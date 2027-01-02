use super::*;
use crate::connector::Connector;
use std::cell::Cell;
use std::sync::{Arc, Mutex};

type File<T> = Arc<Mutex<Vec<T>>>;

struct Chat(File<Directive>);
impl LinkUp for Chat {
    fn put_in_order(&self, o: Directive) {
        self.0.lock().unwrap().push(o);
    }
}

struct Fake(Network, File<Command>);
impl Connector for Fake {
    fn network(&self) -> Network {
        self.0
    }
    fn order(&self, c: Command) {
        self.1.lock().unwrap().push(c);
    }
}

struct Session(File<String>);
impl Accounts for Session {
    fn owns(&self, _: Network) -> bool {
        !self.0.lock().unwrap().is_empty()
    }
    fn read(&self, r: Network) -> Option<String> {
        self.0.lock().unwrap().first().cloned().filter(|_| r == Network::Instagram)
    }
    fn put_down(&self, _: Network, d: &str) -> bool {
        self.0.lock().unwrap().push(d.into());
        true
    }
}

struct Station {
    name: &'static str,
    h: Hub,
    exit: File<Directive>,
    entry: mpsc::Sender<News>,
    commands: File<Command>,
    session: File<String>,
    rel: PollResult,
}

impl Station {
    fn new(name: &'static str) -> Self {
        let mut h = Hub::new(Base::in_memory().unwrap(), Arc::new(|| {})).unwrap();
        // Usually created by the encryption module.
        h.base().cx.execute_batch("CREATE TABLE lz_compte(boite TEXT)").unwrap();
        let (exit, commands, session): (File<Directive>, File<Command>, File<String>) = Default::default();
        for r in Network::ALL {
            h.add(Box::new(Fake(r, commands.clone())));
        }
        let (entry, rx) = mpsc::channel();
        h.synchronise(Box::new(Chat(exit.clone())), Box::new(Session(session.clone())), rx).unwrap();
        Self { name, h, exit, entry, commands, session, rel: PollResult::default() }
    }

    fn link_to(mut self, r: Network, account: &str) -> Self {
        self.h.emitter(r).state(ConnectionState::Connected { account: account.into() });
        if r == Network::WhatsApp {
            self.h.emitter(r).emit(HubEvent::Identity { name: "Me".into(), number: account.into() });
        }
        self.pass_on();
        self
    }

    fn lazarus_account(self) -> Self {
        self.h.base().cx.execute("INSERT INTO lz_compte VALUES('b')", []).unwrap();
        self
    }

    fn pass_on(&mut self) {
        let r = self.h.poll();
        self.rel.new_ones.extend(r.new_ones);
        self.rel.medias_failed.extend(r.medias_failed);
        self.rel.sync.extend(r.sync);
        self.rel.states.extend(r.states);
    }

    fn receive(&mut self, r: Network, conv: &str, id: &str, date: i64) {
        self.h.emitter(r).emit(HubEvent::Message { msg: msg(r, conv, id, date), is_new: true });
        self.pass_on();
    }

    fn ids(&self, r: Network, conv: &str) -> Vec<String> {
        self.h.base().messages(&ConvId::new(r, conv), 5000).unwrap().into_iter().map(|m| m.id).collect()
    }

    fn commands(&self) -> Vec<Command> {
        std::mem::take(&mut self.commands.lock().unwrap())
    }

    fn setting(&self, c: &str) -> String {
        self.h.base().setting(c).unwrap().unwrap_or_default()
    }
}

fn msg(r: Network, conv: &str, id: &str, date: i64) -> Message {
    let conv = ConvId::new(r, conv);
    Message { conv, id: id.into(), author: "Alix".into(), mine: false, text: format!("text {id}"), date, state: State::Sent, media: None }
}

/// Carries everything the two say to each other, until silence. Returns the number of messages exchanged.
fn swap_with(a: &mut Station, b: &mut Station) -> usize {
    let n = Cell::new(0);
    let carry = |de: &Station, toward: &Station| {
        for o in std::mem::take(&mut *de.exit.lock().unwrap()) {
            if let Directive::Send { pair, text, blob } = o {
                assert_eq!(pair, toward.name);
                n.set(n.get() + 1);
                toward.entry.send(News::Got { pair: de.name.into(), text, blob }).unwrap();
            }
        }
    };
    let mut calm = 0;
    for _ in 0..2000 {
        let before = n.get();
        a.pass_on();
        b.pass_on();
        carry(a, b);
        carry(b, a);
        calm = if n.get() == before { calm + 1 } else { 0 };
        if calm == 3 {
            return n.get();
        }
    }
    panic!("the two devices never go quiet");
}

