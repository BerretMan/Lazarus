//! Playback of an MP4 video: H.264 images decoded ahead in one thread, its AAC in another, a single clock. `Voice`
//! plays a voice message in the same way, without an image.
use crate::decoding::{Track, pixels};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui::{self, Color32, ColorImage, TextureHandle, Vec2, vec2};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

/// Images ready in advance.
const LEAD: usize = 5;
/// An image later than that is skipped, but never too many in a row: a slow machine shows something at least.
const LATENESS: f64 = 0.12;
const JUMPS: u32 = 6;
/// Sound kept in memory: ten minutes.
const MAX_SOUND: usize = 600;
/// Beyond that, the image is halved before being shown.
const SIDE: usize = 2000;

struct Clock {
    base: f64,
    /// `None`: stopped.
    from: Option<Instant>,
}

impl Clock {
    fn position(&self) -> f64 {
        self.base + self.from.map_or(0.0, |d| d.elapsed().as_secs_f64())
    }
}

#[derive(Default)]
struct Sound {
    sample_rate: f64,
    /// One, or two interleaved.
    lanes: usize,
    rest_part: Vec<i16>,
}

impl Sound {
    /// Left (0) or right (1), between two samples.
    fn read(&self, n: usize, remainder: f32, side: usize) -> f32 {
        let k = side.min(self.lanes.max(1) - 1);
        match self.rest_part.get((n + 1) * self.lanes + k) {
            Some(b) => (f32::from(self.rest_part[n * self.lanes + k]) * (1.0 - remainder) + f32::from(*b) * remainder) / 32768.0,
            None => 0.0,
        }
    }
}

struct Sharing {
    clock: Mutex<Clock>,
    /// Where to resume, and number of this request.
    jump: Mutex<(u64, f64)>,
    halt: AtomicBool,
    silent: AtomicBool,
    audible: AtomicBool,
    sound: Mutex<Sound>,
}

fn take<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Got {
    /// Duration, in seconds, and quarter turns.
    Ready(f64, u8),
    Image(u64, f64, ColorImage),
    Failure,
}

pub struct Player {
    p: Arc<Sharing>,
    rx: mpsc::Receiver<Got>,
    following_one: Option<(f64, ColorImage)>,
    texture: Option<TextureHandle>,
    pub duration: f64,
    pub quarters: u8,
    pub failure: bool,
    /// What the user wants; the clock also waits for the first image.
    plays: bool,
    awaits: bool,
    prompt: u64,
    #[cfg(test)]
    views: u32,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.p.halt.store(true, Relaxed);
    }
}

