//! Telegram over MTProto (`grammers`), an API open to third-party clients.
use actions::Action;
use grammers_client::client::PasswordToken;
use grammers_client::client::UpdateStream;
use grammers_client::message::{InputMessage, Message as MsgTg};
use grammers_client::peer::Peer;
use grammers_client::update::Update;
use grammers_client::{Client, SignInError, tl};
use grammers_mtsender::{InvocationError, SenderPool, UpdatesConfiguration};
use grammers_session::types::{ChannelState, DcOption, PeerId, PeerInfo, PeerKind, PeerRef, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session as SessionTg, SessionData};
use lazarus_core::connector::{Command, ConnectionState, Emitter, HubEvent};
use lazarus_core::driver::{End, Orders, Session, ask_for};
use lazarus_core::model::{ConvId, Conversation, Media, MediaKind, Message, Network, Participant, State};
use medias::{Attached, File};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc};

mod actions;
mod medias;
mod token;

const MAX_DIALOGS: usize = 100;
const MAX_HISTORY: usize = 60;
const DOWNLOADS: usize = 3;
/// A small profile photo weighs about ten kilobytes.
const MAX_AVATAR: usize = 1024 * 1024;
/// Between two profile photos: the list asks for many at once.
const PAUSE_AVATAR: Duration = Duration::from_millis(300);

pub struct Telegram {
    file: PathBuf,
    /// The next connection will be approved by another of my devices, without asking anything here.
    twin: AtomicBool,
}

impl Telegram {
    pub fn new(folder: &Path) -> Self {
        Self { file: folder.join("telegram.json"), twin: AtomicBool::new(false) }
    }
}

/// Application keys, given by my.telegram.org: at start, otherwise at compile time (Android).
fn keys() -> Option<(i32, String)> {
    let read = |v: &str, c: Option<&'static str>| std::env::var(v).ok().or(c.map(str::to_string)).filter(|s| !s.trim().is_empty());
    let id = read("TELEGRAM_API_ID", option_env!("TELEGRAM_API_ID"))?.trim().parse().ok()?;
    Some((id, read("TELEGRAM_API_HASH", option_env!("TELEGRAM_API_HASH"))?.trim().to_string()))
}

impl Session for Telegram {
    fn stored_one(&self) -> bool {
        // The file exists from the first contact: only a known account counts as a session.
        SessionFile::open(&self.file).is_ok_and(|s| s.connected())
    }

    fn erase(&self) {
        let _ = std::fs::remove_file(&self.file);
    }

    fn offline(&self, c: Command, _: &Emitter) -> Option<Command> {
        match c {
            Command::Twin => self.twin.store(true, Ordering::SeqCst),
            Command::Connect => self.twin.store(false, Ordering::SeqCst),
            c => return Some(c),
        }
        Some(Command::Connect)
    }

    async fn live(self: Arc<Self>, mut orders: Orders, e: Emitter) -> Result<End, String> {
        let twin = self.twin.swap(false, Ordering::SeqCst);
        let Some((id, hash)) = keys() else {
            if twin {
                // The other device will act as the intermediary.
                return Ok(End::Disconnected);
            }
            let reason_text = "Telegram keys are missing: fill in TELEGRAM_API_ID and TELEGRAM_API_HASH (see .env.example).".into();
            return Ok(End::Halt { reason_text, erased: false });
        };
        let session = Arc::new(SessionFile::open(&self.file).map_err(|x| format!("unreadable session: {x}"))?);
        let SenderPool { runner, mut updates, handle } = SenderPool::new(session.clone(), id);
        let client = Client::new(handle.clone());
        let mut task_list = tokio::task::JoinSet::new(); // stopped with the session
        task_list.spawn(async move {
            runner.run().await;
        });
        let s = session.clone();
        task_list.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                s.save_if_needed();
            }
        });

        let r = async {
            if !client.is_authorized().await.map_err(readable)? {
                let mut a = token::Wait { client: &client, session: &session, news_list: &mut updates, keys: (id, &hash) };
                let end = if twin { a.by_device(&mut orders, &e).await? } else { connect(&mut a, &mut orders, &e).await? };
                if let Some(end) = end {
                    return Ok(end);
                }
                session.save().map_err(|x| x.to_string())?;
            }
            let mine = client.get_me().await.map_err(readable)?;
            let stream = client.stream_updates(updates, UpdatesConfiguration { catch_up: true }).await.map_err(|x| x.to_string())?;
            let (avatars, file) = mpsc::unbounded_channel();
            let (reactions, to_read_again) = mpsc::unbounded_channel();
            let mut v = Life {
                client: client.clone(),
                e: e.clone(),
                session: session.clone(),
                pairs: HashMap::new(),
                photos: HashMap::new(),
                avatars,
                reactions,
            };
            v.dialogs().await.map_err(readable)?;
            e.state(ConnectionState::Connected { account: mine.full_name() });
            v.loop_run(stream, &mut orders, file, to_read_again).await
        }
        .await;
        handle.quit();
        session.save_if_needed();
        match r {
            Err(t) if t.contains("AUTH_KEY_UNREGISTERED") || t.contains("SESSION_REVOKED") || t.contains("USER_DEACTIVATED") => {
                Ok(End::Halt { reason_text: "Telegram closed this session. Link the account again.".into(), erased: true })
            }
            r => r,
        }
    }
}