fn attach(a: &mut Station, b: &mut Station) {
    for (x, y) in [(&*a, &*b), (&*b, &*a)] {
        let l = vec![Device { id: y.name.into(), name: y.name.into(), attendee: true }];
        x.entry.send(News::Devices(l)).unwrap();
        x.entry.send(News::Opened(y.name.into())).unwrap();
    }
    swap_with(a, b);
}

fn cut_off(a: &mut Station, b: &mut Station) {
    a.entry.send(News::Closed(b.name.into())).unwrap();
    b.entry.send(News::Closed(a.name.into())).unwrap();
    swap_with(a, b);
}

const W: Network = Network::WhatsApp;
const L: Network = Network::Lazarus;

fn two() -> (Station, Station) {
    (Station::new("pc").link_to(W, "33612345678"), Station::new("tel").link_to(W, "33612345678"))
}

#[test]
fn history_both_ways_then_live() {
    let (mut a, mut b) = two();
    let l: Vec<_> = (0..1000).map(|i| HubEvent::Message { msg: msg(W, "x", &format!("{i:04}"), 1000 + i), is_new: false }).collect();
    l.into_iter().for_each(|e| a.h.emitter(W).emit(e));
    a.pass_on();
    b.receive(W, "y", "z", 5);
    b.rel.new_ones.clear();
    attach(&mut a, &mut b);
    assert_eq!((b.ids(W, "x").len(), a.ids(W, "x").len()), (1000, 1000));
    assert_eq!(a.ids(W, "y"), ["z"]);
    // History doesn't ring.
    assert!(b.rel.new_ones.is_empty());

    // A live message arrives through the other device before the network: notified once, counted once.
    let m = msg(W, "x", "neuf", now_ms());
    a.h.emitter(W).emit(HubEvent::Message { msg: m.clone(), is_new: true });
    swap_with(&mut a, &mut b);
    b.h.emitter(W).emit(HubEvent::Message { msg: m, is_new: true });
    swap_with(&mut a, &mut b);
    assert_eq!(b.rel.new_ones.len(), 1);
    let c = b.h.conversations().unwrap().into_iter().find(|c| c.key.id == "x").unwrap();
    assert_eq!(c.unread, 1);
    assert_eq!(swap_with(&mut a, &mut b), 0);
}

#[test]
fn resumption_without_sending_everything_again() {
    let (mut a, mut b) = two();
    a.receive(W, "x", "1", 1);
    attach(&mut a, &mut b);
    cut_off(&mut a, &mut b);
    a.receive(W, "x", "2", 2);
    // Erased here during the cutoff, without saying so: it must not come back, proof that we don't start from zero.
    b.h.base().cx.execute("DELETE FROM messages WHERE id='1'", []).unwrap();
    attach(&mut a, &mut b);
    assert_eq!(b.ids(W, "x"), ["2"]);
}

#[test]
fn other_number_nothing_passes() {
    let mut a = Station::new("pc").link_to(W, "33612345678");
    let mut b = Station::new("tel").link_to(W, "33700000000");
    a.receive(W, "x", "1", 1);
    attach(&mut a, &mut b);
    assert!(b.ids(W, "x").is_empty());
    // The same number afterwards: everything arrives.
    b.h.emitter(W).emit(HubEvent::Identity { name: "Me".into(), number: "33612345678".into() });
    swap_with(&mut a, &mut b);
    assert_eq!(b.ids(W, "x"), ["1"]);
}

