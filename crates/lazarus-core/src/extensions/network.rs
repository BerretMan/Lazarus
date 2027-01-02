//! Network added by an extension. The module answers each event with actions; everything that touches the outside world is
//! done here, after checking that the server is one of those the person has agreed to.
use super::{Engine, Extensions, NetworkInfo, Starter, manifest};
use crate::base::{Base, Res};
use crate::connector::{Command, ConnectionState, Emitter, HubEvent, Prompt};
use crate::driver::{Driver, End, Orders, Session, ask_for, failure};
use crate::hub::Hub;
use crate::model::{self, ConvId, Conversation, Media, MediaKind, Message, Network, State};
use lazarus_extension::network::{Action, Attachment, Body, Event, Kind, Request};
use reqwest::Url;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio::time::Instant;

/// Answer given to the module.
const MAX_BODY: usize = 4 << 20;
/// File received.
const MAX_FILE: usize = 25 << 20;
const MAX_TIMEOUT: u64 = 120_000;
const MAX_TEXT: usize = 64 << 10;
const AT_ONCE: usize = 16;
/// Above that, the module is going round in circles and would get the account blocked.
const PER_MINUTE: usize = 300;

/// Key in the base: never change it.
pub(super) fn key(id: &str) -> String {
    format!("ext-{id}")
}

fn file(dir: &Path, key: &str) -> PathBuf {
    dir.join("extensions").join(format!("{key}.json"))
}

/// Puts the networks of the active extensions in the hub, and takes out the others. `changed`: extension whose module has
/// just been replaced.
pub fn apply(x: &Extensions, hub: &mut Hub, dir: &Path, rt: &tokio::runtime::Handle, changed: Option<&str>) {
    let wanted: HashMap<Network, _> = x.all.iter().filter(|u| u.active).filter_map(|u| Some((u.network()?, u))).collect();
    for r in hub.networks().into_iter().filter(|r| matches!(r, Network::Extension(_))) {
        if wanted.get(&r).is_none_or(|u| changed == Some(u.id.as_str())) {
            hub.remove(r);
            model::remove_network(r.key());
        }
    }
    for (r, u) in wanted {
        let Some(n) = u.info.network.clone().filter(|_| !hub.networks().contains(&r)) else { continue };
        model::add_network(r.key(), &n.name, n.color, n.can_edit, n.can_delete);
        let s = Module { starter: u.starter.clone(), info: n, file: file(dir, r.key()), insecure: false };
        hub.add(Box::new(Driver::new(s, hub.emitter(r), rt)));
        hub.recall_relay(r);
    }
}

/// Erases the account and the conversations of an extension that is being removed. After `apply`.
pub fn forget(b: &Base, dir: &Path, r: Network) -> Res<()> {
    let _ = std::fs::remove_file(file(dir, r.key()));
    b.forget_network(r)
}

struct Module {
    starter: Starter,
    info: NetworkInfo,
    file: PathBuf,
    /// Tests only: plain HTTP towards this machine.
    insecure: bool,
}

/// What is kept between two starts.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Kept {
    server: String,
    store: String,
}

impl Module {
    fn kept(&self) -> Kept {
        std::fs::read(&self.file).ok().and_then(|o| serde_json::from_slice(&o).ok()).unwrap_or_default()
    }

    fn keep(&self, k: &Kept) {
        let r = self.file.parent().map_or(Ok(()), std::fs::create_dir_all);
        let t = serde_json::to_vec(k).unwrap_or_default();
        if let Err(e) = r.and_then(|_| crate::folders::write_private(&self.file, &t)) {
            log::error!("extension: session not saved: {e}");
        }
    }