fn readable(x: InvocationError) -> String {
    match &x {
        InvocationError::Io(_) | InvocationError::Transport(_) | InvocationError::Dropped(_) => "Telegram can't be reached.".into(),
        InvocationError::Rpc(r) if r.name == "FLOOD_WAIT" => {
            format!("Telegram asks to wait {} s.", r.value.unwrap_or_default())
        }
        InvocationError::Rpc(r) if r.name == "MEDIA_CAPTION_TOO_LONG" => "The caption is too long for Telegram.".into(),
        InvocationError::Rpc(r) if r.name.starts_with("PHOTO_") || r.name.starts_with("IMAGE_") => "Telegram refused the image.".into(),
        InvocationError::Rpc(r) => match r.name.as_str() {
            "MESSAGE_EDIT_TIME_EXPIRED" => "Too late: Telegram no longer allows this message to be edited.".into(),
            "MESSAGE_AUTHOR_REQUIRED" => "Only the author can edit this message.".into(),
            "MESSAGE_DELETE_FORBIDDEN" => "Telegram refuses to delete this message.".into(),
            "MESSAGE_ID_INVALID" => "This message no longer exists.".into(),
            "MESSAGE_TOO_LONG" => "The message is too long for Telegram.".into(),
            "REACTION_INVALID" => "Telegram doesn't accept this emoji as a reaction here.".into(),
            _ => x.to_string(),
        },
        _ => x.to_string(),
    }
}

/// `Some(end)`: the connection stops there.
async fn connect(a: &mut token::Wait<'_>, o: &mut Orders, e: &Emitter) -> Result<Option<End>, String> {
    // On the phone, it is impossible to scan its own screen.
    if !cfg!(target_os = "android") {
        match a.by_qr(o, e).await? {
            token::Issue::Done => return Ok(None),
            token::Issue::GivesUp => return Ok(Some(End::Disconnected)),
            token::Issue::Password => return password(a.client, a.password().await?, o, e).await,
            token::Issue::Keys => return Ok(Some(End::Halt { reason_text: REFUSED_KEYS.into(), erased: true })),
            token::Issue::OtherWay => {}
        }
    }
    by_number(a.client, a.keys.1, o, e).await
}

const REFUSED_KEYS: &str = "Telegram refuses the keys TELEGRAM_API_ID / TELEGRAM_API_HASH.";

async fn by_number(client: &Client, hash: &str, o: &mut Orders, e: &Emitter) -> Result<Option<End>, String> {
    let halt = |reason_text: &str| Ok(Some(End::Halt { reason_text: reason_text.into(), erased: true }));
    let country = lazarus_core::invitation::local_dialling_code();
    let mut help = match country {
        Some(_) => "The one of your Telegram account, for example 06 12 34 56 78. Abroad, start with the country code (+32…).",
        None => "In international format, for example +33 6 12 34 56 78.",
    };
    let token = loop {
        let Some(n) = ask_for(o, e, "Phone number", help, false).await else { return Ok(Some(End::Disconnected)) };
        let Some(n) = lazarus_core::invitation::number_here(&n).map(|n| format!("+{n}")) else {
            help = "The number is incomplete: add the country code, for example +33 6 12 34 56 78.";
            continue;
        };
        match client.request_login_code(&n, hash).await {
            Ok(j) => break j,
            Err(x) if x.is("PHONE_NUMBER_*") => help = "Telegram refused the number. Check the country code, for example +33.",
            Err(x) if x.is("API_ID_*") => return halt(REFUSED_KEYS),
            Err(x) => return Err(readable(x)),
        }
    };
    let mut help = "Telegram has just sent it in the official app, or by SMS.";
    let password_text = loop {
        let Some(c) = ask_for(o, e, "Login code", help, false).await else { return Ok(Some(End::Disconnected)) };
        match client.sign_in(&token, c.trim()).await {
            Ok(_) => return Ok(None),
            Err(SignInError::PasswordRequired(t)) => break t,
            Err(SignInError::InvalidCode) => help = "The code is wrong or has expired. Check it and start again.",
            Err(SignInError::SignUpRequired) => {
                return halt("There is no Telegram account for this number. Create it first with the official app.");
            }
            Err(SignInError::InvalidPassword(_)) => return halt("Unexpected answer from Telegram."),
            Err(SignInError::Other(x)) => return Err(readable(x)),
        }
    };
    password(client, password_text, o, e).await
}

async fn password(client: &Client, mut password_text: PasswordToken, o: &mut Orders, e: &Emitter) -> Result<Option<End>, String> {
    let halt = |reason_text: &str| Ok(Some(End::Halt { reason_text: reason_text.into(), erased: true }));
    let mut refusal = "";
    loop {
        let help = match password_text.hint() {
            Some(h) if !h.is_empty() => format!("{refusal}Two-step verification. Hint: {h}"),
            _ => format!("{refusal}Two-step verification."),
        };
        let Some(m) = ask_for(o, e, "Telegram password", &help, true).await else { return Ok(Some(End::Disconnected)) };
        match client.check_password(password_text, m).await {
            Ok(_) => return Ok(None),
            Err(SignInError::InvalidPassword(t)) => (password_text, refusal) = (t, "Wrong password. "),
            Err(SignInError::Other(x)) => return Err(readable(x)),
            Err(_) => return halt("Unexpected answer from Telegram."),
        }
    }
}

