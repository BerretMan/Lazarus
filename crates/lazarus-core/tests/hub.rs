use lazarus_core::base::Base;
use lazarus_core::connector::{Command, Connector, HubEvent};
use lazarus_core::hub::Hub;
use lazarus_core::model::*;
use std::sync::{Arc, Mutex};

struct Fake(Network, Arc<Mutex<Vec<Command>>>);
impl Connector for Fake {
    fn network(&self) -> Network {
        self.0
    }
    fn order(&self, c: Command) {
        self.1.lock().unwrap().push(c);
    }
}

fn hub() -> (Hub, Arc<Mutex<Vec<Command>>>) {
    let mut h = Hub::new(Base::in_memory().unwrap(), Arc::new(|| {})).unwrap();
    let l = Arc::new(Mutex::new(vec![]));
    h.add(Box::new(Fake(Network::Telegram, l.clone())));
    (h, l)
}

fn msg(id: &str, mine: bool, date: i64) -> Message {
    let conv = ConvId::new(Network::Telegram, "a");
    Message { conv, id: id.into(), author: "Alix".into(), mine, text: format!("text {id}"), date, state: State::Sent, media: None }
}

#[test]
fn duplicate_counted_once() {
    let (mut h, _) = hub();
    let e = h.emitter(Network::Telegram);
    for _ in 0..3 {
        e.emit(HubEvent::Message { msg: msg("1", false, 10), is_new: true });
    }
    e.emit(HubEvent::Message { msg: msg("0", false, 5), is_new: false });
    assert_eq!(h.poll().new_ones.len(), 1);
    let c = &h.conversations().unwrap()[0];
    assert_eq!((c.unread, c.last, c.preview.as_str(), c.title.as_str()), (1, 10, "text 1", "Alix"));
    let ids: Vec<_> = h.base().messages(&c.key, 50).unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, ["0", "1"]);
}

#[test]
fn sending_then_receipt_and_echo_in_both_orders() {
    for echo_before in [true, false] {
        let (mut h, l) = hub();
        let c = ConvId::new(Network::Telegram, "a");
        h.send(&c, "  bonjour ").unwrap();
        let Command::Send { text, local, .. } = l.lock().unwrap()[0].clone() else { panic!() };
        assert_eq!(text, "bonjour");
        assert_eq!(h.base().messages(&c, 9).unwrap()[0].state, State::InProgress);
        let e = h.emitter(Network::Telegram);
        let echo = HubEvent::Message { msg: msg("77", true, now_ms()), is_new: true };
        let acc = HubEvent::Receipt { conv: "a".into(), local, remote: Some("77".into()), state: State::Sent };
        let (x, y) = if echo_before { (echo, acc) } else { (acc, echo) };
        e.emit(x);
        e.emit(y);
        assert!(h.poll().new_ones.is_empty());
        let m = h.base().messages(&c, 9).unwrap();
        assert_eq!((m.len(), m[0].id.as_str(), m[0].state), (1, "77", State::Sent));
    }
}

#[test]
fn state_never_goes_back() {
    let (mut h, _) = hub();
    let e = h.emitter(Network::Telegram);
    e.emit(HubEvent::Message { msg: msg("1", true, 1), is_new: false });
    for state in [State::ReadIt, State::Sent, State::Failure] {
        e.emit(HubEvent::Receipt { conv: "a".into(), local: "1".into(), remote: None, state });
    }
    h.poll();
    assert_eq!(h.base().messages(&ConvId::new(Network::Telegram, "a"), 9).unwrap()[0].state, State::ReadIt);
}

#[test]
fn resending_after_a_failure() {
    let (mut h, l) = hub();
    let c = ConvId::new(Network::Telegram, "a");
    h.send(&c, "test").unwrap();
    let id = h.base().messages(&c, 9).unwrap()[0].id.clone();
    h.send_again(&c, &id).unwrap(); // still in progress: nothing
    assert_eq!(l.lock().unwrap().len(), 1);
    h.emitter(Network::Telegram).emit(HubEvent::Receipt { conv: "a".into(), local: id.clone(), remote: None, state: State::Failure });
    h.poll();
    h.send_again(&c, &id).unwrap();
    assert_eq!(l.lock().unwrap().len(), 2);
    assert_eq!(h.base().messages(&c, 9).unwrap().len(), 1);
}

