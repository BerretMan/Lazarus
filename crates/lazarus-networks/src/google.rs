//! SMS and RCS through Google Messages, like its web version: the phone stays the master, everything goes through it.
#[cfg(not(target_os = "android"))]
use crate::browser;
#[cfg(target_os = "android")]
use crate::browser_android as browser;
use crate::keyring::Keyring;
use gmessages_proto::{
    AccountPairingOptions, Alert, Attestation, CancelToken, Client, Config, Conversation as Chat, Error, Event, Folder, LogoutReason,
    Media as Piece, MediaAvailability, Message as Sms, OutgoingMessage, PairingError, ReactionOp, SendResult, Session as Keys, SimSelector,
    pair_with_google_account,
};
use lazarus_core::connector::{Command, ConnectionState, Emitter, HubEvent};
use lazarus_core::driver::{End, Orders, Session, failure};
use lazarus_core::folders::write_private;
use lazarus_core::medias::{MAX, MAX_SENDING};
use lazarus_core::model::{ConvId, Conversation, Media, MediaKind, Message, Network, Participant, State, now_ms};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

/// In front of a person's identifier, to tell it from a conversation's.
const PERSON: &str = "personne:";
const MAX_CHATS: usize = 100;
/// Conversations whose messages are asked for automatically: the phone is what answers, one by one.
const LOADED_CHATS: usize = 25;
const MAX_HISTORY: i64 = 40;
const DOWNLOADS: usize = 3;
const DELAY: Duration = Duration::from_secs(60);
/// Older than that, a message caught up with after a cutoff no longer deserves a notification.
const RECENT: i64 = 10 * 60_000;

/// `osid=1`, like the official site: without it, Google doesn't set `OSID` and Google Messages doesn't know that we are
/// signed in. The landing page is only a JSON of settings: the real site would open a competing session.
const PAGE: &str = "https://accounts.google.com/ServiceLogin?osid=1&continue=https://messages.google.com/web/config";
/// `OSID` comes last.
const COOKIES: [&str; 6] = ["SID", "HSID", "SSID", "APISID", "SAPISID", "OSID"];
const HOST: &str = "messages.google.com";
const SCRIPT: &str = include_str!("google/attestation.js");
const EXTRA_COOKIE: &str = "__Secure-1PSIDTS";

pub struct GoogleMessages {
    file: PathBuf,
    /// Cookies of the Google account: they open much more than SMS, hence never in a file.
    cookies: Keyring,
}

type CookieJar = BTreeMap<String, String>;

/// Only what Google Messages asks for, once everything is there.
fn pick_cookies(l: Vec<(String, String)>) -> Option<CookieJar> {
    let c: CookieJar = l.into_iter().filter(|(n, _)| COOKIES.contains(&n.as_str()) || n == EXTRA_COOKIE).collect();
    COOKIES.iter().all(|n| c.contains_key(*n)).then_some(c)
}

/// Follows a link while still listening to the user. `None`: they give up.
async fn follow_up<T>(link_up: impl Future<Output = T>, cancel: &CancelToken, orders: &mut Orders, e: &Emitter) -> Option<T> {
    tokio::pin!(link_up);
    loop {
        tokio::select! {
            r = &mut link_up => return Some(r),
            c = orders.recv() => match c {
                None | Some(Command::Disconnect) => {
                    // Leaves time to tell the phone, which would otherwise wait for an answer.
                    cancel.cancel();
                    let _ = tokio::time::timeout(Duration::from_secs(5), &mut link_up).await;
                    return None;
                }
                Some(Command::Send { conv, local, .. }) => failure(e, conv, local),
                Some(_) => {}
            }
        }
    }
}

/// Answer of `SCRIPT`: the proof, and the browser that produced it, under whose name it must be sent.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Proof {
    token: String,
    salt: String,
    error: String,
    user_agent: String,
    sec_ch_ua: String,
    sec_ch_ua_mobile: String,
    sec_ch_ua_platform: String,
}

impl Proof {
    fn read(v: &serde_json::Value) -> Result<Self, String> {
        let p: Self = v["botguard_token"].as_str().and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
        if p.token.is_empty() || p.salt.is_empty() || p.user_agent.is_empty() { Err(p.error) } else { Ok(p) }
    }

    fn put_down(self, c: &mut Config, o: &mut AccountPairingOptions) {
        o.attestation = Some(Attestation { snapshot: self.token, salt: self.salt });
        c.user_agent = self.user_agent;
        (c.sec_ch_ua, c.sec_ch_ua_mobile, c.sec_ch_ua_platform) = (self.sec_ch_ua, self.sec_ch_ua_mobile, self.sec_ch_ua_platform);
    }
}

fn halt<T>(reason_text: &str) -> Result<Result<T, End>, String> {
    Ok(Err(End::Halt { reason_text: reason_text.into(), erased: true }))
}

impl GoogleMessages {
    pub fn new(folder: &Path, rt: &tokio::runtime::Handle) -> Self {
        Self { file: folder.join("google-messages.json"), cookies: Keyring::new("google-messages", folder, rt) }
    }

    /// The file, without the cookies.
    fn write(&self, s: &Keys) -> std::io::Result<()> {
        let mut s = s.clone();
        s.cookies.clear();
        write_private(&self.file, s.to_json().as_bytes())
    }