struct Life {
    client: Client,
    e: Emitter,
    session: Arc<SessionFile>,
    pairs: HashMap<String, PeerRef>,
    /// Current profile photo of each conversation seen; `None`: it has none.
    photos: HashMap<String, Option<Portrait>>,
    avatars: mpsc::UnboundedSender<SeeAvatar>,
    reactions: mpsc::UnboundedSender<SeeReactions>,
}

/// Reactions of a message, to read again from Telegram.
struct SeeReactions {
    conv: String,
    pair: PeerRef,
    id: i32,
}

/// Identifier of the photo and data centre that keeps it.
type Portrait = (i64, i32);

struct SeeAvatar {
    conv: String,
    pair: PeerRef,
    /// `None`: unknown, to be asked for.
    photo: Option<Option<Portrait>>,
    /// Photo changed, and not a request from the interface.
    auto: bool,
}

/// Emits `otherwise` if it disappears before `finished` (error, panic, cutoff): the interface never waits for nothing.
struct Net {
    e: Emitter,
    otherwise: Option<HubEvent>,
}

impl Net {
    fn new(e: &Emitter, otherwise: HubEvent) -> Self {
        Self { e: e.clone(), otherwise: Some(otherwise) }
    }

    fn finished(mut self) {
        self.otherwise = None;
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        if let Some(x) = self.otherwise.take() {
            self.e.emit(x);
        }
    }
}

struct Sending {
    conv: String,
    local: String,
    pair: PeerRef,
    text: String,
    media: Option<Media>,
    net: Net,
}

fn key(p: PeerId) -> String {
    p.bot_api_dialog_id_unchecked().to_string()
}

/// People and groups; broadcast channels don't accept replies and stay out of the MVP.
fn tracking(p: &Peer) -> bool {
    matches!(p, Peer::User(_) | Peer::Group(_))
}

fn name(p: &Peer) -> String {
    match p {
        Peer::User(u) if u.is_self() => "Saved messages".into(),
        Peer::User(u) if u.deleted() => "Deleted account".into(),
        Peer::User(u) => u.full_name(),
        _ => p.name().unwrap_or("Group").into(),
    }
}

/// Beyond that, the list of a very large group would take too many requests.
const MAX_PARTICIPANTS: usize = 400;

async fn participants(c: &Client, p: PeerRef) -> Result<Vec<Participant>, InvocationError> {
    let profile = |x: &Peer| {
        let number = match x {
            Peer::User(u) => u.phone().map(|n| format!("+{n}")),
            _ => None,
        };
        let handle_name = x.username().map(|u| format!("@{u}")).or(number).unwrap_or_default();
        Participant { address: key(x.id()), name: name(x), handle_name }
    };
    let mine = |x: &Peer| matches!(x, Peer::User(u) if u.is_self());
    if p.id.kind() == PeerKind::User {
        let x = c.resolve_peer(p).await?;
        return Ok(if mine(&x) { vec![] } else { vec![profile(&x)] });
    }
    let (mut l, mut it) = (vec![], c.iter_participants(p));
    while let Some(x) = it.next().await? {
        let x = Peer::User(x.user);
        if !mine(&x) {
            l.push(profile(&x));
        }
        if l.len() >= MAX_PARTICIPANTS {
            break;
        }
    }
    Ok(l)
}

/// `None`: the answer says nothing certain (account seen from afar, “min”).
fn portrait(p: &Peer) -> Option<Option<Portrait>> {
    let is_group = |x: &tl::types::ChatPhoto| (x.photo_id, x.dc_id);
    Some(match p {
        Peer::User(u) => match &u.raw {
            tl::enums::User::User(x) if x.min && !x.apply_min_photo => return None,
            _ => u.photo().map(|x| (x.photo_id, x.dc_id)),
        },
        Peer::Group(g) => g.photo().map(is_group),
        Peer::Channel(c) => c.photo().map(is_group),
        Peer::Community(c) => c.photo().map(is_group),
    })
}

fn service(a: &tl::enums::MessageAction) -> String {
    use tl::enums::{MessageAction as A, PhoneCallDiscardReason as End};
    match a {
        A::PhoneCall(x) => match (&x.reason, x.duration) {
            (Some(End::Missed | End::Busy), _) => "[missed call]".into(),
            (_, Some(d)) => format!("[call, {} min {:02} s]", d.max(0) / 60, d.max(0) % 60),
            _ => "[call]".into(),
        },
        A::ChatCreate(_) | A::ChannelCreate(_) => "[group created]".into(),
        A::ChatEditTitle(x) => format!("[new group name: {}]", x.title),
        A::ChatEditPhoto(_) => "[new group photo]".into(),
        A::ChatAddUser(_) | A::ChatJoinedByLink(_) | A::ChatJoinedByRequest => "[new member]".into(),
        A::ChatDeleteUser(_) => "[a member left]".into(),
        A::PinMessage => "[pinned message]".into(),
        A::ContactSignUp => "[joined Telegram]".into(),
        _ => "[service message]".into(),
    }
}