impl Player {
    pub fn open(path: std::path::PathBuf, silent: bool, ctx: &egui::Context) -> Self {
        let (tx, rx) = mpsc::sync_channel(LEAD);
        let p = Arc::new(Sharing {
            clock: Mutex::new(Clock { base: 0.0, from: None }),
            jump: Mutex::new((0, 0.0)),
            halt: AtomicBool::new(false),
            silent: AtomicBool::new(silent),
            audible: AtomicBool::new(false),
            sound: Mutex::default(),
        });
        let (q, ctx) = (p.clone(), ctx.clone());
        std::thread::spawn(move || {
            let tell = |r: Got| {
                let _ = tx.send(r);
                ctx.request_repaint();
            };
            // A decoder panicking on a booby-trapped file only costs this video.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let o: Arc<[u8]> = std::fs::read(&path).ok()?.into();
                let track = Track::read(&o).ok().filter(|p| !p.images.is_empty())?;
                tell(Got::Ready(track.duration, track.quarters));
                let (o2, q2) = (o.clone(), q.clone());
                std::thread::spawn(move || {
                    if add_sound(o2, &q2).is_none() {
                        log::info!("video played without sound");
                    }
                });
                decoder(&o, &track, &q, &tx, &ctx)
            }));
            if !matches!(r, Ok(Some(()))) {
                tell(Got::Failure);
            }
        });
        Self {
            p,
            rx,
            following_one: None,
            texture: None,
            duration: 0.0,
            quarters: 0,
            failure: false,
            plays: true,
            awaits: true,
            prompt: 0,
            #[cfg(test)]
            views: 0,
        }
    }

    pub fn position(&self) -> f64 {
        take(&self.p.clock).position().min(self.duration)
    }

    pub fn plays(&self) -> bool {
        self.plays
    }

    pub fn silent(&self) -> bool {
        self.p.silent.load(Relaxed)
    }

    pub fn cut_off(&self, silent: bool) {
        self.p.silent.store(silent, Relaxed);
    }

    /// The video has a soundtrack we can play.
    pub fn audible(&self) -> bool {
        self.p.audible.load(Relaxed)
    }

    /// Play or pause; at the end, starts again from the beginning.
    pub fn toggle(&mut self) {
        self.plays = !self.plays;
        if self.plays && self.duration > 0.0 && self.position() >= self.duration - 0.05 {
            return self.go_there(0.0);
        }
        self.set_setting();
    }

    pub fn go_there(&mut self, t: f64) {
        let t = t.clamp(0.0, (self.duration - 0.05).max(0.0));
        self.prompt += 1;
        self.awaits = true;
        self.following_one = None;
        *take(&self.p.clock) = Clock { base: t, from: None };
        *take(&self.p.jump) = (self.prompt, t);
    }

    fn set_setting(&self) {
        let mut h = take(&self.p.clock);
        h.base = h.position();
        h.from = (self.plays && !self.awaits).then(Instant::now);
    }

    /// To be called at each pass: the image of the moment, and its size before rotation.
    pub fn image(&mut self, ctx: &egui::Context) -> Option<(egui::TextureId, Vec2)> {
        loop {
            if self.following_one.is_none() {
                match self.rx.try_recv() {
                    Ok(Got::Ready(d, q)) => (self.duration, self.quarters) = (d, q),
                    Ok(Got::Failure) => self.failure = true,
                    Ok(Got::Image(n, t, i)) if n == self.prompt => self.following_one = Some((t, i)),
                    // Decoded before a jump.
                    Ok(Got::Image(..)) => {}
                    Err(_) => break,
                }
                continue;
            }
            let gap = self.following_one.as_ref().map_or(0.0, |s| s.0) - self.position();
            if !self.awaits && gap > 0.0 {
                if self.plays {
                    ctx.request_repaint_after(Duration::from_secs_f64(gap.min(0.5)));
                }
                break;
            }
            if let Some((_, i)) = self.following_one.take() {
                #[cfg(test)]
                {
                    self.views += 1;
                }
                match &mut self.texture {
                    Some(x) => x.set(i, egui::TextureOptions::LINEAR),
                    None => self.texture = Some(ctx.load_texture("film", i, egui::TextureOptions::LINEAR)),
                }
            }
            if std::mem::take(&mut self.awaits) {
                self.set_setting();
            }
        }
        if self.plays && !self.awaits {
            if self.duration > 0.0 && self.position() >= self.duration {
                self.plays = false;
                self.set_setting();
            }
            // The bar moves, and an image may arrive.
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.texture.as_ref().map(|t| (t.id(), t.size_vec2()))
    }

    /// Displayed size, rotation included.
    pub fn standing(&self, t: Vec2) -> Vec2 {
        if self.quarters % 2 == 1 { vec2(t.y, t.x) } else { t }
    }
}

/// Voice message being played. Stops when it is dropped.
pub struct Voice {
    p: Arc<Sharing>,
    /// What the sound thread says: `None`, not ready yet; false, nothing to hear.
    ready: Arc<Mutex<Option<bool>>>,
    duration: f64,
    plays: bool,
    awaits: bool,
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.p.halt.store(true, Relaxed);
    }
}

