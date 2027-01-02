//! Who wrote what. WhatsApp lets anyone name any message in a deletion or an edit: the library knows who is acting, but
//! not whether the message aimed at is really theirs. This register checks it. It also serves for reacting, as a
//! reaction must name the author of the message.
use super::medias::lock_guard;
use lazarus_core::connector::HubEvent;
use lazarus_core::folders::{private_file, write_private};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use whatsapp_rust::waproto::whatsapp as wa;

/// Beyond that, the oldest messages are forgotten at the next start.
const MAX_PROFILES: usize = 100_000;
/// Gestures kept while waiting for the message they aim at.
const MAX_WAIT: usize = 500;
const MAX_MEDIAS: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Address of the author, as WhatsApp gave it; empty if it is me.
    #[serde(rename = "auteur")]
    pub author: String,
    /// The same person under their preferred address (number if it is known).
    #[serde(rename = "personne")]
    pub person: String,
    /// Something other than text: an edit only changes the caption.
    pub joint: bool,
    /// Seconds since 1970.
    pub date: i64,
    #[serde(rename = "retire")]
    pub withdrawn: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Actor {
    /// Right already established: me, my phone, or a verified administrator.
    Safe,
    /// All the known addresses of the one acting: they must be the author.
    Person(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Gesture {
    Withdrawal,
    Text(String),
}

struct Wait {
    conv: String,
    id: String,
    actor: Actor,
    gesture: Gesture,
}

#[derive(Default)]
pub struct Register {
    path: PathBuf,
    profiles: HashMap<String, HashMap<String, Profile>>,
    /// Lines not written yet.
    buffer: Vec<u8>,
    wait: VecDeque<Wait>,
    /// My last media sent: changing a caption requires sending the whole message again.
    medias: VecDeque<(String, wa::Message)>,
}

impl Profile {
    fn is_from(&self, a: &Actor) -> bool {
        match a {
            Actor::Safe => true,
            Actor::Person(l) => !self.author.is_empty() && l.iter().any(|x| *x == self.author || *x == self.person),
        }
    }
}

fn hub_event(conv: &str, id: &str, g: Gesture) -> HubEvent {
    let (conv, id) = (conv.to_string(), id.to_string());
    match g {
        Gesture::Withdrawal => HubEvent::Deleted { conv: Some(conv), id },
        Gesture::Text(text) => HubEvent::Edited { conv, id, text },
    }
}

impl Register {
    /// One JSON line per message; for the same message, the last one wins.
    pub fn open(path: &Path) -> Self {
        let raw_data = std::fs::read_to_string(path).unwrap_or_default();
        let mut lines: Vec<&str> = raw_data.lines().collect();
        if lines.len() > MAX_PROFILES {
            lines.drain(..lines.len() - MAX_PROFILES / 2);
            if let Err(e) = write_private(path, (lines.join("\n") + "\n").as_bytes()) {
                log::warn!("WhatsApp register: {e}");
            }
        }
        let mut r = Self { path: path.into(), ..Default::default() };
        for (conv, id, f) in lines.iter().filter_map(|l| serde_json::from_str::<(String, String, Profile)>(l).ok()) {
            r.profiles.entry(conv).or_default().insert(id, f);
        }
        r
    }

    /// Adds to the file what has changed since last time.
    pub fn write(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let r = private_file(&self.path)
            .and_then(|()| std::fs::OpenOptions::new().append(true).open(&self.path))
            .and_then(|mut f| f.write_all(&self.buffer));
        match r {
            Ok(()) => self.buffer.clear(),
            Err(e) => log::warn!("WhatsApp register: {e}"),
        }
    }

    fn put_down(&mut self, conv: &str, id: &str, f: Profile) {
        if serde_json::to_writer(&mut self.buffer, &(conv, id, &f)).is_ok() {
            self.buffer.push(b'\n');
        }
        self.profiles.entry(conv.into()).or_default().insert(id.into(), f);
    }

    pub fn profile(&self, conv: &str, id: &str) -> Option<&Profile> {
        self.profiles.get(conv)?.get(id)
    }

    /// Stores a message received or sent. False: don't show it (already deleted, or identifier stolen from someone
    /// else).
    pub fn note_down(&mut self, conv: &str, id: &str, mut f: Profile) -> bool {
        if let Some(known_one) = self.profile(conv, id) {
            let same = known_one.author == f.author
                || (!f.author.is_empty() && known_one.is_from(&Actor::Person(vec![f.author.clone(), f.person.clone()])));
            return same && !known_one.withdrawn;
        }
        f.withdrawn = self.wait.iter().any(|a| a.conv == conv && a.id == id && a.gesture == Gesture::Withdrawal && f.is_from(&a.actor));
        let visible = !f.withdrawn;
        self.put_down(conv, id, f);
        visible
    }

    /// A gesture on a message: the event to emit if it is allowed. Unknown message: the gesture waits.
    pub fn act(&mut self, conv: &str, id: &str, actor: Actor, gesture: Gesture) -> Option<HubEvent> {
        let safe = actor == Actor::Safe;
        match self.profile(conv, id).cloned() {
            Some(f) if !f.is_from(&actor) => return None,
            Some(mut f) => {
                if gesture == Gesture::Withdrawal && !f.withdrawn {
                    f.withdrawn = true;
                    self.put_down(conv, id, f);
                }
            }
            None => {
                if self.wait.len() >= MAX_WAIT {
                    self.wait.pop_front();
                }
                self.wait.push_back(Wait { conv: conv.into(), id: id.into(), actor, gesture: gesture.clone() });
                // The database may know a message older than the register: the safe gesture applies all the same.
                if !safe {
                    return None;
                }
            }
        }
        Some(hub_event(conv, id, gesture))
    }

    /// Edits that came before their message, to emit right after it.
    pub fn take_over(&mut self, conv: &str, id: &str) -> Vec<HubEvent> {
        let Some(f) = self.profile(conv, id).cloned() else { return vec![] };
        let (aimed, remainder): (VecDeque<_>, _) = std::mem::take(&mut self.wait).into_iter().partition(|a| a.conv == conv && a.id == id);
        self.wait = remainder;
        aimed.into_iter().filter(|a| f.is_from(&a.actor)).map(|a| hub_event(conv, id, a.gesture)).collect()
    }

    pub fn keep_media(&mut self, id: &str, m: wa::Message) {
        if self.medias.len() >= MAX_MEDIAS {
            self.medias.pop_front();
        }
        self.medias.push_back((id.into(), m));
    }

    pub fn media(&self, id: &str) -> Option<&wa::Message> {
        self.medias.iter().find(|m| m.0 == id).map(|m| &m.1)
    }
}

#[derive(Clone)]
pub struct Sharing(Arc<Mutex<Register>>);

impl Sharing {
    pub fn new(r: Register) -> Self {
        Self(Arc::new(Mutex::new(r)))
    }

    /// Not to be kept during a network wait.
    pub fn take(&self) -> MutexGuard<'_, Register> {
        lock_guard(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: &str = "1@g.us";

    fn de(a: &str) -> Profile {
        Profile { author: a.into(), person: a.into(), ..Default::default() }
    }

    fn by(a: &str) -> Actor {
        Actor::Person(vec![a.into()])
    }

    fn text(t: &str) -> Gesture {
        Gesture::Text(t.into())
    }

    fn deleted(id: &str) -> HubEvent {
        HubEvent::Deleted { conv: Some(G.into()), id: id.into() }
    }

    fn edited(id: &str, t: &str) -> HubEvent {
        HubEvent::Edited { conv: G.into(), id: id.into(), text: t.into() }
    }

    #[test]
    fn only_the_author_acts() {
        let mut r = Register::default();
        assert!(r.note_down(G, "A", Profile { person: "33@s.whatsapp.net".into(), ..de("7@lid") }));
        assert!(r.note_down(G, "M", de("")));
        for id in ["A", "M"] {
            assert_eq!(r.act(G, id, by("8@lid"), Gesture::Withdrawal), None);
            assert_eq!(r.act(G, id, by("8@lid"), text("x")), None);
            assert_eq!(r.act(G, id, by(""), text("x")), None);
        }
        // A message from another conversation isn't aimed at.
        assert_eq!(r.act("2@g.us", "A", by("7@lid"), Gesture::Withdrawal), None);
        // The author under either of their addresses.
        assert_eq!(r.act(G, "A", by("7@lid"), text("x")), Some(edited("A", "x")));
        assert_eq!(r.act(G, "A", by("33@s.whatsapp.net"), Gesture::Withdrawal), Some(deleted("A")));
        assert_eq!(r.act(G, "M", Actor::Safe, Gesture::Withdrawal), Some(deleted("M")));
        // Deleted: a late copy doesn't bring it back.
        assert!(!r.note_down(G, "A", de("7@lid")));
    }

    #[test]
    fn stolen_identifier_ignored() {
        let mut r = Register::default();
        assert!(r.note_down(G, "A", de("7@lid")));
        assert!(!r.note_down(G, "A", de("8@lid")));
        assert!(r.note_down(G, "A", de("7@lid")));
        assert_eq!(r.act(G, "A", by("8@lid"), Gesture::Withdrawal), None);
    }

    #[test]
    fn gesture_before_its_message() {
        let mut r = Register::default();
        assert_eq!(r.act(G, "A", by("7@lid"), Gesture::Withdrawal), None);
        assert_eq!(r.act(G, "B", by("7@lid"), text("x")), None);
        assert_eq!(r.act(G, "C", by("8@lid"), Gesture::Withdrawal), None);
        assert!(!r.note_down(G, "A", de("7@lid")));
        assert!(r.note_down(G, "B", de("7@lid")));
        assert_eq!(r.take_over(G, "B"), [edited("B", "x")]);
        assert!(r.take_over(G, "B").is_empty());
        // Asked for by someone other than the author: the message stays.
        assert!(r.note_down(G, "C", de("7@lid")));
        assert!(r.take_over(G, "C").is_empty());
        for i in 0..MAX_WAIT * 2 {
            r.act(G, &format!("x{i}"), by("7@lid"), Gesture::Withdrawal);
        }
        assert_eq!(r.wait.len(), MAX_WAIT);
    }

    #[test]
    fn read_back_after_a_restart() {
        let d = lazarus_core::medias::Medias::temporary().folder().to_path_buf();
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("registre");
        let mut r = Register::open(&p);
        r.note_down(G, "A\n\"", de("7@lid"));
        r.note_down(G, "B", de(""));
        r.write();
        r.act(G, "B", Actor::Safe, Gesture::Withdrawal);
        r.write();
        let r = Register::open(&p);
        assert_eq!(r.profile(G, "A\n\""), Some(&de("7@lid")));
        assert!(r.profile(G, "B").unwrap().withdrawn);
        std::fs::remove_dir_all(d).unwrap();
    }
}
