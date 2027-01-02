//! Two complete apps (hub, database, connector) against the real relay started locally by Node.
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use lazarus_core::base::{Base, ContactState};
use lazarus_core::connector::{Command, ConnectionState, HubEvent};
use lazarus_core::driver::Driver;
use lazarus_core::hub::Hub;
use lazarus_core::model::{ConvId, Media, MediaKind, Message, Network, State};
use lazarus_crypto::service::Lazarus;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Relay(Child, String);

impl Relay {
    fn launch(port: u16, base: &Path) -> Self {
        Self::fragile(port, base, None)
    }

    /// `breakdown`: the relay stops dead after this number of file chunks received or given back.
    fn fragile(port: u16, base: &Path, breakdown: Option<u32>) -> Self {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../server/test/dev-server.ts");
        let mut p = std::process::Command::new("node")
            .args(["--experimental-strip-types", script, &port.to_string()])
            .arg(base)
            .envs(breakdown.map(|n| ("LAZARUS_PANNE_APRES", n.to_string())))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("node is needed for this test");
        let mut l = String::new();
        BufReader::new(p.stdout.take().unwrap()).read_line(&mut l).unwrap();
        let url = l.trim().rsplit(' ').next().unwrap().to_string();
        assert!(url.starts_with("http://127.0.0.1:"), "{l}");
        Self(p, url)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct AppName {
    rt: Option<tokio::runtime::Runtime>,
    hub: Hub,
    received: Vec<Message>,
}

impl AppName {
    fn launch(folder: &Path) -> Self {
        Self::with_relay(folder, None)
    }

    fn with_relay(folder: &Path, relay: Option<String>) -> Self {
        std::fs::create_dir_all(folder).unwrap();
        let f = folder.join("lazarus.db");
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let mut hub = Hub::new(Base::open(&f).unwrap(), Arc::new(|| {})).unwrap();
        hub.add(Box::new(Driver::new(Lazarus::with_relay(&f, relay).unwrap(), hub.emitter(Network::Lazarus), rt.handle())));
        Self { rt: Some(rt), hub, received: vec![] }
    }

    fn await_it(&mut self, what_part: &str, f: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f(self) {
            assert!(Instant::now() < end, "too long: {what_part} ({:?})", self.hub.state(Network::Lazarus));
            std::thread::sleep(Duration::from_millis(20));
            self.received.extend(self.hub.poll().new_ones);
        }
    }

    fn sign_up(&mut self, name: &str, relay: &str) {
        self.hub.order(Network::Lazarus, Command::Connect);
        for r in [relay, name] {
            self.await_it("question", |a| matches!(a.hub.state(Network::Lazarus), ConnectionState::Awaits(_)));
            self.hub.order(Network::Lazarus, Command::Reply(r.into()));
            self.await_it(
                "answer taken",
                |a| !matches!(a.hub.state(Network::Lazarus), ConnectionState::Awaits(d) if (d.title == "Your name") == (r == name)),
            );
        }
        self.connected();
    }

    fn connected(&mut self) {
        self.await_it("connection", |a| {
            matches!(a.hub.state(Network::Lazarus), ConnectionState::Connected { .. }) && a.hub.ticket().is_some()
        });
    }

    fn conv(&self) -> Option<ConvId> {
        self.hub.conversations().unwrap().first().map(|c| c.key.clone())
    }

    fn has_received(&mut self, t: &str) {
        self.await_it(t, |a| a.received.iter().any(|m| m.text == t));
    }

    fn write(&self, t: &str) {
        self.hub.send(&self.conv().unwrap(), t).unwrap();
    }

    fn attach(&self, kind: MediaKind, bytes: &[u8], caption: &str) {
        let file = Some(self.hub.medias().put_away(Network::Lazarus, bytes).unwrap());
        let m = Media { kind, width: 640, height: 480, reference: String::new(), file };
        self.hub.send_media(&self.conv().unwrap(), caption, Some(m)).unwrap();
    }

    fn messages(&self) -> Vec<Message> {
        self.hub.base().messages(&self.conv().unwrap(), 99).unwrap()
    }

    fn message(&self, text: &str) -> Message {
        self.messages().into_iter().find(|m| m.text == text).unwrap()
    }

    fn load(&self, m: &Message) {
        self.hub.order(Network::Lazarus, Command::LoadMedia { conv: m.conv.id.clone(), id: m.id.clone(), media: m.media.clone().unwrap() });
    }

    /// Waits for the message, asks for its file and returns its bytes.
    fn receive_media(&mut self, caption: &str) -> Vec<u8> {
        self.has_received(caption);
        let m = self.message(caption);
        assert_eq!(m.media.as_ref().unwrap().file, None, "nothing is downloaded without asking");
        self.load(&m);
        self.await_it("media", |a| a.message(caption).media.unwrap().file.is_some());
        self.hub.medias().read(&self.message(caption).media.unwrap().file.unwrap()).unwrap()
    }

    /// Asks for a file and waits for the failure.
    fn refuse(&mut self, caption: &str) {
        self.load(&self.message(caption));
        let end = Instant::now() + Duration::from_secs(20);
        while self.hub.poll().medias_failed.is_empty() {
            assert!(Instant::now() < end, "refusal expected ({:?})", self.hub.state(Network::Lazarus));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(self.message(caption).media.unwrap().file, None);
    }

    fn avatar(&self) -> Option<Vec<u8>> {
        let f = self.hub.conversations().unwrap().first()?.avatar.clone()?;
        Some(self.hub.medias().read(&f).unwrap())
    }

    fn halt_now(mut self) {
        self.rt.take().unwrap().shutdown_timeout(Duration::from_secs(2));
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn folder() -> Folder {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).unwrap();
    let d = Folder(std::env::temp_dir().join(format!("lazarus-e2e-{:x}", u64::from_ne_bytes(b))));
    std::fs::create_dir_all(&d.0).unwrap();
    d
}

fn friends(d: &Path, relay: &str) -> (AppName, AppName) {
    let (mut a, mut b) = (AppName::launch(&d.join("a")), AppName::launch(&d.join("b")));
    a.sign_up("PLAIN-NAME-ALICE", relay);
    b.sign_up("PLAIN-NAME-BOB", relay);
    a.hub.order(Network::Lazarus, Command::AddContact(b.hub.ticket().unwrap().to_string(), None));
    b.await_it("request", |b| b.conv().is_some());
    let c = b.conv().unwrap().id;
    b.hub.order(Network::Lazarus, Command::AcceptContact { conv: c.clone() });
    b.await_it("acceptance", |b| b.hub.base().contact(&c).unwrap().unwrap().state == ContactState::Accepted);
    (a, b)
}

/// Bytes without any regularity, except a repeated readable motif: it would betray a badly encrypted file.
fn file(n: usize) -> Vec<u8> {
    let mut b = vec![0; n];
    getrandom::fill(&mut b).unwrap();
    b.chunks_mut(1000).for_each(|c| {
        let m = &b"PLAIN-IMAGE"[..c.len().min(11)];
        c[..m.len()].copy_from_slice(m);
    });
    b
}

/// Everything the relay owns, including once the base64 is removed.
fn seen_by_the_relay(base: &Path) -> Vec<u8> {
    let mut l = std::fs::read(base).unwrap();
    let cx = rusqlite::Connection::open(base).unwrap();
    for sql in ["SELECT corps FROM messages", "SELECT corps FROM fichiers"] {
        let mut s = cx.prepare(sql).unwrap();
        for c in s.query_map([], |r| r.get::<_, String>(0)).unwrap() {
            l.extend(B64.decode(c.unwrap()).unwrap());
        }
    }
    l
}

fn count_up(base: &Path) -> i64 {
    let cx = rusqlite::Connection::open(base).unwrap();
    cx.busy_timeout(Duration::from_secs(5)).unwrap();
    cx.query_row("SELECT count(*) FROM fichiers", [], |r| r.get(0)).unwrap()
}

#[test]
fn images_profile_photos_and_reading() {
    let d = folder();
    let base = d.0.join("relais.db");
    let relay = Relay::launch(0, &base);
    let (mut a, mut b) = friends(&d.0, &relay.1);

    let (image, gif) = (file(2_000_000), file(900));
    a.attach(MediaKind::Image, &image, "PLAIN-CAPTION");
    b.has_received("PLAIN-CAPTION");
    let seen = seen_by_the_relay(&base);
    assert!(seen.len() > 2_000_000);
    for motif in ["PLAIN-IMAGE", "PLAIN-CAPTION", "\"legende\"", "\"piece\""] {
        assert!(!seen.windows(motif.len()).any(|w| w == motif.as_bytes()), "“{motif}” visible on the relay");
    }
    assert!(b.receive_media("PLAIN-CAPTION") == image);
    let m = b.message("PLAIN-CAPTION").media.unwrap();
    assert_eq!((m.kind, m.width, m.height), (MediaKind::Image, 640, 480));
    b.await_it("deletion on the relay", |_| count_up(&base) == 0);
    b.attach(MediaKind::Gif, &gif, "");
    assert!(a.receive_media("") == gif);
    a.await_it("sent", |a| a.message("PLAIN-CAPTION").state == State::Sent);

    // Read receipt.
    b.hub.read(&b.conv().unwrap()).unwrap();
    a.await_it("lu", |a| a.message("PLAIN-CAPTION").state == State::ReadIt);

    // File altered, then cut short, on the relay.
    a.attach(MediaKind::Image, &image, "ALTERED");
    b.has_received("ALTERED");
    let cx = rusqlite::Connection::open(&base).unwrap();
    let swap_with = "UPDATE fichiers SET corps=CASE substr(corps,1,1) WHEN 'A' THEN 'B' ELSE 'A' END||substr(corps,2) WHERE n=1";
    cx.execute(swap_with, []).unwrap();
    b.refuse("ALTERED");
    cx.execute_batch("UPDATE fichiers SET n=9 WHERE n=0; UPDATE fichiers SET n=0 WHERE n=1; UPDATE fichiers SET n=1 WHERE n=9;").unwrap();
    b.refuse("ALTERED");
    cx.execute("DELETE FROM fichiers WHERE n=1", []).unwrap();
    b.refuse("ALTERED");
    drop(cx);

    // Profile photos: set, changed, removed.
    let (p1, p2) = (file(40_000), file(50_000));
    let change = |x: &AppName, o: Option<&[u8]>| {
        let name = o.map(|o| x.hub.medias().put_away(Network::Lazarus, o).unwrap());
        x.hub.order(Network::Lazarus, Command::MyPhoto(name));
    };
    for p in [Some(&p1), Some(&p2), None] {
        change(&a, p.map(|p| &p[..]));
        b.await_it("profile photo", |b| b.avatar().as_ref() == p);
    }
    change(&a, Some(&p1));
    b.await_it("profile photo", |b| b.avatar().as_ref() == Some(&p1));

    // A new contact gets it on accepting, not before.
    b.await_it("deletion on the relay", |_| count_up(&base) == 2); // the image that was cut short remains
    let mut c = AppName::launch(&d.0.join("c"));
    c.sign_up("PLAIN-NAME-CAROLE", &relay.1);
    a.hub.order(Network::Lazarus, Command::AddContact(c.hub.ticket().unwrap().to_string(), None));
    c.await_it("request", |c| c.conv().is_some());
    a.await_it("photo dropped", |_| count_up(&base) == 3);
    std::thread::sleep(Duration::from_millis(500));
    c.hub.poll();
    assert_eq!(c.avatar(), None);
    c.hub.order(Network::Lazarus, Command::AcceptContact { conv: c.conv().unwrap().id });
    c.await_it("profile photo", |c| c.avatar().as_ref() == Some(&p1));

    // Blocking: not one of Alice's files left, neither here nor on the relay.
    let id = b.conv().unwrap().id;
    b.hub.order(Network::Lazarus, Command::BlockContact { conv: id });
    b.await_it("block", |b| b.conv().is_none() && count_up(&base) == 0);
    let remainder = std::fs::read_dir(b.hub.medias().folder().join("lazarus")).unwrap().count();
    assert_eq!(remainder, 0);
}

#[test]
fn reactions_edits_deletions() {
    let d = folder();
    let base = d.0.join("relais.db");
    let relay = Relay::launch(0, &base);
    let port: u16 = relay.1.rsplit(':').next().unwrap().parse().unwrap();
    let (mut a, mut b) = friends(&d.0, &relay.1);
    let reactions =
        |x: &AppName, t: &str| x.hub.base().notes(&x.conv().unwrap()).unwrap().remove(&x.message(t).id).unwrap_or_default().reactions;
    let edit = |x: &AppName, t: &str, brand_new: &str| {
        let m = x.message(t);
        x.hub.order(Network::Lazarus, Command::Edit { conv: m.conv.id, id: m.id, text: brand_new.into() });
    };

    a.write("ONE");
    b.has_received("ONE");
    b.hub.react_to(&b.conv().unwrap(), &b.message("ONE").id, "👍").unwrap();
    a.await_it("reaction", |a| reactions(a, "ONE") == [("👍".to_string(), 1, false)]);
    assert_eq!(reactions(&b, "ONE"), [("👍".to_string(), 1, true)]);
    edit(&a, "ONE", "ONE-BIS");
    b.await_it("modification", |b| b.messages().iter().any(|m| m.text == "ONE-BIS"));
    assert_eq!(b.hub.conversations().unwrap()[0].preview, "ONE-BIS");

    // Image never downloaded: once deleted, it also disappears from the relay.
    a.attach(MediaKind::Image, &file(1_000_000), "IMAGE");
    b.has_received("IMAGE");
    assert_eq!(count_up(&base), 2);
    a.hub.delete(&a.message("IMAGE")).unwrap();
    for x in [&mut a, &mut b] {
        x.await_it("suppression", |x| !x.messages().iter().any(|m| m.text == "IMAGE") && count_up(&base) == 0);
    }
    assert_eq!(std::fs::read_dir(a.hub.medias().folder().join("lazarus")).unwrap().count(), 0);

    // Recipient switched off: the sender takes their file back themselves.
    b.halt_now();
    a.attach(MediaKind::Image, &file(1_000_000), "IMAGE-ABSENT");
    a.await_it("drop", |a| a.message("IMAGE-ABSENT").state == State::Sent);
    assert_eq!(count_up(&base), 2);
    a.hub.delete(&a.message("IMAGE-ABSENT")).unwrap();
    a.await_it("file resumed", |_| count_up(&base) == 0);

    // Everything offline, then a stop: the gestures and the photo leave on return, only once.
    a.write("TWO");
    a.await_it("drop", |a| a.message("TWO").state == State::Sent);
    drop(relay);
    a.await_it("offline", |a| matches!(a.hub.state(Network::Lazarus), ConnectionState::Offline(_)));
    edit(&a, "ONE-BIS", "ONE-TER");
    a.hub.react_to(&a.conv().unwrap(), &a.message("ONE-BIS").id, "🎉").unwrap();
    a.hub.delete(&a.message("TWO")).unwrap();
    let photo = file(30_000);
    a.hub.order(Network::Lazarus, Command::MyPhoto(Some(a.hub.medias().put_away(Network::Lazarus, &photo).unwrap())));
    std::thread::sleep(Duration::from_millis(500));
    a.hub.poll();
    assert!(!a.message("TWO").text.is_empty() && !a.message("ONE-BIS").text.is_empty(), "nothing changes before it is sent");
    assert_eq!(reactions(&a, "ONE-BIS").len(), 2);
    a.halt_now();
    let _relay = Relay::launch(port, &base);
    let mut a = AppName::launch(&d.0.join("a"));
    a.await_it("suite", |a| a.messages().iter().map(|m| m.text.as_str()).collect::<Vec<_>>() == ["ONE-TER"]);
    let mut b = AppName::launch(&d.0.join("b"));
    b.await_it("suite", |b| b.messages().iter().map(|m| m.text.as_str()).collect::<Vec<_>>() == ["ONE-TER"]);
    b.await_it("reaction", |b| reactions(b, "ONE-TER").len() == 2);
    b.await_it("profile photo", |b| b.avatar().as_ref() == Some(&photo));
}

#[test]
fn cutoffs_while_sending() {
    let d = folder();
    let base = d.0.join("relais.db");
    let relay = Relay::fragile(0, &base, Some(3));
    let port: u16 = relay.1.rsplit(':').next().unwrap().parse().unwrap();
    let (mut a, mut b) = friends(&d.0, &relay.1);

    // The relay goes down after three chunks and without answering the fourth; then Alice stops too.
    let image = file(6_000_000);
    a.attach(MediaKind::Image, &image, "CUT");
    a.await_it("offline", |a| matches!(a.hub.state(Network::Lazarus), ConnectionState::Offline(_)));
    assert_eq!(a.message("CUT").state, State::InProgress);
    a.halt_now();
    assert_eq!(count_up(&base), 4);
    drop(relay);
    // This one lets the six missing chunks through, then goes down at the third one Bob downloads.
    let relay = Relay::fragile(port, &base, Some(8));
    let mut a = AppName::launch(&d.0.join("a"));
    a.connected();
    a.await_it("sent", |a| a.message("CUT").state == State::Sent);
    assert_eq!(count_up(&base), 9);
    b.has_received("CUT");
    b.refuse("CUT");
    b.await_it("offline", |b| matches!(b.hub.state(Network::Lazarus), ConnectionState::Offline(_)));
    drop(relay);
    let _relay = Relay::launch(port, &base);
    a.connected();
    b.connected();
    assert!(b.receive_media("CUT") == image);
    // A following message proves that nothing else is on its way.
    a.write("AFTER");
    b.has_received("AFTER");
    assert_eq!(b.messages().iter().filter(|m| m.text == "CUT").count(), 1);
    b.await_it("deletion on the relay", |_| count_up(&base) == 0);
}

#[test]
fn two_apps_one_relay() {
    let d = folder();
    let relay_base = d.0.join("relais.db");
    let relay = Relay::launch(0, &relay_base);
    let port: u16 = relay.1.rsplit(':').next().unwrap().parse().unwrap();

    let (mut a, mut b) = (AppName::launch(&d.0.join("a")), AppName::launch(&d.0.join("b")));
    a.sign_up("PLAIN-NAME-ALICE", &relay.1);
    b.sign_up("PLAIN-NAME-BOB", &relay.1);

    // Alice adds Bob; Bob sees the request and accepts.
    let t = b.hub.ticket().unwrap().to_string();
    a.hub.order(Network::Lazarus, Command::AddContact(t, None));
    b.await_it("request", |b| b.conv().is_some());
    let c = b.conv().unwrap();
    assert_eq!(b.hub.base().contact(&c.id).unwrap().unwrap().state, ContactState::Prompt);
    b.hub.order(Network::Lazarus, Command::AcceptContact { conv: c.id.clone() });
    b.await_it("acceptance", |b| b.hub.base().contact(&c.id).unwrap().unwrap().state == ContactState::Accepted);

    // Live: the WebSocket wakes the recipient long before the fallback polling (30 s).
    let beginning = Instant::now();
    a.write("PLAIN-TEXT-ONE");
    b.has_received("PLAIN-TEXT-ONE");
    b.write("PLAIN-TEXT-TWO");
    a.has_received("PLAIN-TEXT-TWO");
    assert!(beginning.elapsed() < Duration::from_secs(15), "{:?}", beginning.elapsed());
    a.await_it("receipt", |a| {
        a.hub.base().messages(&a.conv().unwrap(), 9).unwrap().iter().filter(|m| m.mine).all(|m| m.state == State::Sent)
    });

    // Bob switched off, Alice writes, Bob comes back.
    b.halt_now();
    for i in 0..3 {
        a.write(&format!("PLAIN-TEXT-ABSENT-{i}"));
    }
    a.await_it("drop", |a| a.hub.base().messages(&a.conv().unwrap(), 9).unwrap().iter().filter(|m| m.mine).all(|m| m.state == State::Sent));
    // The relay has nothing readable, neither in its raw files nor in the envelopes once the base64 is removed.
    let mut content = std::fs::read(&relay_base).unwrap();
    content.extend(std::fs::read(d.0.join("relais.db-wal")).unwrap_or_default());
    let cx = rusqlite::Connection::open(&relay_base).unwrap();
    let body: Vec<String> =
        cx.prepare("SELECT corps FROM messages").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(body.len(), 3);
    drop(cx);
    body.iter().for_each(|c| content.extend(B64.decode(c).unwrap()));
    let mine = a.conv().unwrap().id; // Bob's address; Alice's is at Bob's
    for motif in ["PLAIN-TEXT", "PLAIN-NAME", "lazarus1:", &mine, &c.id] {
        assert!(!content.windows(motif.len()).any(|w| w == motif.as_bytes()), "“{motif}” visible on the relay");
    }
    let mut b = AppName::launch(&d.0.join("b"));
    for i in 0..3 {
        b.has_received(&format!("PLAIN-TEXT-ABSENT-{i}"));
    }

    // Relay cut off during a sending: the message leaves by itself when it returns, only once.
    drop(relay);
    a.write("PLAIN-TEXT-CUTOFF");
    a.await_it("offline", |a| matches!(a.hub.state(Network::Lazarus), ConnectionState::Offline(_)));
    let _relay = Relay::launch(port, &relay_base);
    a.connected();
    b.has_received("PLAIN-TEXT-CUTOFF");
    let n = b.hub.base().messages(&b.conv().unwrap(), 99).unwrap().iter().filter(|m| m.text == "PLAIN-TEXT-CUTOFF").count();
    assert_eq!(n, 1);

    // Signing out: no trace left of the account on the relay nor of the contact here.
    a.hub.disconnect(Network::Lazarus).unwrap();
    a.await_it("departure", |a| a.hub.state(Network::Lazarus) == ConnectionState::Absent);
    assert!(a.conv().is_none() && a.hub.ticket().is_none());
    a.halt_now();
    b.halt_now();
}

#[test]
fn known_relay_only_the_name_is_asked() {
    let d = folder();
    let r = Relay::launch(0, &d.0.join("relais.db"));
    let mut a = AppName::with_relay(&d.0.join("a"), Some(r.1.clone()));
    a.hub.order(Network::Lazarus, Command::Connect);
    a.await_it("question", |a| matches!(a.hub.state(Network::Lazarus), ConnectionState::Awaits(_)));
    assert!(matches!(a.hub.state(Network::Lazarus), ConnectionState::Awaits(d) if d.title == "Your name"));
    a.hub.order(Network::Lazarus, Command::Reply("Alice".into()));
    a.connected();
    a.halt_now();
}

/// Against the public relay, with two disposable accounts erased at the end: `cargo test -p lazarus-crypto -- --ignored
/// public_relay`.
#[test]
#[ignore = "network: public relay"]
fn public_relay() {
    let d = folder();
    let r = lazarus_crypto::PUBLIC_RELAY;
    let (mut a, mut b) = (AppName::with_relay(&d.0.join("a"), Some(r.into())), AppName::with_relay(&d.0.join("b"), Some(r.into())));
    for (x, name) in [(&mut a, "Trial A"), (&mut b, "Trial B")] {
        x.hub.order(Network::Lazarus, Command::Connect);
        x.await_it("nom", |x| matches!(x.hub.state(Network::Lazarus), ConnectionState::Awaits(d) if d.title == "Your name"));
        x.hub.order(Network::Lazarus, Command::Reply(name.into()));
        x.connected();
    }
    a.hub.order(Network::Lazarus, Command::AddContact(b.hub.ticket().unwrap().to_string(), None));
    b.await_it("request", |b| b.conv().is_some());
    let c = b.conv().unwrap().id;
    b.hub.order(Network::Lazarus, Command::AcceptContact { conv: c.clone() });
    b.await_it("acceptance", |b| b.hub.base().contact(&c).unwrap().unwrap().state == ContactState::Accepted);
    a.write("there");
    b.has_received("there");
    b.write("back");
    a.has_received("back");
    let photo = file(200_000);
    a.attach(MediaKind::Image, &photo, "photo");
    assert_eq!(b.receive_media("photo"), photo);
    for x in [&mut a, &mut b] {
        x.hub.disconnect(Network::Lazarus).unwrap();
        x.await_it("departure", |x| x.hub.state(Network::Lazarus) == ConnectionState::Absent);
    }
    // The sign-off leaves right after: give it time to arrive.
    std::thread::sleep(Duration::from_secs(3));
    a.halt_now();
    b.halt_now();
}

/// Stage WhatsApp: keeps the orders, the test carries the messages itself.
struct BearerOf(std::sync::mpsc::Sender<Command>);

impl lazarus_core::connector::Connector for BearerOf {
    fn network(&self) -> Network {
        Network::WhatsApp
    }
    fn order(&self, c: Command) {
        let _ = self.0.send(c);
    }
}

struct Phone {
    orders: std::sync::mpsc::Receiver<Command>,
    e: lazarus_core::connector::Emitter,
    number: &'static str,
}

impl Phone {
    fn link_to(a: &mut AppName, number: &'static str) -> Self {
        let (tx, orders) = std::sync::mpsc::channel();
        a.hub.add(Box::new(BearerOf(tx)));
        let e = a.hub.emitter(Network::WhatsApp);
        e.emit(HubEvent::Identity { name: "Name".into(), number: number.into() });
        e.state(ConnectionState::Connected { account: "Name".into() });
        a.hub.poll();
        Self { orders, e, number }
    }

    fn sent(&self) -> Option<(String, String)> {
        self.orders.try_iter().find_map(|c| match c {
            Command::Send { conv, text, .. } => Some((conv, text)),
            _ => None,
        })
    }

    fn receives(&self, de: &Phone, text: &str) {
        let msg = Message {
            conv: ConvId::new(Network::WhatsApp, format!("{}@s.whatsapp.net", de.number)),
            id: format!("m{}", text.len()),
            author: "Other".into(),
            mine: false,
            text: text.into(),
            date: lazarus_core::model::now_ms(),
            state: State::Sent,
            media: None,
        };
        self.e.emit(HubEvent::Message { msg, is_new: true });
    }
}

#[test]
fn added_by_number() {
    let d = folder();
    let relay = Relay::launch(0, &d.0.join("relais.db"));
    let (mut a, mut b) = (AppName::launch(&d.0.join("a")), AppName::launch(&d.0.join("b")));
    a.sign_up("Alice", &relay.1);
    b.sign_up("Bob", &relay.1);
    assert!(a.hub.invite_number("+33 6 22 22 22 22").is_err(), "WhatsApp isn't linked");
    let (ta, tb) = (Phone::link_to(&mut a, "33611111111"), Phone::link_to(&mut b, "33622222222"));
    let lazarus = |x: &AppName| x.hub.conversations().unwrap().into_iter().map(|c| c.key).find(|c| c.network == Network::Lazarus);
    let as_a_whole = |x: &AppName| x.hub.base().persons().unwrap().iter().any(|p| p.accounts.len() == 2);

    // My own number, or a number WhatsApp doesn't know: nothing leaves.
    assert!(a.hub.invite_number("06 11 11 11 11").is_err());
    a.hub.invite_number("06 33 33 33 33").unwrap();
    ta.e.emit(HubEvent::Number(Ok(None)));
    a.hub.poll();
    assert!(ta.sent().is_none());

    a.hub.invite_number("06 22 22 22 22").unwrap();
    assert!(ta.orders.try_iter().any(|c| c == Command::FindNumber("33622222222".into())));
    ta.e.emit(HubEvent::Number(Ok(Some("33622222222@s.whatsapp.net".into()))));
    a.hub.poll();
    let (conv, invitation) = ta.sent().unwrap();
    assert_eq!(conv, "33622222222@s.whatsapp.net");

    // Receiving an invitation adds nobody: Bob has to accept.
    tb.receives(&ta, &invitation);
    b.hub.poll();
    std::thread::sleep(Duration::from_millis(300));
    b.hub.poll();
    assert!(lazarus(&b).is_none());
    let origin = b.conv().unwrap();
    let (t, _) = lazarus_core::invitation::extract(&invitation).unwrap();
    assert!(b.hub.accept_invitation(&origin, &t.write()).unwrap());
    b.await_it("contact added", |b| lazarus(b).is_some() && as_a_whole(b));

    // Bob's answer is enough for Alice.
    let (_, answer) = tb.sent().unwrap();
    ta.receives(&tb, &answer);
    let accepted = |x: &AppName| {
        lazarus(x).is_some_and(|c| x.hub.base().contact(&c.id).unwrap().is_some_and(|k| k.state == ContactState::Accepted)) && as_a_whole(x)
    };
    a.await_it("contact added in return", accepted);
    assert!(ta.sent().is_none(), "an answer doesn't call for another");
    a.hub.send(&lazarus(&a).unwrap(), "BY-NUMBER").unwrap();
    b.has_received("BY-NUMBER");

    // Already in contact: no second invitation.
    a.hub.invite_number("+33622222222").unwrap();
    ta.e.emit(HubEvent::Number(Ok(Some("33622222222@s.whatsapp.net".into()))));
    a.hub.poll();
    assert!(ta.sent().is_none());
}

/// A call offer goes through the real relay, and a call while offline fails at once.
#[test]
fn call_announced_to_the_contact() {
    use lazarus_core::call::{News, Offer, Signal};
    let d = folder();
    let r = Relay::launch(0, &d.0.join("relais.db"));
    let (mut a, b) = friends(&d.0, &r.1);
    // Without `poll`: calls don't wait for the interface.
    let [on_a, on_b] = [&a, &b].map(|x| {
        let (tx, rx) = std::sync::mpsc::channel();
        x.hub.listen_to_calls(move |n| drop(tx.send(n)));
        rx
    });
    let next_up = |x: &std::sync::mpsc::Receiver<News>| x.recv_timeout(Duration::from_secs(20)).expect("no news of a call");
    let order = a.hub.commander(Network::Lazarus).unwrap();
    let conv = a.conv().unwrap().id;
    let offer = Signal { id: "a".repeat(32), offer: Some(Offer { address: "{}".into(), secret: "b".repeat(32) }), busy: false };
    for s in [offer.clone(), Signal::end(&offer.id)] {
        order(Command::SignalCall { conv: conv.clone(), signal: s.clone() });
        match next_up(&on_b) {
            News::Got { conv, signal, age } => assert!(conv == b.conv().unwrap().id && signal == s && age < 10_000),
            n => panic!("{n:?}"),
        }
    }
    b.hub.note_call(&b.conv().unwrap(), &offer.id, false, "Missed call", 5, true).unwrap();
    assert_eq!(b.message("Missed call").author, "PLAIN-NAME-ALICE");

    drop(r);
    a.await_it("cutoff", |a| matches!(a.hub.state(Network::Lazarus), ConnectionState::Offline(_)));
    a.hub.order(Network::Lazarus, Command::SignalCall { conv, signal: offer.clone() });
    assert_eq!(next_up(&on_a), News::NotGone { id: offer.id });
    a.halt_now();
    b.halt_now();
}