/// Text and media to show. With a media, the text is only its caption.
fn content(j: Attached, action: Option<&tl::enums::MessageAction>, text: &str) -> (String, Option<Media>) {
    match (j, text) {
        (Attached::Media(m), t) => (t.into(), Some(m)),
        (Attached::Label(x), "") => (x, None),
        (Attached::Label(x), t) => (format!("{x} {t}"), None),
        (Attached::Nothing, "") => (action.map_or_else(|| "[unsupported content]".into(), service), None),
        (Attached::Nothing, t) => (t.into(), None),
    }
}

fn convert(m: &MsgTg) -> Message {
    let (text, media) = content(medias::attached(m.media().as_ref()), m.action(), m.text());
    Message {
        conv: ConvId::new(Network::Telegram, key(m.peer_id())),
        id: m.id().to_string(),
        author: m.sender().map(name).unwrap_or_default(),
        mine: m.outgoing(),
        text,
        date: m.date().as_millisecond(),
        state: State::Sent,
        media,
    }
}

/// In a group: who the displayed name belongs to.
fn member(m: &MsgTg) -> Option<HubEvent> {
    let p = m.sender().filter(|p| p.id() != m.peer_id() && !m.outgoing())?;
    Some(HubEvent::Member { conv: key(m.peer_id()), name: name(p), address: key(p.id()) })
}

/// Message from history, perhaps already known: everything that may have happened to it while we were away.
fn already_written(e: &Emitter, m: &MsgTg) {
    let msg = convert(m);
    let (conv, id, text) = (msg.conv.id.clone(), msg.id.clone(), msg.text.clone());
    member(m).into_iter().for_each(|x| e.emit(x));
    e.emit(HubEvent::Message { msg, is_new: false });
    if actions::touch_up(&m.raw) {
        e.emit(HubEvent::Edited { conv: conv.clone(), id: id.clone(), text });
    }
    if let Some(list) = actions::totals(actions::reactions(m)) {
        e.emit(HubEvent::Reactions { conv, id, list });
    }
}

/// `conv` = `None`: Telegram doesn't say where, except for a channel or a supergroup.
fn withdrawn_ones(channel: Option<i64>, ids: &[i32]) -> Vec<HubEvent> {
    let conv = channel.map(|c| key(PeerId::channel_unchecked(c)));
    ids.iter().map(|id| HubEvent::Deleted { conv: conv.clone(), id: id.to_string() }).collect()
}

/// Sends in the order typed, outside the loop: a big image doesn't delay receiving.
async fn sendings(c: Client, e: Emitter, mut file: mpsc::UnboundedReceiver<Sending>) {
    while let Some(Sending { conv, local, pair, text, media, net }) = file.recv().await {
        match dispatch(&c, &e, pair, text, media).await {
            Ok(id) => {
                net.finished();
                // 0: sent, but Telegram didn't give the message back.
                let remote = (id != 0).then(|| id.to_string());
                e.emit(HubEvent::Receipt { conv, local, remote, state: State::Sent });
            }
            Err(t) => e.emit(HubEvent::Notice(t)),
        }
    }
}

async fn dispatch(c: &Client, e: &Emitter, pair: PeerRef, text: String, media: Option<Media>) -> Result<i32, String> {
    let silent = |_| "Telegram isn't answering.".to_string();
    let mut m = InputMessage::new().text(text);
    if let Some(k) = media {
        let lost = "Image not found, message not sent.";
        let bytes = e.medias().read(k.file.as_deref().ok_or(lost)?).map_err(|_| lost)?;
        let format = medias::format(&bytes, k.kind)?;
        // Gives a slow connection its chance (32 KiB/s), without blocking the queue forever.
        let delay = Duration::from_secs(60 + bytes.len() as u64 / (32 * 1024));
        let mut stream = bytes.as_slice();
        let dropped = tokio::time::timeout(delay, c.upload_stream(&mut stream, bytes.len(), format.0.into())).await.map_err(silent)?;
        let dropped = dropped.map_err(|_| "Sending the file failed.")?;
        let size = bytes.len();
        let wave = match k.kind {
            MediaKind::Audio => tokio::task::spawn_blocking(move || medias::wave(&bytes)).await.ok().flatten(),
            _ => None,
        };
        m = m.media(medias::piece(dropped.raw, format, &k, size, wave));
    }
    let r = tokio::time::timeout(Duration::from_secs(30), c.send_message(pair, m)).await.map_err(silent)?;
    r.map(|m| m.id()).map_err(readable)
}