    /// Server typed by the person: `example.org`, `https://example.org/`, `example.org:8448`.
    fn server(&self, typed: &str) -> Option<String> {
        let t = typed.trim().trim_end_matches('/').to_lowercase();
        let t = t.strip_prefix("https://").unwrap_or(&t);
        let u = Url::parse(&format!("https://{t}/")).ok()?;
        let plain = u.path() == "/" && u.query().is_none() && u.username().is_empty() && u.fragment().is_none();
        let host = u.host_str().filter(|h| plain && (self.insecure || h.contains('.')))?;
        Some(u.port().map_or(host.to_string(), |p| format!("{host}:{p}")))
    }
}

/// The only way out: HTTPS, towards a declared server or the one the person typed.
fn allowed(u: &Url, hosts: &[String], server: &str) -> bool {
    let Some(h) = u.host_str() else { return false };
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() {
        return false;
    }
    let whole = u.port().map_or(h.to_string(), |p| format!("{h}:{p}"));
    if !server.is_empty() && whole == server {
        return true;
    }
    u.port().is_none() && hosts.iter().any(|a| a.strip_prefix('*').map_or(h == a, |end| h.len() > end.len() && h.ends_with(end)))
}

/// What comes back from a task.
enum Done {
    Event(Event),
    File { chat: String, id: String, bytes: Option<Vec<u8>> },
    Picture { chat: String, bytes: Option<Vec<u8>> },
}

/// One connection. Messages still being sent when it ends are marked as failed.
struct Live {
    http: reqwest::Client,
    hosts: Vec<String>,
    kept: Kept,
    insecure: bool,
    e: Emitter,
    tasks: JoinSet<Done>,
    /// Waiting for a free slot.
    queue: VecDeque<Request>,
    /// Being sent: chat and file, by local identifier.
    sending: HashMap<String, (String, Option<String>)>,
    /// Added to downloads of files.
    file_headers: Vec<(String, String)>,
    timer: Option<Instant>,
    recent: VecDeque<Instant>,
    connected: bool,
}

impl Drop for Live {
    fn drop(&mut self) {
        for (local, (chat, _)) in self.sending.drain() {
            failure(&self.e, chat, local);
        }
    }
}

fn to_kit(g: MediaKind) -> Kind {
    match g {
        MediaKind::Image => Kind::Image,
        MediaKind::Gif => Kind::Gif,
        MediaKind::Video => Kind::Video,
        MediaKind::Audio => Kind::Audio,
    }
}

fn from_kit(k: Kind) -> MediaKind {
    match k {
        Kind::Image => MediaKind::Image,
        Kind::Gif => MediaKind::Gif,
        Kind::Video => MediaKind::Video,
        Kind::Audio => MediaKind::Audio,
    }
}