    fn keep(&self, s: &Keys) {
        if !s.cookies.is_empty() {
            self.cookies.replace_with(serde_json::to_string(&s.cookies).unwrap_or_default());
        }
        if let Err(x) = self.write(s) {
            log::error!("google messages: session: {x}");
        }
    }

    /// `Ok(None)`: the stored session is no longer worth anything.
    async fn read_again(&self) -> Result<Option<Keys>, String> {
        let t = std::fs::read_to_string(&self.file).map_err(|x| x.to_string())?;
        let Some(mut s) = Keys::from_json(&t).ok().filter(Keys::is_complete) else { return Ok(None) };
        if s.is_google_account() {
            let c = self.cookies.read().await.map_err(|x| {
                log::warn!("google messages: keyring: {x}");
                "The system keyring is locked or isn't responding.".to_string()
            })?;
            let Some(c) = c.and_then(|c| serde_json::from_str(&c).ok()) else { return Ok(None) };
            s.cookies = c;
        }
        Ok(Some(s))
    }

    /// Through the Google account; by QR code if a browser or a keyring is missing.
    #[cfg(not(target_os = "android"))]
    async fn link_to(&self, orders: &mut Orders, e: &Emitter) -> Result<Result<Keys, End>, String> {
        let Some(program) = browser::find_it() else { return self.by_qr(orders, e).await };
        if let Err(x) = self.cookies.read().await {
            log::warn!("google messages: no keyring, linking by QR code: {x}");
            return self.by_qr(orders, e).await;
        }
        self.by_account(&program, orders, e).await
    }

    /// On the phone itself, no QR code: it can't scan its own screen.
    #[cfg(target_os = "android")]
    async fn link_to(&self, orders: &mut Orders, e: &Emitter) -> Result<Result<Keys, End>, String> {
        if let Err(x) = self.cookies.read().await {
            log::warn!("google messages: {x}");
            return halt("This phone can't keep the connection safely.");
        }
        let help = "Sign in with the Google account used in Google Messages on this phone.";
        let read = |f: &browser::Fenetre| pick_cookies(f.cookies(HOST));
        let r = browser::await_it(PAGE, help, orders, e, read).await;
        let r = self.sign_up(r, "Signed in. A few more seconds: Google is running a check.", orders, e).await;
        lazarus_core::platform::keep_active(None);
        r
    }

    #[cfg(not(target_os = "android"))]
    async fn by_account(&self, program: &Path, orders: &mut Orders, e: &Emitter) -> Result<Result<Keys, End>, String> {
        let help = "Sign in in the window that just opened, with the Google account used in Google Messages on your phone. A page of technical text shows at the end: that's normal. Lazarus takes over within a minute, or as soon as you close that window.";
        let profile_info = self.file.with_file_name("google-navigateur");
        let read = |f: &browser::Fenetre| pick_cookies(f.cookies(&[".google.com", "messages.google.com"]).ok()?);
        let r = browser::await_it((program, profile_info, PAGE), help, orders, e, read).await;
        let rest_part = "Signed in. The window opens again for a few seconds for a check by Google: let it close by itself.";
        self.sign_up(r, rest_part, orders, e).await
    }

    /// Once signed in to the account: the proof Google asks for, then the confirmation on the phone.
    async fn sign_up(
        &self,
        connection: Result<Option<(CookieJar, browser::Fenetre)>, String>,
        rest_part: &str,
        orders: &mut Orders,
        e: &Emitter,
    ) -> Result<Result<Keys, End>, String> {
        let (mut cookies, mut window) = match connection {
            Ok(Some(x)) => x,
            Ok(None) => return Ok(Err(End::Disconnected)),
            Err(t) => return halt(&t),
        };
        e.state(ConnectionState::Elsewhere { help: rest_part.into() });
        let cancel = CancelToken::new();
        let check = follow_up(window.run_it(PAGE, HOST, SCRIPT), &cancel, orders, e).await;
        window.finish().await;
        let (mut settings_table, mut options) = (config(), AccountPairingOptions::default());
        match check {
            None => return Ok(Err(End::Disconnected)),
            Some(Ok((v, l))) => {
                // Google may have renewed them when the page opened again.
                cookies = pick_cookies(l).unwrap_or(cookies);
                match Proof::read(&v) {
                    Ok(p) => p.put_down(&mut settings_table, &mut options),
                    Err(x) => log::warn!("google messages: check: {x}"),
                }
            }
            Some(Err(x)) => log::warn!("google messages: check: {x}"),
        }
        // Not every account requires it: without it, we try anyway.
        let verified = options.attestation.is_some();
        e.state(ConnectionState::Elsewhere {
            help: if cfg!(target_os = "android") {
                "Google Messages is about to ask for a confirmation."
            } else {
                "Unlock your phone: Google Messages is about to ask for a confirmation there."
            }
            .into(),
        });
        let emoji = |p: &gmessages_proto::EmojiPrompt| {
            // On Android, keeps the link alive while the user is in Google Messages, and the emoji in sight.
            lazarus_core::platform::keep_active(Some(p.emoji));
            e.state(ConnectionState::Code {
                code: p.emoji.into(),
                help: if cfg!(target_os = "android") {
                    "Open Google Messages or its notification\nTap this same emoji; a notification from Lazarus reminds you of it"
                } else {
                    "On your phone, open Google Messages or its notification\nTap this same emoji"
                }
                .into(),
            })
        };
        let link_up = pair_with_google_account(settings_table, cookies, options, &cancel, emoji);
        let Some(r) = follow_up(link_up, &cancel, orders, e).await else { return Ok(Err(End::Disconnected)) };
        let s = match r {
            Ok(s) => s,
            Err(x) => {
                log::warn!("google messages: link: {x}");
                if !verified && matches!(&x, Error::Pairing(PairingError::BadCookies(_))) {
                    return halt("Google asks for a check that wasn't completed in the window. Start again, without closing it.");
                }
                return halt(&refusal(&x));
            }
        };
        let guard = self.cookies.keep(serde_json::to_string(&s.cookies).map_err(|x| x.to_string())?).await;
        if guard.is_err() || self.write(&s).is_err() {
            let _ = tokio::time::timeout(Duration::from_secs(10), gmessages_proto::unpair(config(), s)).await;
            return halt("The session couldn't be saved in the system keyring. Unlock it and start again.");
        }
        Ok(Ok(s))
    }