#[test]
fn deletion_spreads_but_not_signing_out() {
    let (mut a, mut b) = two();
    for id in ["1", "2"] {
        a.receive(W, "x", id, 1);
    }
    attach(&mut a, &mut b);
    a.h.emitter(W).emit(HubEvent::Deleted { conv: Some("x".into()), id: "1".into() });
    swap_with(&mut a, &mut b);
    assert_eq!(b.ids(W, "x"), ["2"]);
    b.h.disconnect(W).unwrap();
    b.h.emitter(W).state(ConnectionState::Absent);
    swap_with(&mut a, &mut b);
    assert_eq!((a.ids(W, "x").len(), b.ids(W, "x").len()), (1, 0));
    // Linked again: everything comes back, except the deleted message.
    b.h.emitter(W).emit(HubEvent::Identity { name: "Me".into(), number: "33612345678".into() });
    swap_with(&mut a, &mut b);
    assert_eq!(b.ids(W, "x"), ["2"]);
}

#[test]
fn instagram_session_entrusted_once() {
    let (mut a, mut b) = two();
    a.session.lock().unwrap().push("cookies".into());
    a.h.emitter(Network::Instagram).state(ConnectionState::Connected { account: "moi".into() });
    a.pass_on();
    attach(&mut a, &mut b);
    assert_eq!(*b.session.lock().unwrap(), ["cookies"]);
    assert_eq!(b.commands(), [Command::Connect]);
    // Disconnected on purpose: don't take it up again.
    b.h.disconnect(Network::Instagram).unwrap();
    b.session.lock().unwrap().clear();
    cut_off(&mut a, &mut b);
    attach(&mut a, &mut b);
    assert!(b.session.lock().unwrap().is_empty());
}

#[test]
fn guest_goes_through_the_one_with_the_keys() {
    let mut a = Station::new("pc").lazarus_account();
    let mut b = Station::new("tel");
    a.h.emitter(L).emit(HubEvent::Ticket("lazarus1:x".into()));
    let sql = "INSERT INTO contacts(id,nom,etat,verifie,securite) VALUES('c','Alix',1,0,'123')";
    a.h.base().cx.execute(sql, []).unwrap();
    a.receive(L, "c", "1", now_ms());
    attach(&mut a, &mut b);
    assert!(b.h.is_guest() && !a.h.is_guest());
    assert_eq!(b.h.state(L), ConnectionState::Connected { account: "through pc".into() });
    assert_eq!(b.h.ticket(), Some("lazarus1:x"));
    assert_eq!((b.ids(L, "c"), b.rel.new_ones.len()), (vec!["1".to_string()], 1));
    assert_eq!(b.h.base().contact("c").unwrap().unwrap().safety, "123");
    a.commands();

    // Written offline: leaves on reconnecting, only once, with its file.
    cut_off(&mut a, &mut b);
    assert!(matches!(b.h.state(L), ConnectionState::Offline(_)));
    let c = ConvId::new(L, "c");
    let f = b.h.medias().put_away(L, b"image").unwrap();
    let k = Media { kind: MediaKind::Image, width: 1, height: 1, reference: String::new(), file: Some(f) };
    b.h.send_media(&c, "salut", Some(k)).unwrap();
    attach(&mut a, &mut b);
    let l = a.commands();
    let [Command::Send { conv, text, local, media }] = &l[..] else { panic!("{} commands", l.len()) };
    assert_eq!((conv.as_str(), text.as_str()), ("c", "salut"));
    assert_eq!(a.h.medias().read(media.as_ref().unwrap().file.as_ref().unwrap()).unwrap(), b"image");
    // The receipt comes back on the same message, without a duplicate.
    a.h.emitter(L).emit(HubEvent::Receipt { conv: "c".into(), local: local.clone(), remote: None, state: State::ReadIt });
    swap_with(&mut a, &mut b);
    assert_eq!(b.h.base().message(&c, local).unwrap().unwrap().state, State::ReadIt);
    assert_eq!((a.ids(L, "c").len(), b.ids(L, "c").len()), (2, 2));

    // An image received over there loads here, as the interface asks once it knows that the account is linked.
    assert!(b.rel.states.contains(&L));
    let mut m = msg(L, "c", "photo", now_ms());
    m.media = Some(Media { kind: MediaKind::Image, width: 1, height: 1, reference: String::new(), file: None });
    a.h.emitter(L).emit(HubEvent::Message { msg: m.clone(), is_new: true });
    let f = a.h.medias().put_away(L, b"photo").unwrap();
    a.h.emitter(L).emit(HubEvent::MediaReady { conv: "c".into(), id: "photo".into(), file: f });
    swap_with(&mut a, &mut b);
    b.h.order(L, Command::LoadMedia { conv: "c".into(), id: "photo".into(), media: m.media.unwrap() });
    swap_with(&mut a, &mut b);
    let f = b.h.base().message(&c, "photo").unwrap().unwrap().media.unwrap().file.unwrap();
    assert_eq!(b.h.medias().read(&f).unwrap(), b"photo");
    b.h.base().withdraw(L, Some("c"), "photo").unwrap();

    // Read and verified here: the other one knows.
    b.h.read(&c).unwrap();
    b.h.verify_contact("c", true).unwrap();
    swap_with(&mut a, &mut b);
    assert!(a.h.base().contact("c").unwrap().unwrap().verified);
    assert_eq!(a.h.conversations().unwrap()[0].unread, 0);

    // The account closed over there disappears here, and nothing else does.
    a.h.base().cx.execute("DELETE FROM lz_compte", []).unwrap();
    a.h.emitter(L).state(ConnectionState::Absent);
    swap_with(&mut a, &mut b);
    assert!(!b.h.is_guest() && b.ids(L, "c").is_empty());
}