fn mime(o: &[u8]) -> &'static str {
    match o {
        [0xFF, 0xD8, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [b'G', b'I', b'F', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        [b'O', b'g', b'g', b'S', ..] => "audio/ogg",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "video/mp4",
        _ => "application/octet-stream",
    }
}

async fn fetch(r: reqwest::RequestBuilder, max: usize) -> Option<(u16, Vec<u8>)> {
    let mut a = r.send().await.ok()?;
    let (status, mut o) = (a.status().as_u16(), vec![]);
    while let Some(c) = a.chunk().await.ok()? {
        o.extend_from_slice(&c);
        if o.len() > max {
            return None;
        }
    }
    Some((status, o))
}

impl Live {
    /// `None`: refused. The module is not told why: it knows what it declared.
    fn prepare(&self, r: &Request, more: &[(String, String)]) -> Option<reqwest::RequestBuilder> {
        let mut u = Url::parse(&r.url).ok().filter(|u| allowed(u, &self.hosts, &self.kept.server))?;
        if self.insecure {
            u.set_scheme("http").ok()?;
        }
        let m = r.method.to_ascii_uppercase();
        if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&m.as_str()) {
            return None;
        }
        let m = reqwest::Method::from_bytes(m.as_bytes()).ok()?;
        let mut b = self.http.request(m, u).timeout(Duration::from_millis(r.timeout_ms.clamp(1_000, MAX_TIMEOUT)));
        for (k, v) in r.headers.iter().chain(more) {
            // These say where the request goes and where it ends: they are Lazarus's business.
            if !["host", "content-length", "transfer-encoding", "connection"].contains(&k.to_ascii_lowercase().as_str()) {
                b = b.header(k, v);
            }
        }
        Some(match &r.body {
            Body::Empty => b,
            Body::Text(t) => b.body(t.clone()),
            Body::Attachment { local } => b.body(self.e.medias().read(self.sending.get(local)?.1.as_ref()?).ok()?),
        })
    }

    /// Error: the module sends requests without end.
    fn start_requests(&mut self) -> Result<(), String> {
        while self.tasks.len() < AT_ONCE
            && let Some(r) = self.queue.pop_front()
        {
            let now = Instant::now();
            self.recent.retain(|t| now - *t < Duration::from_secs(60));
            if self.recent.len() >= PER_MINUTE {
                return Err("This extension sends too many requests.".into());
            }
            self.recent.push_back(now);
            let (b, id) = (self.prepare(&r, &[]), r.id);
            if b.is_none() {
                log::warn!("{}: request refused", self.e.network.key());
            }
            self.tasks.spawn(async move {
                let a = match b {
                    Some(b) => fetch(b, MAX_BODY).await,
                    None => None,
                };
                Done::Event(match a {
                    Some((status, o)) => Event::Http { id, status, body: String::from_utf8_lossy(&o).into_owned() },
                    None => Event::HttpFailed { id },
                })
            });
        }
        Ok(())
    }

    fn download(&mut self, r: &Request, done: impl FnOnce(Option<Vec<u8>>) -> Done + Send + 'static) {
        let b = self.prepare(r, &self.file_headers);
        self.tasks.spawn(async move {
            let a = match b {
                Some(b) => fetch(b, MAX_FILE).await,
                None => None,
            };
            done(a.filter(|a| (200..300).contains(&a.0)).map(|a| a.1))
        });
    }

    /// Order of the interface, as an event for the module. `None`: dealt with here, or without object.
    fn translate(&mut self, c: Command) -> Option<Event> {
        Some(match c {
            Command::Reply(t) => {
                self.e.state(ConnectionState::InProgress);
                Event::Answer(t)
            }
            Command::Send { conv, text, local, media } => {
                if !self.connected {
                    failure(&self.e, conv, local);
                    return None;
                }
                let attachment = match &media {
                    Some(m) => {
                        let Some(o) = m.file.as_ref().and_then(|f| self.e.medias().read(f).ok()) else {
                            failure(&self.e, conv, local);
                            return None;
                        };
                        let (kind, mime) = (to_kit(m.kind), mime(&o).to_string());
                        Some(Attachment { kind, mime, size: o.len() as u64, width: m.width, height: m.height })
                    }
                    None => None,
                };
                self.sending.insert(local.clone(), (conv.clone(), media.and_then(|m| m.file)));
                Event::Send { chat: conv, local, text, attachment }
            }
            Command::LoadMedia { conv, id, media } | Command::LoadFilm { conv, id, media } => {
                match serde_json::from_str::<Request>(&media.reference) {
                    Ok(r) => self.download(&r, move |bytes| Done::File { chat: conv, id, bytes }),
                    Err(_) => self.e.emit(HubEvent::MediaFailed { conv, id }),
                }
                return None;
            }
            Command::LoadHistory { conv } => Event::Open { chat: conv },
            Command::MarkRead { conv } => Event::Read { chat: conv },
            Command::ReactTo { conv, id, emoji } => Event::React { chat: conv, id, emoji },
            Command::Delete { conv, id } => Event::Delete { chat: conv, id },
            Command::Edit { conv, id, text } => Event::Edit { chat: conv, id, text },
            _ => return None,
        })
    }

    /// `Some`: the connection is over.
    fn act(&mut self, m: &Module, a: Action) -> Option<Result<End, String>> {
        let e = self.e.clone();
        let line = |t: &str| manifest::clean(t, 300);
        // An identifier is stored as it is: the module must recognise it. Beyond this size it is not one.
        let bad = |t: &str| t.is_empty() || t.len() > 1024;
        match a {
            Action::Ask { title, help, secret } => {
                let d = Prompt { title: line(&title), help: line(&help), secret, browser: false, trouble: String::new() };
                e.state(ConnectionState::Awaits(d));
            }
            Action::Http(r) => self.queue.push_back(r),
            Action::Timer { ms } => self.timer = Some(Instant::now() + Duration::from_millis(ms.clamp(100, 86_400_000))),
            Action::Store(t) => {
                self.kept.store = t;
                m.keep(&self.kept);
            }
            Action::Connected { account } => {
                self.connected = true;
                e.state(ConnectionState::Connected { account: line(&account) });
            }
            Action::Retry { reason } => return Some(Err(line(&reason))),
            Action::Fail { reason, forget } => return Some(Ok(End::Halt { reason_text: line(&reason), erased: forget })),
            Action::Notice(t) => e.emit(HubEvent::Notice(line(&t))),
            Action::FileHeaders(l) => self.file_headers = l,
            Action::Chat { id, title, group, unread } if !bad(&id) => {
                let conv = Conversation {
                    key: ConvId::new(e.network, id),
                    title: line(&title),
                    is_group: group,
                    unread: 0,
                    last: 0,
                    preview: String::new(),
                    avatar: None,
                };
                e.emit(HubEvent::Conversation { conv, unread });
            }
            Action::Message { chat, id, author, mine, mut text, date, media, new } if !bad(&chat) && !bad(&id) => {
                if text.len() > MAX_TEXT {
                    text.truncate(text.floor_char_boundary(MAX_TEXT));
                }
                let media = media.and_then(|f| {
                    let reference = serde_json::to_string(&f.request).ok()?;
                    Some(Media { kind: from_kit(f.kind), width: f.width, height: f.height, reference, file: None })
                });
                let msg = Message {
                    conv: ConvId::new(e.network, chat),
                    id,
                    author: if mine { String::new() } else { line(&author) },
                    mine,
                    text,
                    date,
                    state: State::Sent,
                    media,
                };
                e.emit(HubEvent::Message { msg, is_new: new && !mine });
            }
            Action::Sent { local, id } if !bad(&id) => {
                if let Some((conv, _)) = self.sending.remove(&local) {
                    e.emit(HubEvent::Receipt { conv, local, remote: Some(id), state: State::Sent });
                }
            }
            Action::NotSent { local } => {
                if let Some((conv, _)) = self.sending.remove(&local) {
                    failure(&e, conv, local);
                }
            }
            Action::Edited { chat, id, text } if text.len() <= MAX_TEXT => e.emit(HubEvent::Edited { conv: chat, id, text }),
            Action::Deleted { chat, id } => e.emit(HubEvent::Deleted { conv: Some(chat), id }),
            Action::Reactions { chat, id, list } => {
                let list = list.into_iter().filter(|r| !r.0.is_empty() && r.0.len() <= 64).take(50).collect();
                e.emit(HubEvent::Reactions { conv: chat, id, list });
            }
            Action::ReadElsewhere { chat } => e.emit(HubEvent::ReadElsewhere { conv: chat }),
            Action::Avatar { chat, request } => self.download(&request, move |bytes| Done::Picture { chat, bytes }),
            Action::Chat { .. } | Action::Message { .. } | Action::Sent { .. } | Action::Edited { .. } => {
                log::warn!("{}: action without a usable identifier or text", e.network.key());
            }
        }
        None
    }
}