    #[cfg(not(target_os = "android"))]
    /// Shows QR codes until the phone scans one.
    async fn by_qr(&self, orders: &mut Orders, e: &Emitter) -> Result<Result<Keys, End>, String> {
        let cancel = CancelToken::new();
        let qr = |url: &str| {
            e.state(ConnectionState::Qr {
                content: url.into(),
                help: "Open Google Messages on your phone\nYour photo at the top right, then Device pairing\nTap “QR code scanner”".into(),
                other: String::new(),
            })
        };
        let Some(r) = follow_up(gmessages_proto::pair_with_qr(config(), &cancel, qr), &cancel, orders, e).await else {
            return Ok(Err(End::Disconnected));
        };
        match r {
            Ok(s) => {
                self.keep(&s);
                Ok(Ok(s))
            }
            Err(x) => {
                log::warn!("google messages: link: {x}");
                halt(&refusal(&x))
            }
        }
    }
}

fn refusal(x: &Error) -> String {
    let Error::Pairing(p) = x else { return "Google Messages can't be reached. Check the connection and start again.".into() };
    match p {
        PairingError::QrExpired => "The code has expired. Start again when the phone is ready.",
        PairingError::WrongEmoji => "That wasn't the right emoji. Start again.",
        PairingError::CancelledOnPhone => "The link was declined on the phone.",
        PairingError::TimedOut => "The phone didn't answer in time. Unlock it, open Google Messages and start again.",
        PairingError::NoPhone => {
            "No phone found on this account. In Google Messages, your photo, Device pairing: sign in with this same account, then start again."
        }
        // The detail (missing cookie, server code) contains nothing secret.
        PairingError::BadCookies(d) => return format!("Google didn't accept this connection. Start again. Detail: {d}"),
        PairingError::Phone(c) => return format!("The phone declined the link (code {}).", c.0),
        _ => "The phone declined the link. Start again.",
    }
    .into()
}

fn config() -> Config {
    Config::with_device_name("Lazarus")
}

impl Session for GoogleMessages {
    fn stored_one(&self) -> bool {
        self.file.exists()
    }

    fn erase(&self) {
        let _ = std::fs::remove_file(&self.file);
        self.cookies.forget();
    }

    async fn live(self: Arc<Self>, mut orders: Orders, e: Emitter) -> Result<End, String> {
        let lost = || End::Halt { reason_text: "The phone broke the link. Link it again.".into(), erased: true };
        let session = if self.stored_one() {
            match self.read_again().await? {
                Some(s) => s,
                None => return Ok(lost()),
            }
        } else {
            match self.link_to(&mut orders, &e).await? {
                Ok(s) => s,
                Err(end) => return Ok(end),
            }
        };
        e.state(ConnectionState::InProgress);
        let (client, evts) = match Client::connect(config(), session).await {
            Ok(x) => x,
            Err(x) if x.is_session_gone() => return Ok(lost()),
            Err(x) => return Err(readable(&x)),
        };
        let (sendings, to_send) = mpsc::unbounded_channel();
        let mut task_list = JoinSet::new(); // stopped with the session
        let gone_ones = GoneOnes::default();
        task_list.spawn(dispatch(client.clone(), e.clone(), gone_ones.clone(), to_send));
        let (pages, to_read) = mpsc::unbounded_channel();
        let mut v = Life {
            client,
            e,
            source: self.clone(),
            chats: HashMap::new(),
            reactions: HashMap::new(),
            gone_ones,
            sendings,
            pages,
            places: Arc::new(Semaphore::new(DOWNLOADS)),
            task_list,
            seen: false,
            elsewhere: false,
        };
        let r = v.loop_run(evts, to_read, &mut orders).await;
        v.task_list.shutdown().await;
        v.client.disconnect();
        r
    }
}

fn readable(x: &Error) -> String {
    match x {
        Error::Timeout => "The phone isn't answering. Check that it is on and connected.".into(),
        Error::PhoneRefused(_) => "The phone refused.".into(),
        Error::Network(_) | Error::Server { .. } | Error::Closed => "Google Messages can't be reached.".into(),
        _ => "Unexpected answer from Google Messages.".into(),
    }
}