/// One profile photo at a time, with a pause.
async fn avatars(c: Client, e: Emitter, s: Arc<SessionFile>, mut file: mpsc::UnboundedReceiver<SeeAvatar>) {
    while let Some(SeeAvatar { conv, pair, photo, auto }) = file.recv().await {
        let photo = match photo {
            Some(p) => p,
            None => match c.resolve_peer(pair).await {
                Ok(p) => portrait(&p).flatten(),
                Err(_) => continue,
            },
        };
        let id = photo.map_or(0, |p| p.0);
        // Several messages in a row signal the same change.
        if auto && s.photo(&conv) == Some(id) {
            continue;
        }
        match photo {
            None => {
                s.note_photo(&conv, 0);
                e.emit(HubEvent::Avatar { conv, file: None });
                continue; // no request: no pause
            }
            Some((id, dc)) => match medias::simple(&c, &File::portrait(pair, id, dc), MAX_AVATAR).await {
                Ok(o) => {
                    s.note_photo(&conv, id);
                    e.avatar(conv, &o);
                }
                Err(t) => log::warn!("telegram: profile photo: {t}"),
            },
        }
        tokio::time::sleep(PAUSE_AVATAR).await;
    }
}

impl Life {
    async fn dialogs(&mut self) -> Result<(), InvocationError> {
        let mut it = self.client.iter_dialogs().limit(MAX_DIALOGS);
        while let Some(d) = it.next().await? {
            if !tracking(&d.peer) {
                continue;
            }
            let id = key(d.peer_id());
            self.pairs.insert(id.clone(), d.peer_ref());
            let (unread, reads) = match &d.raw {
                tl::enums::Dialog::Dialog(x) => (x.unread_count.max(0) as u32, x.read_outbox_max_id),
                _ => (0, 0),
            };
            self.conversation(&d.peer, Some(unread));
            if let Some(m) = &d.last_message {
                already_written(&self.e, m);
            }
            self.e.emit(HubEvent::ReadUpTo { conv: id, id: reads.into() });
        }
        Ok(())
    }

    fn conversation(&mut self, p: &Peer, unread: Option<u32>) {
        let conv = Conversation {
            key: ConvId::new(Network::Telegram, key(p.id())),
            title: name(p),
            is_group: matches!(p, Peer::Group(_)),
            unread: 0,
            last: 0,
            preview: String::new(),
            avatar: None,
        };
        let id = conv.key.id.clone();
        self.e.emit(HubEvent::Conversation { conv, unread });
        let Some(photo) = portrait(p) else { return };
        self.photos.insert(id.clone(), photo);
        // Already shown, but changed since: the interface won't ask for it again.
        if self.session.photo(&id).is_some_and(|view| view != photo.map_or(0, |p| p.0))
            && let Some(&pair) = self.pairs.get(&id)
        {
            let _ = self.avatars.send(SeeAvatar { conv: id, pair, photo: Some(photo), auto: true });
        }
    }

    async fn pair(&self, conv: &str) -> Option<PeerRef> {
        if let Some(p) = self.pairs.get(conv) {
            return Some(*p);
        }
        let id = PeerId::from_bot_api_dialog_id(conv.parse().ok()?)?;
        self.session.peer_ref(id).await.ok().flatten()
    }

