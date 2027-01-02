//! Microphone and speaker. One thread per call runs the `Motor`; the system's threads only fill and empty two short
//! queues.
use crate::SettingsTable;
use crate::buffer::Buffer;
use crate::motor::{FRAME, Motor, SAMPLE_RATE};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Sound ready in advance for the speaker: forty milliseconds, more if the device asks for more at once.
const LEAD: usize = 4 * FRAME;
const MAX_LEAD: usize = 20 * FRAME;
/// Microphone frames processed between two visits to the speaker.
const TAKES: usize = 3;
/// Beyond that, the thread is running late: better to lose the past (half a second).
const FILE: usize = 24_000;
/// An unplugged headset: another try with what remains.
pub(crate) const RESUMPTION: Duration = Duration::from_millis(700);

pub(crate) fn lock_guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) type File = Arc<Mutex<VecDeque<f32>>>;

/// What the audio exchanges with the connection.
pub struct Exchange {
    pub sending: mpsc::Sender<Vec<u8>>,
    pub buffer: Arc<Mutex<Buffer>>,
    pub settings_table: Arc<SettingsTable>,
}

/// Stops when it is dropped.
pub struct Chat(Arc<AtomicBool>);

impl Drop for Chat {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

pub(crate) fn chat(name: &str, f: impl FnOnce(&AtomicBool) + Send + 'static) -> Option<Chat> {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    match std::thread::Builder::new().name(name.into()).spawn(move || f(&s)) {
        Ok(_) => Some(Chat(stop)),
        Err(e) => {
            log::error!("call: sound thread: {e}");
            None
        }
    }
}

/// Changes the sample rate, by interpolation.
struct Cadence {
    step: f64,
    pos: f64,
    before: f32,
}

impl Cadence {
    fn new(de: u32, toward: u32) -> Self {
        Self { step: f64::from(de) / f64::from(toward), pos: 0.0, before: 0.0 }
    }

    fn push_out(&mut self, x: f32, mut f: impl FnMut(f32)) {
        while self.pos < 1.0 {
            f(self.before + (x - self.before) * self.pos as f32);
            self.pos += self.step;
        }
        self.pos -= 1.0;
        self.before = x;
    }

    /// One output sample, drawing what it takes from `source`.
    fn pull(&mut self, current_one: &mut f32, mut source: impl FnMut() -> f32) -> f32 {
        while self.pos >= 1.0 {
            self.before = *current_one;
            *current_one = source();
            self.pos -= 1.0;
        }
        let y = self.before + (*current_one - self.before) * self.pos as f32;
        self.pos += self.step;
        y
    }
}

/// Empties the speaker's queue. `missing`: samples asked for too early, once playback has started.
fn draw_from(file: File, missing: Arc<AtomicUsize>) -> impl FnMut() -> f32 + Send + 'static {
    let mut started = false;
    move || match lock_guard(&file).pop_front() {
        Some(x) => {
            started = true;
            x
        }
        None => {
            missing.fetch_add(usize::from(started), Relaxed);
            0.0
        }
    }
}

/// Lead to hold after running short of `n` samples: what it takes, in whole frames.
fn lengthen(lead: usize, n: usize) -> usize {
    (lead + n.div_ceil(FRAME) * FRAME).min(MAX_LEAD)
}

/// A passing failure (late thread) cuts nothing; a device that vanished requires opening another one.
fn watch(lost_one: &Arc<AtomicBool>) -> impl FnMut(cpal::Error) + Send + 'static {
    use cpal::ErrorKind as K;
    let lost_one = lost_one.clone();
    move |e| {
        if matches!(e.kind(), K::DeviceNotAvailable | K::StreamInvalidated | K::DeviceChanged | K::HostUnavailable) {
            lost_one.store(true, Relaxed);
        }
        log::warn!("call: sound: {e}");
    }
}

macro_rules! by_format {
    ($format:expr, $f:ident($($a:expr),*)) => {
        match $format {
            cpal::SampleFormat::F32 => $f::<f32>($($a),*),
            cpal::SampleFormat::I16 => $f::<i16>($($a),*),
            cpal::SampleFormat::I32 => $f::<i32>($($a),*),
            cpal::SampleFormat::U8 => $f::<u8>($($a),*),
            _ => None,
        }
    };
}