impl Voice {
    /// Starts at `t` seconds; `duration`: that of the whole sound.
    pub fn open(path: std::path::PathBuf, t: f64, duration: f64, ctx: &egui::Context) -> Self {
        let p = Arc::new(Sharing {
            clock: Mutex::new(Clock { base: t, from: None }),
            jump: Mutex::default(),
            halt: AtomicBool::new(false),
            silent: AtomicBool::new(false),
            audible: AtomicBool::new(true),
            sound: Mutex::default(),
        });
        let ready = Arc::new(Mutex::new(None));
        let (q, tell, ctx) = (p.clone(), ready.clone(), ctx.clone());
        std::thread::spawn(move || {
            let exit = (|| {
                let s = lazarus_voice::read(&std::fs::read(path).ok()?).ok()?;
                *take(&q.sound) = Sound { sample_rate: f64::from(s.sample_rate), lanes: 1, rest_part: s.rest_part };
                speaker(&q)
            })();
            *take(&tell) = Some(exit.is_some());
            ctx.request_repaint();
            while exit.is_some() && !q.halt.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(30));
            }
        });
        Self { p, ready, duration, plays: true, awaits: true }
    }

    pub fn plays(&self) -> bool {
        self.plays
    }

    pub fn awaits(&self) -> bool {
        self.awaits
    }

    pub fn position(&self) -> f64 {
        take(&self.p.clock).position().min(self.duration)
    }

    pub fn toggle(&mut self) {
        self.plays = !self.plays;
        self.go_there(self.position());
    }

    pub fn go_there(&mut self, t: f64) {
        let from = (self.plays && !self.awaits).then(Instant::now);
        *take(&self.p.clock) = Clock { base: t.clamp(0.0, self.duration), from };
    }

    /// To be called at each pass. `Some`: finished; false if nothing could be played.
    pub fn follow_up(&mut self, ctx: &egui::Context) -> Option<bool> {
        if self.awaits {
            match *take(&self.ready) {
                None => return None,
                Some(false) => return Some(false),
                Some(true) => self.awaits = false,
            }
            self.go_there(self.position());
        }
        if self.plays {
            if self.position() >= self.duration {
                return Some(true);
            }
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        None
    }
}

enum RestPart {
    GoOn,
    /// The user went elsewhere in the video.
    Skip,
    HaltNow,
}