/// What it takes to write in a conversation and name its members.
#[derive(Clone, Default)]
struct Tracking {
    mine: String,
    sim: Option<SimSelector>,
    names: HashMap<String, String>,
    attendees: Vec<Participant>,
    /// Person whose photo to show; none for a group.
    other: Option<String>,
    is_group: Option<String>,
    last: String,
    read_only: bool,
}

fn participant(p: &gmessages_proto::Participant) -> Participant {
    let number = if p.formatted_number.is_empty() { &p.number } else { &p.formatted_number };
    // Without an entry in the address book, the name is the number: don't write it twice.
    let name = p.display_name();
    let name = if name == number || name == p.number { "" } else { name };
    Participant { address: format!("{PERSON}{}", p.id), name: name.into(), handle_name: number.clone() }
}

impl Tracking {
    fn new(c: &Chat) -> Self {
        Self {
            mine: c.our_participant_id.clone(),
            sim: c.sim_selector(),
            names: c.participants.iter().filter(|p| !p.is_me).map(|p| (p.id.clone(), p.display_name().to_string())).collect(),
            attendees: c.participants.iter().filter(|p| !p.is_me && p.visible).map(participant).collect(),
            other: c.other_participant().filter(|_| !c.is_group).map(|p| p.id.clone()),
            is_group: c.group_avatar_url.clone(),
            last: c.latest_message_id.clone(),
            read_only: c.read_only,
        }
    }
}

/// Sendings in progress: temporary identifier given to the phone → local identifier.
type GoneOnes = Arc<Mutex<HashMap<String, String>>>;

fn lock_guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Sending {
    e: Emitter,
    conv: String,
    local: String,
    tracking: Tracking,
    text: String,
    media: Option<Media>,
    finished: bool,
}

impl Drop for Sending {
    fn drop(&mut self) {
        if !self.finished {
            failure(&self.e, self.conv.clone(), self.local.clone());
        }
    }
}

struct Life {
    client: Client,
    e: Emitter,
    source: Arc<GoogleMessages>,
    chats: HashMap<String, Tracking>,
    /// My reaction on a message: to withdraw it, it has to be named.
    reactions: HashMap<String, String>,
    gone_ones: GoneOnes,
    sendings: mpsc::UnboundedSender<Sending>,
    pages: mpsc::UnboundedSender<Page>,
    places: Arc<Semaphore>,
    task_list: JoinSet<()>,
    /// The conversations have been asked for.
    seen: bool,
    /// Another Google Messages page took over.
    elsewhere: bool,
}

enum Page {
    Chats(Vec<Chat>),
    Messages(Vec<Sms>),
}

/// What it takes to download an attachment again.
#[derive(Serialize, Deserialize)]
struct Reference {
    id: String,
    #[serde(rename = "cle")]
    key: Vec<u8>,
}

fn kind(m: &Piece) -> Option<MediaKind> {
    match m.mime_type() {
        "image/gif" => Some(MediaKind::Gif),
        t if t.starts_with("image/") => Some(MediaKind::Image),
        t if t.starts_with("video/") => Some(MediaKind::Video),
        t if t.starts_with("audio/") => Some(MediaKind::Audio),
        _ => None,
    }
}

fn media(m: &Piece) -> Option<Media> {
    let kind = kind(m)?;
    let (id, key) = match m.availability() {
        MediaAvailability::Full => (&m.media_id, &m.key),
        MediaAvailability::PreviewOnly if !matches!(kind, MediaKind::Video | MediaKind::Audio) => (&m.preview_id, &m.preview_key),
        _ => return None,
    };
    let reference = serde_json::to_string(&Reference { id: id.clone(), key: key.clone() }).ok()?;
    let side = |n: i64| u32::try_from(n).unwrap_or(0);
    let (width, height) = m.dimensions.map_or((0, 0), |d| (side(d.width), side(d.height)));
    Some(Media { kind, width, height, reference, file: None })
}

fn label(m: &Piece) -> &'static str {
    match m.mime_type() {
        t if t.starts_with("image/") => "[photo]",
        t if t.starts_with("video/") => "[video]",
        t if t.starts_with("audio/") => "[voice message]",
        "text/vcard" => "[contact]",
        _ => "[file]",
    }
}

fn state(m: &Sms) -> State {
    match m.status {
        s if s.is_not_sent() => State::Failure,
        s if s.is_read() => State::ReadIt,
        s if s.is_pending() => State::InProgress,
        _ => State::Sent,
    }
}