#[test]
fn two_lazarus_accounts_stay_separate() {
    let mut a = Station::new("pc").lazarus_account();
    let mut b = Station::new("tel").lazarus_account();
    a.receive(L, "c", "1", 1);
    attach(&mut a, &mut b);
    assert!(!a.h.is_guest() && !b.h.is_guest() && b.ids(L, "c").is_empty());
}

#[test]
fn two_lazarus_accounts_become_one() {
    let mut a = Station::new("pc").lazarus_account().link_to(L, "a");
    let mut b = Station::new("tel").lazarus_account().link_to(L, "b");
    a.receive(L, "c", "1", 1);
    b.receive(L, "c", "lost", 1);
    attach(&mut a, &mut b);
    assert_eq!((a.h.doubled_account(), b.h.doubled_account()), (Some("tel"), Some("pc")));
    b.h.adopt_account().unwrap();
    assert!(matches!(b.commands()[..], [Command::Disconnect]));
    // Keys erased, closing not announced yet: too early.
    b.h.base().cx.execute("DELETE FROM lz_compte", []).unwrap();
    swap_with(&mut a, &mut b);
    assert!(!b.h.is_guest());
    b.h.emitter(L).state(ConnectionState::Absent);
    swap_with(&mut a, &mut b);
    assert!(b.h.is_guest() && !a.h.is_guest());
    assert_eq!((b.ids(L, "c"), a.ids(L, "c")), (vec!["1".to_string()], vec!["1".to_string()]));
    assert_eq!((a.h.doubled_account(), b.h.doubled_account()), (None, None));
}

#[test]
fn unknown_device_or_unrequested_subject() {
    let (mut a, mut b) = two();
    attach(&mut a, &mut b);
    let batch = |subject: &str| {
        let articles = vec![Article::Dead { conv: "x".into(), id: "1".into() }];
        serde_json::to_string(&Sending::Batch { subject: subject.into(), articles, up_to: 9, finished: true }).unwrap()
    };
    a.receive(W, "x", "1", 1);
    a.receive(L, "x", "1", 1);
    for (pair, subject) in [("intruder", "whatsapp"), ("tel", "lazarus")] {
        a.entry.send(News::Got { pair: pair.into(), text: batch(subject), blob: vec![] }).unwrap();
    }
    a.entry.send(News::Got { pair: "tel".into(), text: "{not json".into(), blob: vec![] }).unwrap();
    a.pass_on();
    assert_eq!((a.ids(W, "x").len(), a.ids(L, "x").len()), (1, 1));
}

#[test]
fn image_requested_from_the_other_device() {
    let (mut a, mut b) = two();
    let mut m = msg(W, "x", "1", 1);
    m.media = Some(Media { kind: MediaKind::Image, width: 2, height: 2, reference: "r".into(), file: None });
    a.h.emitter(W).emit(HubEvent::Message { msg: m, is_new: false });
    a.pass_on();
    let c = ConvId::new(W, "x");
    attach(&mut a, &mut b);
    let failure = |b: &Station| b.h.emitter(W).emit(HubEvent::MediaFailed { conv: "x".into(), id: "1".into() });
    // The other one doesn't have it either: the failure shows.
    failure(&b);
    swap_with(&mut a, &mut b);
    assert_eq!(std::mem::take(&mut b.rel.medias_failed), [(c.clone(), "1".to_string())]);
    let f = a.h.medias().put_away(W, b"octets").unwrap();
    a.h.base().media_ready(&c, "1", &f).unwrap();
    failure(&b);
    swap_with(&mut a, &mut b);
    let f = b.h.base().message(&c, "1").unwrap().unwrap().media.unwrap().file.unwrap();
    assert_eq!(b.h.medias().read(&f).unwrap(), b"octets");
    assert!(b.rel.medias_failed.is_empty());
}