/// Runs the module away from the threads that carry the network: an event may take a second.
async fn run(engine: Box<dyn Engine>, e: Event) -> Result<(Box<dyn Engine>, Vec<Action>), String> {
    let mut engine = engine;
    let r = tokio::task::spawn_blocking(move || {
        let a = engine.event(e);
        (engine, a)
    });
    let (engine, a) = r.await.map_err(|_| "This extension stopped unexpectedly.")?;
    Ok((engine, a.map_err(|e| format!("This extension isn't working properly ({e})."))?))
}

impl Session for Module {
    fn stored_one(&self) -> bool {
        !self.kept().store.is_empty()
    }

    fn erase(&self) {
        let _ = std::fs::remove_file(&self.file);
    }

    async fn live(self: Arc<Self>, mut orders: Orders, e: Emitter) -> Result<End, String> {
        let mut kept = self.kept();
        if self.info.asks_server && kept.server.is_empty() {
            let Some(t) = ask_for(&mut orders, &e, "Server", "The address of your server, for example example.org.", false).await else {
                return Ok(End::Disconnected);
            };
            let Some(s) = self.server(&t) else {
                return Ok(End::Halt { reason_text: "This server address isn't valid.".into(), erased: true });
            };
            kept.server = s;
        }
        let http = crate::net::client_builder().user_agent("Lazarus").redirect(reqwest::redirect::Policy::none());
        let start = Event::Start { store: kept.store.clone(), server: kept.server.clone(), now: model::now_ms() };
        let mut l = Live {
            http: http.build().map_err(|e| e.without_url().to_string())?,
            hosts: self.info.hosts.clone(),
            kept,
            insecure: self.insecure,
            e,
            tasks: JoinSet::new(),
            queue: VecDeque::new(),
            sending: HashMap::new(),
            file_headers: vec![],
            timer: None,
            recent: VecDeque::new(),
            connected: false,
        };
        let starter = self.starter.clone();
        let mut engine = tokio::task::spawn_blocking(move || starter()).await.map_err(|_| "This extension doesn't start.")??;
        let mut next = Some(start);
        loop {
            if let Some(v) = next.take() {
                let (back, actions) = run(engine, v).await?;
                engine = back;
                for a in actions {
                    if let Some(end) = l.act(&self, a) {
                        return end;
                    }
                }
                l.start_requests()?;
            }
            let at = l.timer.unwrap_or_else(Instant::now);
            tokio::select! {
                c = orders.recv() => match c {
                    Some(Command::Disconnect) => break,
                    Some(c) => next = l.translate(c),
                    // Extension switched off: the account stays as it is.
                    None => return Ok(End::Halt { reason_text: String::new(), erased: false }),
                },
                Some(d) = l.tasks.join_next(), if !l.tasks.is_empty() => {
                    match d {
                        Ok(Done::Event(v)) => next = Some(v),
                        Ok(Done::File { chat, id, bytes: Some(o) }) => l.e.media_ready(chat, id, &o),
                        Ok(Done::File { chat, id, bytes: None }) => l.e.emit(HubEvent::MediaFailed { conv: chat, id }),
                        Ok(Done::Picture { chat, bytes: Some(o) }) => l.e.avatar(chat, &o),
                        Ok(Done::Picture { .. }) | Err(_) => {}
                    }
                    l.start_requests()?;
                }
                () = tokio::time::sleep_until(at), if l.timer.is_some() => {
                    l.timer = None;
                    next = Some(Event::Timer);
                }
            }
        }
        // Signing out: a few seconds for the module to close its session on the server.
        l.tasks.abort_all();
        l.queue.clear();
        if let Ok((_, actions)) = run(engine, Event::Stop).await {
            let mine: HashSet<_> = actions.iter().filter_map(|a| if let Action::Http(r) = a { Some(r.id.clone()) } else { None }).collect();
            l.queue.extend(actions.into_iter().filter_map(|a| if let Action::Http(r) = a { Some(r) } else { None }));
            let _ = l.start_requests();
            let all = async {
                let mut left = mine.len();
                while left > 0
                    && let Some(d) = l.tasks.join_next().await
                {
                    left -= usize::from(d.is_ok());
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(4), all).await;
        }
        Ok(End::Disconnected)
    }
}

#[cfg(test)]
mod tests;
