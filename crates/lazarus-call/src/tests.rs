//! Two phones, a real QUIC connection on this machine, and a fake microphone. The encrypted messages are replaced by
//! handing them over directly.
use super::*;
use crate::motor::{FRAME, Motor};
use std::sync::Mutex;

const ALICE: &str = "alice";
const BOB: &str = "bob";

type Ear = Arc<Mutex<Vec<f32>>>;

/// Microphone that emits a note, speaker that remembers what it plays.
fn fake_sound(note: f32, ear: Ear) -> impl Fn(Exchange) -> Option<Chat> + Send + Sync {
    move |e: Exchange| {
        let ear = ear.clone();
        std::thread::spawn(move || {
            let mut m = Motor::new().unwrap();
            let mut i = 0;
            while !e.sending.is_closed() {
                let t: [f32; FRAME] = std::array::from_fn(|_| {
                    i += 1;
                    (i as f32 * note * std::f32::consts::TAU / 48_000.0).sin() * 0.3
                });
                if let Some(p) = m.capture(&t, e.settings_table.silent.load(Relaxed), e.settings_table.distort.load(Relaxed)) {
                    let _ = e.sending.try_send(p);
                }
                let s = m.give_back(&mut sound::lock_guard(&e.buffer));
                ear.lock().unwrap().extend(s);
                std::thread::sleep(Duration::from_millis(9));
            }
        });
        None
    }
}

