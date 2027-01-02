//! Voice calls between Lazarus contacts. `Phone` holds the state of a call; it knows neither the database nor the
//! interface: the app gives it what arrives from contacts and carries out what it asks (`Exit`). It has its own thread:
//! a hidden window, which the system no longer runs, doesn't stop it from ringing or hanging up.
//! `dictation` records voice messages, with the same microphone.
mod buffer;
pub mod dictation;
mod line;
mod motor;
mod sound;
mod voice;

use lazarus_core::call::{self, Offer, RINGTONE, Signal};
use lazarus_core::model::now_ms;
use line::{End, News, Station};
use sound::{Chat, Exchange, lock_guard};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// Clock difference tolerated between two devices before believing that an offer is stale (milliseconds).
const GAP: i64 = 30_000;
/// Without voice for this long, the connection is said to be unstable (milliseconds).
const UNSTABLE: i64 = 2_000;

/// Distorts a whole sound (48 kHz, one channel).
pub fn distort(sound: &mut [f32]) {
    let mut v = voice::Voice::default();
    sound.chunks_mut(motor::FRAME).for_each(|t| v.process(t));
}

static MIC: OnceLock<Box<dyn Fn() -> bool + Send + Sync>> = OnceLock::new();

/// Android: asks for the right to use the microphone and waits for the answer.
pub fn set_micro(f: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = MIC.set(Box::new(f));
}

fn mic_allowed() -> bool {
    MIC.get().is_none_or(|f| f())
}

/// Call number or secret: 128 bits.
fn chance() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("system random generator");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// What the tests replace.
struct Tools {
    local: bool,
    mic: fn() -> bool,
    talk: Box<dyn Fn(Exchange) -> Option<Chat> + Send + Sync>,
    ring: fn(bool) -> Option<Chat>,
}

/// Changed during the call, read by the sound thread.
#[derive(Default)]
struct SettingsTable {
    silent: AtomicBool,
    distort: AtomicBool,
    no_mic: AtomicBool,
    /// Date of the last packet received.
    heard: AtomicI64,
}

