//! Exchanges between vaults, with a fake in-memory relay that can lose, shuffle, repeat or lie.
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use lazarus_core::base::{self, Base, ContactState};
use lazarus_core::call::{Offer, Signal};
use lazarus_core::model::{ConvId, Media, MediaKind, Message, Network, State};
use lazarus_crypto::piece::Piece;
use lazarus_crypto::vault::{Action, Error, Got, Packet, Vault, WhatPart};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;

struct Persona {
    c: Vault,
    keys: Value,
    file: PathBuf,
}

impl Drop for Persona {
    fn drop(&mut self) {
        for s in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{s}", self.file.display()));
        }
    }
}

fn persona(name: &str, n: u8) -> Persona {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).unwrap();
    let file = std::env::temp_dir().join(format!("lazarus-coffre-{:x}.db", u64::from_ne_bytes(b)));
    let mut c = Vault::open(&file).unwrap();
    let keys = c.create(name, "https://relais.example").unwrap();
    c.signed_up(&format!("{n:032x}")).unwrap();
    Persona { c, keys, file }
}

impl Persona {
    fn ticket(&self) -> String {
        self.c.ticket().unwrap().write()
    }

    fn id(&self) -> String {
        self.c.ticket().unwrap().fingerprint.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// What the relay returns to whoever asks for keys: a one-time one as long as there are some left.
    fn packet(&mut self) -> Value {
        let mut take = |k: &str| self.keys[k].as_array_mut().unwrap().pop();
        let (unique, kyber) = (take("uniques"), take("kyber_uniques"));
        json!({
            "identite": self.keys["identite"], "enregistrement": self.keys["enregistrement"], "signee": self.keys["signee"],
            "unique": unique, "kyber": kyber.unwrap_or(self.keys["kyber"].clone()),
        })
    }

    fn write(&mut self, a: &mut Persona, text: &str) -> Vec<u8> {
        self.send(a, WhatPart::Text(text), None);
        self.get_out()
    }

    /// Queues it, with the keys of `a` if needed.
    fn send(&mut self, a: &mut Persona, what_part: WhatPart<'_>, local: Option<&str>) -> bool {
        match self.c.encrypt(&a.id(), what_part, local, None) {
            Err(Error::NoSession) => {
                let p: Packet = serde_json::from_value(a.packet()).unwrap();
                self.c.encrypt(&a.id(), what_part, local, Some(&p)).unwrap()
            }
            r => r.unwrap(),
        }
    }

    /// The waiting file is deemed dropped.
    fn drop_off(&mut self) {
        let d = self.c.next_drop(&HashSet::new()).unwrap().expect("a file to drop");
        self.c.dropped_file(d.n).unwrap();
    }

    fn messages(&self, de: &str) -> Vec<Message> {
        self.base().messages(&ConvId::new(Network::Lazarus, de), 99).unwrap()
    }

    /// Like the app: the message is in the database before being entrusted to the connector.
    fn note_down(&self, a: &str, local: &str, text: &str, media: Option<Media>) {
        let m = Message {
            conv: ConvId::new(Network::Lazarus, a),
            id: local.into(),
            author: String::new(),
            mine: true,
            text: text.into(),
            date: 1,
            state: State::InProgress,
            media,
        };
        base::store_message(&self.base().cx, &m, false).unwrap();
    }

    fn get_out(&mut self) -> Vec<u8> {
        let mut l = self.c.sendings().unwrap();
        assert_eq!(l.len(), 1);
        self.c.withdraw(l[0].n, State::Sent).unwrap();
        B64.decode(l.remove(0).body).unwrap()
    }

    fn read(&mut self, e: &[u8]) -> String {
        match self.c.receive(e).unwrap() {
            Got::Message(m) => m.text,
            r => panic!("{r:?}"),
        }
    }

    fn base(&self) -> Base {
        Base::open(&self.file).unwrap()
    }

    fn texts(&self, de: &str) -> Vec<String> {
        self.base().messages(&ConvId::new(Network::Lazarus, de), 99).unwrap().into_iter().map(|m| m.text).collect()
    }

    /// Simulates a sudden stop, then a restart.
    fn restart(&mut self) {
        self.c = Vault::open(&self.file).unwrap();
    }
}

fn friends() -> (Persona, Persona) {
    let (mut a, mut b) = (persona("Alice", 1), persona("Bob", 2));
    a.c.add(&b.ticket()).unwrap();
    let e = a.write(&mut b, "bonjour");
    assert_eq!(b.c.receive(&e).unwrap(), Got::Prompt("Alice".into()));
    b.c.accept(&a.id()).unwrap();
    let r = b.write(&mut a, "salut");
    assert_eq!(a.read(&r), "salut");
    (a, b)
}

#[test]
fn request_acceptance_exchange_and_safety_number() {
    let (mut a, mut b) = (persona("Alice", 1), persona("Bob", 2));
    a.c.add(&b.ticket()).unwrap();
    let e = a.write(&mut b, "secret-alice");
    // Nothing readable for the relay: neither the text, nor the name, nor the sender's address.
    for motif in [&b"secret"[..], b"Alice", a.id().as_bytes(), a.ticket().as_bytes()] {
        assert!(!e.windows(motif.len()).any(|w| w == motif));
    }
    assert_eq!(b.c.receive(&e).unwrap(), Got::Prompt("Alice".into()));
    assert_eq!(b.texts(&a.id()), ["secret-alice"]);
    // No answer possible before accepting.
    assert!(matches!(b.c.encrypt(&a.id(), WhatPart::Text("x"), None, None), Err(Error::Refusal(_))));
    assert_eq!(b.base().contact(&a.id()).unwrap().unwrap().state, ContactState::Prompt);
    b.c.accept(&a.id()).unwrap();
    let r = b.write(&mut a, "back");
    assert_eq!(a.read(&r), "back");
    let (na, nb) = (a.base().contact(&b.id()).unwrap().unwrap().safety, b.base().contact(&a.id()).unwrap().unwrap().safety);
    assert_eq!(na, nb);
    assert!(na.len() == 60 && na.bytes().all(|x| x.is_ascii_digit()));
}

#[test]
fn disorder_loss_duplicate_and_restarts() {
    let (mut a, mut b) = friends();
    let l: Vec<_> = (0..6).map(|i| a.write(&mut b, &format!("m{i}"))).collect();
    for i in [5, 0, 3, 1] {
        b.restart();
        assert_eq!(b.read(&l[i]), format!("m{i}")); // 2 and 4 keep us waiting
        assert_eq!(b.c.receive(&l[i]).unwrap(), Got::Nothing, "duplicate");
    }
    a.restart();
    let r = b.write(&mut a, "ok");
    assert_eq!(a.read(&r), "ok");
    let e = a.write(&mut b, "suite");
    assert_eq!(b.read(&e), "suite");
    assert_eq!(b.read(&l[2]), "m2", "latecomer from a previous chain");
}

#[test]
fn damaged_envelope_without_effect() {
    let (mut a, mut b) = friends();
    let e = a.write(&mut b, "intact");
    for i in [0, 1, 40, e.len() / 2, e.len() - 1] {
        let mut x = e.clone();
        x[i] ^= 0x80; // byte 0: major version (libsignal ignores the minor one, in the low bits)
        assert!(matches!(b.c.receive(&x), Err(Error::Refusal(_))), "byte {i}");
    }
    assert!(b.c.receive(&[]).is_err() && b.c.receive(&e[..e.len() - 1]).is_err());
    assert_eq!(b.read(&e), "intact");
}

#[test]
fn lying_relay_refused() {
    let (mut a, mut b, mut m) = (persona("Alice", 1), persona("Bob", 2), persona("Mallory", 3));
    a.c.add(&b.ticket()).unwrap();
    // Complete keys of another person.
    let p: Packet = serde_json::from_value(m.packet()).unwrap();
    assert!(matches!(a.c.encrypt(&b.id(), WhatPart::Text("x"), None, Some(&p)), Err(Error::Refusal(_))));
    // Right identity, but signed key or Kyber key replaced.
    for k in ["signee", "kyber"] {
        let mut p = b.packet();
        p[k] = m.packet()[k].clone();
        let p: Packet = serde_json::from_value(p).unwrap();
        assert!(matches!(a.c.encrypt(&b.id(), WhatPart::Text("x"), None, Some(&p)), Err(Error::Refusal(_))), "{k}");
    }
    assert!(a.c.sendings().unwrap().is_empty());
}

#[test]
fn one_time_keys_used_up_and_replay_refused() {
    let (mut a, mut b) = (persona("Alice", 1), persona("Bob", 2));
    b.keys["uniques"] = json!([]);
    b.keys["kyber_uniques"] = json!([]);
    a.c.add(&b.ticket()).unwrap();
    let e = a.write(&mut b, "last resort");
    assert_eq!(b.c.receive(&e).unwrap(), Got::Prompt("Alice".into()));
    // Replay of the very first message: no duplicate, no new session.
    assert!(!matches!(b.c.receive(&e), Ok(Got::Message(_) | Got::Prompt(_))));
    assert_eq!(b.texts(&a.id()).len(), 1);
}

#[test]
fn both_write_at_the_same_time() {
    let (mut a, mut b) = (persona("Alice", 1), persona("Bob", 2));
    a.c.add(&b.ticket()).unwrap();
    b.c.add(&a.ticket()).unwrap();
    let (x, y) = (a.write(&mut b, "from alice"), b.write(&mut a, "from bob"));
    assert_eq!((b.read(&x), a.read(&y)), ("from alice".into(), "from bob".into()));
    for i in 0..4 {
        let e = a.write(&mut b, &format!("a{i}"));
        assert_eq!(b.read(&e), format!("a{i}"));
        let e = b.write(&mut a, &format!("b{i}"));
        assert_eq!(a.read(&e), format!("b{i}"));
    }
}

#[test]
fn blocking_and_queue_without_duplicates() {
    let (mut a, mut b) = friends();
    // Sending the same local message again: a single envelope.
    for _ in 0..2 {
        a.c.encrypt(&b.id(), WhatPart::Text("once"), Some("local:abc"), None).unwrap();
    }
    a.restart();
    let e = a.get_out();
    b.c.block_out(&a.id()).unwrap();
    assert_eq!(b.c.receive(&e).unwrap(), Got::Nothing);
    assert!(b.texts(&a.id()).is_empty() && b.base().conversations().unwrap().is_empty());
    assert!(matches!(b.c.encrypt(&a.id(), WhatPart::Text("x"), None, None), Err(Error::Refusal(_))));
}

#[test]
fn renewal_of_the_keys() {
    let (mut a, mut b) = friends();
    b.c.renewed().unwrap();
    assert!(b.c.renew(60, 60).unwrap().is_none());
    let v = b.c.renew(3, 60).unwrap().unwrap();
    assert_eq!((v["uniques"].as_array().unwrap().len(), v["kyber_uniques"].as_array().unwrap().len()), (57, 0));
    // The former signed keys still work, the new ones too.
    let mut c = persona("Carole", 3);
    for (k, x) in v.as_object().unwrap() {
        b.keys[k] = x.clone();
    }
    c.c.add(&b.ticket()).unwrap();
    let e = c.write(&mut b, "new key");
    assert_eq!(b.c.receive(&e).unwrap(), Got::Prompt("Carole".into()));
    let e = a.write(&mut b, "still there");
    assert_eq!(b.read(&e), "still there");
}

#[test]
fn too_long_message_refused() {
    let (mut a, b) = friends();
    assert!(matches!(a.c.encrypt(&b.id(), WhatPart::Text(&"x".repeat(70_000)), None, None), Err(Error::Refusal(_))));
}

fn image(file: &str) -> Media {
    Media { kind: MediaKind::Image, width: 4, height: 3, reference: String::new(), file: Some(file.into()) }
}

#[test]
fn attached_image_waits_for_its_file_and_acceptance() {
    let (mut a, mut b) = (persona("Alice", 1), persona("Bob", 2));
    a.c.add(&b.ticket()).unwrap();
    let piece = Piece::prepare(b"bytes of the image").unwrap();
    let media = image("lazarus/x");
    a.note_down(&b.id(), "local:abc", "my photo", Some(media.clone()));
    let what_part = WhatPart::File { caption: "my photo", media: &media, piece: &piece };
    assert!(a.send(&mut b, what_part, Some("local:abc")));
    assert!(!a.send(&mut b, what_part, Some("local:abc")), "only once");
    // The envelope doesn't leave before its file; the progress survives a stop.
    assert!(a.c.sendings().unwrap().is_empty());
    let n = a.c.next_drop(&HashSet::new()).unwrap().unwrap().n;
    assert!(a.c.chunk_dropped(n, 7).unwrap());
    a.restart();
    let d = a.c.next_drop(&HashSet::new()).unwrap().unwrap();
    assert!((d.done_ones, d.file.as_str()) == (7, "lazarus/x") && d.piece == piece);
    assert!(a.c.next_drop(&HashSet::from([d.address.relay])).unwrap().is_none());
    a.c.dropped_file(n).unwrap();
    let e = a.get_out();
    assert_eq!(a.messages(&b.id())[0].state, State::Sent);
    assert!(!a.send(&mut b, what_part, Some("local:abc")), "already sent");

    assert_eq!(b.c.receive(&e).unwrap(), Got::Prompt("Alice".into()));
    let m = b.messages(&a.id()).remove(0);
    let k = m.media.unwrap();
    assert_eq!((m.text.as_str(), k.kind, k.width, k.height, &k.file), ("my photo", MediaKind::Image, 4, 3, &None));
    // Nothing to download as long as the stranger isn't accepted.
    assert!(b.c.media_to_load(&a.id(), &m.id).unwrap().is_none());
    b.c.accept(&a.id()).unwrap();
    assert!(b.c.media_to_load(&a.id(), &m.id).unwrap() == Some(piece.clone()));
    assert!(b.c.media_charge(&a.id(), &m.id, &piece, "lazarus/y").unwrap());
    assert!(!b.c.media_charge(&a.id(), &m.id, &piece, "lazarus/z").unwrap());
    let k = b.messages(&a.id()).remove(0).media.unwrap();
    assert_eq!((k.file.as_deref(), k.reference.as_str()), (Some("lazarus/y"), ""), "key forgotten once the file is received");
    assert_eq!(b.c.erasures().unwrap(), std::slice::from_ref(&piece.id));
}

#[test]
fn blocking_erases_the_files() {
    let (mut a, mut b) = friends();
    let pieces: Vec<_> = (0..3).map(|i| Piece::prepare(&[i]).unwrap()).collect();
    let media = image("lazarus/x");
    for p in &pieces[..2] {
        a.send(&mut b, WhatPart::File { caption: "", media: &media, piece: p }, None);
        a.drop_off();
        let e = a.get_out();
        assert_eq!(b.read(&e), "");
    }
    a.send(&mut b, WhatPart::Photo { version: "v", photo: Some(("lazarus/p", &pieces[2])) }, None);
    a.drop_off();
    let e = a.get_out();
    b.c.receive(&e).unwrap();
    // One image already downloaded, another one and the profile photo still on the relay, a sending on its way to the
    // contact.
    let id = b.messages(&a.id()).into_iter().find(|m| m.media.as_ref().is_some_and(|k| k.reference.contains(&pieces[0].id))).unwrap().id;
    assert!(b.c.media_charge(&a.id(), &id, &pieces[0], "lazarus/recu").unwrap());
    let brand_new_one = Piece::prepare(b"z").unwrap();
    b.send(&mut a, WhatPart::File { caption: "", media: &media, piece: &brand_new_one }, None);
    assert_eq!(b.c.block_out(&a.id()).unwrap(), ["lazarus/recu"]);
    let mut wanted_one: Vec<_> = pieces.iter().map(|p| p.id.clone()).collect();
    wanted_one.sort();
    assert_eq!(b.c.erasures().unwrap(), wanted_one);
    assert!(b.c.next_drop(&HashSet::new()).unwrap().is_none() && b.c.sendings().unwrap().is_empty());
    assert!(b.c.photos_to_load().unwrap().is_empty());
}

#[test]
fn profile_photo_only_to_accepted_contacts() {
    let (mut a, mut b) = (persona("Alice", 1), persona("Bob", 2));
    let (p1, p2) = (Piece::prepare(b"une").unwrap(), Piece::prepare(b"deux").unwrap());
    a.c.add(&b.ticket()).unwrap();
    b.c.change_photo(Some(("lazarus/b", "vb"))).unwrap();
    a.c.change_photo(Some(("lazarus/1", "v1"))).unwrap();
    assert_eq!(a.c.contacts_without_my_photo().unwrap(), [b.id()]);
    a.send(&mut b, WhatPart::Photo { version: "v1", photo: Some(("lazarus/1", &p1)) }, None);
    assert!(a.c.contacts_without_my_photo().unwrap().is_empty(), "once is enough");
    a.drop_off();
    let e = a.get_out();
    assert_eq!(b.c.receive(&e).unwrap(), Got::Prompt("Alice".into()));
    // Bob accepted nothing: he downloads nothing and doesn't send his own.
    assert!(b.c.photos_to_load().unwrap().is_empty() && b.c.contacts_without_my_photo().unwrap().is_empty());
    assert!(matches!(b.c.encrypt(&a.id(), WhatPart::Photo { version: "vb", photo: None }, None, None), Err(Error::Refusal(_))));
    b.c.accept(&a.id()).unwrap();
    assert_eq!(b.c.contacts_without_my_photo().unwrap(), [a.id()]);
    assert!(b.c.photos_to_load().unwrap() == [(a.id(), p1.clone())]);
    assert_eq!(b.c.photo_loaded(&a.id(), &p1, Some("lazarus/r1")).unwrap(), None);
    assert_eq!(b.base().conversations().unwrap()[0].avatar.as_deref(), Some("lazarus/r1"));
    // Download finished too late: the file is given back, the photo in place doesn't move.
    assert_eq!(b.c.photo_loaded(&a.id(), &p2, Some("lazarus/r2")).unwrap().as_deref(), Some("lazarus/r2"));

    // A photo replaced before it left no longer leaves, then the withdrawal reaches Bob.
    a.c.change_photo(Some(("lazarus/2", "v2"))).unwrap();
    a.send(&mut b, WhatPart::Photo { version: "v2", photo: Some(("lazarus/2", &p2)) }, None);
    a.c.change_photo(None).unwrap();
    assert!(a.c.next_drop(&HashSet::new()).unwrap().is_none() && a.c.sendings().unwrap().is_empty());
    assert_eq!(a.c.contacts_without_my_photo().unwrap(), [b.id()]);
    a.send(&mut b, WhatPart::Photo { version: "", photo: None }, None);
    let r = a.get_out();
    assert_eq!(b.c.receive(&r).unwrap(), Got::NoPhoto(Some("lazarus/r1".into())));
    assert_eq!(b.base().conversations().unwrap()[0].avatar, None);
}

#[test]
fn read_receipts() {
    let (mut a, mut b) = (persona("Alice", 1), persona("Bob", 2));
    a.c.add(&b.ticket()).unwrap();
    let mut l = vec![];
    for i in 0..2 {
        let (local, t) = (format!("local:{i}"), format!("m{i}"));
        a.note_down(&b.id(), &local, &t, None);
        a.send(&mut b, WhatPart::Text(&t), Some(&local));
        l.push(a.get_out());
    }
    b.c.receive(&l[0]).unwrap();
    let read = |p: &Persona, c: &str| p.base().mark_read(&ConvId::new(Network::Lazarus, c)).unwrap();
    // Read, but the stranger isn't accepted: no receipt possible.
    read(&b, &a.id());
    assert!(b.c.reads_to_acknowledge().unwrap().is_empty());
    assert!(matches!(b.c.encrypt(&a.id(), WhatPart::Reads, None, None), Err(Error::Refusal(_))));
    b.c.accept(&a.id()).unwrap();
    assert_eq!(b.c.reads_to_acknowledge().unwrap(), [a.id()]);
    // A message that came since, not seen yet: nothing is acknowledged too early.
    b.read(&l[1]);
    assert!(!b.send(&mut a, WhatPart::Reads, None));
    read(&b, &a.id());
    assert!(b.send(&mut a, WhatPart::Reads, None));
    assert!(!b.send(&mut a, WhatPart::Reads, None), "acknowledged only once");
    let e = b.get_out();
    assert_eq!(a.c.receive(&e).unwrap(), Got::Nothing);
    assert!(a.messages(&b.id()).iter().all(|m| m.state == State::ReadIt));
}

#[test]
fn message_never_queued_taken_up_again() {
    let (mut a, mut b) = friends();
    a.note_down(&b.id(), "local:f00", "forgotten", Some(image("lazarus/x")));
    a.restart();
    let o = a.c.orphans().unwrap().remove(0);
    assert_eq!((o.contact, o.text.as_str(), o.media), (b.id(), "forgotten", Some(image("lazarus/x"))));
    a.send(&mut b, WhatPart::Text("forgotten"), Some("local:f00"));
    assert!(a.c.orphans().unwrap().is_empty());
}

/// Database created by the first version, with a text message still in the queue.
#[test]
fn base_of_the_first_version() {
    let (mut a, mut b) = friends();
    a.send(&mut b, WhatPart::Text("from before"), None);
    a.base()
        .cx
        .execute_batch(
            "ALTER TABLE lz_envois DROP COLUMN genre; DROP TABLE lz_pieces; DROP TABLE lz_photo;
             DROP TABLE lz_photos_envoyees; DROP TABLE lz_photos_recues; DROP TABLE lz_effacements;
             DROP TABLE lz_retraits; DROP TABLE lz_rangs; DROP TABLE lz_gestes_envoyes; DROP TABLE lz_gestes_recus;",
        )
        .unwrap();
    a.restart();
    let e = a.get_out();
    assert_eq!(b.read(&e), "from before");
    a.c.change_photo(Some(("lazarus/1", "v1"))).unwrap();
    assert_eq!(a.c.contacts_without_my_photo().unwrap(), [b.id()]);
}

impl Persona {
    fn gesture(&mut self, a: &mut Persona, message: &str, action: Action<'_>) -> Vec<u8> {
        assert!(self.send(a, WhatPart::Gesture { message, action }, None));
        self.get_out()
    }