pub(crate) fn mic(file: &File, lost_one: &Arc<AtomicBool>) -> Option<cpal::Stream> {
    let a = cpal::default_host().default_input_device()?;
    let c = a.default_input_config().ok()?;
    by_format!(c.sample_format(), listen(&a, c.into(), file.clone(), lost_one))
}

fn listen<T: cpal::SizedSample>(a: &cpal::Device, c: cpal::StreamConfig, file: File, lost_one: &Arc<AtomicBool>) -> Option<cpal::Stream>
where
    f32: cpal::FromSample<T>,
{
    use cpal::Sample;
    let lanes = usize::from(c.channels).max(1);
    let mut cadence = Cadence::new(c.sample_rate, SAMPLE_RATE);
    let read = move |b: &[T], _: &cpal::InputCallbackInfo| {
        let mut f = lock_guard(&file);
        for v in b.chunks(lanes) {
            let x = v.iter().map(|x| f32::from_sample(*x)).sum::<f32>() / lanes as f32;
            cadence.push_out(x, |y| f.push_back(y));
        }
        let too_much = f.len().saturating_sub(FILE);
        f.drain(..too_much);
    };
    let s = a.build_input_stream(c, read, watch(lost_one), None).ok()?;
    s.play().ok()?;
    Some(s)
}

/// `source`: one sample at 48 kHz per call, from the system's thread.
fn speaker<S: FnMut() -> f32 + Send + 'static>(source: S, lost_one: &Arc<AtomicBool>) -> Option<cpal::Stream> {
    let a = cpal::default_host().default_output_device()?;
    let c = a.default_output_config().ok()?;
    by_format!(c.sample_format(), play(&a, c.into(), source, lost_one))
}

fn play<T: cpal::SizedSample + cpal::FromSample<f32>>(
    a: &cpal::Device,
    c: cpal::StreamConfig,
    mut source: impl FnMut() -> f32 + Send + 'static,
    lost_one: &Arc<AtomicBool>,
) -> Option<cpal::Stream> {
    let lanes = usize::from(c.channels).max(1);
    let (mut cadence, mut current_one) = (Cadence::new(SAMPLE_RATE, c.sample_rate), 0.0);
    let give_back = move |b: &mut [T], _: &cpal::OutputCallbackInfo| {
        for v in b.chunks_mut(lanes) {
            let x = T::from_sample(cadence.pull(&mut current_one, &mut source));
            v.iter_mut().enumerate().for_each(|(i, y)| *y = if i < 2 { x } else { T::EQUILIBRIUM });
        }
    };
    let s = a.build_output_stream(c, give_back, watch(lost_one), None).ok()?;
    s.play().ok()?;
    Some(s)
}

