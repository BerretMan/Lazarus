//! Recording of a voice message. Nothing touches the disk or the network: the app receives the file once it asks to
//! stop.
use crate::motor::{FRAME, Own, SAMPLE_RATE};
use crate::sound::{self, Chat, File, RESUMPTION, lock_guard};
use lazarus_voice::Coder;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Beyond that, the recording stops by itself and waits to be sent.
const MAX_DURATION: u32 = 15 * 60_000;
/// One point of the curve every tenth of a second.
const POINT: usize = 10;
/// Without a single sound from the microphone after this time, it doesn't work.
const SILENT: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    /// The system asks for the right to use the microphone, or opens it.
    Wait,
    Stored,
    /// Ogg Opus file and duration in milliseconds.
    Finished(Vec<u8>, u32),
    Failure(String),
}

struct State {
    stage: Stage,
    duration: u32,
    levels: Vec<f32>,
}

/// A recording in progress; dropping it abandons it.
pub struct Dictation {
    state: Arc<Mutex<State>>,
    finish: Arc<AtomicBool>,
    _chat: Option<Chat>,
}

impl Dictation {
    /// `wake`: called when there is something new to show.
    pub fn begin(wake: impl Fn() + Send + 'static) -> Self {
        Self::with(crate::mic_allowed, sound::mic, wake)
    }

    fn with<M: 'static>(
        allowed: fn() -> bool,
        open: impl Fn(&File, &Arc<AtomicBool>) -> Option<M> + Send + 'static,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        let state = Arc::new(Mutex::new(State { stage: Stage::Wait, duration: 0, levels: vec![] }));
        let finish = Arc::new(AtomicBool::new(false));
        let (e, f) = (state.clone(), finish.clone());
        let chat = sound::chat("dictation", move |stop| {
            let r = if allowed() { store(stop, &f, &e, open, &wake) } else { Err("Microphone access isn't allowed.".into()) };
            lock_guard(&e).stage = match r {
                Ok((o, d)) => Stage::Finished(o, d),
                Err(t) => Stage::Failure(t),
            };
            wake();
        });
        if chat.is_none() {
            lock_guard(&state).stage = Stage::Failure("Recording isn't possible.".into());
        }
        Self { state, finish, _chat: chat }
    }

    /// Asks for the file: `stage` becomes `Finished` shortly after.
    pub fn finish(&self) {
        self.finish.store(true, Relaxed);
    }

    pub fn stage(&self) -> Stage {
        lock_guard(&self.state).stage.clone()
    }

    pub fn duration(&self) -> Duration {
        Duration::from_millis(lock_guard(&self.state).duration.into())
    }

    /// The last `n` levels, from 0 to 1.
    pub fn levels(&self, n: usize) -> Vec<f32> {
        let e = lock_guard(&self.state);
        e.levels[e.levels.len().saturating_sub(n)..].to_vec()
    }
}

fn store<M>(
    stop: &AtomicBool,
    finish: &AtomicBool,
    state: &Mutex<State>,
    open: impl Fn(&File, &Arc<AtomicBool>) -> Option<M>,
    wake: &impl Fn(),
) -> Result<(Vec<u8>, u32), String> {
    let silent = || "The microphone isn't responding. Check that it is plugged in and allowed.".to_string();
    let (file, lost_one) = (File::default(), Arc::new(AtomicBool::new(false)));
    let (mut coder, mut own) = (Coder::new()?, Own::new());
    let mut stream = open(&file, &lost_one);
    let mut attempt = Instant::now();
    let beginning = Instant::now();
    let (mut force, mut frames, mut heard) = (0.0f32, 0, false);
    loop {
        if stop.load(Relaxed) {
            return Err(String::new());
        }
        // Read before emptying the queue: what was said before the stop is part of it.
        let end = finish.load(Relaxed);
        loop {
            let mut t = [0.0; FRAME];
            {
                let mut f = lock_guard(&file);
                if f.len() < FRAME {
                    break;
                }
                t.iter_mut().zip(f.drain(..FRAME)).for_each(|(a, b)| *a = b);
            }
            heard = true;
            let net = own.pass_on(&t);
            coder.push_out(&net)?;
            force += net.iter().map(|x| x * x).sum::<f32>();
            frames += 1;
            if frames == POINT {
                let mut e = lock_guard(state);
                e.stage = Stage::Stored;
                e.duration = coder.milliseconds();
                e.levels.push(((force / (POINT * FRAME) as f32).sqrt() * 5.0).sqrt().min(1.0));
                (force, frames) = (0.0, 0);
                drop(e);
                wake();
            }
        }
        if end || coder.milliseconds() >= MAX_DURATION {
            // Close the microphone first: its indicator goes off as soon as it stops.
            drop(stream);
            let d = coder.milliseconds();
            return if heard { coder.finish().map(|o| (o, d)) } else { Err(silent()) };
        }
        if !heard && beginning.elapsed() > SILENT {
            return Err(silent());
        }
        // An unplugged headset: the rest is recorded with the microphone that remains.
        if (lost_one.load(Relaxed) || stream.is_none()) && attempt.elapsed() > RESUMPTION {
            lost_one.store(false, Relaxed);
            drop(stream);
            stream = open(&file, &lost_one);
            attempt = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

const _: () = assert!(SAMPLE_RATE == lazarus_voice::SAMPLE_RATE);

#[cfg(test)]
mod tests {
    use super::*;

    fn await_it(d: &Dictation, f: impl Fn(&Stage) -> bool) -> Stage {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let e = d.stage();
            if f(&e) {
                return e;
            }
            assert!(Instant::now() < end, "too long");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Two seconds of voice at once, like a microphone emptied late.
    fn fake(file: &File, _: &Arc<AtomicBool>) -> Option<()> {
        lock_guard(file).extend((0..96_000).map(|i| (i as f32 * 200.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin() * 0.2));
        Some(())
    }

    #[test]
    fn stores_then_returns_the_file() {
        let d = Dictation::with(|| true, fake, || {});
        await_it(&d, |e| *e == Stage::Stored);
        d.finish();
        let Stage::Finished(o, ms) = await_it(&d, |e| matches!(e, Stage::Finished(..))) else { unreachable!() };
        assert_eq!((ms, d.duration()), (2000, Duration::from_secs(2)));
        assert_eq!(lazarus_voice::read(&o).unwrap().milliseconds(), 2000);
        assert!(d.levels(5).len() == 5 && d.levels(5).iter().all(|n| *n > 0.2), "{:?}", d.levels(5));
    }

    #[test]
    fn refusal_and_missing_mic() {
        let d = Dictation::with(|| false, fake, || {});
        assert_eq!(await_it(&d, |e| *e != Stage::Wait), Stage::Failure("Microphone access isn't allowed.".into()));
        // Stop requested although nothing ever arrived.
        let d = Dictation::with(|| true, |_: &File, _: &Arc<AtomicBool>| None::<()>, || {});
        d.finish();
        assert!(matches!(await_it(&d, |e| *e != Stage::Wait), Stage::Failure(t) if t.contains("micro")));
    }
}