    /// Writes a message known to its own database, like the app.
    fn tell(&mut self, a: &mut Persona, id: &str, text: &str) -> Vec<u8> {
        let local = format!("local:{id}");
        self.note_down(&a.id(), &local, text, None);
        self.send(a, WhatPart::Text(text), Some(&local));
        self.get_out()
    }

    fn reactions(&self, de: &str, id: &str) -> Vec<(String, u32, bool)> {
        self.base().notes(&ConvId::new(Network::Lazarus, de)).unwrap().remove(id).unwrap_or_default().reactions
    }
}

#[test]
fn react_edit_delete() {
    let (mut a, mut b) = friends();
    let e = a.tell(&mut b, "a1", "first");
    assert_eq!(b.read(&e), "first");

    // Each one reacts to the same message, which doesn't have the same name on both sides.
    let g = b.gesture(&mut a, "r:a1", Action::ReactTo("👍"));
    a.c.receive(&g).unwrap();
    assert_eq!(a.reactions(&b.id(), "local:a1"), [("👍".into(), 1, false)]);
    let g = a.gesture(&mut b, "local:a1", Action::ReactTo("🎉"));
    b.c.receive(&g).unwrap();
    assert_eq!(b.reactions(&a.id(), "r:a1"), [("🎉".into(), 1, false)]);
    let g = a.gesture(&mut b, "local:a1", Action::ReactTo(""));
    b.c.receive(&g).unwrap();
    assert!(b.reactions(&a.id(), "r:a1").is_empty());

    let g = a.gesture(&mut b, "local:a1", Action::Edit(" corrected "));
    assert_eq!(g.len(), e.len(), "the relay can't tell an edit from a short message");
    b.c.receive(&g).unwrap();
    assert_eq!((a.texts(&b.id())[0].as_str(), b.texts(&a.id())[1].as_str()), ("corrected", "corrected"));

    // Rights, even before sending.
    let refuse = |p: &mut Persona, c: &str, message: &str, action| {
        assert!(matches!(p.c.encrypt(c, WhatPart::Gesture { message, action }, None, None), Err(Error::Refusal(_))));
    };
    refuse(&mut b, &a.id(), "r:a1", Action::Edit("impersonated"));
    refuse(&mut b, &a.id(), "r:a1", Action::Delete);
    refuse(&mut a, &b.id(), "local:a1", Action::Edit("  "));
    refuse(&mut a, &b.id(), "local:a1", Action::ReactTo("not an emoji"));
    refuse(&mut a, &b.id(), "local:absent", Action::Delete);

    // Asked for twice, a deletion only leaves once; it only shows here once it has left.
    let q = WhatPart::Gesture { message: "local:a1", action: Action::Delete };
    assert!(a.send(&mut b, q, None) && !a.send(&mut b, q, None));
    a.restart();
    assert_eq!(a.texts(&b.id()).len(), 2);
    let g = a.get_out();
    assert_eq!(a.texts(&b.id()), ["salut"]);
    b.c.receive(&g).unwrap();
    assert!(!b.texts(&a.id()).contains(&"corrected".into()));
}

#[test]
fn gesture_refused_by_the_relay_without_effect_here() {
    let (mut a, mut b) = friends();
    a.tell(&mut b, "a1", "rest");
    let conv = ConvId::new(Network::Lazarus, b.id());
    a.base().react_to(&conv, "local:a1", "", "👍").unwrap();
    for action in [Action::Delete, Action::ReactTo("👍")] {
        a.send(&mut b, WhatPart::Gesture { message: "local:a1", action }, None);
        let n = a.c.sendings().unwrap()[0].n;
        a.c.withdraw(n, State::Failure).unwrap();
        assert!(a.texts(&b.id()).contains(&"rest".into()));
    }
    assert!(a.reactions(&b.id(), "local:a1").is_empty());
}

#[test]
fn gesture_arrives_before_its_message() {
    let (mut a, mut b) = friends();
    let e1 = a.tell(&mut b, "a1", "un");
    let e2 = a.tell(&mut b, "a2", "deux");
    let l = [
        a.gesture(&mut b, "local:a1", Action::Edit("one bis")),
        a.gesture(&mut b, "local:a1", Action::ReactTo("🎉")),
        a.gesture(&mut b, "local:a2", Action::Delete),
    ];
    for g in &l {
        assert_eq!(b.c.receive(g).unwrap(), Got::Nothing);
    }
    b.restart();
    assert_eq!(b.read(&e1), "one bis");
    assert_eq!(b.reactions(&a.id(), "r:a1"), [("🎉".into(), 1, false)]);
    assert_eq!(b.c.receive(&e2).unwrap(), Got::Nothing, "deleted before it arrived: neither shown nor notified");
    let mut seen_ones = b.texts(&a.id());
    seen_ones.sort();
    assert_eq!(seen_ones, ["bonjour", "one bis"]);
}

#[test]
fn gestures_of_a_pending_contact_ignored() {
    let (mut a, mut b) = (persona("Alice", 1), persona("Bob", 2));
    a.c.add(&b.ticket()).unwrap();
    let e = a.tell(&mut b, "a1", "origine");
    b.c.receive(&e).unwrap();
    for action in [Action::Edit("changed"), Action::ReactTo("👍"), Action::Delete] {
        let g = a.gesture(&mut b, "local:a1", action);
        b.c.receive(&g).unwrap();
    }
    assert_eq!(b.texts(&a.id()), ["origine"]);
    assert!(b.reactions(&a.id(), "r:a1").is_empty());
    // And I don't react to a stranger: they would know that I read it.
    let q = WhatPart::Gesture { message: "r:a1", action: Action::ReactTo("👍") };
    assert!(matches!(b.c.encrypt(&a.id(), q, None, None), Err(Error::Refusal(_))));
}

#[test]
fn deleting_erases_the_file_everywhere() {
    let (mut a, mut b) = friends();
    let put_away = |p: &Persona| p.base().medias.put_away(Network::Lazarus, b"octets").unwrap();
    let mut pieces = vec![];
    for i in 0..3 {
        let (p, local) = (Piece::prepare(b"octets").unwrap(), format!("local:a{i}"));
        let media = image(&put_away(&a));
        a.note_down(&b.id(), &local, "", Some(media.clone()));
        a.send(&mut b, WhatPart::File { caption: "", media: &media, piece: &p }, Some(&local));
        pieces.push((p, media.file.unwrap()));
        // The third one is deleted before its file is dropped.
        if i < 2 {
            a.drop_off();
            let e = a.get_out();
            b.read(&e);
        }
    }
    // Bob only downloaded the first one.
    let got = put_away(&b);
    assert!(b.c.media_charge(&a.id(), "r:a0", &pieces[0].0, &got).unwrap());
    b.c.erased(&pieces[0].0.id).unwrap();
    for (i, (_, file)) in pieces.iter().enumerate() {
        let g = a.gesture(&mut b, &format!("local:a{i}"), Action::Delete);
        b.c.receive(&g).unwrap();
        assert!(a.base().medias.read(file).is_err());
    }
    assert!(b.base().medias.read(&got).is_err());
    assert_eq!(b.c.erasures().unwrap(), [pieces[1].0.id.clone()]);
    let mut ids: Vec<_> = pieces.iter().map(|p| p.0.id.clone()).collect();
    ids.sort();
    let withdrawals: Vec<_> = a.c.withdrawals().unwrap().into_iter().map(|r| r.1).collect();
    assert_eq!(withdrawals, ids);
    assert!(a.c.next_drop(&HashSet::new()).unwrap().is_none() && a.c.sendings().unwrap().is_empty());
}

#[test]
fn call_kept_for_accepted_contacts() {
    let h = |c: char| c.to_string().repeat(32);
    let offer = Signal { id: h('a'), offer: Some(Offer { address: "PLAIN-ADDRESS".into(), secret: h('b') }), busy: false };
    let (mut a, mut b) = friends();
    for s in [offer.clone(), Signal::end(&h('a'))] {
        assert!(a.send(&mut b, WhatPart::Call(&s), None));
        let env = a.get_out();
        assert!(!env.windows(13).any(|w| w == b"PLAIN-ADDRESS"));
        match b.c.receive(&env).unwrap() {
            Got::Call(de, got, age) => assert!(de == a.id() && got == s && (0..10_000).contains(&age)),
            r => panic!("{r:?}"),
        }
        assert_eq!(b.c.receive(&env).unwrap(), Got::Nothing, "a replayed offer doesn't ring");
    }
    assert!(b.messages(&a.id()).iter().all(|m| !m.text.contains("appel")), "the text is for older versions");

    // A stranger, even with my ticket, makes nothing ring.
    let mut c = persona("Carole", 9);
    c.c.add(&b.ticket()).unwrap();
    c.send(&mut b, WhatPart::Call(&offer), None);
    let env = c.get_out();
    assert!(!matches!(b.c.receive(&env).unwrap(), Got::Call(..)));
}