    async fn loop_run(
        &mut self,
        mut stream: UpdateStream,
        orders: &mut Orders,
        file_avatars: mpsc::UnboundedReceiver<SeeAvatar>,
        file_reactions: mpsc::UnboundedReceiver<SeeReactions>,
    ) -> Result<End, String> {
        // Orders run in their own tasks: a slow history blocks neither receiving nor sending.
        let mut task_list = tokio::task::JoinSet::new();
        let (send, file) = mpsc::unbounded_channel();
        task_list.spawn(sendings(self.client.clone(), self.e.clone(), file));
        task_list.spawn(avatars(self.client.clone(), self.e.clone(), self.session.clone(), file_avatars));
        let (act, file) = mpsc::unbounded_channel();
        task_list.spawn(actions::actions(self.client.clone(), self.e.clone(), file));
        task_list.spawn(actions::read_again(self.client.clone(), self.e.clone(), file_reactions));
        let places = Arc::new(Semaphore::new(DOWNLOADS));
        loop {
            tokio::select! {
                u = stream.next() => {
                    self.news(u.map_err(readable)?).await;
                    stream.sync_update_state().await.map_err(|x| x.to_string())?;
                }
                Some(_) = task_list.join_next(), if !task_list.is_empty() => {
                    // A panic took a queue away: without it, nothing would leave any more. The driver restarts
                    // everything.
                    if send.is_closed() || act.is_closed() || self.avatars.is_closed() || self.reactions.is_closed() {
                        return Err("internal error of the connector".into());
                    }
                }
                c = orders.recv() => match c {
                    None => return Err("app closed".into()),
                    Some(Command::Disconnect) => {
                        let _ = tokio::time::timeout(Duration::from_secs(5), self.client.sign_out()).await;
                        return Ok(End::Disconnected);
                    }
                    Some(Command::Approve(token)) => {
                        let (c, e) = (self.client.clone(), self.e.clone());
                        task_list.spawn(async move {
                            if let Err(x) = c.invoke(&tl::functions::auth::AcceptLoginToken { token }).await {
                                log::warn!("telegram: approval: {}", x.to_string().split(':').next().unwrap_or_default());
                                e.emit(HubEvent::Notice("your other device couldn't connect.".into()));
                            }
                        });
                    }
                    Some(Command::Send { conv, text, local, media }) => {
                        let otherwise = HubEvent::Receipt { conv: conv.clone(), local: local.clone(), remote: None, state: State::Failure };
                        let net = Net::new(&self.e, otherwise);
                        if let Some(pair) = self.pair(&conv).await {
                            let _ = send.send(Sending { conv, local, pair, text, media, net });
                        }
                    }
                    Some(c @ (Command::LoadMedia { .. } | Command::LoadFilm { .. })) => {
                        let film = matches!(c, Command::LoadFilm { .. });
                        let (Command::LoadMedia { conv, id, media } | Command::LoadFilm { conv, id, media }) = c else { continue };
                        let net = Net::new(&self.e, HubEvent::MediaFailed { conv: conv.clone(), id: id.clone() });
                        let pair = self.pair(&conv).await;
                        let (c, e, places) = (self.client.clone(), self.e.clone(), places.clone());
                        task_list.spawn(async move {
                            let Ok(_place) = places.acquire().await else { return };
                            match medias::download_file(&c, pair, &id, &media.reference, film).await {
                                Ok(o) => {
                                    net.finished();
                                    e.media_ready(conv, id, &o);
                                }
                                Err(t) => log::warn!("telegram: media: {t}"),
                            }
                        });
                    }
                    Some(Command::LoadAvatar { conv }) => if let Some(pair) = self.pair(&conv).await {
                        let photo = self.photos.get(&conv).copied();
                        let _ = self.avatars.send(SeeAvatar { conv, pair, photo, auto: false });
                    },
                    Some(Command::MarkRead { conv }) => if let Some(p) = self.pair(&conv).await {
                        let c = self.client.clone();
                        task_list.spawn(async move { drop(c.mark_as_read(p).await) });
                    },
                    Some(Command::LoadHistory { conv }) => if let Some(p) = self.pair(&conv).await {
                        let (c, e) = (self.client.clone(), self.e.clone());
                        task_list.spawn(async move {
                            let mut it = c.iter_messages(p).limit(MAX_HISTORY);
                            while let Ok(Some(m)) = it.next().await {
                                already_written(&e, &m);
                            }
                        });
                    },
                    Some(Command::LoadParticipants { conv }) => if let Some(p) = self.pair(&conv).await {
                        let (c, e) = (self.client.clone(), self.e.clone());
                        task_list.spawn(async move {
                            match participants(&c, p).await {
                                Ok(list) => e.emit(HubEvent::Participants { conv, list }),
                                // A group can hide its members.
                                Err(x) => log::warn!("telegram: members: {}", x.to_string().chars().take(80).collect::<String>()),
                            }
                        });
                    },
                    Some(o @ (Command::ReactTo { .. } | Command::Delete { .. } | Command::Edit { .. })) => {
                        let pair = match &o {
                            Command::ReactTo { conv, .. } | Command::Delete { conv, .. } | Command::Edit { conv, .. } => {
                                self.pair(conv).await
                            }
                            _ => None,
                        };
                        let _ = act.send(Action::new(&self.e, o, pair));
                    }
                    Some(_) => {}
                }
            }
        }
    }

    /// Reactions announced live.
    async fn reacted(&self, p: PeerId, id: i32, r: Option<&tl::enums::MessageReactions>) {
        let conv = key(p);
        // A broadcast channel isn't followed: `photos` knows all the conversations shown.
        if p.kind() == PeerKind::Channel && !self.photos.contains_key(&conv) {
            return;
        }
        if let Some(list) = actions::totals(r) {
            self.e.emit(HubEvent::Reactions { conv, id: id.to_string(), list });
        } else if let Some(pair) = self.pair(&conv).await {
            let _ = self.reactions.send(SeeReactions { conv, pair, id });
        }
    }

    async fn news(&mut self, u: Update) {
        match u {
            Update::NewMessage(m) => {
                if let Some(p) = m.peer() {
                    if !tracking(p) {
                        return;
                    }
                    self.conversation(p, None);
                }
                member(&m).into_iter().for_each(|x| self.e.emit(x));
                self.e.emit(HubEvent::Message { msg: convert(&m), is_new: !m.outgoing() });
            }
            // Also comes for a mere change of reactions or preview: the text is then the same, without effect.
            Update::MessageEdited(m) => {
                let Message { conv, id, text, .. } = convert(&m);
                self.e.emit(HubEvent::Edited { conv: conv.id, id, text });
                self.reacted(m.peer_id(), m.id(), actions::reactions(&m)).await;
            }
            Update::MessageDeleted(d) => {
                withdrawn_ones(d.channel_id(), d.messages()).into_iter().for_each(|x| self.e.emit(x));
            }
            Update::Raw(r) => match r.raw {
                tl::enums::Update::MessageReactions(x) => self.reacted(x.peer.into(), x.msg_id, Some(&x.reactions)).await,
                tl::enums::Update::ReadHistoryOutbox(x) => {
                    self.e.emit(HubEvent::ReadUpTo { conv: key(x.peer.into()), id: x.max_id.into() });
                }
                tl::enums::Update::ReadChannelOutbox(x) => {
                    self.e.emit(HubEvent::ReadUpTo { conv: key(PeerId::channel_unchecked(x.channel_id)), id: x.max_id.into() });
                }
                tl::enums::Update::ReadHistoryInbox(x) if x.still_unread_count == 0 => {
                    self.e.emit(HubEvent::ReadElsewhere { conv: key(x.peer.into()) });
                }
                tl::enums::Update::ReadChannelInbox(x) if x.still_unread_count == 0 => {
                    self.e.emit(HubEvent::ReadElsewhere { conv: key(PeerId::channel_unchecked(x.channel_id)) });
                }
                _ => {}
            },
            _ => {}
        }
    }
}