/// Opens the microphone and the speaker, and carries the voice until the result is dropped.
pub fn talk(e: Exchange) -> Option<Chat> {
    chat("appel", move |stop| {
        let mut motor = match Motor::new() {
            Ok(m) => m,
            Err(x) => return log::error!("call: encoder: {x}"),
        };
        let (entry, exit) = (File::default(), File::default());
        let (lost_one, missing) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let mut lead = LEAD;
        let open = || {
            let hp = speaker(draw_from(exit.clone(), missing.clone()), &lost_one);
            let m = mic(&entry, &lost_one);
            e.settings_table.no_mic.store(m.is_none(), Relaxed);
            (m, hp)
        };
        let mut stream = open();
        let mut attempt = Instant::now();
        // Without a microphone, silence leaves at the pace of the clock: the other side sees that the connection holds.
        let mut clock = Instant::now();
        while !stop.load(Relaxed) {
            if (lost_one.load(Relaxed) || stream.0.is_none() || stream.1.is_none()) && attempt.elapsed() > RESUMPTION {
                lost_one.store(false, Relaxed);
                // Close before opening again: some systems only lend the microphone once.
                drop(stream);
                stream = open();
                attempt = Instant::now();
            }
            if lock_guard(&entry).len() >= FRAME {
                clock = Instant::now();
            } else if clock.elapsed() > Duration::from_millis(if stream.0.is_none() { 10 } else { 300 }) {
                clock += Duration::from_millis(10);
                lock_guard(&entry).extend([0.0; FRAME]);
            }
            // No more at a time: on a device that is too slow, the other person's voice goes before mine.
            for _ in 0..TAKES {
                let mut t = [0.0; FRAME];
                {
                    let mut f = lock_guard(&entry);
                    if f.len() < FRAME {
                        break;
                    }
                    t.iter_mut().zip(f.drain(..FRAME)).for_each(|(a, b)| *a = b);
                }
                let r = &e.settings_table;
                if let Some(p) = motor.capture(&t, r.silent.load(Relaxed), r.distort.load(Relaxed)) {
                    // Connection stuck: late voice is no longer of any use.
                    let _ = e.sending.try_send(p);
                }
            }
            if stream.1.is_some() {
                let n = missing.swap(0, Relaxed);
                if n > 0 && lead < MAX_LEAD {
                    lead = lengthen(lead, n);
                    log::info!("call: {} ms of lead", lead * 1000 / SAMPLE_RATE as usize);
                }
                while lock_guard(&exit).len() < lead {
                    let t = motor.give_back(&mut lock_guard(&e.buffer));
                    lock_guard(&exit).extend(t);
                }
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    })
}

/// Rings until the result is dropped. `incoming`: someone is calling me; otherwise, the waiting tone.
pub fn ring(incoming: bool) -> Option<Chat> {
    chat("ringtone", move |stop| {
        let mut i = 0u64;
        let note = move || {
            let t = i as f32 / SAMPLE_RATE as f32;
            i += 1;
            if incoming { chime(t % 3.0) } else { wait(t % 5.0) }
        };
        let lost_one = Arc::new(AtomicBool::new(false));
        let _stream = speaker(note, &lost_one);
        while !stop.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
        }
    })
}

/// Four notes of a lamellophone, then a silence.
fn chime(t: f32) -> f32 {
    [(0.0, 587.33), (0.18, 739.99), (0.36, 880.0), (0.72, 739.99)]
        .iter()
        .filter(|n| t >= n.0)
        .map(|(d, f)| {
            let t = t - d;
            let s = |k: f32| (std::f32::consts::TAU * f * k * t).sin();
            (s(1.0) + 0.35 * s(2.0) * (-9.0 * t).exp()) * (-5.0 * t).exp() * (t * 400.0).min(1.0) * 0.28
        })
        .sum()
}

fn wait(t: f32) -> f32 {
    let edge_line = (t.min(1.5 - t) * 60.0).clamp(0.0, 1.0);
    (std::f32::consts::TAU * 440.0 * t).sin() * edge_line * 0.06
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device that asks for a hundred milliseconds at once ends up getting all of them.
    #[test]
    fn lead_follows_the_device() {
        let (file, missing) = (File::default(), Arc::new(AtomicUsize::new(0)));
        let mut source = draw_from(file.clone(), missing.clone());
        assert_eq!((source(), missing.load(Relaxed)), (0.0, 0), "nothing has arrived yet");
        let (mut lead, mut cutoffs) = (LEAD, vec![]);
        for _ in 0..5 {
            let l = lock_guard(&file).len();
            lock_guard(&file).extend(vec![1.0; lead - l]);
            let _ = (0..10 * FRAME).map(|_| source()).sum::<f32>();
            let n = missing.swap(0, Relaxed);
            cutoffs.push(n);
            lead = lengthen(lead, n);
        }
        assert_eq!(cutoffs, [6 * FRAME, 0, 0, 0, 0]);
        assert_eq!(lengthen(LEAD, usize::MAX / 2), MAX_LEAD);
    }

    #[test]
    fn cadences() {
        for (de, toward) in [(44_100, 48_000), (16_000, 48_000), (96_000, 48_000), (48_000, 48_000)] {
            let wave = |i: usize, sample_rate: u32| (i as f32 * 300.0 * std::f32::consts::TAU / sample_rate as f32).sin();
            let (mut c, mut l) = (Cadence::new(de, toward), vec![]);
            (0..de as usize).for_each(|i| c.push_out(wave(i, de), |y| l.push(y)));
            assert!(l.len().abs_diff(toward as usize) <= 2, "{de}: {}", l.len());
            let (mut c, mut current_one, mut i) = (Cadence::new(de, toward), 0.0, 0);
            let mut takes = 0u32;
            for _ in 0..toward {
                c.pull(&mut current_one, || {
                    i += 1;
                    takes += 1;
                    wave(i, de)
                });
            }
            assert!(takes.abs_diff(de) <= 2, "{de}: {takes}");
        }
        let (c, a) = ((0..144_000).map(|i| chime(i as f32 / 48_000.0)), (0..240_000).map(|i| wait(i as f32 / 48_000.0)));
        assert!(c.chain(a).all(|x| x.abs() < 0.9));
    }
}