#[test]
fn groupings_and_drafts() {
    let (mut a, mut b) = two();
    for p in [&mut a, &mut b] {
        p.receive(W, "x", "1", 1);
        p.receive(Network::Telegram, "t", "1", 1);
    }
    let (x, t, i) = (ConvId::new(W, "x"), ConvId::new(Network::Telegram, "t"), ConvId::new(Network::Instagram, "i"));
    // Instagram is only known here: its place in the group survives what the other device says.
    b.receive(Network::Instagram, "i", "1", 1);
    b.h.base().group_with(&x, &i).unwrap();
    attach(&mut a, &mut b);
    std::thread::sleep(std::time::Duration::from_millis(5));
    a.h.base().cx.execute("DELETE FROM personnes WHERE reseau='instagram'", []).unwrap();
    a.h.base().group_with(&x, &t).unwrap();
    a.h.base().keep_draft(&x, "to finish").unwrap();
    swap_with(&mut a, &mut b);
    let l = b.h.base().persons().unwrap();
    assert_eq!(l.iter().map(|p| p.accounts.len()).collect::<Vec<_>>(), [3]);
    assert_eq!(b.h.base().draft(&x).unwrap(), "to finish");
}

#[test]
fn request_by_whatsapp() {
    let (mut a, mut b) = two();
    b.h.search_devices(true);
    assert!(matches!(b.exit.lock().unwrap().pop(), Some(Directive::Propose)));
    let t = DeviceTicket { address: "ici".into(), secret: "s".into(), name: "Phone".into(), date: now_ms() };
    b.entry.send(News::Ticket(t.clone(), "123456".into())).unwrap();
    b.pass_on();
    let l = b.commands();
    let [Command::Send { conv, text, local, .. }] = &l[..] else { panic!() };
    assert_eq!(conv, "33612345678@s.whatsapp.net");
    // The code doesn't travel with the request: it is read on the screen.
    assert!(!text.contains("123456") && b.h.my_request().is_some_and(|d| d.1 == "123456" && d.2));
    b.h.emitter(W).emit(HubEvent::Receipt { conv: conv.clone(), local: local.clone(), remote: Some("M1".into()), state: State::Sent });

    // The same text coming from someone else is only a message.
    let mut m = msg(W, conv, "M1", 1);
    m.text.clone_from(text);
    a.h.emitter(W).emit(HubEvent::Message { msg: m.clone(), is_new: true });
    a.pass_on();
    assert_eq!(a.h.link_request(), None);
    m.mine = true;
    for p in [&mut a, &mut b] {
        p.h.emitter(W).emit(HubEvent::Message { msg: m.clone(), is_new: true });
        p.pass_on();
    }
    assert_eq!((a.h.link_request(), b.h.link_request()), (Some("Phone"), None));
    assert!(b.ids(W, conv).is_empty());
    a.h.answer_request(Some("123 456"));
    assert!(matches!(a.exit.lock().unwrap().pop(), Some(Directive::BindTo(x, c)) if x == t && c == "123456"));

    // Linked: the request erases itself from WhatsApp.
    b.entry.send(News::Lie("pc".into())).unwrap();
    b.pass_on();
    assert_eq!(b.commands(), [Command::Delete { conv: conv.clone(), id: "M1".into() }]);
    assert!(b.h.my_request().is_none() && b.rel.sync.len() == 1);
    assert!(DeviceTicket::read(&DeviceTicket { date: 5, ..t }.write()).is_none());
}

