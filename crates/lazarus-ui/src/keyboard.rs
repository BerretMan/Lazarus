//! On-screen keyboard provided by the host (Android).
//!
//! Android's keyboard only works well with a real text field of the system: the host keeps an invisible one, a copy of
//! the one shown here. `follow_up` notes the active field, `after` sends it to the host if we changed it, `before`
//! carries what the keyboard wrote over to egui.
use eframe::egui::text::{CCursor, CCursorRange};
use eframe::egui::{self, Event, Id, Key, Modifiers, TextEdit};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

/// Values shared with `Field.java`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Purpose {
    Message = 0,
    Line = 1,
    Secret = 2,
    Number = 3,
}

/// Text and selection, in character ranks.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct State {
    pub text: String,
    pub beginning: usize,
    pub end: usize,
}

/// What the host must do with its field.
pub enum Directive<'a> {
    Write { epoch: i32, state: &'a State, kind: Purpose, show: bool },
    Show,
    Hide,
}

type Host = Box<dyn Fn(Directive<'_>) + Send + Sync>;
static HOST: OnceLock<Host> = OnceLock::new();
static STATE: Mutex<Keyboard> = Mutex::new(Keyboard::is_new());

struct Seen {
    id: Id,
    kind: Purpose,
    text: String,
    /// The user has just touched the field: the keyboard may have been closed in the meantime.
    key_press: bool,
}

struct Keyboard {
    epoch: i32,
    received: Vec<Got>,
    seen: Option<Seen>,
    /// Field followed by the host, and what its copy contains.
    tracking: Option<(Id, Purpose, State)>,
    /// Selection wanted by the keyboard, to set once its text is inserted.
    to_place: Option<State>,
    long_press: bool,
    /// Since when no field has been active.
    lost_one: Option<f64>,
}

/// Seconds without an active field before closing the keyboard.
const GRACE: f64 = 0.2;

enum Got {
    Text(i32, State),
    Validate,
}

impl Keyboard {
    const fn is_new() -> Self {
        Self { epoch: 0, received: vec![], seen: None, tracking: None, to_place: None, long_press: false, lost_one: None }
    }
}

fn state() -> MutexGuard<'static, Keyboard> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn set_provider(f: impl Fn(Directive<'_>) + Send + Sync + 'static) {
    let _ = HOST.set(Box::new(f));
}

/// Positions in UTF-16 units (Java's) to character ranks.
pub fn rank(t: &str, utf16: usize) -> usize {
    let mut n = 0;
    t.chars().take_while(|c| (n < utf16).then(|| n += c.len_utf16()).is_some()).count()
}

pub fn utf16(t: &str, rank: usize) -> usize {
    t.chars().take(rank).map(char::len_utf16).sum()
}

/// The host reports the state of its field after a key press.
pub fn typed_text(epoch: i32, text: String, beginning: usize, end: usize) {
    state().received.push(Got::Text(epoch, State { text, beginning, end }));
}

/// “OK” key of the keyboard.
pub fn validate() {
    state().received.push(Got::Validate);
}

/// True once after a long press in a field.
pub fn long_press() -> bool {
    std::mem::take(&mut state().long_press)
}

/// To be called after each input field.
pub fn follow_up(rep: &egui::Response, text: &str, kind: Purpose) {
    if HOST.get().is_some() && rep.has_focus() {
        let mut c = state();
        c.long_press |= rep.long_touched();
        c.seen = Some(Seen { id: rep.id, kind, text: text.into(), key_press: rep.clicked() });
    }
}

/// Smallest replacement that leads from `a` to `b`: replaced part (in characters) and new text.
fn difference(a: &str, b: &str) -> (usize, usize, String) {
    let (x, y): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let beginning = x.iter().zip(&y).take_while(|(p, q)| p == q).count();
    let end = x[beginning..].iter().rev().zip(y[beginning..].iter().rev()).take_while(|(p, q)| p == q).count();
    (beginning, x.len() - end, y[beginning..y.len() - end].iter().collect())
}

fn put_down(ctx: &egui::Context, id: Id, beginning: usize, end: usize) {
    let mut e = TextEdit::load_state(ctx, id).unwrap_or_default();
    e.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(beginning), CCursor::new(end))));
    e.store(ctx, id);
}

fn selection(ctx: &egui::Context, id: Id, n: usize) -> (usize, usize) {
    TextEdit::load_state(ctx, id).and_then(|e| e.cursor.char_range()).map_or((n, n), |r| {
        let [a, b] = r.sorted_cursors();
        (a.index.0.min(n), b.index.0.min(n))
    })
}

fn key_press(l: &mut Vec<Event>, key: Key) {
    for pressed in [true, false] {
        l.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
    }
}