#[test]
fn a_connector_stays_in_its_network() {
    let (mut h, _) = hub();
    h.emitter(Network::Instagram).emit(HubEvent::Message { msg: msg("1", false, 1), is_new: true });
    h.poll();
    assert_eq!(h.conversations().unwrap()[0].key.network, Network::Instagram);
}

#[test]
fn persistence_rights_and_interrupted_sending() {
    let d = std::env::temp_dir().join(id_local().replace(':', "-"));
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join("l.db");
    let c = ConvId::new(Network::Telegram, "a");
    {
        let mut h = Hub::new(Base::open(&p).unwrap(), Arc::new(|| {})).unwrap();
        h.add(Box::new(Fake(Network::Telegram, Default::default())));
        h.send(&c, "coupé").unwrap();
        h.base().keep_draft(&c, "suite").unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let h = Hub::new(Base::open(&p).unwrap(), Arc::new(|| {})).unwrap();
    assert_eq!(h.base().messages(&c, 9).unwrap()[0].state, State::Failure);
    assert_eq!(h.base().draft(&c).unwrap(), "suite");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn command_never_readable_in_a_log() {
    assert!(!format!("{:?}", Command::Reply("motdepasse".into())).contains("motdepasse"));
}

#[test]
fn read_up_to_only_touches_my_sent_messages() {
    let (mut h, _) = hub();
    let c = ConvId::new(Network::Telegram, "a");
    h.send(&c, "pending").unwrap();
    let e = h.emitter(Network::Telegram);
    for (id, mine) in [("1", true), ("2", false), ("3", true)] {
        e.emit(HubEvent::Message { msg: msg(id, mine, 1), is_new: false });
    }
    e.emit(HubEvent::ReadUpTo { conv: "a".into(), id: 2 });
    h.poll();
    let reads: Vec<_> = h.base().messages(&c, 9).unwrap().into_iter().filter(|m| m.state == State::ReadIt).map(|m| m.id).collect();
    assert_eq!(reads, ["1"]);
}

#[test]
fn a_known_name_is_not_replaced_by_the_one_in_the_message() {
    let (mut h, _) = hub();
    let e = h.emitter(Network::WhatsApp);
    let id = "33600000000@s.whatsapp.net";
    let m = |i: &str, mine, author: &str| Message { conv: ConvId::new(Network::WhatsApp, id), author: author.into(), ..msg(i, mine, 1) };
    let title = |h: &mut Hub| {
        h.poll();
        h.conversations().unwrap()[0].title.clone()
    };
    e.emit(HubEvent::Name { conv: id.into(), name: "Ghost".into() });
    h.poll();
    assert!(h.conversations().unwrap().is_empty());
    e.emit(HubEvent::Message { msg: m("1", true, ""), is_new: false });
    assert_eq!(title(&mut h), "+33600000000");
    e.emit(HubEvent::Message { msg: m("2", false, "pseudo"), is_new: false });
    assert_eq!(title(&mut h), "pseudo");
    e.emit(HubEvent::Name { conv: id.into(), name: "Camille".into() });
    e.emit(HubEvent::Message { msg: m("3", false, "other handle"), is_new: false });
    assert_eq!(title(&mut h), "Camille");
}

#[test]
fn medias_from_download_to_forgetting() {
    let (mut h, l) = hub();
    let e = h.emitter(Network::Telegram);
    let c = ConvId::new(Network::Telegram, "a");
    let photo = |r: &str| Some(Media { kind: MediaKind::Image, width: 4, height: 3, reference: r.into(), file: None });
    let with = |r: &str| Message { text: String::new(), media: photo(r), ..msg("1", false, 10) };
    // An old text message gets its media, then a fresher address.
    e.emit(HubEvent::Message { msg: msg("1", false, 10), is_new: false });
    e.emit(HubEvent::Message { msg: with("vieux"), is_new: false });
    e.emit(HubEvent::Message { msg: with("neuf"), is_new: false });
    e.media_ready("a".into(), "1".into(), b"octets");
    e.emit(HubEvent::Message { msg: with("too late"), is_new: false });
    e.avatar("a".into(), b"un");
    e.avatar("a".into(), b"deux");
    e.emit(HubEvent::MediaFailed { conv: "a".into(), id: "9".into() });
    assert_eq!(h.poll().medias_failed, [(c.clone(), "9".to_string())]);
    let k = h.base().messages(&c, 9).unwrap().remove(0).media.unwrap();
    assert_eq!((k.reference.as_str(), h.medias().read(&k.file.clone().unwrap()).unwrap()), ("neuf", b"octets".to_vec()));
    let avatar = h.conversations().unwrap()[0].avatar.clone().unwrap();
    assert_eq!(h.medias().read(&avatar).unwrap(), b"deux");
    assert_eq!(std::fs::read_dir(h.medias().folder().join("telegram")).unwrap().count(), 2, "the former photo is erased");

    // Sending a photo without a caption; the echo that came first keeps the local file.
    h.send_media(&c, "", Some(Media { reference: String::new(), ..k.clone() })).unwrap();
    let Some(Command::Send { local, media: Some(_), .. }) = l.lock().unwrap().last().cloned() else { panic!() };
    assert_eq!(h.conversations().unwrap()[0].preview, "Photo");
    e.emit(HubEvent::Message { msg: Message { id: "2".into(), mine: true, ..with("x") }, is_new: false });
    e.emit(HubEvent::Receipt { conv: "a".into(), local, remote: Some("2".into()), state: State::Sent });
    h.poll();
    assert_eq!(h.base().message(&c, "2").unwrap().unwrap().media.unwrap().file, k.file);

    for x in ["../lazarus.db", "telegram/../../x", "telegram/", "autre/00000000000000000000000000000000"] {
        assert!(h.medias().path(x).is_none(), "{x}");
    }
    h.disconnect(Network::Telegram).unwrap();
    assert!(!h.medias().folder().join("telegram").exists());
}

#[test]
fn base_of_an_older_version_completed() {
    let d = std::env::temp_dir().join(id_local().replace(':', "-"));
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join("lazarus.db");
    let c = ConvId::new(Network::Telegram, "a");
    drop(Base::open(&p).unwrap());
    let cx = rusqlite::Connection::open(&p).unwrap();
    // Before the sync: neither a journal nor its triggers.
    let sql = "SELECT 'DROP '||type||' '||name||';' FROM sqlite_master WHERE name LIKE 'journal%' AND type IN ('trigger','table') ORDER BY type DESC";
    let withdrawals: Vec<String> = cx.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert!(withdrawals.len() > 5);
    cx.execute_batch(&withdrawals.concat()).unwrap();
    for (t, k) in [("messages", "m_genre"), ("messages", "m_ref"), ("conversations", "avatar")] {
        cx.execute_batch(&format!("ALTER TABLE {t} DROP COLUMN {k}")).unwrap();
    }
    cx.execute_batch("INSERT INTO messages(reseau,conv,id,auteur,moi,texte,date,etat) VALUES('telegram','a','1','',1,'before',1,2)")
        .unwrap();
    drop(cx);
    let b = Base::open(&p).unwrap();
    assert_eq!(b.messages(&c, 9).unwrap()[0].text, "before");
    // The history from before will also leave for the other devices.
    let n: i64 = b.cx.query_row("SELECT count(*) FROM journal WHERE genre=1 AND conv='a' AND id='1'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn deletion_edit_and_reactions() {
    let (mut h, l) = hub();
    let e = h.emitter(Network::Telegram);
    let c = ConvId::new(Network::Telegram, "a");
    // A small group whose key starts like a channel's, and a channel whose key doesn't look like one.
    let is_group = ConvId::new(Network::Telegram, "-1001234567");
    let channel = ConvId::new(Network::Telegram, "-1010000000000");
    for (conv, id, d) in [(&c, "1", 1), (&c, "2", 2), (&is_group, "2", 3), (&channel, "2", 4)] {
        e.emit(HubEvent::Message { msg: Message { conv: conv.clone(), ..msg(id, false, d) }, is_new: false });
    }
    e.emit(HubEvent::Edited { conv: "a".into(), id: "1".into(), text: "corrected".into() });
    e.emit(HubEvent::Edited { conv: "a".into(), id: "2".into(), text: "text 2".into() });
    for (author, emoji) in [("Noor", "👍"), ("Noor", "🔥"), ("Sacha", "🔥"), ("Alix", "👍"), ("Alix", "")] {
        e.emit(HubEvent::Reaction { conv: "a".into(), id: "1".into(), author: author.into(), emoji: emoji.into() });
    }
    h.poll();
    h.react_to(&c, "1", "🔥").unwrap();
    assert!(matches!(l.lock().unwrap().last(), Some(Command::ReactTo { .. })));
    let n = h.base().notes(&c).unwrap();
    assert_eq!(n["1"], Notes { edited: true, reactions: vec![("🔥".into(), 3, true)] });
    assert!(!n.contains_key("2"), "same text: not “edited”");
    let list = vec![("❤".to_string(), 5, true), ("👍".to_string(), 1, false)];
    e.emit(HubEvent::Reactions { conv: "a".into(), id: "1".into(), list: list.clone() });
    // Without a conversation: the channel, numbered separately, isn't touched.
    e.emit(HubEvent::Deleted { conv: None, id: "2".into() });
    h.poll();
    assert_eq!(h.base().notes(&c).unwrap()["1"].reactions, list);
    assert_eq!(h.base().messages(&channel, 9).unwrap().len(), 1);
    assert!(h.base().messages(&is_group, 9).unwrap().is_empty());
    let a = h.conversations().unwrap().into_iter().find(|x| x.key == c).unwrap();
    assert_eq!((h.base().messages(&c, 9).unwrap().len(), a.preview.as_str()), (1, "corrected"));
}

/// A version without media only kept “[photo]”: opening asks for these messages again, and the answer completes them.
#[test]
fn voice_note_apart_from_the_text() {
    let (h, l) = hub();
    let c = ConvId::new(Network::Telegram, "a");
    let f = h.medias().put_away(c.network, b"OggS").unwrap();
    h.send_media(&c, "with a word", Some(Media::voice_note(f, 2500))).unwrap();
    let sendings: Vec<_> = l
        .lock()
        .unwrap()
        .iter()
        .map(|x| match x {
            Command::Send { text, media, .. } => (text.clone(), media.as_ref().map(|k| (k.kind, k.width))),
            _ => panic!(),
        })
        .collect();
    assert_eq!(sendings, [(String::new(), Some((MediaKind::Audio, 2500))), ("with a word".into(), None)]);
    // Kept by a version that only showed its label: to be asked for again. The labels of older versions, in French,
    // count too.
    let old_man = |id: &str, text: &str| Message { text: text.into(), ..msg(id, false, 5) };
    let (mut h, _) = hub();
    for m in [
        old_man("1", "[voice message]"),
        old_man("2", "[vocal] à vue unique, à ouvrir sur le téléphone"),
        old_man("3", "[vocal]"),
        old_man("4", "[voice message] view once, to open on the phone"),
    ] {
        h.emitter(c.network).emit(HubEvent::Message { msg: m, is_new: false });
    }
    h.poll();
    let ids: Vec<_> = h.base().lost_medias(&c, 1, 9).unwrap().into_iter().map(|r| r.id).collect();
    assert_eq!(ids, ["3", "1"]);
}

#[test]
fn photos_kept_without_media_requested_again() {
    let (mut h, l) = hub();
    h.add(Box::new(Fake(Network::WhatsApp, l.clone())));
    let e = h.emitter(Network::WhatsApp);
    let c = ConvId::new(Network::WhatsApp, "a");
    let got = |id: &str, date, text: &str| {
        let m = Message { conv: c.clone(), text: text.into(), ..msg(id, false, date) };
        e.emit(HubEvent::Message { msg: m, is_new: false });
    };
    got("vieille", 1, "[photo]");
    for i in 0..60 {
        got(&format!("t{i}"), 10 + i, "salut");
    }
    got("photo", 100, "[photo] la mer");
    got("meme", 100, "same second");
    got("apres", 101, "belle");
    got("unique", 102, "[photo] à vue unique, à ouvrir sur le téléphone");
    h.poll();
    let prompt = |h: &Hub| {
        l.lock().unwrap().clear();
        h.open(&c).unwrap();
        l.lock().unwrap().iter().find_map(|x| match x {
            Command::FindMedias { before, .. } => Some(before.iter().map(|r| r.id.clone()).collect::<Vec<_>>()),
            _ => None,
        })
    };
    assert_eq!(prompt(&h).unwrap(), ["apres", "t0"]);
    let k = Media { kind: MediaKind::Image, width: 4, height: 3, reference: "r".into(), file: None };
    for (id, date) in [("vieille", 1), ("photo", 100)] {
        let m = Message { conv: c.clone(), text: String::new(), media: Some(k.clone()), ..msg(id, false, date) };
        e.emit(HubEvent::Message { msg: m, is_new: false });
    }
    h.poll();
    assert_eq!(h.base().message(&c, "photo").unwrap().unwrap().media, Some(k));
    assert_eq!(prompt(&h), None);
}

/// A preview follows its message, and disappears with it, files included.
#[test]
fn previews_stored_and_erased() {
    use lazarus_core::links::Preview;
    let mut h = Hub::new(Base::in_memory().unwrap(), Arc::new(|| {})).unwrap();
    let e = h.emitter(Network::WhatsApp);
    let c = ConvId::new(Network::WhatsApp, "a");
    let file = || h.medias().put_away(Network::WhatsApp, b"GIF89a").unwrap();
    let (image, film, orphan_one) = (file(), file(), file());
    let msg = Message {
        conv: c.clone(),
        id: "local:1".into(),
        author: String::new(),
        mine: true,
        text: "https://youtu.be/x".into(),
        date: 1,
        state: State::InProgress,
        media: None,
    };
    let a = Preview { url: "https://youtu.be/x".into(), title: "T".into(), image: Some(image.clone()), ..Default::default() };
    e.emit(HubEvent::Message { msg, is_new: false });
    e.emit(HubEvent::Preview { conv: "a".into(), id: "local:1".into(), preview: Some(a.clone()) });
    e.emit(HubEvent::Receipt { conv: "a".into(), local: "local:1".into(), remote: Some("9".into()), state: State::Sent });
    e.emit(HubEvent::Film { conv: "a".into(), id: "9".into(), file: Some(film.clone()) });
    // Unknown message: nothing is kept.
    let lost_one = Preview { image: Some(orphan_one.clone()), ..a.clone() };
    e.emit(HubEvent::Preview { conv: "a".into(), id: "absent".into(), preview: Some(lost_one) });
    e.emit(HubEvent::Preview { conv: "a".into(), id: "9".into(), preview: None });
    let r = h.poll();
    assert_eq!(r.medias_failed, [(c.clone(), "9".to_string())]);
    let l = h.base().previews(&c).unwrap();
    assert_eq!((l.len(), &l["9"]), (1, &Preview { film: Some(film.clone()), ..a }));
    assert!(h.medias().read(&film).is_ok() && h.medias().read(&orphan_one).is_err());
    e.emit(HubEvent::Deleted { conv: Some("a".into()), id: "9".into() });
    h.poll();
    assert!(h.base().previews(&c).unwrap().is_empty());
    assert!(h.medias().read(&film).is_err() && h.medias().read(&image).is_err());
}

#[test]
fn mention_of_the_other_images_erased() {
    let (mut h, _) = hub();
    let c = ConvId::new(Network::Instagram, "a");
    let e = h.emitter(c.network);
    let got = |text: &str| {
        let k = Media { kind: MediaKind::Image, width: 4, height: 3, reference: "r".into(), file: None };
        let m = Message { conv: c.clone(), text: text.into(), media: Some(k), ..msg("1", false, 5) };
        e.emit(HubEvent::Message { msg: m, is_new: false });
    };
    got("[+ 7 à voir sur Instagram]");
    // The image is already on the disk: it stays there.
    e.emit(HubEvent::MediaReady { conv: "a".into(), id: "1".into(), file: "f".into() });
    got("");
    h.poll();
    let m = h.base().message(&c, "1").unwrap().unwrap();
    assert_eq!((m.text.as_str(), m.media.unwrap().file.as_deref()), ("", Some("f")));
}