// ---- Session stored in a 0600 file ------------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Content {
    centre: i32,
    centres: Vec<DcOption>,
    pairs: Vec<PeerInfo>,
    #[serde(rename = "suivi")]
    tracking: UpdatesState,
    /// Profile photo already downloaded per conversation (0: none), to notice a change.
    #[serde(default)]
    photos: HashMap<String, i64>,
}

pub struct SessionFile {
    file: PathBuf,
    data: Mutex<SessionData>,
    photos: Mutex<HashMap<String, i64>>,
    edited: AtomicBool,
}

impl SessionFile {
    pub fn open(file: &Path) -> io::Result<Self> {
        let mut d = SessionData::default();
        let mut photos = HashMap::new();
        match std::fs::read(file) {
            Ok(b) => {
                let c: Content = serde_json::from_slice(&b)?;
                d.home_dc = c.centre;
                d.dc_options.extend(c.centres.into_iter().map(|o| (o.id, o)));
                d.peer_infos = c.pairs.into_iter().map(|p| (p.id(), p)).collect();
                d.updates_state = c.tracking;
                photos = c.photos;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(Self { file: file.into(), data: Mutex::new(d), photos: Mutex::new(photos), edited: AtomicBool::new(false) })
    }

    fn d(&self) -> MutexGuard<'_, SessionData> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn views(&self) -> MutexGuard<'_, HashMap<String, i64>> {
        self.photos.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn photo(&self, conv: &str) -> Option<i64> {
        self.views().get(conv).copied()
    }

    fn note_photo(&self, conv: &str, id: i64) {
        self.views().insert(conv.into(), id);
        self.edited.store(true, Ordering::SeqCst);
    }

    fn connected(&self) -> bool {
        self.d().peer_infos.values().any(|p| matches!(p, PeerInfo::User { is_self: Some(true), .. }))
    }

    pub fn save(&self) -> io::Result<()> {
        self.edited.store(false, Ordering::SeqCst);
        let c = {
            let d = self.d();
            Content {
                centre: d.home_dc,
                centres: d.dc_options.values().cloned().collect(),
                pairs: d.peer_infos.values().cloned().collect(),
                tracking: d.updates_state.clone(),
                photos: self.views().clone(),
            }
        };
        lazarus_core::folders::write_private(&self.file, &serde_json::to_vec(&c)?)
    }

    fn save_if_needed(&self) {
        if self.edited.load(Ordering::SeqCst)
            && let Err(e) = self.save()
        {
            log::error!("Telegram session: {e}");
        }
    }

    fn change(&self, f: impl FnOnce(&mut SessionData)) {
        f(&mut self.d());
        self.edited.store(true, Ordering::SeqCst);
    }
}

impl SessionTg for SessionFile {
    type Error = io::Error;

    fn home_dc_id(&self) -> io::Result<i32> {
        Ok(self.d().home_dc)
    }

    fn set_home_dc_id(&self, id: i32) -> BoxFuture<'_, io::Result<()>> {
        self.change(|d| d.home_dc = id);
        Box::pin(async { Ok(()) })
    }

    fn dc_option(&self, id: i32) -> io::Result<Option<DcOption>> {
        Ok(self.d().dc_options.get(&id).cloned())
    }

    fn set_dc_option(&self, o: &DcOption) -> BoxFuture<'_, io::Result<()>> {
        self.change(|d| {
            d.dc_options.insert(o.id, o.clone());
        });
        Box::pin(async { Ok(()) })
    }

    fn peer(&self, id: PeerId) -> BoxFuture<'_, io::Result<Option<PeerInfo>>> {
        let d = self.d();
        // `self_user` is a generic identifier: it names the connected account.
        let p = if id == PeerId::self_user() {
            d.peer_infos.values().find(|p| matches!(p, PeerInfo::User { is_self: Some(true), .. })).cloned()
        } else {
            d.peer_infos.get(&id).cloned()
        };
        Box::pin(async { Ok(p) })
    }