struct Duo {
    a: Phone,
    b: Phone,
    exits: [Arc<Mutex<Vec<Exit>>>; 2],
    ear_b: Ear,
    /// Everything that was asked of the app, with who asked for it.
    seen: Vec<(&'static str, Exit)>,
    /// Signals held on their way.
    hold_back: bool,
    on_the_way: Vec<(&'static str, Signal)>,
    _rt: tokio::runtime::Runtime,
}

fn duo() -> Duo {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let ear_b = Ear::default();
    let exits = [(); 2].map(|_| Arc::<Mutex<Vec<Exit>>>::default());
    let tel = |note, o: Ear, i: usize| {
        let tools = Tools { local: true, mic: || true, talk: Box::new(fake_sound(note, o)), ring: |_| None };
        let s = exits[i].clone();
        Phone::with(rt.handle().clone(), Arc::new(|| {}), false, tools, Box::new(move |x| s.lock().unwrap().push(x)))
    };
    let (a, b) = (tel(440.0, Ear::default(), 0), tel(700.0, ear_b.clone(), 1));
    Duo { a, b, exits, ear_b, seen: vec![], hold_back: false, on_the_way: vec![], _rt: rt }
}

impl Duo {
    fn turn(&mut self) {
        for (i, (mine, other)) in [(ALICE, BOB), (BOB, ALICE)].into_iter().enumerate() {
            for s in std::mem::take(&mut *self.exits[i].lock().unwrap()) {
                if let Exit::Signal { conv, signal } = &s {
                    assert_eq!(conv, other);
                    assert!(signal.valid());
                    // As on the network: only text.
                    let t = serde_json::to_string(signal).unwrap();
                    self.on_the_way.push((other, serde_json::from_str(&t).unwrap()));
                }
                self.seen.push((mine, s));
            }
        }
        if !self.hold_back {
            for (a, signal) in std::mem::take(&mut self.on_the_way) {
                let conv = if a == ALICE { BOB } else { ALICE }.to_string();
                let n = call::News::Got { conv, signal, age: 40 };
                if a == ALICE { self.a.receive(n) } else { self.b.receive(n) }
            }
        }
    }

    fn up_until(&mut self, what_part: &str, f: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while !f(self) {
            assert!(Instant::now() < end, "too long: {what_part}; {:?}", self.seen);
            self.turn();
            std::thread::sleep(Duration::from_millis(5));
        }
        // What the last change caused to be asked.
        self.turn();
    }

    fn stages(&self) -> [Option<Stage>; 2] {
        [&self.a, &self.b].map(|t| t.view().map(|v| v.stage))
    }

    fn on_line(&self) -> bool {
        self.stages().iter().all(|e| matches!(e, Some(Stage::Speaks { .. })))
    }

    fn finished(&self) -> bool {
        self.stages() == [None, None]
    }

    fn traces(&self, de: &str) -> Vec<(&str, bool, bool)> {
        self.seen
            .iter()
            .filter(|(q, _)| *q == de)
            .filter_map(
                |(_, s)| if let Exit::Trace { text, mine, missing, .. } = s { Some((text.as_str(), *mine, *missing)) } else { None },
            )
            .collect()
    }

    /// Strength of this note in the last quarter of a second heard by Bob.
    fn note(&self, f: f32) -> f32 {
        let o = self.ear_b.lock().unwrap();
        let s = &o[o.len().saturating_sub(12_000)..];
        let (mut x, mut y) = (0.0, 0.0);
        for (i, v) in s.iter().enumerate() {
            let w = i as f32 * f * std::f32::consts::TAU / 48_000.0;
            (x, y) = (x + v * w.cos(), y + v * w.sin());
        }
        (x * x + y * y).sqrt() * 2.0 / 12_000.0
    }
}

fn id(t: &Phone) -> String {
    lock_guard(&t.0.state).call.as_ref().unwrap().id.clone()
}

#[test]
fn whole_call() {
    let mut d = duo();
    d.a.place_call(BOB);
    d.up_until("ringtone", |d| d.b.view().is_some());
    assert_eq!(d.stages(), [Some(Stage::Calling), Some(Stage::Rings)]);
    assert!(d.seen.contains(&(BOB, Exit::Rings { conv: ALICE.into() })));
    d.b.reply();
    d.up_until("liaison", Duo::on_line);
    d.up_until("plain voice", |d| d.note(440.0) > 0.05);
    d.a.distort(true);
    d.up_until("distorted voice", |d| d.note(440.0) < 0.02 && d.note(92.0) + d.note(184.0) + d.note(368.0) + d.note(460.0) > 0.01);
    d.a.mute_mic(true);
    d.up_until("silence", |d| [92.0, 184.0, 276.0, 368.0, 440.0].iter().all(|f| d.note(*f) < 0.001));
    assert!(d.a.view().unwrap().silent && d.a.distorted());
    d.b.hang_up();
    d.up_until("fin", Duo::finished);
    d.turn();
    assert!(matches!(d.traces(ALICE)[..], [(t, true, false)] if t.starts_with("Voice call, ")), "{:?}", d.seen);
    assert!(matches!(d.traces(BOB)[..], [(t, false, false)] if t.starts_with("Voice call, ")));
    let mic = |q| d.seen.iter().filter_map(|(x, s)| if let Exit::Mic(m) = s { (*x == q).then_some(*m) } else { None }).collect::<Vec<_>>();
    assert_eq!((mic(ALICE), mic(BOB)), (vec![true, false], vec![true, false]));
}

/// Hanging up is noticed even if the encrypted messages no longer arrive.
#[test]
fn hang_up_without_the_relay() {
    let mut d = duo();
    d.b.place_call(ALICE);
    d.up_until("ringtone", |d| d.a.view().is_some());
    d.a.reply();
    d.up_until("liaison", Duo::on_line);
    d.hold_back = true;
    d.b.hang_up();
    d.up_until("fin", Duo::finished);
}

#[test]
fn refusal_giving_up_and_busy() {
    let mut d = duo();
    d.a.place_call(BOB);
    d.up_until("ringtone", |d| d.b.view().is_some());
    d.b.hang_up();
    d.up_until("declined", Duo::finished);
    assert_eq!((d.traces(ALICE), d.traces(BOB)), (vec![("Call declined", true, false)], vec![("Call declined", false, false)]));

    d.seen.clear();
    d.a.place_call(BOB);
    d.up_until("ringtone", |d| d.b.view().is_some());
    d.a.hang_up();
    d.up_until("given up", Duo::finished);
    d.turn();
    assert_eq!((d.traces(ALICE), d.traces(BOB)), (vec![("Call cancelled", true, false)], vec![("Missed call", false, true)]));
    assert!(d.seen.contains(&(BOB, Exit::Missing { conv: ALICE.into() })));

    // A third person calls Bob while their phone is already ringing.
    d.seen.clear();
    d.a.place_call(BOB);
    d.up_until("ringtone", |d| d.b.view().is_some());
    let o = Offer { address: "{}".into(), secret: chance() };
    let signal = Signal { id: chance(), offer: Some(o), busy: false };
    d.b.receive(call::News::Got { conv: "carole".into(), signal: signal.clone(), age: 0 });
    let for_carole = |s: &Exit| matches!(s, Exit::Signal { conv, signal: x } if conv == "carole" && x.busy && x.id == signal.id);
    let end = Instant::now() + Duration::from_secs(5);
    while !d.exits[1].lock().unwrap().iter().any(for_carole) {
        assert!(Instant::now() < end, "Carole gets no answer");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(d.b.view().unwrap().conv, ALICE);
    d.a.receive(call::News::Got { conv: "carole".into(), signal: Signal::end(&id(&d.a)), age: 0 });
    std::thread::sleep(Duration::from_millis(50));
    assert!(d.a.view().is_some(), "another contact doesn't close my call");
}

#[test]
fn crossed_calls() {
    for _ in 0..4 {
        let mut d = duo();
        d.hold_back = true;
        d.a.place_call(BOB);
        d.b.place_call(ALICE);
        d.up_until("two offers", |d| d.on_the_way.len() == 2);
        d.hold_back = false;
        d.up_until("liaison", Duo::on_line);
        assert_eq!(id(&d.a), id(&d.b));
        d.up_until("voice", |d| d.note(440.0) > 0.05);
    }
}

#[test]
fn stale_or_booby_trapped_offer() {
    let mut d = duo();
    let o = Offer { address: "{}".into(), secret: chance() };
    let signal = Signal { id: chance(), offer: Some(o), busy: false };
    d.a.receive(call::News::Got { conv: BOB.into(), signal, age: 600_000 });
    d.up_until("missed call", |d| !d.traces(ALICE).is_empty());
    assert!(d.a.view().is_none());
    assert_eq!(d.traces(ALICE), [("Missed call", false, true)]);

    // Someone who had the address without the secret doesn't get in.
    d.hold_back = true;
    d.a.place_call(BOB);
    d.up_until("offer", |d| !d.on_the_way.is_empty());
    d.on_the_way[0].1.offer.as_mut().unwrap().secret = chance();
    d.hold_back = false;
    d.up_until("ringtone", |d| d.b.view().is_some());
    d.b.reply();
    d.up_until("declined", |d| d.b.view().is_none());
    assert_eq!(d.ear_b.lock().unwrap().len(), 0);
    assert_eq!(d.traces(BOB), [("Call failed", false, false)]);
}

#[test]
fn durations() {
    let d = |s| duration(Duration::from_secs(s));
    assert_eq!([d(8), d(192), d(3900)], ["8 s", "3 min 12 s", "1 h 05 min"]);
}