#[test]
fn rebuilt_base_starts_over() {
    let (mut a, mut b) = two();
    a.receive(W, "x", "1", 1);
    attach(&mut a, &mut b);
    cut_off(&mut a, &mut b);
    assert_ne!(b.setting("synchro/pc/whatsapp"), "");
    let mut a = Station::new("pc").link_to(W, "33612345678");
    a.receive(W, "x", "2", 2);
    attach(&mut a, &mut b);
    assert_eq!(b.ids(W, "x"), ["1", "2"]);
    assert_eq!(a.ids(W, "x"), ["1", "2"]);
}

const G: Network = Network::GoogleMessages;
const T: Network = Network::Telegram;

/// A network linked on a single device serves the other: reading, writing, images, then the end of the relaying.
#[test]
fn network_relayed_by_the_other_device() {
    for r in [G, W] {
        let (mut a, mut b) = (Station::new("tel").link_to(r, "33612345678"), Station::new("pc"));
        a.receive(r, "x", "1", 1);
        attach(&mut a, &mut b);
        assert!(b.h.relayed(r) && !a.h.relayed(r), "{r:?}");
        assert_eq!(b.h.state(r), ConnectionState::Connected { account: "through tel".into() });
        assert_eq!((b.ids(r, "x"), b.h.accounts_of("tel")), (vec!["1".to_string()], vec![r]));
        a.commands();
        b.commands();

        // Written while cut off, then restarted: leaves only once, without being reported as lost.
        cut_off(&mut a, &mut b);
        let c = ConvId::new(r, "x");
        b.h.send(&c, "salut").unwrap();
        b.h.base().interrupted_sendings().unwrap();
        attach(&mut a, &mut b);
        let l = a.commands();
        let [Command::Send { text, local, .. }] = &l[..] else { panic!("{l:?}") };
        assert_eq!(text, "salut");
        assert_eq!(b.h.base().message(&c, local).unwrap().unwrap().state, State::InProgress);
        // The receipt arrives during a cutoff: the message still takes its real name, without a duplicate.
        cut_off(&mut a, &mut b);
        let receipt = |local: &str, remote: Option<&str>, state| HubEvent::Receipt {
            conv: "x".into(),
            local: local.into(),
            remote: remote.map(Into::into),
            state,
        };
        a.h.emitter(r).emit(receipt(local, Some("M2"), State::Sent));
        a.pass_on();
        attach(&mut a, &mut b);
        assert_eq!((a.ids(r, "x"), b.ids(r, "x")), (vec!["1".to_string(), "M2".into()], vec!["1".to_string(), "M2".into()]));
        assert_eq!(b.h.base().message(&c, "M2").unwrap().unwrap().state, State::Sent);
        assert!(a.commands().iter().all(|c| !matches!(c, Command::Send { .. })));

        // A failure shows too.
        b.h.send(&c, "failed").unwrap();
        swap_with(&mut a, &mut b);
        let l = a.commands();
        let Some(Command::Send { local, .. }) = l.last() else { panic!() };
        a.h.emitter(r).emit(receipt(local, None, State::Failure));
        swap_with(&mut a, &mut b);
        assert_eq!(b.h.base().message(&c, local).unwrap().unwrap().state, State::Failure);
        assert_eq!(swap_with(&mut a, &mut b), 0);

        // An image the other one doesn't have yet: it downloads it for me.
        let mut m = msg(r, "x", "photo", now_ms());
        m.media = Some(Media { kind: MediaKind::Image, width: 1, height: 1, reference: "ref".into(), file: None });
        a.h.emitter(r).emit(HubEvent::Message { msg: m.clone(), is_new: true });
        swap_with(&mut a, &mut b);
        assert_eq!(b.rel.new_ones.len(), 1);
        b.h.order(r, Command::LoadMedia { conv: "x".into(), id: "photo".into(), media: m.media.unwrap() });
        swap_with(&mut a, &mut b);
        assert!(a.commands().iter().any(|c| matches!(c, Command::LoadMedia { media, .. } if media.reference == "ref")));
        let f = a.h.medias().put_away(r, b"photo").unwrap();
        a.h.emitter(r).emit(HubEvent::MediaReady { conv: "x".into(), id: "photo".into(), file: f });
        swap_with(&mut a, &mut b);
        let f = b.h.base().message(&c, "photo").unwrap().unwrap().media.unwrap().file.unwrap();
        assert_eq!(b.h.medias().read(&f).unwrap(), b"photo");

        // The profile photo and the read state follow.
        let f = a.h.medias().put_away(r, b"face").unwrap();
        a.h.emitter(r).emit(HubEvent::Avatar { conv: "x".into(), file: Some(f) });
        b.h.read(&c).unwrap();
        swap_with(&mut a, &mut b);
        let (ca, cb) = (a.h.conversations().unwrap().remove(0), b.h.conversations().unwrap().remove(0));
        assert_eq!((ca.unread, cb.unread), (0, 0));
        assert_eq!(b.h.medias().read(&cb.avatar.unwrap()).unwrap(), b"face");

        // None of this asked anything of the connector here.
        assert!(b.commands().is_empty());

        // Disconnected here: the conversations leave and don't come back by themselves.
        b.h.disconnect(r).unwrap();
        swap_with(&mut a, &mut b);
        assert!(!b.h.relayed(r) && b.ids(r, "x").is_empty() && !a.ids(r, "x").is_empty());
        assert_eq!(b.h.available_elsewhere(r), Some("tel"));
        b.h.take_over(r).unwrap();
        swap_with(&mut a, &mut b);
        assert!(b.h.relayed(r) && b.ids(r, "x").len() == a.ids(r, "x").len());

        // Closed over there: it disappears here too.
        a.h.disconnect(r).unwrap();
        a.h.emitter(r).state(ConnectionState::Absent);
        swap_with(&mut a, &mut b);
        assert!(!b.h.relayed(r) && b.ids(r, "x").is_empty());
    }
}