/// Before the interface is drawn: what the keyboard wrote becomes egui events.
pub fn before(ctx: &egui::Context, hub_events: &mut Vec<Event>) {
    let mut c = state();
    let received = std::mem::take(&mut c.received);
    let mut valid = false;
    let mut last = None;
    for r in received {
        match r {
            Got::Text(e, x) if e == c.epoch => last = Some(x),
            Got::Text(..) => {}
            Got::Validate => valid = true,
        }
    }
    let Some((id, _, known)) = &mut c.tracking else { return };
    let id = *id;
    if let Some(x) = last {
        let (a, b, t) = difference(&known.text, &x.text);
        if a != b || !t.is_empty() {
            put_down(ctx, id, a, b);
            if t.is_empty() {
                key_press(hub_events, Key::Backspace);
            } else {
                // Like a paste: the only form egui inserts as it is, line breaks included.
                hub_events.push(Event::Paste(t));
            }
        }
        *known = x.clone();
        c.to_place = Some(x);
    }
    if valid {
        key_press(hub_events, Key::Enter);
    }
}

/// Once the interface is drawn: the host learns which field is active and what it contains.
pub fn after(ctx: &egui::Context) {
    let Some(host) = HOST.get() else { return };
    // Without this, egui closes then reopens the keyboard at each move of the cursor.
    ctx.output_mut(|o| o.ime = None);
    let mut c = state();
    let wanted_one = c.to_place.take();
    let Some(v) = c.seen.take() else {
        if c.tracking.is_none() {
            return;
        }
        // A button takes the focus for a moment then gives it back (send, emoji): the keyboard must not flicker.
        let t = ctx.input(|i| i.time);
        let lost_one = *c.lost_one.get_or_insert(t);
        if t - lost_one < GRACE {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(GRACE));
            return;
        }
        (c.tracking, c.lost_one) = (None, None);
        c.epoch += 1;
        host(Directive::Hide);
        return;
    };
    c.lost_one = None;
    if let Some(x) = wanted_one.filter(|x| x.text == v.text) {
        put_down(ctx, v.id, x.beginning, x.end);
        ctx.request_repaint();
    }
    let (beginning, end) = selection(ctx, v.id, v.text.chars().count());
    let here = State { text: v.text, beginning, end };
    let is_new = c.tracking.as_ref().is_none_or(|(id, g, _)| (*id, *g) != (v.id, v.kind));
    if is_new || c.tracking.as_ref().is_some_and(|(_, _, e)| *e != here) {
        c.epoch += 1;
        host(Directive::Write { epoch: c.epoch, state: &here, kind: v.kind, show: is_new || v.key_press });
        c.tracking = Some((v.id, v.kind, here));
    } else if v.key_press {
        host(Directive::Show);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differences_and_positions() {
        for (a, b, expected) in [
            ("bonj", "bonjour", (4, 4, "our")),
            ("bonjour", "bonj", (4, 7, "")),
            ("je sui la", "je suis là", (6, 9, "s là")),
            ("aa", "aaa", (2, 2, "a")),
            ("été 🔥", "été 🎉", (4, 5, "🎉")),
            ("x", "x", (1, 1, "")),
        ] {
            let (d, f, t) = difference(a, b);
            assert_eq!((d, f, t.as_str()), expected, "{a} → {b}");
        }
        assert_eq!((rank("a🔥b", 3), rank("a🔥b", 1), rank("a🔥b", 9), utf16("a🔥b", 2)), (2, 1, 3, 3));
    }

    /// The keyboard writes, corrects and erases; the app empties the field: both sides stay in agreement.
    #[test]
    fn back_and_forth() {
        static ORDERS: Mutex<Vec<(i32, String, usize, usize)>> = Mutex::new(vec![]);
        set_provider(|o| {
            if let Directive::Write { epoch, state, .. } = o {
                ORDERS.lock().unwrap().push((epoch, state.text.clone(), state.beginning, state.end));
            }
        });
        let (ctx, mut t) = (egui::Context::default(), String::new());
        let draw = |t: &mut String| {
            let mut raw = egui::RawInput { focused: true, ..Default::default() };
            before(&ctx, &mut raw.events);
            let _ = ctx.run_ui(raw, |ui| {
                let r = TextEdit::multiline(t).id(Id::new("test-field")).show(ui).response.response;
                r.request_focus();
                follow_up(&r, t, Purpose::Message);
                after(ui.ctx());
            });
        };
        let last = || ORDERS.lock().unwrap().last().cloned().unwrap();
        draw(&mut t);
        draw(&mut t);
        let (e, ..) = last();
        typed_text(e, "bonj".into(), 4, 4);
        typed_text(e, "bonjour\nà 🔥".into(), 11, 11);
        draw(&mut t);
        assert_eq!(t, "bonjour\nà 🔥");
        typed_text(e, "bonsoir\nà 🔥".into(), 3, 7);
        draw(&mut t);
        assert_eq!((t.as_str(), selection(&ctx, Id::new("test-field"), 99)), ("bonsoir\nà 🔥", (3, 7)));
        typed_text(e, "bonsoir".into(), 7, 7);
        draw(&mut t);
        assert_eq!(t, "bonsoir");
        let n = ORDERS.lock().unwrap().len();
        draw(&mut t);
        assert_eq!(ORDERS.lock().unwrap().len(), n, "nothing to send back to the keyboard");
        // Message sent: the field empties, and a key press that comes too late doesn't fill it.
        t.clear();
        draw(&mut t);
        assert_eq!(last(), (e + 1, String::new(), 0, 0));
        typed_text(e, "bonsoir !".into(), 9, 9);
        draw(&mut t);
        assert_eq!(t, "");
    }
}