/// Decodes from the last resume point, again and again, until closing. `None`: nothing readable.
fn decoder(o: &[u8], track: &Track, p: &Sharing, tx: &mpsc::SyncSender<Got>, ctx: &egui::Context) -> Option<()> {
    let mut shown_ones = 0u64;
    loop {
        let (prompt, target_one) = *take(&p.jump);
        let state = || match () {
            () if p.halt.load(Relaxed) => RestPart::HaltNow,
            () if take(&p.jump).0 != prompt => RestPart::Skip,
            () => RestPart::GoOn,
        };
        // Last complete image before the target.
        let departure = track.images.iter().rposition(|i| i.complete && i.instant <= target_one).unwrap_or(0);
        let directive = track.directive(departure);
        let (mut given_back, mut skipped) = (0, 0);
        let mut show = |y: &openh264::decoder::DecodedYUV<'_>| -> RestPart {
            let (t, duration) = directive.get(given_back).copied().unwrap_or((track.duration, 0.0));
            given_back += 1;
            if t + duration <= target_one && given_back < directive.len() {
                return state();
            }
            let running_late = {
                let h = take(&p.clock);
                h.from.is_some() && h.position() - t > LATENESS
            };
            if running_late && skipped < JUMPS && given_back < directive.len() {
                skipped += 1;
                return state();
            }
            skipped = 0;
            let Some((l, h, b)) = pixels(y) else { return state() };
            let mut image = Got::Image(prompt, t, colors(l, h, &b));
            shown_ones += 1;
            loop {
                match state() {
                    RestPart::GoOn => {}
                    s => return s,
                }
                match tx.try_send(image) {
                    Ok(()) => {
                        ctx.request_repaint();
                        return RestPart::GoOn;
                    }
                    Err(mpsc::TrySendError::Full(i)) => image = i,
                    Err(mpsc::TrySendError::Disconnected(_)) => return RestPart::HaltNow,
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        };
        let mut d = Track::decoder().ok()?;
        let mut rest_part = RestPart::GoOn;
        for n in departure..track.images.len() {
            rest_part = match track.packet(o, n).map(|b| d.decode(&b)) {
                Some(Ok(Some(y))) => show(&y),
                Some(_) => state(),
                None => break,
            };
            if !matches!(rest_part, RestPart::GoOn) {
                break;
            }
        }
        if matches!(rest_part, RestPart::GoOn)
            && let Ok(remainder) = d.flush_remaining()
        {
            for y in &remainder {
                rest_part = show(y);
                if !matches!(rest_part, RestPart::GoOn) {
                    break;
                }
            }
        }
        if shown_ones == 0 && matches!(rest_part, RestPart::GoOn) {
            return None;
        }
        // End of the video: wait for a step back or for closing.
        while let RestPart::GoOn = rest_part {
            std::thread::sleep(Duration::from_millis(30));
            rest_part = state();
        }
        if let RestPart::HaltNow = rest_part {
            return Some(());
        }
    }
}

fn colors(l: usize, h: usize, b: &[u8]) -> ColorImage {
    let step = if l.max(h) > SIDE { 2 } else { 1 };
    let size = [l / step, h / step];
    if step == 1 {
        return ColorImage::from_rgba_premultiplied(size, b);
    }
    let mut px = Vec::with_capacity(size[0] * size[1]);
    for y in 0..size[1] {
        for x in 0..size[0] {
            let i = (y * step * l + x * step) * 4;
            px.push(Color32::from_rgb(b[i], b[i + 1], b[i + 2]));
        }
    }
    ColorImage::new(size, px)
}

/// Decodes all the sound ahead, which makes pause and jumps immediate. `None`: no sound, or unreadable.
fn add_sound(o: Arc<[u8]>, p: &Arc<Sharing>) -> Option<()> {
    use symphonia::core::{audio::SampleBuffer, codecs, formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint};
    let stream = MediaSourceStream::new(Box::new(std::io::Cursor::new(o)), Default::default());
    let read_it = symphonia::default::get_probe().format(
        Hint::new().with_extension("mp4"),
        stream,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    );
    let mut f = read_it.ok()?.format;
    // The MP4 reader also gives the video track, without recognising it.
    let track = f.tracks().iter().find(|t| t.codec_params.codec == codecs::CODEC_TYPE_AAC)?;
    let id = track.id;
    let mut d = symphonia::default::get_codecs().make(&track.codec_params, &codecs::DecoderOptions::default()).ok()?;
    let mut exit = None;
    while let Ok(packet) = f.next_packet() {
        if p.halt.load(Relaxed) {
            return Some(());
        }
        if packet.track_id() != id {
            continue;
        }
        let Ok(a) = d.decode(&packet) else { continue };
        let (shape, n) = (*a.spec(), a.capacity() as u64);
        let lanes = shape.channels.count();
        let mut b = SampleBuffer::<i16>::new(n, shape);
        b.copy_interleaved_ref(a);
        let mut s = take(&p.sound);
        (s.sample_rate, s.lanes) = (f64::from(shape.rate), 2);
        s.rest_part.extend(b.samples().chunks_exact(lanes.max(1)).flat_map(|v| [v[0], v[usize::from(lanes > 1)]]));
        let full_shape = s.rest_part.len() > 2 * MAX_SOUND * shape.rate as usize;
        drop(s);
        if exit.is_none() {
            exit = Some(speaker(p)?);
            p.audible.store(true, Relaxed);
        }
        if full_shape {
            break;
        }
    }
    let _exit = exit?;
    while !p.halt.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
    Some(())
}

fn speaker(p: &Arc<Sharing>) -> Option<cpal::Stream> {
    let a = cpal::default_host().default_output_device()?;
    let c = a.default_output_config().ok()?;
    let f = c.sample_format();
    let c: cpal::StreamConfig = c.into();
    match f {
        cpal::SampleFormat::F32 => play::<f32>(&a, c, p.clone()),
        cpal::SampleFormat::I16 => play::<i16>(&a, c, p.clone()),
        cpal::SampleFormat::I32 => play::<i32>(&a, c, p.clone()),
        cpal::SampleFormat::U8 => play::<u8>(&a, c, p.clone()),
        _ => None,
    }
}

fn play<T: cpal::SizedSample + cpal::FromSample<f32>>(a: &cpal::Device, c: cpal::StreamConfig, p: Arc<Sharing>) -> Option<cpal::Stream> {
    let (lanes, sample_rate) = (usize::from(c.channels).max(1), f64::from(c.sample_rate));
    let mut cursor = 0.0;
    let give_back = move |exit: &mut [T], i: &cpal::OutputCallbackInfo| {
        let t = i.timestamp();
        let latency = t.playback.duration_since(t.callback).as_secs_f64().min(0.5);
        fill_up(
            &p,
            &mut cursor,
            latency,
            sample_rate,
            exit.chunks_mut(lanes).map(|v| {
                move |g: f32, d: f32| {
                    let alone_one = v.len() == 1;
                    for (n, x) in v.iter_mut().enumerate() {
                        *x = T::from_sample(match n {
                            0 if alone_one => (g + d) / 2.0,
                            0 => g,
                            1 => d,
                            _ => 0.0,
                        });
                    }
                }
            }),
        );
    };
    let s = a.build_output_stream(c, give_back, |e| log::warn!("sound: {e}"), None).ok()?;
    s.play().ok()?;
    Some(s)
}

/// Fills the output with the sound of the instant given by the clock; `cursor` moves by itself as long as it stays
/// close to it.
fn fill_up<F: FnMut(f32, f32)>(p: &Sharing, cursor: &mut f64, latency: f64, sample_rate: f64, exit: impl Iterator<Item = F>) {
    // Never any waiting in the sound thread: a lock that is taken costs a short silence.
    let instant = p.clock.try_lock().ok().filter(|h| h.from.is_some()).map(|h| h.position() + latency);
    let sound = p.sound.try_lock().ok();
    let (Some(t), Some(sound)) = (instant, sound.filter(|s| s.sample_rate > 0.0)) else {
        exit.for_each(|mut f| f(0.0, 0.0));
        return;
    };
    let wanted_one = t * sound.sample_rate;
    if (*cursor - wanted_one).abs() > 0.08 * sound.sample_rate {
        *cursor = wanted_one;
    }
    let silent = p.silent.load(Relaxed);
    for mut f in exit {
        let (n, r) = (*cursor as usize, cursor.fract() as f32);
        let v = |k: usize| if silent { 0.0 } else { sound.read(n, r, k) };
        f(v(0), v(1));
        *cursor += sound.sample_rate / sample_rate;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILM: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../lazarus-core/demo/film.mp4");

    fn await_it(l: &mut Player, ctx: &egui::Context, f: impl Fn(&Player) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f(l) {
            assert!(Instant::now() < end, "too long, position {}", l.position());
            l.image(ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn playback_pause_and_jumps() {
        let ctx = egui::Context::default();
        let mut l = Player::open(FILM.into(), true, &ctx);
        await_it(&mut l, &ctx, |l| l.texture.is_some());
        assert!((l.duration - 6.0).abs() < 0.1, "{}", l.duration);
        assert_eq!(l.image(&ctx).unwrap().1, vec2(360.0, 640.0));
        await_it(&mut l, &ctx, |l| l.position() > 0.3);
        l.toggle();
        let t = l.position();
        std::thread::sleep(Duration::from_millis(60));
        assert!(!l.plays() && l.position() == t);
        // While paused, a jump shows the image asked for without resuming playback.
        l.go_there(4.5);
        await_it(&mut l, &ctx, |l| !l.awaits);
        assert!(!l.plays() && (l.position() - 4.5).abs() < 0.001);
        l.toggle();
        l.go_there(5.8);
        await_it(&mut l, &ctx, |l| !l.plays());
        assert!((l.position() - l.duration).abs() < 0.1);
        l.toggle();
        await_it(&mut l, &ctx, |l| l.plays() && !l.awaits && l.position() < 1.0);
    }

    /// `LAZARUS_FILM=/path.mp4 cargo test … real_film -- --ignored --nocapture`: silent, on the real sound output.
    #[test]
    #[ignore = "needs a file"]
    fn real_film() {
        let ctx = egui::Context::default();
        let mut l = Player::open(std::env::var("LAZARUS_FILM").unwrap().into(), true, &ctx);
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            l.image(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("{:.2} s of {:.2}, {} images, sound {}", l.position(), l.duration, l.views, l.audible());
        assert!(!l.failure && l.views > 0);
    }

    /// The decoder resumes at a complete image, but only returns what follows the target, in order.
    #[test]
    fn times_of_images() {
        let o = std::fs::read(FILM).unwrap();
        let track = Track::read(&o).unwrap();
        assert!(track.images.iter().filter(|i| i.complete).count() > 1, "the film must have several resume points");
        for target_one in [0.0, 1.0, 3.21] {
            let p = Sharing {
                clock: Mutex::new(Clock { base: target_one, from: None }),
                jump: Mutex::new((0, target_one)),
                halt: AtomicBool::new(false),
                silent: AtomicBool::new(true),
                audible: AtomicBool::new(false),
                sound: Mutex::default(),
            };
            let (tx, rx) = mpsc::sync_channel(LEAD);
            let mut seen_ones = vec![];
            std::thread::scope(|s| {
                let ctx = egui::Context::default();
                let (o, track, q) = (&o, &track, &p);
                s.spawn(move || decoder(o, track, q, &tx, &ctx));
                while let Ok(Got::Image(_, t, _)) = rx.recv_timeout(Duration::from_secs(3)) {
                    seen_ones.push(t);
                    if t > 5.95 {
                        break;
                    }
                }
                p.halt.store(true, Relaxed);
            });
            assert!((seen_ones[0] - target_one).abs() < 0.04, "{target_one}: {}", seen_ones[0]);
            assert!(seen_ones.windows(2).all(|w| (w[1] - w[0] - 1.0 / 30.0).abs() < 0.002));
            assert!((seen_ones.len() as f64 - (6.0 - target_one) * 30.0).abs() < 2.0, "{} images", seen_ones.len());
        }
    }

    #[test]
    fn sound_on_time() {
        let p = Sharing {
            clock: Mutex::new(Clock { base: 1.0, from: None }),
            jump: Mutex::new((0, 0.0)),
            halt: AtomicBool::new(false),
            silent: AtomicBool::new(false),
            audible: AtomicBool::new(false),
            // Each sample equals its rank: we read the instant played.
            sound: Mutex::new(Sound { sample_rate: 1000.0, lanes: 2, rest_part: (0..3000).flat_map(|n| [n, n]).collect() }),
        };
        let mut c = 0.0;
        let mut pull = |p: &Sharing, n: usize| {
            let mut v = vec![0.0f32; n];
            fill_up(p, &mut c, 0.0, 2000.0, v.iter_mut().map(|x| move |g: f32, _: f32| *x = g * 32768.0));
            v
        };
        assert!(pull(&p, 10).iter().all(|x| *x == 0.0), "paused: silence");
        take(&p.clock).from = Some(Instant::now());
        let v = pull(&p, 40);
        assert!((v[0] - 1000.0).abs() < 60.0 && (v[39] - v[0] - 19.5).abs() < 0.1, "{v:?}");
        // What follows carries on without a hole.
        assert!((pull(&p, 1)[0] - v[39] - 0.5).abs() < 0.1);
        p.silent.store(true, Relaxed);
        assert_eq!(pull(&p, 1), [0.0]);
        take(&p.clock).base = 10.0;
        assert_eq!(pull(&p, 5), [0.0; 5], "after the end of the sound");
    }
}