#[test]
fn telegram_opens_its_own_session() {
    let (mut a, mut b) = (Station::new("tel").link_to(T, "Me"), Station::new("pc"));
    a.receive(T, "x", "1", 1);
    attach(&mut a, &mut b);
    assert_eq!(b.commands(), [Command::Twin]);
    b.h.emitter(T).emit(HubEvent::Token(vec![1, 2]));
    swap_with(&mut a, &mut b);
    assert_eq!(a.commands(), [Command::Approve(vec![1, 2])]);
    assert_eq!(a.rel.sync, ["Telegram is also being linked on “pc”."]);
    b.h.emitter(T).state(ConnectionState::Connected { account: "Me".into() });
    swap_with(&mut a, &mut b);
    assert!(!b.h.relayed(T) && b.ids(T, "x") == ["1"]);

    // The link fails: Telegram goes through the other device, without insisting.
    let mut c = Station::new("pc");
    let mut a = Station::new("tel").link_to(T, "Me");
    attach(&mut a, &mut c);
    c.h.emitter(T).state(ConnectionState::Absent);
    swap_with(&mut a, &mut c);
    assert!(c.h.relayed(T));
    assert_eq!(c.commands(), [Command::Twin]);

    // Then it gets its session here: no more relaying, and nothing is erased.
    a.receive(T, "x", "1", 1);
    swap_with(&mut a, &mut c);
    c.h.link_here(T).unwrap();
    c.h.emitter(T).state(ConnectionState::InProgress);
    c.h.emitter(T).state(ConnectionState::Connected { account: "Me".into() });
    swap_with(&mut a, &mut c);
    assert!(!c.h.relayed(T) && c.ids(T, "x") == ["1"]);
}

/// A device that doesn't have this network doesn't use it on behalf of whoever asks, and approves no token.
#[test]
fn relay_refused_without_account() {
    let (mut a, mut b) = two();
    attach(&mut a, &mut b);
    a.commands();
    let tell = |e: &Sending| a.entry.send(News::Got { pair: "tel".into(), text: serde_json::to_string(e).unwrap(), blob: vec![] }).unwrap();
    let gesture = || Gesture::Send { conv: "x".into(), id: "local:1".into(), text: "t".into(), date: 1, media: None };
    tell(&Sending::Gesture { n: 1, gesture: gesture(), network: Some("telegram".into()) });
    tell(&Sending::Gesture { n: 2, gesture: gesture(), network: None });
    tell(&Sending::Gesture { n: 3, gesture: gesture(), network: Some("inconnu".into()) });
    tell(&Sending::Token { network: "telegram".into(), token: vec![1] });
    tell(&Sending::Load { network: "telegram".into(), conv: "x".into(), what_part: WhatPart::History });
    a.pass_on();
    assert!(a.commands().is_empty() && a.ids(T, "x").is_empty());
}