    fn cache_peer(&self, p: PeerInfo) -> BoxFuture<'_, io::Result<()>> {
        self.change(|d| {
            d.peer_infos.entry(p.id()).or_insert_with(|| p.clone()).extend_info(&p);
        });
        Box::pin(async { Ok(()) })
    }

    fn updates_state(&self) -> BoxFuture<'_, io::Result<UpdatesState>> {
        let u = self.d().updates_state.clone();
        Box::pin(async { Ok(u) })
    }

    fn set_update_state(&self, u: UpdateState) -> BoxFuture<'_, io::Result<()>> {
        self.change(|d| {
            let s = &mut d.updates_state;
            match u {
                UpdateState::All(x) => *s = x,
                UpdateState::Primary { pts, date, seq } => (s.pts, s.date, s.seq) = (pts, date, seq),
                UpdateState::Secondary { qts } => s.qts = qts,
                UpdateState::Channel { id, pts } => {
                    s.channels.retain(|c| c.id != id);
                    s.channels.push(ChannelState { id, pts });
                }
            }
        });
        Box::pin(async { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lazarus_core::model::MediaKind;

    #[test]
    fn caption_only_with_a_media() {
        let m = || Media { kind: MediaKind::Image, width: 1, height: 1, reference: "{}".into(), file: None };
        assert_eq!(content(Attached::Media(m()), None, "holidays"), ("holidays".into(), Some(m())));
        assert_eq!(content(Attached::Media(m()), None, ""), (String::new(), Some(m())));
        assert_eq!(content(Attached::Label("[voice message]".into()), None, "t"), ("[voice message] t".into(), None));
        assert_eq!(content(Attached::Nothing, None, "t"), ("t".into(), None));
        assert_eq!(content(Attached::Nothing, None, "").0, "[unsupported content]");
        assert_eq!(content(Attached::Nothing, Some(&tl::enums::MessageAction::PinMessage), "").0, "[pinned message]");
    }

    #[test]
    fn deletions_and_identifiers() {
        let s = |conv: Option<&str>, id: &str| HubEvent::Deleted { conv: conv.map(Into::into), id: id.into() };
        assert_eq!(withdrawn_ones(None, &[3, 4]), [s(None, "3"), s(None, "4")]);
        assert_eq!(withdrawn_ones(Some(1234567890), &[3]), [s(Some("-1001234567890"), "3")]);
        // The “-100” prefix isn't enough to recognise a channel: only the value (beyond -10^12) decides.
        assert_eq!(key(PeerId::channel_unchecked(10_000_000_001)), "-1010000000001");
        assert_eq!(key(PeerId::chat_unchecked(1_001_234_567)), "-1001234567");
    }

    #[test]
    fn net_answers_unless_finished() {
        let (tx, rx) = std::sync::mpsc::channel();
        let e = Emitter::new(Network::Telegram, tx, Arc::new(|| {}));
        let failure = || HubEvent::MediaFailed { conv: "a".into(), id: "1".into() };
        drop(Net::new(&e, failure()));
        Net::new(&e, failure()).finished();
        assert_eq!(rx.try_iter().map(|(_, x)| x).collect::<Vec<_>>(), [failure()]);
    }

    /// The client has no network: an error here proves that nothing was asked of Telegram.
    #[tokio::test]
    async fn lost_image_nothing_is_sent() {
        let s = SessionFile::open(Path::new("/nonexistent/lazarus-tg.json")).unwrap();
        let c = Client::new(SenderPool::new(Arc::new(s), 1).handle);
        let (tx, _rx) = std::sync::mpsc::channel();
        let e = Emitter::new(Network::Telegram, tx, Arc::new(|| {}));
        let pair = PeerRef { id: PeerId::user_unchecked(5), auth: Default::default() };
        for file in [None, Some("telegram/00000000000000000000000000000000".into())] {
            let m = Media { kind: MediaKind::Image, width: 1, height: 1, reference: String::new(), file };
            let r = dispatch(&c, &e, pair, "légende".into(), Some(m)).await;
            assert_eq!(r, Err("Image not found, message not sent.".into()));
        }
    }

    #[tokio::test]
    async fn session_read_back_identical() {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).unwrap();
        let f = std::env::temp_dir().join(format!("lazarus-tg-{:x}.json", u64::from_ne_bytes(b)));
        let s = SessionFile::open(&f).unwrap();
        assert!(!s.connected());
        s.set_home_dc_id(4).await.unwrap();
        let mut dc = s.dc_option(4).unwrap().unwrap();
        dc.auth_key = Some([7; 256]);
        s.set_dc_option(&dc).await.unwrap();
        let mine = PeerInfo::User { id: 42, auth: None, bot: Some(false), is_self: Some(true) };
        s.cache_peer(mine.clone()).await.unwrap();
        s.set_update_state(UpdateState::Channel { id: 5, pts: 9 }).await.unwrap();
        s.note_photo("42", 7);
        s.save_if_needed();
        let r = SessionFile::open(&f).unwrap();
        assert!(r.connected());
        assert_eq!(r.home_dc_id().unwrap(), 4);
        assert_eq!((r.photo("42"), r.photo("43")), (Some(7), None));
        assert_eq!(r.dc_option(4).unwrap().unwrap(), dc);
        assert_eq!(r.peer(PeerId::self_user()).await.unwrap(), Some(mine));
        assert_eq!(r.updates_state().await.unwrap().channels, [ChannelState { id: 5, pts: 9 }]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_file(f).unwrap();
    }
}