/// One message per attachment; the text goes with the first one.
fn convert(m: &Sms, author: &str) -> Vec<Message> {
    let mut text = [m.subject.clone().unwrap_or_default(), m.text()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
    let mut l = vec![];
    let mut push_out = |text: String, media: Option<Media>| {
        let id = if l.is_empty() { m.id.clone() } else { format!("{}#{}", m.id, l.len()) };
        l.push(Message {
            conv: ConvId::new(Network::GoogleMessages, m.conversation_id.clone()),
            id,
            author: author.into(),
            mine: m.is_ours(),
            text,
            date: m.timestamp.as_millis(),
            state: state(m),
            media,
        });
    };
    for (_, p) in m.media() {
        let t = std::mem::take(&mut text);
        match media(p) {
            Some(x) => push_out(t, Some(x)),
            None => push_out(format!("{} {t}", label(p)).trim_end().into(), None),
        }
    }
    if !text.is_empty() {
        push_out(text, None);
    } else if l.is_empty() && m.status.is_awaiting_download() {
        l.push(Message {
            conv: ConvId::new(Network::GoogleMessages, m.conversation_id.clone()),
            id: m.id.clone(),
            author: author.into(),
            mine: false,
            text: "[photo] to download on the phone".into(),
            date: m.timestamp.as_millis(),
            state: State::Sent,
            media: None,
        });
    }
    l
}

/// Totals by emoji, and mine.
fn reactions(m: &Sms, mine: &str) -> (Vec<(String, u32, bool)>, Option<String>) {
    let l: Vec<_> = m
        .reactions
        .iter()
        .filter(|g| !g.emoji.is_empty() && !g.participant_ids.is_empty())
        .map(|g| (g.emoji.clone(), g.participant_ids.len() as u32, !mine.is_empty() && g.participant_ids.iter().any(|p| p == mine)))
        .collect();
    let my_one = l.iter().find(|x| x.2).map(|x| x.0.clone());
    (l, my_one)
}

/// Name and type of a file to send, from its content.
fn format(o: &[u8]) -> Option<(&'static str, &'static str)> {
    Some(match o {
        [0xff, 0xd8, 0xff, ..] => ("photo.jpg", "image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => ("photo.png", "image/png"),
        [b'G', b'I', b'F', b'8', ..] => ("animation.gif", "image/gif"),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => ("video.mp4", "video/mp4"),
        [b'O', b'g', b'g', b'S', ..] => ("vocal.ogg", "audio/ogg"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => ("photo.webp", "image/webp"),
        _ => return None,
    })
}

/// One sending at a time, in the order they were typed.
async fn dispatch(client: Client, e: Emitter, gone_ones: GoneOnes, mut file: mpsc::UnboundedReceiver<Sending>) {
    while let Some(mut x) = file.recv().await {
        if let Err(t) = send(&client, &gone_ones, &x).await {
            e.emit(HubEvent::Notice(t));
        } else {
            // The rest (sent, delivered, read, failed) comes with the message itself.
            x.finished = true;
        }
    }
}

async fn send(client: &Client, gone_ones: &GoneOnes, x: &Sending) -> Result<(), String> {
    let mut m = OutgoingMessage {
        conversation_id: x.conv.clone(),
        sender_id: x.tracking.mine.clone(),
        sim: x.tracking.sim,
        text: x.text.clone(),
        ..Default::default()
    };
    if let Some(k) = &x.media {
        let lost = "File not found, message not sent.";
        let bytes = x.e.medias().read(k.file.as_deref().ok_or(lost)?).map_err(|_| lost)?;
        if bytes.len() > MAX_SENDING {
            return Err("The file is too big.".into());
        }
        let (name, mime) = format(&bytes).ok_or("This file format can't be sent by SMS.")?;
        // Gives a slow connection its chance (32 KiB/s).
        let delay = DELAY + Duration::from_secs(bytes.len() as u64 / (32 * 1024));
        let r = tokio::time::timeout(delay, client.upload_media(&bytes, name, mime)).await;
        m.media.push(r.map_err(|_| "Sending the file failed.")?.map_err(|x| readable(&x))?);
    }
    let temporary = uuid();
    m.tmp_id = Some(temporary.clone());
    // Before sending: the phone may announce the message before it has answered.
    lock_guard(gone_ones).insert(temporary.clone(), x.local.clone());
    let r = client.send_message(m).await;
    match r {
        Ok(o) if matches!(o.result, SendResult::Accepted) => Ok(()),
        // It is already announced: it has left, whatever the answer says.
        _ if !lock_guard(gone_ones).contains_key(&temporary) => Ok(()),
        Ok(_) => {
            lock_guard(gone_ones).remove(&temporary);
            Err("The phone couldn't send the message.".into())
        }
        // May still leave later: the phone's announcement will correct the failure shown.
        Err(x) => Err(readable(&x)),
    }
}

/// Identifier in the format the phone expects (UUID version 4).
fn uuid() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("system random generator");
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h: String = b.iter().map(|o| format!("{o:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

impl Life {
    async fn loop_run(
        &mut self,
        mut evts: mpsc::UnboundedReceiver<Event>,
        mut pages: mpsc::UnboundedReceiver<Page>,
        orders: &mut Orders,
    ) -> Result<End, String> {
        loop {
            tokio::select! {
                x = evts.recv() => match x {
                    None => return Err("Google Messages can't be reached.".into()),
                    Some(x) => if let Some(end) = self.hub_event(x) {
                        return Ok(end);
                    },
                },
                Some(p) = pages.recv() => match p {
                    Page::Chats(l) => self.inventory(l),
                    Page::Messages(l) => l.iter().for_each(|m| self.message(m, false)),
                },
                c = orders.recv() => match c {
                    None => return Err("app closed".into()),
                    Some(Command::Disconnect) => {
                        // Removes Lazarus from the paired devices; without a network, erasing locally is enough.
                        let _ = tokio::time::timeout(Duration::from_secs(10), self.client.unpair()).await;
                        return Ok(End::Disconnected);
                    }
                    Some(c) => self.command(c),
                },
                Some(_) = self.task_list.join_next(), if self.task_list.len() > 1 => {}
            }
        }
    }

    fn connected(&self) {
        self.e.state(ConnectionState::Connected { account: "Your phone's SMS and RCS".into() });
    }

    fn hub_event(&mut self, x: Event) -> Option<End> {
        match x {
            Event::Connected | Event::PhoneResponding => self.connected(),
            Event::Active => {
                self.elsewhere = false;
                self.connected();
                if !std::mem::replace(&mut self.seen, true) {
                    self.ask_chats();
                }
            }
            Event::ConversationUpdated(c) if c.is_deleted() => {}
            Event::ConversationUpdated(c) => self.chat(&c, false),
            Event::MessageUpserted { message, old } => self.message(&message, !old && now_ms() - message.timestamp.as_millis() < RECENT),
            Event::Alert(a) if a.is_browser_inactive() => {
                if a == Alert::BrowserInactive {
                    self.elsewhere = true;
                    self.e.state(ConnectionState::Offline("Google Messages is open in another browser.".into()));
                } else {
                    self.take_over();
                }
            }
            Event::PhoneNotResponding => {
                self.e.state(ConnectionState::Offline("The phone isn't answering. Check that it is on and connected.".into()));
            }
            Event::DefaultSmsApp(false) => {
                self.e.emit(HubEvent::Notice("Google Messages isn't the phone's default SMS app: nothing will arrive.".into()));
            }
            Event::SessionChanged(s) => self.source.keep(&s),
            Event::Disconnected { .. } => self.e.state(ConnectionState::Offline(String::new())),
            Event::LoggedOut(r) => {
                let reason_text = match r {
                    LogoutReason::Unpaired => "The phone broke the link. Link it again.",
                    _ => "Google closed this link. Link the phone again.",
                };
                return Some(End::Halt { reason_text: reason_text.into(), erased: true });
            }
            _ => {}
        }
        None
    }

    /// Takes over again from another Google Messages page.
    fn take_over(&mut self) {
        let c = self.client.clone();
        self.task_list.spawn(async move {
            let _ = tokio::time::timeout(DELAY, c.activate()).await;
        });
    }

    fn ask_chats(&mut self) {
        let (c, tx) = (self.client.clone(), self.pages.clone());
        self.task_list.spawn(async move {
            // The phone may be asleep: its first answer is sometimes late.
            for _ in 0..3 {
                match c.list_all_conversations(Folder::Inbox, 25, MAX_CHATS).await {
                    Ok(l) => {
                        let ids: Vec<_> = l.iter().take(LOADED_CHATS).map(|f| f.id.clone()).collect();
                        let _ = tx.send(Page::Chats(l));
                        for id in ids {
                            if let Ok(p) = c.list_messages(&id, MAX_HISTORY, None).await {
                                let _ = tx.send(Page::Messages(p.messages));
                            }
                        }
                        return;
                    }
                    Err(x) => log::warn!("google messages: conversation list: {x}"),
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
    }

    fn inventory(&mut self, l: Vec<Chat>) {
        for c in &l {
            self.chat(c, true);
        }
    }

    fn chat(&mut self, c: &Chat, inventory: bool) {
        if c.id.is_empty() {
            return;
        }
        let tracking = Tracking::new(c);
        let before = self.chats.insert(c.id.clone(), tracking.clone());
        // Archives, spam and bin: only if the conversation is already there.
        if c.folder() != Some(Folder::Inbox) {
            return;
        }
        let conv = Conversation {
            key: ConvId::new(Network::GoogleMessages, c.id.clone()),
            title: if c.name.is_empty() {
                c.other_participant().map(|p| p.display_name().to_string()).unwrap_or_default()
            } else {
                c.name.clone()
            },
            is_group: c.is_group,
            unread: 0,
            last: c.last_activity.as_millis(),
            preview: c.preview.as_ref().map(|p| p.text.clone()).unwrap_or_default(),
            avatar: None,
        };
        // The phone only says whether there is something unread. Live, Lazarus counts by itself.
        let unread = match (c.unread, inventory) {
            (false, _) => Some(0),
            (true, true) => Some(1),
            (true, false) => None,
        };
        self.e.emit(HubEvent::Conversation { conv, unread });
        if !tracking.attendees.is_empty() && before.is_none_or(|a| a.attendees != tracking.attendees) {
            self.e.emit(HubEvent::Participants { conv: c.id.clone(), list: tracking.attendees });
        }
    }

    fn message(&mut self, m: &Sms, is_new: bool) {
        if m.id.is_empty() || m.conversation_id.is_empty() || m.is_system_notice() {
            return;
        }
        let conv = m.conversation_id.clone();
        if m.is_deleted() {
            self.e.emit(HubEvent::Deleted { conv: Some(conv), id: m.id.clone() });
            return;
        }
        let f = self.chats.entry(conv.clone()).or_default();
        if !m.is_ours() {
            f.last = m.id.clone();
        }
        let (list, my_one) = reactions(m, &f.mine);
        match my_one {
            Some(x) => self.reactions.insert(m.id.clone(), x),
            None => self.reactions.remove(&m.id),
        };
        let local = m.tmp_id.as_ref().and_then(|t| lock_guard(&self.gone_ones).remove(t));
        if let Some(local) = local {
            self.e.emit(HubEvent::Receipt { conv, local, remote: Some(m.id.clone()), state: state(m) });
            return;
        }
        let author = m.sender.as_ref().map(|p| p.display_name().to_string()).filter(|n| !n.is_empty());
        let author = author.or_else(|| f.names.get(&m.sender_id).cloned()).unwrap_or_default();
        let author = if m.is_ours() { String::new() } else { author };
        if f.other.is_none() && !m.is_ours() {
            let address = format!("{PERSON}{}", m.sender_id);
            self.e.emit(HubEvent::Member { conv: conv.clone(), name: author.clone(), address });
        }
        for msg in convert(m, &author) {
            self.e.emit(HubEvent::Message { msg, is_new: is_new && !m.is_ours() });
        }
        if m.is_ours() {
            self.e.emit(HubEvent::Receipt { conv: conv.clone(), local: m.id.clone(), remote: None, state: state(m) });
        }
        self.e.emit(HubEvent::Reactions { conv, id: m.id.clone(), list });
    }

    fn command(&mut self, c: Command) {
        let (client, e) = (self.client.clone(), self.e.clone());
        if self.elsewhere && matches!(c, Command::Connect | Command::Send { .. } | Command::LoadHistory { .. }) {
            self.take_over();
        }
        match c {
            Command::Send { conv, text, local, media } => {
                let tracking = self.chats.get(&conv).cloned().unwrap_or_default();
                let silent = tracking.read_only || tracking.mine.is_empty();
                let x = Sending { e, conv, local, tracking, text, media, finished: false };
                if silent {
                    let t = if x.tracking.read_only {
                        "This conversation doesn't accept replies."
                    } else {
                        "The phone hasn't given this conversation yet. Try again in a moment."
                    };
                    self.e.emit(HubEvent::Notice(t.into()));
                    return;
                }
                let _ = self.sendings.send(x);
            }
            Command::LoadHistory { conv } => {
                let tx = self.pages.clone();
                self.task_list.spawn(async move {
                    if let Ok(p) = client.list_messages(&conv, MAX_HISTORY, None).await {
                        let _ = tx.send(Page::Messages(p.messages));
                    }
                });
            }
            Command::MarkRead { conv } => {
                let Some(id) = self.chats.get(&conv).map(|f| f.last.clone()).filter(|d| !d.is_empty()) else { return };
                self.task_list.spawn(async move {
                    let _ = client.mark_read(&conv, &id).await;
                });
            }
            Command::LoadMedia { conv, id, media } => {
                let places = self.places.clone();
                self.task_list.spawn(async move {
                    let _p = places.acquire_owned().await;
                    let r = async {
                        let k: Reference = serde_json::from_str(&media.reference).ok()?;
                        let mut d = client.download_media_stream(&k.id, &k.key).await.ok()?;
                        let mut o = vec![];
                        while let Some(b) = d.next_chunk().await.ok()? {
                            o.extend(b);
                            if o.len() > MAX {
                                return None;
                            }
                        }
                        Some(o)
                    };
                    match tokio::time::timeout(DELAY * 3, r).await {
                        Ok(Some(o)) => e.media_ready(conv, id, &o),
                        _ => e.emit(HubEvent::MediaFailed { conv, id }),
                    }
                });
            }
            Command::LoadFilm { conv, id, .. } => e.emit(HubEvent::MediaFailed { conv, id }),
            Command::LoadAvatar { conv } => {
                let (other, is_group) = match (conv.strip_prefix(PERSON), self.chats.get(&conv)) {
                    (Some(p), _) => (Some(p.to_string()), None),
                    (None, Some(f)) => (f.other.clone(), f.is_group.clone()),
                    (None, None) => return,
                };
                let places = self.places.clone();
                self.task_list.spawn(async move {
                    let _p = places.acquire_owned().await;
                    let image = match (other, is_group) {
                        (Some(p), _) => client.participant_thumbnails(&[p]).await.ok().map(|l| l.into_iter().next().map(|t| t.image)),
                        (None, Some(u)) => client.fetch_group_avatar(&u).await.ok().map(Some),
                        _ => Some(None),
                    };
                    match image {
                        Some(Some(o)) if !o.is_empty() => e.avatar(conv, &o),
                        Some(_) => e.emit(HubEvent::Avatar { conv, file: None }),
                        None => {}
                    }
                });
            }
            Command::ReactTo { conv, id, emoji } => {
                let former_one = self.reactions.get(&id).cloned();
                let sim = self.chats.get(&conv).and_then(|f| f.sim);
                let (op, x) = match (&former_one, emoji.is_empty()) {
                    (None, true) => return,
                    (Some(a), true) => (ReactionOp::Remove, a.clone()),
                    (Some(_), false) => (ReactionOp::Replace, emoji),
                    (None, false) => (ReactionOp::Add, emoji),
                };
                self.task_list.spawn(async move {
                    if let Err(r) = client.react(&id, &x, op, sim).await {
                        e.emit(HubEvent::Notice(format!("Reaction not sent. {}", readable(&r))));
                        e.emit(HubEvent::Reaction { conv, id, author: String::new(), emoji: former_one.unwrap_or_default() });
                    }
                });
            }
            Command::Delete { .. } => {
                e.emit(HubEvent::Notice("An SMS that was sent can't be taken back from the other person.".into()));
            }
            Command::Edit { .. } => e.emit(HubEvent::Notice("An SMS that was sent can't be edited.".into())),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gmessages_proto::{MediaFormat, MessagePart, MessageStatus, PartContent, ReactionGroup, Timestamp};

    fn sms(id: &str, status: MessageStatus, parts: Vec<PartContent>) -> Sms {
        Sms {
            id: id.into(),
            conversation_id: "7".into(),
            sender_id: "p1".into(),
            timestamp: Timestamp::now(),
            status,
            parts: parts.into_iter().map(|content| MessagePart { part_id: None, content }).collect(),
            ..Default::default()
        }
    }

    fn piece(mime: &str, id: &str) -> PartContent {
        PartContent::Media(Piece { format: MediaFormat::from_mime(mime), media_id: id.into(), key: vec![9; 32], ..Default::default() })
    }

    #[test]
    fn text_and_pieces() {
        let l = convert(&sms("m", MessageStatus::RECEIVED, vec![PartContent::Text("Hi".into())]), "Noor");
        assert_eq!((l.len(), l[0].text.as_str(), l[0].author.as_str(), l[0].mine), (1, "Hi", "Noor", false));

        let parts = vec![piece("image/jpeg", "a"), piece("image/gif", "b"), PartContent::Text("holidays".into())];
        let l = convert(&sms("m", MessageStatus::SENT, parts), "");
        let ids: Vec<_> = l.iter().map(|m| (m.id.as_str(), m.text.as_str(), m.media.as_ref().unwrap().kind)).collect();
        assert_eq!(ids, [("m", "holidays", MediaKind::Image), ("m#1", "", MediaKind::Gif)]);
        let k: Reference = serde_json::from_str(&l[1].media.as_ref().unwrap().reference).unwrap();
        assert_eq!((k.id.as_str(), k.key.len()), ("b", 32));

        let l = convert(&sms("m", MessageStatus::RECEIVED, vec![piece("audio/amr", "x")]), "Noor");
        assert_eq!((l[0].text.as_str(), l[0].media.as_ref().unwrap().kind), ("", MediaKind::Audio));
        assert_eq!(format(b"OggS\0"), Some(("vocal.ogg", "audio/ogg")));

        // Nothing to download, or a kind the app doesn't show: a label, never an empty message.
        let l = convert(&sms("m", MessageStatus::RECEIVED, vec![piece("image/png", ""), piece("audio/ogg", "")]), "Noor");
        assert_eq!(l.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["[photo]", "[voice message]"]);
        assert_eq!(convert(&sms("m", MessageStatus::WAITING_MANUAL_DOWNLOAD, vec![]), "Noor").len(), 1);
    }

    #[test]
    fn account_cookies() {
        let l = |names: &[&str]| names.iter().map(|n| (n.to_string(), "v".to_string())).collect::<Vec<_>>();
        let between = ["SID", "HSID", "SSID", "APISID", "SAPISID", "NID"];
        assert_eq!(pick_cookies(l(&between)), None, "without OSID, Google Messages doesn't know this account");
        let c = pick_cookies(l(&[&between[..], &["OSID"]].concat())).unwrap();
        assert!(c.len() == 6 && !c.contains_key("NID"), "nothing superfluous");
    }

    #[test]
    fn proof() {
        let v = |t: &str| serde_json::json!({ "botguard_token": t });
        let p = Proof::read(&v(r#"{"token":"t","salt":"s","user_agent":"Chrome"}"#)).unwrap();
        let (mut c, mut o) = (config(), AccountPairingOptions::default());
        p.put_down(&mut c, &mut o);
        assert_eq!((c.user_agent.as_str(), o.attestation.unwrap().snapshot.as_str()), ("Chrome", "t"));
        assert_eq!(Proof::read(&v(r#"{"error":"timed out"}"#)).err().as_deref(), Some("timed out"));
        assert!(Proof::read(&serde_json::Value::Null).is_err());
    }

    #[test]
    fn states() {
        for (s, expected) in [
            (MessageStatus::SENDING, State::InProgress),
            (MessageStatus::SENT, State::Sent),
            (MessageStatus::DELIVERED, State::Sent),
            (MessageStatus::READ, State::ReadIt),
            (MessageStatus::FAILED, State::Failure),
        ] {
            assert_eq!(state(&sms("m", s, vec![])), expected, "{s:?}");
        }
    }

    #[test]
    fn totals_of_the_reactions() {
        let mut m = sms("m", MessageStatus::RECEIVED, vec![]);
        let is_group = |e: &str, p: &[&str]| ReactionGroup {
            emoji: e.into(),
            participant_ids: p.iter().map(|x| x.to_string()).collect(),
            ..Default::default()
        };
        m.reactions = vec![is_group("👍", &["p1", "moi"]), is_group("😂", &["p1"]), is_group("😮", &[])];
        let (l, my_one) = reactions(&m, "moi");
        assert_eq!(l, [("👍".to_string(), 2, true), ("😂".to_string(), 1, false)]);
        assert_eq!(my_one.as_deref(), Some("👍"));
        assert_eq!(reactions(&m, "").1, None);
    }

    #[test]
    fn temporary_identifier() {
        let u = uuid();
        assert_eq!((u.len(), &u[14..15], u.matches('-').count()), (36, "4", 4));
        assert_ne!(u, uuid());
    }
}