impl SettingsTable {
    fn heard(&self) {
        self.heard.store(now_ms(), Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// I am calling: the connection is opening, or it is ringing at the other end.
    Calling,
    /// Someone is calling me.
    Rings,
    /// I have answered, the connection is being made.
    Linked,
    Speaks {
        /// Nothing received for a while.
        unstable: bool,
        no_mic: bool,
    },
}

pub struct View {
    /// Lazarus contact.
    pub conv: String,
    pub stage: Stage,
    pub silent: bool,
    pub duration: Duration,
}

/// What the app must do.
#[derive(Debug, PartialEq, Eq)]
pub enum Exit {
    /// To send to the contact.
    Signal {
        conv: String,
        signal: Signal,
    },
    /// Line to keep in the conversation. `missing`: counts as unread.
    Trace {
        conv: String,
        id: String,
        mine: bool,
        text: String,
        date: i64,
        missing: bool,
    },
    Notice(&'static str),
    /// To notify.
    Rings {
        conv: String,
    },
    Missing {
        conv: String,
    },
    /// The microphone is about to be used, or is no longer.
    Mic(bool),
}

struct Call {
    id: String,
    conv: String,
    incoming: bool,
    stage: Step,
    /// The other side received my offer, or sent it to me: they must be told that it is over.
    warn_of: bool,
    offer: Option<Offer>,
    settings_table: Arc<SettingsTable>,
    /// Dropped: the connection closes.
    halt: Option<oneshot::Sender<()>>,
    from: Option<Instant>,
    date: i64,
    _ringtone: Option<Chat>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Calling,
    Rings,
    Linked,
    Speaks,
}

enum Entry {
    Contact(call::News),
    /// From the connection of the call with this number.
    Line(String, News),
}

/// Carries out an `Exit`, from any thread. Must not call the `Phone` back.
type DoIt = Box<dyn Fn(Exit) + Send + Sync>;

#[derive(Clone)]
pub struct Phone(Arc<Sharing>);

struct Sharing {
    state: Mutex<Central>,
    tx: mpsc::Sender<Entry>,
    do_it: DoIt,
}

struct Central {
    rt: tokio::runtime::Handle,
    tools: Arc<Tools>,
    tx: mpsc::Sender<Entry>,
    call: Option<Call>,
    exits: Vec<Exit>,
    distort: bool,
    mic: bool,
}

impl Phone {
    /// `wake`: called from another thread when the `view` has changed.
    pub fn new(
        rt: tokio::runtime::Handle,
        wake: Arc<dyn Fn() + Send + Sync>,
        distort: bool,
        do_it: impl Fn(Exit) + Send + Sync + 'static,
    ) -> Self {
        Self::with(
            rt,
            wake,
            distort,
            Tools { local: false, mic: mic_allowed, talk: Box::new(sound::talk), ring: sound::ring },
            Box::new(do_it),
        )
    }

    fn with(rt: tokio::runtime::Handle, wake: Arc<dyn Fn() + Send + Sync>, distort: bool, tools: Tools, do_it: DoIt) -> Self {
        let (tx, rx) = mpsc::channel();
        let c = Central { rt, tools: Arc::new(tools), tx: tx.clone(), call: None, exits: vec![], distort, mic: false };
        let t = Self(Arc::new(Sharing { state: Mutex::new(c), tx, do_it }));
        let mine = t.clone();
        let chat = std::thread::Builder::new().name("telephone".into()).spawn(move || {
            for e in rx {
                mine.safe(|c| match e {
                    Entry::Contact(n) => c.receive(n),
                    Entry::Line(id, n) => c.line(id, n),
                });
                wake();
            }
        });
        if let Err(e) = chat {
            log::error!("calls: {e}");
        }
        t
    }

    /// Changes the state and carries out what follows from it. Under the same lock: the end of a call never overtakes
    /// its offer.
    fn safe(&self, f: impl FnOnce(&mut Central)) {
        let mut c = lock_guard(&self.0.state);
        f(&mut c);
        let mic = c.call.as_ref().is_some_and(|a| a.stage != Step::Rings);
        if mic != std::mem::replace(&mut c.mic, mic) {
            c.exits.push(Exit::Mic(mic));
        }
        for s in std::mem::take(&mut c.exits) {
            (self.0.do_it)(s);
        }
    }

    pub fn view(&self) -> Option<View> {
        lock_guard(&self.0.state).view()
    }

    pub fn distorted(&self) -> bool {
        lock_guard(&self.0.state).distort
    }

    /// Applies to this call and the next ones.
    pub fn distort(&self, yes: bool) {
        self.safe(|c| c.distort(yes));
    }

    pub fn mute_mic(&self, yes: bool) {
        self.safe(|c| c.mute_mic(yes));
    }

    pub fn place_call(&self, conv: &str) {
        self.safe(|c| c.place_call(conv));
    }

    pub fn reply(&self) {
        self.safe(Central::reply);
    }

    /// Hangs up, declines or gives up, depending on the stage.
    pub fn hang_up(&self) {
        self.safe(Central::hang_up);
    }

    /// This contact no longer exists for me.
    pub fn forget(&self, conv: &str) {
        self.safe(|c| c.forget(conv));
    }

    /// News from a contact, or of something I sent. Returns at once.
    pub fn receive(&self, n: call::News) {
        let _ = self.0.tx.send(Entry::Contact(n));
    }
}

impl Central {
    fn view(&self) -> Option<View> {
        let a = self.call.as_ref()?;
        let stage = match a.stage {
            Step::Calling => Stage::Calling,
            Step::Rings => Stage::Rings,
            Step::Linked => Stage::Linked,
            Step::Speaks => Stage::Speaks {
                unstable: now_ms() - a.settings_table.heard.load(Relaxed) > UNSTABLE,
                no_mic: a.settings_table.no_mic.load(Relaxed),
            },
        };
        Some(View {
            conv: a.conv.clone(),
            stage,
            silent: a.settings_table.silent.load(Relaxed),
            duration: a.from.map(|d| d.elapsed()).unwrap_or_default(),
        })
    }

    fn distort(&mut self, yes: bool) {
        self.distort = yes;
        if let Some(a) = &self.call {
            a.settings_table.distort.store(yes, Relaxed);
        }
    }

    fn mute_mic(&mut self, yes: bool) {
        if let Some(a) = &self.call {
            a.settings_table.silent.store(yes, Relaxed);
        }
    }

    fn place_call(&mut self, conv: &str) {
        if self.call.is_none() {
            self.open(conv, chance(), None, Step::Calling, now_ms());
            self.link_to();
        }
    }

    fn reply(&mut self) {
        if let Some(a) = self.call.as_mut().filter(|a| a.stage == Step::Rings) {
            a.stage = Step::Linked;
            a._ringtone = None;
            self.link_to();
        }
    }

    fn hang_up(&mut self) {
        let t = match self.call.as_ref().map(|a| (a.stage, a.incoming)) {
            Some((Step::Rings, _)) => "Call declined",
            _ => "Call cancelled",
        };
        self.finish(t, false);
    }

    fn forget(&mut self, conv: &str) {
        if self.call.as_ref().is_some_and(|a| a.conv == conv) {
            self.hang_up();
        }
    }

    fn receive(&mut self, n: call::News) {
        match n {
            call::News::NotGone { id } => {
                if let Some(a) = self.call.as_mut().filter(|a| a.id == id) {
                    a.warn_of = false;
                    self.finish("Call failed", false);
                }
            }
            call::News::Got { conv, signal, age } => match signal.offer {
                Some(o) => self.ring(conv, signal.id, o, age),
                None => {
                    let Some(a) = self.call.as_mut().filter(|a| a.id == signal.id && a.conv == conv) else { return };
                    a.warn_of = false;
                    match (a.incoming, a.stage) {
                        // The connection itself says when it closes; this backs it up in case it is cut.
                        (_, Step::Speaks) => self.finish("", false),
                        (true, Step::Rings) => self.finish("Missed call", true),
                        (true, _) => self.finish("Call failed", false),
                        (false, _) if signal.busy => {
                            self.exits.push(Exit::Notice("This person is already on a call."));
                            self.finish("No answer", false);
                        }
                        (false, _) => self.finish("Call declined", false),
                    }
                }
            },
        }
    }

    fn ring(&mut self, conv: String, id: String, o: Offer, age: i64) {
        let missing = |s: &mut Self| {
            let date = now_ms() - age.max(0);
            s.exits.push(Exit::Trace { conv: conv.clone(), id: id.clone(), mine: false, text: "Missed call".into(), date, missing: true });
            s.exits.push(Exit::Missing { conv: conv.clone() });
        };
        if age > RINGTONE + GAP {
            return missing(self);
        }
        let mut reply = false;
        match &self.call {
            Some(a) if a.id == id => return,
            Some(a) if a.conv != conv => {
                self.exits.push(Exit::Signal { conv: conv.clone(), signal: Signal { busy: true, ..Signal::end(&id) } });
                return missing(self);
            }
            // We are calling each other: the smallest number wins on both sides.
            Some(a) if !a.incoming && a.stage == Step::Calling => {
                if a.id < id {
                    return;
                }
                reply = true;
                self.call = None;
            }
            // They are calling again: our previous call no longer exists on their side.
            Some(_) => self.finish("Call failed", false),
            None => {}
        }
        let date = now_ms();
        self.open(&conv, id.clone(), Some(o), Step::Rings, date);
        if reply {
            return self.reply();
        }
        self.exits.push(Exit::Rings { conv });
        // The caller says when they give up. If they couldn't, it stops anyway.
        let tx = self.tx.clone();
        let remainder = Duration::from_millis((RINGTONE + 5_000 - age.max(0)).max(1_000) as u64);
        self.rt.spawn(async move {
            tokio::time::sleep(remainder).await;
            let _ = tx.send(Entry::Line(id, News::FinishedOne(End::NoAnswer)));
        });
    }

    fn open(&mut self, conv: &str, id: String, offer: Option<Offer>, stage: Step, date: i64) {
        let incoming = offer.is_some();
        let settings_table = Arc::new(SettingsTable::default());
        settings_table.distort.store(self.distort, Relaxed);
        self.call = Some(Call {
            id,
            conv: conv.into(),
            incoming,
            stage,
            warn_of: incoming,
            offer,
            settings_table,
            halt: None,
            from: None,
            date,
            _ringtone: if incoming { (self.tools.ring)(true) } else { None },
        });
    }

    /// Starts the connection of the current call.
    fn link_to(&mut self) {
        let Some(a) = &mut self.call else { return };
        let (halt, rx) = oneshot::channel();
        a.halt = Some(halt);
        let (id, tx) = (a.id.clone(), self.tx.clone());
        let tell = Box::new(move |n| drop(tx.send(Entry::Line(id.clone(), n))));
        let p = Station { tools: self.tools.clone(), settings_table: a.settings_table.clone(), tell };
        self.rt.spawn(p.live(a.offer.take(), rx));
    }

    /// `text`: what the conversation keeps of it if nobody spoke.
    fn finish(&mut self, text: &str, missing: bool) {
        let Some(a) = self.call.take() else { return };
        // During the call, the connection carries the goodbye; this message backs it up in case it is cut.
        if a.warn_of {
            self.exits.push(Exit::Signal { conv: a.conv.clone(), signal: Signal::end(&a.id) });
        }
        if missing {
            self.exits.push(Exit::Missing { conv: a.conv.clone() });
        }
        let text = a.from.map_or_else(|| text.into(), |d| format!("Voice call, {}", duration(d.elapsed())));
        self.exits.push(Exit::Trace { conv: a.conv, id: a.id, mine: !a.incoming, text, date: a.date, missing });
    }

    fn line(&mut self, id: String, n: News) {
        // News of a call that is already over.
        let Some(a) = self.call.as_mut().filter(|a| a.id == id) else { return };
        match n {
            News::ReadyOne(o) => {
                a.warn_of = true;
                a._ringtone = (self.tools.ring)(false);
                let signal = Signal { id, offer: Some(o), busy: false };
                self.exits.push(Exit::Signal { conv: a.conv.clone(), signal });
            }
            News::Established => {
                a.stage = Step::Speaks;
                a._ringtone = None;
                a.from = Some(Instant::now());
            }
            News::FinishedOne(f) => {
                let (incoming, rings) = (a.incoming, a.stage == Step::Rings);
                let notice = match f {
                    End::HungUp => {
                        a.warn_of = false;
                        None
                    }
                    // The ringing timeout, while I have answered in the meantime.
                    End::NoAnswer if incoming && !rings => return,
                    End::NoAnswer if incoming => None,
                    End::NoAnswer => Some("No answer."),
                    End::Unreachable => Some("The connection couldn't be made. Try again."),
                    End::Lost => Some("Call interrupted: the connection was lost."),
                    End::NoMic => Some("Lazarus can't use the microphone. Allow it in the phone's settings."),
                };
                self.exits.extend(notice.map(Exit::Notice));
                let text = match f {
                    End::NoAnswer if incoming => "Missed call",
                    End::NoAnswer => "No answer",
                    _ => "Call failed",
                };
                self.finish(text, f == End::NoAnswer && incoming);
            }
        }
    }
}

pub fn duration(d: Duration) -> String {
    let s = d.as_secs();
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, s) => format!("{m} min {s:02} s"),
        (h, m, _) => format!("{h} h {m:02} min"),
    }
}

#[cfg(test)]
mod tests;
