//! Instagram private messages through the website's interface, with the browser's session cookie. Undocumented
//! interface: it can change without warning, and the account can be suspended. Hence a slow pace, no insistent retries,
//! and a complete stop at the slightest request for a check.
mod access;
mod content;
mod graphql;
pub(crate) mod medias;

#[cfg(not(target_os = "android"))]
use crate::browser;
#[cfg(target_os = "android")]
use crate::browser_android;
use crate::web::{self, BROWSER, Canvas};
use access::Access;
use content::{Film, content, reactions};
use graphql::{Operation, Tokens};
use lazarus_core::connector::{Command, ConnectionState, Emitter, HubEvent, Prompt};
use lazarus_core::driver::{Answer, End, Orders, Session, ask_question, failure};
use lazarus_core::folders::write_private;
use lazarus_core::model::{ConvId, Conversation, Media, MediaKind, Message, Network, Participant, State};
use medias::{Downloader, Rate, identifier};
use reqwest::{Url, header, redirect};
use serde_json::Value;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::web::INSTAGRAM as SITE;
/// Where the site uploads the images to send.
const REPOSITORY: &str = "https://rupload.instagram.com";
/// Public identifier of the web application, the same for everyone.
const APP: &str = "936619743392459";
const MAX_ANSWER: usize = 8 * 1024 * 1024;
/// A conversation read again serves all its images that expired during this time.
const FRESHNESS: Duration = Duration::from_secs(600);
/// Pages read again at most to find an old image.
const MAX_PAGES: u8 = 3;
/// Failed pollings in a row before saying we are offline.
const MAX_MISSED: u8 = 3;
/// Codes with which the site refuses its own tokens, to be taken again from a fresh page.
const EXPIRED_TOKENS: [i64; 3] = [1357004, 1357005, 1357032];

pub struct Instagram {
    file: PathBuf,
    site: String,
    /// Average interval between two pollings.
    rhythm: Duration,
    /// Media addresses accepted.
    allowed: fn(&Url) -> bool,
}

/// Session stored by another device: does it have the expected shape?
pub fn readable_session(s: &str) -> bool {
    Access::read_again(s.as_bytes()).is_some()
}

impl Instagram {
    pub fn new(folder: &Path) -> Self {
        Self { file: folder.join("instagram.json"), site: SITE.into(), rhythm: Duration::from_secs(45), allowed: medias::allowed }
    }

    /// Which profile photo is stored for each conversation: what it takes to notice that it changed.
    fn photos(&self) -> PathBuf {
        self.file.with_file_name("instagram-photos.json")
    }
}

fn chance<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    let _ = getrandom::fill(&mut b);
    b
}

fn uuid() -> String {
    let h: String = chance::<16>().iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-4{}-a{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..])
}

/// Number of a sending, like the site: the time, then 22 random bits.
fn context() -> String {
    let hour = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    ((hour << 22 | u64::from_ne_bytes(chance()) & 0x3f_ffff) & (u64::MAX >> 1)).to_string()
}

fn account(cookie: &str) -> String {
    let n: String = cookie.chars().take_while(char::is_ascii_digit).collect();
    if cookie[n.len()..].starts_with(['%', ':']) { n } else { String::new() }
}

#[derive(Debug, PartialEq)]
enum Breakdown {
    Transient(String),
    /// Nothing was done: the same request will go through with new tokens.
    Tokens,
    /// Going on would make things worse: only the user can unblock it.
    Halt {
        reason_text: String,
        erased: bool,
    },
}

const REFUSED_TOKENS: &str = "Instagram refuses the tokens of its own website.";

impl From<Breakdown> for Result<End, String> {
    fn from(p: Breakdown) -> Self {
        match p {
            Breakdown::Transient(t) => Err(t),
            Breakdown::Tokens => Err(REFUSED_TOKENS.into()),
            Breakdown::Halt { reason_text, erased } => Ok(End::Halt { reason_text, erased }),
        }
    }
}

/// `spot`: where the redirect leads, if there is one.
fn judge(status: u16, spot: &str, body: &[u8]) -> Result<Value, Breakdown> {
    // Prefix the site puts before some answers, against their theft by another page.
    let v: Option<Value> = serde_json::from_slice(body.strip_prefix(b"for (;;);").unwrap_or(body)).ok();
    let field = |k: &str| v.as_ref().map(|v| text(&v[k])).unwrap_or_default();
    let errors: Vec<&Value> = v.iter().flat_map(|v| v["errors"].as_array().into_iter().flatten()).collect();
    let mut motif = format!("{} {} {spot}", field("message"), field("error_type"));
    errors.iter().for_each(|e| motif.extend([" ", &text(&e["message"])]));
    let codes: Vec<i64> = errors.iter().map(|e| text(&e["code"])).chain([field("error")]).filter_map(|c| c.parse().ok()).collect();
    let real_one = |k: &str| v.as_ref().is_some_and(|v| v[k] == true);
    if motif.contains("challenge") || motif.contains("checkpoint") || motif.contains("consent_required") {
        let reason_text = "Instagram asks for a check. Do it on instagram.com, then link the account.".into();
        return Err(Breakdown::Halt { reason_text, erased: false });
    }
    // 368 and 1390008: “temporarily blocked”.
    if motif.contains("feedback_required") || real_one("spam") || codes.iter().any(|c| [368, 1390008].contains(c)) {
        let reason_text = "Instagram has limited this account. Wait a few days before linking it.".into();
        return Err(Breakdown::Halt { reason_text, erased: false });
    }
    // Any other redirect leads to the sign-in page.
    if motif.contains("login_required")
        || real_one("require_login")
        || codes.contains(&1357001)
        || (300..400).contains(&status)
        || status == 401
    {
        let reason_text = "Instagram closed this session. Link the account with a new cookie.".into();
        return Err(Breakdown::Halt { reason_text, erased: true });
    }
    if codes.iter().any(|c| EXPIRED_TOKENS.contains(c)) {
        return Err(Breakdown::Tokens);
    }
    match (status, v) {
        (429, _) => Err(Breakdown::Transient("Instagram asks to slow down.".into())),
        _ if codes.contains(&1675004) => Err(Breakdown::Transient("Instagram asks to slow down.".into())),
        (200, Some(v)) => Ok(v),
        (200, _) => Err(Breakdown::Transient(UNEXPECTED.into())),
        (404, _) => {
            Err(Breakdown::Transient("Instagram refused the request (404): its website has changed, Lazarus needs an update.".into()))
        }
        (400..=499, _) => Err(Breakdown::Transient(format!("Instagram refused the request ({status})."))),
        _ => Err(Breakdown::Transient(format!("Instagram answered with an error ({status})."))),
    }
}

const UNEXPECTED: &str = "Unexpected answer from Instagram: its website may have changed.";

/// Instagram gives the same field sometimes as a number, sometimes as text.
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.len() < 64 && s.bytes().all(|b| b.is_ascii_digit())
}

fn mics(i: &Value) -> i64 {
    text(&i["timestamp"]).parse().unwrap_or(0)
}

/// Dates in microseconds.
fn date(v: &Value) -> i64 {
    text(v).parse::<i64>().unwrap_or(0) / 1000
}

struct Api {
    http: reqwest::Client,
    site: String,
    access: Access,
    tokens: Tokens,
    /// Identifier of this “tab”, drawn at random as the site does.
    device: String,
}

impl Api {
    /// Opens the session as a browser would, and returns the inbox.
    async fn open(site: &str, access: &Access) -> Result<(Self, Value), Breakdown> {
        let http = lazarus_core::net::client_builder()
            .user_agent(&access.agent)
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| Breakdown::Transient(e.to_string()))?;
        let tokens = Self::page(&http, site, access).await?;
        let device = uuid();
        let mut api = Self { http, site: site.into(), access: access.clone(), tokens, device };
        let b = api.mailbox().await?;
        Ok((api, b))
    }

    /// Page of the messaging: it carries the tokens every request must present. Opening it marks nothing as read.
    async fn page(http: &reqwest::Client, site: &str, access: &Access) -> Result<Tokens, Breakdown> {
        let r = http
            .get(format!("{site}/direct/inbox/"))
            .header(header::COOKIE, Self::cookies(access)?)
            .header(header::ACCEPT, "text/html,application/xhtml+xml")
            .header("sec-fetch-dest", "document")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-site", "none");
        let (status, spot, b) = Self::read(r).await?;
        if status != 200 {
            return judge(status, &spot, &b).and(Err(Breakdown::Transient(UNEXPECTED.into())));
        }
        Tokens::read(&String::from_utf8_lossy(&b)).ok_or_else(|| Breakdown::Transient(UNEXPECTED.into()))
    }

    fn cookies(access: &Access) -> Result<header::HeaderValue, Breakdown> {
        let mut c = header::HeaderValue::from_str(&access.header()).map_err(|_| Breakdown::Transient("Invalid cookie.".into()))?;
        c.set_sensitive(true);
        Ok(c)
    }

    /// Code, redirect address and body.
    async fn read(r: reqwest::RequestBuilder) -> Result<(u16, String, Vec<u8>), Breakdown> {
        // Without the original error: it contains the address.
        let cut = |_: reqwest::Error| Breakdown::Transient("Instagram can't be reached.".into());
        let mut r = r.send().await.map_err(cut)?;
        let spot = r.headers().get(header::LOCATION).and_then(|l| l.to_str().ok()).unwrap_or_default().to_string();
        let mut b = vec![];
        while let Some(c) = r.chunk().await.map_err(cut)? {
            if b.len() + c.len() > MAX_ANSWER {
                return Err(Breakdown::Transient("Instagram's answer is too big.".into()));
            }
            b.extend_from_slice(&c);
        }
        Ok((r.status().as_u16(), spot, b))
    }

    /// Returns the expected field of the answer. Expired tokens are renewed once. A single refused request doesn't
    /// prove that the session is closed: the messaging page decides, otherwise the cookie would be wrongly erased and
    /// the account would need linking again.
    async fn call(&mut self, o: &Operation, variables: &Value) -> Result<Value, Breakdown> {
        let mut r = self.attempt(o, variables).await;
        if r == Err(Breakdown::Tokens) {
            self.tokens = Self::page(&self.http, &self.site, &self.access).await?;
            r = self.attempt(o, variables).await;
        }
        self.confirm(o.name, r).await
    }

    async fn confirm<T>(&mut self, what_part: &str, r: Result<T, Breakdown>) -> Result<T, Breakdown> {
        match r {
            Err(Breakdown::Halt { reason_text, erased: true }) => match Self::page(&self.http, &self.site, &self.access).await {
                Ok(j) if !j.name.is_empty() => {
                    log::warn!("instagram: {what_part} refused, session still open");
                    self.tokens = j;
                    Err(Breakdown::Transient("Instagram refused a request, without closing the session.".into()))
                }
                Err(Breakdown::Transient(t)) if t != UNEXPECTED => Err(Breakdown::Transient(t)),
                Err(p @ Breakdown::Halt { .. }) => Err(p),
                _ => Err(Breakdown::Halt { reason_text, erased: true }),
            },
            r => r,
        }
    }

    /// Uploads an image or a video, as the site does before sending it, and returns its number. Nobody sees it yet.
    /// `wave`: curve of a voice message, as the site expects it.
    async fn drop_off(&mut self, bytes: Vec<u8>, kind: MediaKind, wave: &str) -> Result<String, Breakdown> {
        let mut r = self.repository(&bytes, kind, wave).await;
        if r == Err(Breakdown::Tokens) {
            self.tokens = Self::page(&self.http, &self.site, &self.access).await?;
            r = self.repository(&bytes, kind, wave).await;
        }
        self.confirm("file upload", r).await
    }

    async fn repository(&self, bytes: &[u8], kind: MediaKind, wave: &str) -> Result<String, Breakdown> {
        let (at_where, name, mime) = match kind {
            MediaKind::Audio => ("messenger_audio", "audio.wav", "audio/wav"),
            MediaKind::Video => ("messenger_video", "video.mp4", "video/mp4"),
            MediaKind::Gif => ("messenger_gif", "image.gif", "image/gif"),
            _ if bytes.starts_with(b"\x89PNG") => ("messenger_image", "image.png", "image/png"),
            _ => ("messenger_image", "image.jpg", "image/jpeg"),
        };
        let host = if self.site == SITE { REPOSITORY } else { &self.site };
        let mut u = Url::parse(&format!("{host}/{at_where}/{}", uuid())).map_err(|_| Breakdown::Transient(UNEXPECTED.into()))?;
        u.query_pairs_mut().extend_pairs(self.tokens.base());
        let (sort, value) = match kind {
            MediaKind::Audio => ("audio_type", "fb_voice_message"),
            MediaKind::Video => ("video_type", "FILE_ATTACHMENT"),
            _ => ("image_type", "FILE_ATTACHMENT"),
        };
        let mut r = self
            .http
            .post(u)
            .timeout(Duration::from_secs(if matches!(kind, MediaKind::Video | MediaKind::Audio) { 900 } else { 120 }))
            .header(header::COOKIE, Self::cookies(&self.access)?)
            .header(header::ORIGIN, SITE)
            .header(header::REFERER, format!("{SITE}/"))
            .header("x-entity-name", name)
            .header("x-entity-type", mime)
            .header("x-entity-length", bytes.len())
            .header("offset", "0")
            .header("ig-u-ds-user-id", self.access.account())
            .header(sort, value)
            .header("sec-fetch-dest", "empty")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-site", "same-site")
            .body(bytes.to_vec());
        if !wave.is_empty() {
            r = r.header("waveform_data", wave);
        }
        let (status, spot, b) = Self::read(r).await?;
        let v = judge(status, &spot, &b)?;
        let id = [&v["media_id_str"], &v["media_id"]].map(text).into_iter().find(|i| digits(i));
        id.ok_or_else(|| Breakdown::Transient(UNEXPECTED.into()))
    }

    async fn attempt(&self, o: &Operation, variables: &Value) -> Result<Value, Breakdown> {
        let r = self
            .http
            .post(format!("{}/api/graphql", self.site))
            .header(header::COOKIE, Self::cookies(&self.access)?)
            .header(header::ORIGIN, SITE)
            .header(header::REFERER, format!("{SITE}/direct/inbox/"))
            .header("x-ig-app-id", APP)
            .header("x-csrftoken", self.access.token())
            .header("x-fb-lsd", self.tokens.lsd())
            .header("x-fb-friendly-name", o.name)
            .header("sec-fetch-dest", "empty")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-site", "same-origin")
            .form(&self.tokens.shape(o, variables));
        let (status, spot, b) = Self::read(r).await?;
        let mut v = judge(status, &spot, &b)?;
        match v["data"][o.field].take() {
            Value::Null => {
                log::warn!("instagram: {} without an answer", o.name);
                Err(Breakdown::Transient(UNEXPECTED.into()))
            }
            x => Ok(x),
        }
    }

    /// Address of the video of a post, with the account's rights.
    async fn publication(&mut self, code: &str) -> Result<Option<String>, Breakdown> {
        let v = self.call(&graphql::PUBLICATION, &graphql::publication(code)).await?;
        let m = &v["items"][0];
        let l = m["carousel_media"].as_array().into_iter().flatten();
        Ok([m].into_iter().chain(l).find_map(|m| web::video(&m["video_versions"])))
    }

    async fn mailbox(&mut self) -> Result<Value, Breakdown> {
        let v = graphql::mailbox(&self.device);
        Ok(graphql::read_mailbox(&self.call(&graphql::MAILBOX, &v).await?))
    }

    /// A page of a conversation, without marking it as read; empty `cursor`: the most recent one.
    async fn chat(&mut self, conv: &str, cursor: &str) -> Result<Value, Breakdown> {
        let v = if cursor.is_empty() {
            self.call(&graphql::CHAT, &graphql::chat(conv)).await?
        } else {
            self.call(&graphql::REST_PART, &graphql::rest_part(conv, cursor)).await?
        };
        Ok(graphql::read_chat(&v["as_ig_direct_thread"]))
    }
}

#[cfg(target_os = "android")]
const PASTE_ANDROID: &str = "Another way: if Instagram is already linked on your PC, link your two devices in Settings. Or paste here the “sessionid” cookie of a browser that is signed in.";

const PASTE: &str = "Another way, in a browser signed in to instagram.com: press F12, Application or Storage tab, Cookies, then copy the value of “sessionid”. It gives access to the account: don't give it to anyone.";

impl Instagram {
    /// First connection: starts again as long as Instagram refuses, saying why.
    async fn go_in(&self, orders: &mut Orders, e: &Emitter) -> Result<Result<(Api, Value), End>, String> {
        let mut trouble = String::new();
        loop {
            #[cfg(not(target_os = "android"))]
            let program = browser::find_it();
            #[cfg(target_os = "android")]
            let program = lazarus_core::platform::web_page().map(|_| ());
            let d =
                Prompt { title: "Signing in to Instagram".into(), help: PASTE.into(), secret: true, browser: program.is_some(), trouble };
            #[cfg(target_os = "android")]
            let d = Prompt { help: PASTE_ANDROID.into(), ..d };
            let access = match (ask_question(orders, e, d).await, program) {
                (None, _) => return Ok(Err(End::Disconnected)),
                (Some(Answer::Text(t)), _) => {
                    Access::read(&t).ok_or("This isn't a “sessionid” cookie. It starts with digits, followed by %3A.".to_string())
                }
                (Some(Answer::Browser), Some(p)) => match self.by_browser(&p, orders, e).await {
                    Ok(None) => return Ok(Err(End::Disconnected)),
                    Ok(Some(a)) => Ok(a),
                    Err(t) => Err(t),
                },
                (Some(Answer::Browser), _) => Err("No compatible browser is installed.".into()),
            };
            trouble = match access {
                Err(t) => t,
                Ok(a) => match Api::open(&self.site, &a).await {
                    Ok(x) => return Ok(Ok(x)),
                    Err(Breakdown::Halt { reason_text, erased: false }) => return Ok(Err(End::Halt { reason_text, erased: false })),
                    Err(Breakdown::Halt { .. }) => {
                        "Instagram doesn't recognise this session: the cookie is incomplete, expired or already closed.".into()
                    }
                    Err(Breakdown::Transient(t)) => format!("The connection failed. {t}"),
                    Err(Breakdown::Tokens) => format!("The connection failed. {REFUSED_TOKENS}"),
                },
            };
        }
    }

    /// `None`: the user gives up.
    #[cfg(target_os = "android")]
    async fn by_browser(&self, _: &(), orders: &mut Orders, e: &Emitter) -> Result<Option<Access>, String> {
        let page = "https://www.instagram.com/accounts/login/";
        // The session is then used as from a computer, like one that is pasted: no browser name.
        let read = |f: &browser_android::Fenetre| Access::new(f.cookies("www.instagram.com"), None);
        let r = browser_android::await_it(page, "Sign in on Instagram's page.", orders, e, read).await?;
        // The page closes here, and its cookies are erased from the device.
        Ok(r.map(|(a, _)| a))
    }

    /// `None`: the user gives up.
    #[cfg(not(target_os = "android"))]
    async fn by_browser(&self, program: &Path, orders: &mut Orders, e: &Emitter) -> Result<Option<Access>, String> {
        const SITES: [&str; 3] = ["instagram.com", ".instagram.com", "www.instagram.com"];
        let page = "https://www.instagram.com/accounts/login/";
        let help = "Sign in in the window that just opened, on Instagram's website. Lazarus takes over within a minute. To go faster, close that window once you are signed in.";
        let profile_info = self.file.with_file_name("instagram-navigateur");
        browser::sign_in((program, profile_info, page), help, orders, e, |f| Access::new(f.cookies(&SITES).ok()?, f.agent())).await
    }
}

impl Session for Instagram {
    fn stored_one(&self) -> bool {
        self.file.exists()
    }

    fn erase(&self) {
        // No signing out on Instagram's side: it would also close the browser's session, which shares this cookie.
        let _ = std::fs::remove_file(&self.file);
        let _ = std::fs::remove_file(self.photos());
    }

    async fn live(self: Arc<Self>, mut orders: Orders, e: Emitter) -> Result<End, String> {
        let known = std::fs::read(&self.file).ok().and_then(|b| Access::read_again(&b));
        let (api, mailbox) = match known {
            Some(a) => match Api::open(&self.site, &a).await {
                Ok(x) => x,
                Err(p) => return p.into(),
            },
            None => match self.go_in(&mut orders, &e).await? {
                Ok(x) => x,
                Err(end) => return Ok(end),
            },
        };
        let b = serde_json::to_vec(&api.access).map_err(|x| x.to_string())?;
        write_private(&self.file, &b).map_err(|x| x.to_string())?;
        let mut v = Life::new(api, e, self.rhythm, Downloader::new(self.allowed)?, Canvas::new(&self.site)?, self.photos());
        v.apply_to(&mailbox, true);
        let name = v.api.tokens.name.clone();
        v.e.state(ConnectionState::Connected { account: if name.is_empty() { "Instagram".into() } else { name } });
        let end = v.loop_run(&mut orders).await;
        // Without an answer, the interface would wait for these images forever. The tasks stop with `v`.
        for (conv, id) in v.in_progress.drain() {
            v.e.emit(HubEvent::MediaFailed { conv, id });
        }
        end
    }
}

/// Who a finished download is for. The site sends WAV, with ten points per second to draw the curve.
fn voice_note(o: &[u8]) -> Option<(Vec<u8>, String)> {
    const POINTS: usize = 10;
    // Beyond that, the request headers would be too long: the curve is then coarser.
    const MAX_POINTS: usize = 600;
    let s = lazarus_voice::read(o).ok()?;
    let seconds = s.milliseconds() as f64 / 1000.0;
    let n = ((seconds * POINTS as f64) as usize).clamp(1, MAX_POINTS);
    let l: Vec<f64> = s.wave(n).into_iter().map(|x| (f64::from(x) * 100.0).round() / 100.0).collect();
    let sample_rate = (n as f64 / seconds.max(0.1)).round().max(1.0);
    Some((s.wav(), serde_json::json!({"amplitudes": l, "sampling_freq": sample_rate as u32}).to_string()))
}

enum Target {
    /// `film`: the video, and not the image.
    Message {
        conv: String,
        id: String,
        reference: String,
        read_twice: bool,
        film: bool,
    },
    Avatar {
        conv: String,
        image: String,
    },
}

/// Message seen during this session, as Instagram showed it last time.
struct Known {
    /// In microseconds, like Instagram.
    when: i64,
    text: String,
    /// `None`: only seen in the inbox, which doesn't give them.
    reactions: Option<Vec<(String, u32, bool)>>,
    edits: u64,
}

/// New addresses of a conversation read again.
struct ReadBack {
    when: Instant,
    addresses: HashMap<String, String>,
    /// Cursor of the next page, empty for the first; `None`: there are no more.
    rest_part: Option<String>,
    pages: u8,
}

struct Life {
    api: Api,
    e: Emitter,
    rhythm: Duration,
    seen_ones: HashSet<String>,
    /// Conversations unread according to Instagram.
    unread: HashSet<String>,
    /// Last message received in each conversation, for the read receipt.
    last_ones: HashMap<String, String>,
    /// Sendings that left without the answer giving their identifier: context → local identifier.
    gone_ones: HashMap<String, String>,
    tel: Downloader,
    canvas: Canvas,
    task_list: JoinSet<(Target, Result<Vec<u8>, Rate>)>,
    /// Few downloads at a time; profile photos go one by one.
    places: Arc<Semaphore>,
    avatar_spot: Arc<Semaphore>,
    /// Images of messages asked for and not returned yet.
    in_progress: HashSet<(String, String)>,
    read_back_ones: HashMap<String, ReadBack>,
    /// Current profile photo according to Instagram; `None`: there is none.
    photos: HashMap<String, Option<String>>,
    /// Image stored for each conversation, kept from one session to the next.
    rows: HashMap<String, String>,
    rows_file: PathBuf,
    /// Last image tried: a failure isn't retried at each polling.
    tried: HashMap<String, String>,
    /// Photos asked for before the conversation was known.
    wanted_ones: HashSet<String>,
    /// Conversation → message → last state seen: only changes are announced.
    known_ones: HashMap<String, HashMap<String, Known>>,
    /// Messages taken back: a late answer must not bring them back.
    withdrawn_ones: HashSet<String>,
    /// Doubts already cleared, so as not to read the conversation again endlessly.
    verified_ones: HashSet<String>,
    /// Conversations for which the inbox doesn't say everything (image, reaction, message missing or edited): to read
    /// again. True: what will be found there dates from before the connection.
    doubtful: HashMap<String, bool>,
    /// Failed second readings of each conversation: after a few, we no longer insist.
    missed: HashMap<String, u8>,
    /// Members already announced, by conversation.
    attendees: HashMap<String, Vec<Participant>>,
    /// How many photos and videos follow the first, by message.
    pieces: HashMap<String, usize>,
    /// Second identifier of conversations, which the read receipt asks for.
    igids: HashMap<String, String>,
    /// Date of the most recent message at connection: nothing earlier is news.
    departure: i64,
}

impl Life {
    fn new(api: Api, e: Emitter, rhythm: Duration, tel: Downloader, canvas: Canvas, rows_file: PathBuf) -> Self {
        let rows = std::fs::read(&rows_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self {
            api,
            e,
            rhythm,
            seen_ones: HashSet::new(),
            unread: HashSet::new(),
            last_ones: HashMap::new(),
            gone_ones: HashMap::new(),
            tel,
            canvas,
            task_list: JoinSet::new(),
            places: Arc::new(Semaphore::new(3)),
            avatar_spot: Arc::new(Semaphore::new(1)),
            in_progress: HashSet::new(),
            read_back_ones: HashMap::new(),
            photos: HashMap::new(),
            rows,
            rows_file,
            tried: HashMap::new(),
            wanted_ones: HashSet::new(),
            known_ones: HashMap::new(),
            withdrawn_ones: HashSet::new(),
            verified_ones: HashSet::new(),
            doubtful: HashMap::new(),
            missed: HashMap::new(),
            attendees: HashMap::new(),
            pieces: HashMap::new(),
            igids: HashMap::new(),
            departure: 0,
        }
    }

    /// ± 30%, so as not to poll every account at the same instant.
    fn upcoming(&self) -> Instant {
        Instant::now() + self.rhythm.mul_f32(0.7 + f32::from(chance::<1>()[0]) / 425.0)
    }

    async fn loop_run(&mut self, orders: &mut Orders) -> Result<End, String> {
        let mut upcoming = self.upcoming();
        let mut second_reading = Instant::now();
        let mut missed = 0;
        loop {
            let r = tokio::select! {
                // One conversation at a time, without bursts: 5 s in normal times.
                _ = tokio::time::sleep_until(second_reading), if !self.doubtful.is_empty() => {
                    let r = self.verify().await;
                    second_reading = Instant::now() + if r.is_ok() { self.rhythm / 9 } else { self.rhythm };
                    r
                }
                _ = tokio::time::sleep_until(upcoming) => {
                    upcoming = self.upcoming();
                    match self.api.mailbox().await {
                        Ok(b) => { missed = 0; self.apply_to(&b, false); Ok(()) }
                        Err(Breakdown::Transient(t)) => {
                            missed += 1;
                            if missed >= MAX_MISSED {
                                return Err(t);
                            }
                            Err(Breakdown::Transient(t))
                        }
                        Err(p) => Err(p),
                    }
                }
                Some(t) = self.task_list.join_next(), if !self.task_list.is_empty() => match t {
                    Ok((target, res)) => self.downloaded(target, res).await,
                    Err(_) => Ok(()),
                },
                c = orders.recv() => match c {
                    None => return Err("app closed".into()),
                    Some(Command::Disconnect) => return Ok(End::Disconnected),
                    Some(Command::Send { conv, local, media: Some(m), .. }) => self.send_image(conv, local, m).await,
                    Some(Command::Send { conv, text, local, media: None }) => self.send(conv, text, local).await,
                    Some(Command::LoadMedia { conv, id, media }) => {
                        if self.in_progress.insert((conv.clone(), id.clone())) {
                            // A voice message has no still image: it is the thing we want.
                            let film = media.kind == MediaKind::Audio;
                            self.download_file(Target::Message { conv, id, reference: media.reference.clone(), read_twice: false, film }, media.reference);
                        }
                        Ok(())
                    }
                    Some(Command::LoadFilm { conv, id, media }) => {
                        if self.in_progress.insert((conv.clone(), id.clone())) {
                            self.download_file(Target::Message { conv, id, reference: media.reference.clone(), read_twice: false, film: true }, media.reference);
                        }
                        Ok(())
                    }
                    Some(Command::LoadAvatar { conv }) => { self.load_avatar(conv); Ok(()) }
                    Some(Command::MarkRead { conv }) => self.mark_read(&conv).await,
                    Some(Command::LoadHistory { conv }) if digits(&conv) => {
                        self.read_chat(&conv, true).await
                    }
                    Some(Command::Delete { .. }) => {
                        // The site only loads this query when it is about to use it: its number isn't known.
                        self.e.emit(HubEvent::Notice("Lazarus can no longer delete a message on Instagram. Nothing has changed.".into()));
                        Ok(())
                    }
                    Some(Command::ReactTo { conv, id, emoji }) => self.react_to(conv, id, emoji).await,
                    Some(Command::Edit { .. }) => {
                        self.e.emit(HubEvent::Notice("Lazarus can't edit an Instagram message yet. Nothing has changed.".into()));
                        Ok(())
                    }
                    Some(_) => Ok(()),
                }
            };
            match r {
                Ok(()) => {}
                // A failed request doesn't cut the session: only failed pollings in a row say that we are offline.
                Err(Breakdown::Transient(t)) => log::warn!("instagram: {t}"),
                Err(p) => return p.into(),
            }
        }
    }

    async fn read_chat(&mut self, conv: &str, story_text: bool) -> Result<(), Breakdown> {
        self.doubtful.remove(conv);
        let f = self.api.chat(conv, "").await?;
        self.chat(&f, &text(&f["viewer_id"]), story_text, true);
        Ok(())
    }

    /// Reads again a conversation for which the inbox doesn't say everything.
    async fn verify(&mut self) -> Result<(), Breakdown> {
        let Some((conv, story_text)) = self.doubtful.iter().next().map(|(c, h)| (c.clone(), *h)) else { return Ok(()) };
        let r = self.read_chat(&conv, story_text).await;
        if r.is_ok() {
            self.missed.remove(&conv);
        } else {
            let n = self.missed.entry(conv.clone()).or_default();
            *n += 1;
            if *n < MAX_MISSED {
                self.doubtful.insert(conv, story_text);
            }
        }
        r
    }

    fn withdraw(&mut self, conv: &str, id: String) {
        if let Some(l) = self.known_ones.get_mut(conv) {
            l.remove(&id);
        }
        self.withdrawn_ones.insert(id.clone());
        for n in 1..=self.pieces.remove(&id).unwrap_or(0) {
            self.e.emit(HubEvent::Deleted { conv: Some(conv.into()), id: content::piece_id(&id, n) });
        }
        self.e.emit(HubEvent::Deleted { conv: Some(conv.into()), id });
    }

    /// The interface has already shown the reaction: on failure, we put back what Instagram shows.
    async fn react_to(&mut self, conv: String, mut id: String, emoji: String) -> Result<(), Breakdown> {
        // Instagram only knows the whole message: the reaction goes on its first image.
        let whole_number = content::id_message(&id).to_string();
        if whole_number != id {
            let placed = |id: String, emoji: String| HubEvent::Reaction { conv: conv.clone(), id, author: String::new(), emoji };
            self.e.emit(placed(id, String::new()));
            self.e.emit(placed(whole_number.clone(), emoji.clone()));
            id = whole_number;
        }
        let all_known = self.known_ones.get(&conv).and_then(|l| l.get(&id)).and_then(|c| c.reactions.clone());
        let my_one = all_known.iter().flatten().find(|r| r.2).map(|r| r.0.clone());
        let r = if !digits(&conv) || id.starts_with("local:") {
            Err(Breakdown::Transient("This message has no identifier at Instagram yet.".into()))
        } else if emoji.is_empty() {
            // Withdrawing requires naming the emoji that was placed.
            match &my_one {
                Some(m) => self.api.call(&graphql::REACTION, &graphql::reaction(&conv, &id, m, true)).await,
                None => Err(Breakdown::Transient("Open the conversation again, then retry.".into())),
            }
        } else {
            self.api.call(&graphql::REACTION, &graphql::reaction(&conv, &id, &emoji, false)).await
        };
        let r = match r {
            Ok(v) if v["success"] == true => Ok(()),
            Ok(_) => Err(Breakdown::Transient("Instagram refused it.".into())),
            Err(p) => Err(p),
        };
        let Err(p) = r else {
            // A person only has one reaction per message: the new one replaces mine.
            if let Some(l) = self.known_ones.get_mut(&conv).and_then(|l| l.get_mut(&id)).and_then(|c| c.reactions.as_mut()) {
                if let Some(x) = l.iter_mut().find(|x| x.2) {
                    (x.1, x.2) = (x.1.saturating_sub(1), false);
                }
                l.retain(|x| x.1 > 0);
                match l.iter_mut().find(|x| x.0 == emoji) {
                    _ if emoji.is_empty() => {}
                    Some(x) => (x.1, x.2) = (x.1 + 1, true),
                    None => l.push((emoji, 1, true)),
                }
            }
            return Ok(());
        };
        if let Breakdown::Transient(t) = &p {
            self.e.emit(HubEvent::Notice(format!("Reaction not sent. {t}")));
        }
        self.e.emit(HubEvent::Reaction { conv: conv.clone(), id: id.clone(), author: String::new(), emoji: String::new() });
        if let Some(list) = all_known {
            self.e.emit(HubEvent::Reactions { conv, id, list });
        }
        Err(p)
    }

    /// Reactions and edits: only announces what has changed since last time. The inbox doesn't give them: it can only
    /// point out a different text.
    fn follow_up(&mut self, conv: &str, id: String, i: &Value, mine: &str, story_text: bool, page: bool) {
        let Some((text_received, _)) = content(i) else { return };
        let edits = text(&i["edit_count"]).parse().unwrap_or(0);
        let known = self.known_ones.entry(conv.into()).or_default().entry(id.clone());
        if !page {
            match known {
                Entry::Vacant(v) => drop(v.insert(Known { when: mics(i), text: text_received, reactions: None, edits })),
                Entry::Occupied(o) if o.get().text != text_received && self.verified_ones.insert(format!("{id} {text_received}")) => {
                    self.doubtful.entry(conv.into()).or_insert(story_text);
                }
                Entry::Occupied(_) => {}
            }
            return;
        }
        let brand_new = Known { when: mics(i), text: text_received.clone(), reactions: Some(reactions(i, mine)), edits };
        let (before, already) = match known {
            Entry::Occupied(mut o) => (Some(o.insert(brand_new)), o.into_mut()),
            Entry::Vacant(v) => (None, v.insert(brand_new)),
        };
        // First time in this session: the database may have kept an old state, even if there is no reaction left.
        if before.as_ref().is_none_or(|a| a.reactions != already.reactions) {
            let list = already.reactions.clone().unwrap_or_default();
            self.e.emit(HubEvent::Reactions { conv: conv.into(), id: id.clone(), list });
        }
        if edits > before.map_or(0, |a| a.edits) && i["item_type"] == "text" {
            self.e.emit(HubEvent::Edited { conv: conv.into(), id, text: text_received });
        }
    }

    /// A known message missing *between* two messages that are present has been taken back. At the edge of a page,
    /// nothing can be said.
    /// `page`: conversation read again for good. The inbox only raises a doubt.
    fn absences(&mut self, conv: &str, items: &[&Value], page: bool) {
        let dates: Vec<i64> = items.iter().map(|i| mics(i)).collect();
        let attendees: HashSet<String> = items.iter().map(|i| text(&i["item_id"])).collect();
        let (Some(&recent), Some(&former)) = (dates.first(), dates.last()) else { return };
        // Page out of order or incomplete: no conclusion.
        if former <= 0 || attendees.contains("") || !dates.is_sorted_by(|a, b| a >= b) {
            return;
        }
        let missing = |(id, c): (&String, &Known)| (former < c.when && c.when < recent && !attendees.contains(id)).then(|| id.clone());
        let absentees: Vec<String> = self.known_ones.get(conv).into_iter().flatten().filter_map(missing).collect();
        for id in absentees {
            if page {
                self.withdraw(conv, id);
            // Marked separately: an image has already been checked once, when it arrived.
            } else if self.verified_ones.insert(format!("{id} absent")) {
                self.doubtful.entry(conv.into()).or_insert(false);
            }
        }
    }

    /// `reference`: address of an image, or reference of a media.
    fn download_file(&mut self, target: Target, reference: String) {
        let (film, canvas) = (matches!(target, Target::Message { film: true, .. }), self.canvas.clone());
        let (tel, avatar) = (self.tel.clone(), matches!(target, Target::Avatar { .. }));
        let places = if avatar { self.avatar_spot.clone() } else { self.places.clone() };
        self.task_list.spawn(async move {
            let _place = places.acquire_owned().await;
            let res = match content::film(&reference).filter(|_| film) {
                None if !film => tel.read(content::still(&reference)).await,
                Some(Film::Address(a)) => tel.film(&a).await,
                // Without the account first: the page of a public post is enough.
                Some(Film::Publication(c)) => match canvas.publication(&c).await {
                    Some(a) => tel.film(&a).await,
                    None => Err(Rate::Expired),
                },
                // Message stored before Lazarus could play videos: reading it again will tell where it is.
                None => Err(Rate::Expired),
            };
            if avatar {
                // Slot kept for a moment: a long list doesn't leave in a burst.
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            (target, res)
        });
    }

    async fn downloaded(&mut self, target: Target, res: Result<Vec<u8>, Rate>) -> Result<(), Breakdown> {
        match (target, res) {
            (Target::Message { conv, id, .. }, Ok(b)) => {
                self.in_progress.remove(&(conv.clone(), id.clone()));
                self.e.media_ready(conv, id, &b);
            }
            (Target::Message { conv, id, reference, read_twice: false, film }, Err(Rate::Expired)) => {
                match self.read_again(&conv, &id).await {
                    // Private post: only the session has access to it.
                    Ok(Some(n))
                        if film
                            && n == reference
                            && let Some(Film::Publication(c)) = content::film(&n) =>
                    {
                        match self.api.publication(&c).await {
                            Ok(Some(a)) => {
                                let n = format!("{}\n{a}", content::still(&n));
                                self.download_file(Target::Message { conv, id, reference: n.clone(), read_twice: true, film }, n);
                            }
                            r => {
                                self.media_failed(conv, id);
                                r?;
                            }
                        }
                    }
                    Ok(Some(n)) if n != reference => {
                        // Through its public page first, here too.
                        let read_twice = !matches!(content::film(&n), Some(Film::Publication(_)) if film);
                        self.download_file(Target::Message { conv, id, reference: n.clone(), read_twice, film }, n);
                    }
                    r => {
                        self.media_failed(conv, id);
                        r?;
                    }
                }
            }
            (Target::Message { conv, id, .. }, Err(_)) => self.media_failed(conv, id),
            (Target::Avatar { conv, image }, Ok(b)) => {
                self.e.avatar(conv.clone(), &b);
                self.rows.insert(conv, image);
                self.keep_rows();
            }
            // A failure doesn't erase a photo already stored.
            (Target::Avatar { conv, .. }, Err(_)) if self.rows.contains_key(&conv) => {}
            (Target::Avatar { conv, .. }, Err(_)) => self.e.emit(HubEvent::Avatar { conv, file: None }),
        }
        Ok(())
    }

    fn media_failed(&mut self, conv: String, id: String) {
        self.in_progress.remove(&(conv.clone(), id.clone()));
        self.e.emit(HubEvent::MediaFailed { conv, id });
    }

    /// New address of an image, by reading the conversation again page by page, without marking it as read.
    async fn read_again(&mut self, conv: &str, id: &str) -> Result<Option<String>, Breakdown> {
        if !digits(conv) {
            return Ok(None);
        }
        if self.read_back_ones.get(conv).is_none_or(|r| r.when.elapsed() > FRESHNESS) {
            let brand_new_one = ReadBack { when: Instant::now(), addresses: HashMap::new(), rest_part: Some(String::new()), pages: 0 };
            self.read_back_ones.insert(conv.into(), brand_new_one);
        }
        let Some(r) = self.read_back_ones.get_mut(conv) else { return Ok(None) };
        loop {
            if let Some(a) = r.addresses.get(id) {
                return Ok(Some(a.clone()));
            }
            let Some(c) = r.rest_part.take().filter(|_| r.pages < MAX_PAGES) else { return Ok(None) };
            let f = match self.api.chat(conv, &c).await {
                Ok(f) => f,
                Err(p) => {
                    // Page to resume from at the next attempt.
                    r.rest_part = Some(c);
                    return Err(p);
                }
            };
            for i in f["items"].as_array().into_iter().flatten() {
                if let Some((_, Some(m))) = content(i) {
                    r.addresses.insert(text(&i["item_id"]), m.reference);
                }
                for (n, (_, m)) in content::rest_part(i).into_iter().enumerate() {
                    if let Some(m) = m {
                        r.addresses.insert(content::piece_id(&text(&i["item_id"]), n + 1), m.reference);
                    }
                }
            }
            r.rest_part = Some(text(&f["oldest_cursor"])).filter(|c| f["has_older"] == true && !c.is_empty() && c.len() < 500);
            r.pages += 1;
        }
    }

    fn load_avatar(&mut self, conv: String) {
        match self.photos.get(&conv).cloned() {
            None => drop(self.wanted_ones.insert(conv)),
            Some(None) => {
                if self.rows.remove(&conv).is_some() {
                    self.keep_rows();
                }
                self.e.emit(HubEvent::Avatar { conv, file: None });
            }
            Some(Some(address)) => {
                let image = identifier(&address).unwrap_or_default();
                self.tried.insert(conv.clone(), image.clone());
                self.download_file(Target::Avatar { conv, image }, address);
            }
        }
    }

    /// Profile photo seen in the chat: only download it if we are waiting for it, or if the stored image has changed.
    fn see_photo(&mut self, conv: &str, address: Option<String>) {
        // Field missing, and not photo removed: erase nothing.
        if address.as_deref() == Some("") && self.rows.contains_key(conv) {
            return;
        }
        let image = address.as_deref().and_then(identifier);
        let row_line = self.rows.get(conv);
        let change = row_line.is_some() && row_line != image.as_ref() && (image.is_none() || self.tried.get(conv) != image.as_ref());
        self.photos.insert(conv.into(), address.filter(|_| image.is_some()));
        if self.wanted_ones.remove(conv) || change {
            self.load_avatar(conv.into());
        }
    }

    fn keep_rows(&self) {
        let r = serde_json::to_vec(&self.rows).map_err(std::io::Error::other).and_then(|b| write_private(&self.rows_file, &b));
        if let Err(e) = r {
            log::warn!("instagram: profile photos: {e}");
        }
    }

    /// The site first uploads the image, then sends it by its number. There is no caption: `Hub` sends it separately.
    async fn send_image(&mut self, conv: String, local: String, m: Media) -> Result<(), Breakdown> {
        let mut bytes = m.file.as_deref().and_then(|f| self.e.medias().read(f).ok());
        let mut wave = String::new();
        if m.kind == MediaKind::Audio {
            let o = bytes.take().unwrap_or_default();
            if let Some((o, c)) = tokio::task::spawn_blocking(move || voice_note(&o)).await.ok().flatten() {
                (bytes, wave) = (Some(o), c);
            }
        }
        // A WebP animation would pass for a video.
        let fits = |o: &Vec<u8>| match m.kind {
            MediaKind::Gif => o.starts_with(b"GIF8"),
            MediaKind::Video => o.get(4..8) == Some(b"ftyp"),
            _ => true,
        };
        let Some(bytes) = bytes.filter(fits) else {
            failure(&self.e, conv, local);
            self.e.emit(HubEvent::Notice("File not sent: Instagram only accepts photos, MP4 videos, real GIFs and voice messages.".into()));
            return Ok(());
        };
        if !digits(&conv) {
            failure(&self.e, conv, local);
            return Ok(());
        }
        let context = context();
        let r = match self.api.drop_off(bytes, m.kind, &wave).await {
            Ok(file) => self.api.call(&graphql::IMAGE, &graphql::image_sending(&conv, &file, &context)).await,
            Err(p) => Err(p),
        };
        self.conclude(conv, local, context, r)
    }

    async fn send(&mut self, conv: String, t: String, local: String) -> Result<(), Breakdown> {
        if !digits(&conv) {
            failure(&self.e, conv, local);
            return Ok(());
        }
        let context = context();
        let r = self.api.call(&graphql::SENDING, &graphql::sending(&conv, &t, &context)).await;
        self.conclude(conv, local, context, r)
    }

    /// Announces what became of a sending.
    fn conclude(&mut self, conv: String, local: String, context: String, r: Result<Value, Breakdown>) -> Result<(), Breakdown> {
        match r {
            Ok(v) => {
                let id = text(&v["message_id"]);
                let remote = (!id.is_empty()).then_some(id);
                match &remote {
                    Some(id) => drop(self.seen_ones.insert(id.clone())),
                    None => drop(self.gone_ones.insert(context, local.clone())),
                }
                self.e.emit(HubEvent::Receipt { conv, local, remote, state: State::Sent });
                Ok(())
            }
            Err(p) => {
                failure(&self.e, conv, local);
                if let Breakdown::Transient(t) = &p {
                    self.e.emit(HubEvent::Notice(format!("Message not sent. {t}")));
                }
                Err(p)
            }
        }
    }

    async fn mark_read(&mut self, conv: &str) -> Result<(), Breakdown> {
        let (Some(id), Some(igid)) = (self.last_ones.get(conv), self.igids.get(conv)) else { return Ok(()) };
        if !self.unread.remove(conv) {
            return Ok(()); // already read: no useless call
        }
        match self.api.call(&graphql::READ_IT, &graphql::read_it(igid, id)).await {
            Err(Breakdown::Transient(_)) => Ok(()), // a lost receipt isn't worth a cutoff
            r => r.map(drop),
        }
    }

    fn apply_to(&mut self, v: &Value, beginning: bool) {
        let chats = v["inbox"]["threads"].as_array().into_iter().flatten();
        if beginning {
            self.departure = chats.clone().flat_map(|f| f["items"].as_array().into_iter().flatten()).map(mics).max().unwrap_or(0);
        }
        for f in chats {
            self.chat(f, &text(&f["viewer_id"]), beginning, false);
        }
    }

    /// `story_text`: messages already old, without a notification. `page`: the conversation itself, and not the inbox.
    fn chat(&mut self, f: &Value, mine: &str, story_text: bool, page: bool) {
        let conv = text(&f["thread_id"]);
        if !digits(&conv) {
            return;
        }
        let mine = if mine.is_empty() { self.api.access.account().to_string() } else { mine.to_string() };
        let people_list: HashMap<String, String> = f["users"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|u| (text(&u["pk"]), Some(text(&u["full_name"])).filter(|n| !n.is_empty()).unwrap_or(text(&u["username"]))))
            .collect();
        if digits(&text(&f["igid"])) {
            self.igids.insert(conv.clone(), text(&f["igid"]));
        }
        let is_group = f["is_group"] == true;
        let title = match people_list.values().next() {
            Some(n) if !is_group => n.clone(),
            _ => text(&f["thread_title"]),
        };
        let unread_one = text(&f["read_state"]).parse::<i64>().unwrap_or(0) > 0;
        let was = if unread_one { !self.unread.insert(conv.clone()) } else { self.unread.remove(&conv) };
        let c = Conversation {
            key: ConvId::new(Network::Instagram, &*conv),
            title,
            is_group,
            unread: 0,
            last: 0,
            preview: String::new(),
            avatar: None,
        };
        // Instagram says “unread” without a number: 1 at connection, then Lazarus counts by itself.
        let counter = (story_text && !was).then_some(u32::from(unread_one));
        self.e.emit(HubEvent::Conversation { conv: c, unread: counter });
        if !story_text && was && !unread_one {
            self.e.emit(HubEvent::ReadElsewhere { conv: conv.clone() });
        }

        let person = |u: &Value| {
            let (pk, handle_name) = (text(&u["pk"]), text(&u["username"]));
            Participant {
                address: format!("u/{pk}"),
                name: people_list.get(&pk).cloned().unwrap_or_default(),
                handle_name: if handle_name.is_empty() { handle_name } else { format!("@{handle_name}") },
            }
        };
        let list: Vec<Participant> = f["users"].as_array().into_iter().flatten().map(person).collect();
        if !list.is_empty() && self.attendees.get(&conv) != Some(&list) {
            self.attendees.insert(conv.clone(), list.clone());
            self.e.emit(HubEvent::Participants { conv: conv.clone(), list });
        }

        // A group sometimes has an image; one to one, it is the other person's photo.
        let photo = match &f["users"][0] {
            _ if is_group => content::image(&f["thread_image"], MediaKind::Image).map(|m| m.reference),
            u if u["has_anonymous_profile_picture"] == true => None,
            u => Some(text(&u["profile_pic_url"])),
        };
        self.see_photo(&conv, photo);
        for u in f["users"].as_array().into_iter().flatten().filter(|_| is_group) {
            let (pk, address) = (text(&u["pk"]), format!("u/{}", text(&u["pk"])));
            let Some(name) = people_list.get(&pk).cloned() else { continue };
            self.e.emit(HubEvent::Member { conv: conv.clone(), name, address: address.clone() });
            self.see_photo(&address, (u["has_anonymous_profile_picture"] != true).then(|| text(&u["profile_pic_url"])));
        }

        // Received from the most recent to the oldest.
        let items: Vec<&Value> = f["items"].as_array().into_iter().flatten().collect();
        if let Some(i) = items.iter().find(|i| text(&i["user_id"]) != mine) {
            self.last_ones.insert(conv.clone(), text(&i["item_id"]));
        }
        self.absences(&conv, &items, page);
        for i in items.iter().rev() {
            let id = text(&i["item_id"]);
            let author = text(&i["user_id"]);
            let from_me = author == mine;
            // The inbox only gives the texts, without the context that lets us recognise my own sendings.
            let incomplete = !page && (i["item_type"] != "text" || from_me && !self.gone_ones.is_empty());
            if incomplete && !self.seen_ones.contains(&id) {
                if self.verified_ones.insert(id) {
                    self.doubtful.entry(conv.clone()).or_insert(story_text);
                }
                continue;
            }
            if id.is_empty() || self.withdrawn_ones.contains(&id) || !self.seen_ones.insert(id.clone()) {
                continue;
            }
            let Some((t, media)) = content(i) else { continue };
            if let Some(local) = self.gone_ones.remove(&text(&i["client_context"])).filter(|_| from_me) {
                self.e.emit(HubEvent::Receipt { conv: conv.clone(), local, remote: Some(id), state: State::Sent });
                continue;
            }
            let msg = Message {
                conv: ConvId::new(Network::Instagram, &*conv),
                id,
                author: if from_me { String::new() } else { people_list.get(&author).cloned().unwrap_or_default() },
                mine: from_me,
                text: t,
                date: date(&i["timestamp"]),
                state: State::Sent,
                media,
            };
            let rest_part = content::rest_part(i);
            if !rest_part.is_empty() {
                self.pieces.insert(msg.id.clone(), rest_part.len());
            }
            let rest_part: Vec<Message> = rest_part
                .into_iter()
                .enumerate()
                .map(|(n, (text, media))| Message { id: content::piece_id(&msg.id, n + 1), text, media, ..msg.clone() })
                .collect();
            self.e.emit(HubEvent::Message { msg, is_new: !story_text && !from_me && mics(i) > self.departure });
            // A single message received: a single notification.
            for msg in rest_part {
                self.e.emit(HubEvent::Message { msg, is_new: false });
            }
        }
        // After the messages: a reaction only attaches to a message already stored.
        for i in items.iter().filter(|i| page || i["item_type"] == "text") {
            let id = text(&i["item_id"]);
            if !id.is_empty() && !self.withdrawn_ones.contains(&id) {
                self.follow_up(&conv, id, i, &mine, story_text, page);
            }
        }
        // Read by the other person, only one to one.
        if let (false, Some(other)) = (is_group, people_list.keys().next()) {
            let seen = date(&f["last_seen_at"][other]["timestamp"]);
            for i in items.iter().filter(|i| text(&i["user_id"]) == mine && date(&i["timestamp"]) <= seen) {
                let id = text(&i["item_id"]);
                let pieces = self.pieces.get(&id).copied().unwrap_or(0);
                for local in (1..=pieces).map(|n| content::piece_id(&id, n)).chain([id.clone()]) {
                    self.e.emit(HubEvent::Receipt { conv: conv.clone(), local, remote: None, state: State::ReadIt });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lazarus_core::base::Base;
    use lazarus_core::driver::Driver;
    use lazarus_core::hub::{Hub, PollResult};
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const COOKIE: &str = "1000%3AAbCdEfGhIjKlMn%3A12%3AAYxyz";

    #[test]
    fn answers_judged() {
        let halt = |s, spot: &str, v: Value| match judge(s, spot, v.to_string().as_bytes()) {
            Err(Breakdown::Halt { erased, .. }) => Some(erased),
            _ => None,
        };
        assert_eq!(halt(400, "", json!({"message": "challenge_required"})), Some(false));
        assert_eq!(halt(400, "", json!({"message": "checkpoint_required", "status": "fail"})), Some(false));
        assert_eq!(halt(302, "https://www.instagram.com/challenge/?next=/direct/", json!(null)), Some(false));
        assert_eq!(halt(400, "", json!({"message": "feedback_required", "spam": true})), Some(false));
        assert_eq!(halt(200, "", json!({"errors": [{"message": "x", "code": 368}]})), Some(false));
        assert_eq!(halt(403, "", json!({"message": "login_required"})), Some(true));
        assert_eq!(halt(302, "https://www.instagram.com/accounts/login/", json!(null)), Some(true));
        assert_eq!(halt(200, "", json!({"error": 1357001})), Some(true));
        assert_eq!(judge(200, "", br#"for (;;);{"error":1357004}"#), Err(Breakdown::Tokens));
        assert!(matches!(judge(429, "", b""), Err(Breakdown::Transient(_))));
        assert!(matches!(judge(200, "", b"<html>"), Err(Breakdown::Transient(_))));
        assert!(judge(200, "", br#"{"data":{}}"#).is_ok());
    }

    /// State of the fake site, which the test moves along.
    #[derive(Default)]
    struct Site {
        is_group: bool,
        items: Vec<Value>,
        blocked: bool,
        /// Requests that the site sends to the sign-in page, and requests without a useful answer.
        sent_back: Vec<&'static str>,
        empty_ones: Vec<&'static str>,
        /// The messaging page also sends to the sign-in page.
        closed: bool,
        /// Name of the profile photo's file; empty: the person has none.
        photo: String,
        /// Images served; any other address has “expired”.
        images: Vec<String>,
        /// The inbox forgets this message, which the conversation still shows.
        cache: String,
        /// Tokens of the current page; the previous ones are refused.
        token: u32,
        /// Address asked for, or name of the query and its variables.
        views: Vec<String>,
    }

    /// Fake site: one conversation. The images are served by the same server, under `/img/`.
    async fn site(state: Arc<Mutex<Site>>) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let here = url.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let (mut b, mut t) = (vec![], [0u8; 4096]);
                let req = loop {
                    let n = s.read(&mut t).await.unwrap();
                    b.extend_from_slice(&t[..n]);
                    let r = String::from_utf8_lossy(&b).to_string();
                    let Some((head_part, body)) = r.split_once("\r\n\r\n") else { continue };
                    let long =
                        head_part.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(|n| n.parse().unwrap()));
                    if n == 0 || body.len() >= long.unwrap_or(0) {
                        break r;
                    }
                };
                let (code, v) = {
                    let mut e = state.lock().unwrap();
                    let address = req.split(' ').nth(1).unwrap().to_string();
                    if address.starts_with("/reel/") || address.starts_with("/film/") {
                        assert!(!req.to_lowercase().contains("cookie") && !req.contains(COOKIE), "{req}");
                        e.views.push(address.clone());
                        match address.as_str() {
                            "/reel/PUBLIC01/" => {
                                let v = json!([{"url": format!("{here}/film/public")}]);
                                (200, format!(r#"<html>{{"code":"PUBLIC01","video_versions":{v}}}"#))
                            }
                            "/film/lost" | "/reel/PRIVE001/" => (403, String::new()),
                            _ => (200, format!("\0\0\0\u{18}ftyp {address}")),
                        }
                    } else if let Some(name) = address.strip_prefix("/img/") {
                        let bottom = req.to_lowercase();
                        assert!(
                            !bottom.contains("cookie")
                                && !bottom.contains("sessionid")
                                && !bottom.contains("x-ig-")
                                && !req.contains(COOKIE),
                            "{req}"
                        );
                        e.views.push(address.clone());
                        if e.images.iter().any(|i| i == name) { (200, format!("GIF89a {name}")) } else { (403, String::new()) }
                    } else {
                        assert!(
                            req.contains(&format!("ds_user_id=1000; sessionid={COOKIE}\r\n")) && req.contains("cookie: csrftoken="),
                            "{req}"
                        );
                        reply(&mut e, &here, &address, &req)
                    }
                };
                let _ = s
                    .write_all(format!("HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{v}", v.len()).as_bytes())
                    .await;
            }
        });
        url
    }

    /// The real site, as seen on 23 December 2026: the old address answers 404, the page gives the tokens, the rest is
    /// in GraphQL.
    fn reply(e: &mut Site, here: &str, address: &str, req: &str) -> (u16, String) {
        if e.blocked {
            return (400, json!({"message": "challenge_required", "status": "fail"}).to_string());
        }
        if address == "/direct/inbox/" {
            e.views.push(address.into());
            if e.closed {
                return (401, String::new());
            }
            e.token += 1;
            let j = e.token;
            let page = format!(
                r#"<html>["DTSGInitialData",[],{{"token":"jeton{j}"}},258],["LSD",[],{{"token":"lsd"}},323],["PolarisViewer",[],{{"data":{{"username":"moi"}}}}]"#
            );
            return (200, page);
        }
        if let Some((at_where, rest_part)) = address[1..].split_once('/').filter(|x| x.0.starts_with("messenger_")) {
            let bottom = req.to_lowercase();
            let (type_mime, kind, end) = match at_where {
                "messenger_video" => ("x-entity-type: video/mp4", "video_type: file_attachment", "ftypisom"),
                "messenger_audio" => {
                    assert!(
                        bottom.contains(r#"waveform_data: {"amplitudes":[0."#)
                            && bottom.contains(r#"],"sampling_freq":10}"#)
                            && bottom.contains("wavefmt ")
                    );
                    ("x-entity-type: audio/wav", "audio_type: fb_voice_message", "")
                }
                _ => ("x-entity-type: image/", "image_type: file_attachment", "GIF89a"),
            };
            for h in ["offset: 0", "x-entity-length: ", type_mime, "ig-u-ds-user-id: 1000", kind] {
                assert!(bottom.contains(h), "{h}");
            }
            assert!(rest_part.contains("fb_dtsg=jeton") && rest_part.find('?') == Some(36) && req.ends_with(end));
            e.views.push(at_where.into());
            if e.sent_back.contains(&"drop") {
                return (412, json!({"debug_info": {"type": "AuthorizationFailedError"}}).to_string());
            }
            return (200, r#"{"media_id":17900000000000001}"#.into());
        }
        if address != "/api/graphql" {
            return (404, "<html>Page Not Found".into());
        }
        let body = req.split_once("\r\n\r\n").unwrap().1;
        // Same encoding as the “query” part of an address.
        let shape: HashMap<String, String> = Url::parse(&format!("http://x/?{body}")).unwrap().query_pairs().into_owned().collect();
        let v: Value = serde_json::from_str(&shape["variables"]).unwrap();
        let name = shape["fb_api_req_friendly_name"].as_str();
        e.views.push(format!("{name} {v}"));
        if shape["fb_dtsg"] != format!("jeton{}", e.token) {
            return (200, r#"for (;;);{"error":1357004,"errorSummary":"x"}"#.into());
        }
        if e.sent_back.contains(&name) {
            return (401, String::new());
        }
        if e.empty_ones.contains(&name) {
            return (200, r#"{"data":{}}"#.into());
        }
        let page = |l: Vec<Value>, rest_part: bool| {
            json!({"edges": l.into_iter().map(|n| json!({"node": n})).collect::<Vec<_>>(),
            "page_info": {"has_next_page": rest_part, "end_cursor": "c1"}})
        };
        let chat = |l: Vec<Value>| {
            json!({"id": "77", "thread_fbid": "77", "thread_id": "3402", "thread_title": "noor", "is_group": e.is_group, "viewer_id": "1000",
                "viewer": {"id": "1000", "interop_messaging_user_fbid": "91"},
                "users": [{"id": "2000", "interop_messaging_user_fbid": "92", "username": "noor", "full_name": "Noor",
                    "profile_pic_url": if e.photo.is_empty() { String::new() } else { format!("{here}/img/{}?signature={}", e.photo, e.views.len()) }}],
                "slide_read_receipts": [{"participant_fbid": "91", "watermark_timestamp_ms": "0"}, {"participant_fbid": "92", "watermark_timestamp_ms": "3000"}],
                "slide_messages": page(l, true)})
        };
        let (field, x) = match name {
            "PolarisDirectInboxQuery" => {
                // The inbox keeps quiet about the content of images, reactions and edits.
                let l = e.items.iter().filter(|i| i["id"] != e.cache.as_str()).cloned().map(|mut i| {
                    i.as_object_mut()
                        .unwrap()
                        .retain(|k, _| !["reactions", "slide_edit_history", "offline_threading_id"].contains(&k.as_str()));
                    if i["content_type"] != "TEXT" {
                        i["content"] = Value::Null;
                    }
                    i
                });
                let l = json!({"edges": [{"node": {"as_ig_direct_thread": chat(l.collect())}}]});
                ("get_slide_mailbox_for_iris_subscription", json!({"threads_by_folder": l}))
            }
            "IGDThreadDetailQuery" if v["thread_fbid"] == "77" => {
                ("get_slide_thread_nullable", json!({"as_ig_direct_thread": chat(e.items.clone())}))
            }
            // The next page only contains the old image.
            "IGDMessageListOffMsysQuery" if v["id"] == "77" && v["after"] == "c1" => {
                let l = page(vec![photo("0", 500, &format!("{here}/img/ancienne"))], false);
                ("fetch__SlideThread", json!({"as_ig_direct_thread": {"id": "77", "slide_messages": l}}))
            }
            "PolarisPostRootQuery" => {
                assert_eq!(v["shortcode"], "PRIVE001");
                let v = json!([{"url": format!("{here}/film/prive")}]);
                ("xdt_api__v1__media__shortcode__web_info", json!({"items": [{"video_versions": v}]}))
            }
            "IGDirectTextSendMutation" => {
                assert_eq!(v["ig_thread_igid"], "77");
                let t = v["text"]["sensitive_string_value"].as_str().unwrap();
                let id = if t == "salut & à toi" { "3" } else { "10" };
                e.items.insert(0, said(id, "91", id.parse::<i64>().unwrap() * 1000, t));
                ("xig_direct_text_send_with_slide_messaging_response", json!({"message_id": id}))
            }
            "IGDirectMediaSendMutation" => {
                assert_eq!((&v["attachment_fbid"], &v["thread_id"]), (&json!("17900000000000001"), &json!("77")));
                let mut i = photo("9", 9000, &format!("{here}/img/envoyee"));
                i["sender_fbid"] = json!("91");
                e.items.insert(0, i);
                ("xig_direct_media_send_with_slide_messaging_response", json!({"message_id": "9", "timestamp_ms": "9000"}))
            }
            "IGDirectReactionSendMutation" => {
                let r = &v["input"];
                let i = e.items.iter_mut().find(|i| i["id"] == r["message_id"]).unwrap();
                let mut l = i["reactions"].as_array().cloned().unwrap_or_default();
                l.retain(|x| x["sender_fbid"] != "91");
                if r["reaction_status"] == "created" {
                    l.push(json!({"sender_fbid": "91", "reaction": r["emoji"]}));
                }
                i["reactions"] = json!(l);
                ("xig_direct_reaction_send_with_slide_messaging_response", json!({"success": true}))
            }
            "useIGDMarkThreadAsReadMutation" => {
                assert_eq!((&v["data"]["message_id"], &v["metadata"]["ig_thread_igid"]), (&json!("2"), &json!("3402")));
                ("xig_direct_item_seen_mutation_with_slide_messaging_response", json!({"watermark_timestamp_ms": "0"}))
            }
            _ => panic!("unknown query: {name} {v}"),
        };
        (200, json!({"data": {field: x}}).to_string())
    }

    /// `who_is`: 91 is me; 92, the other person.
    fn said(id: &str, who_is: &str, t: i64, x: &str) -> Value {
        json!({"id": id, "sender_fbid": who_is, "timestamp_ms": t.to_string(), "content_type": "TEXT", "text_body": x,
            "content": {"__typename": "SlideMessageText", "text_body": x}})
    }

    fn got(id: &str, t: i64, x: &str) -> Value {
        said(id, "92", t, x)
    }

    fn photo(id: &str, t: i64, address: &str) -> Value {
        json!({"id": id, "sender_fbid": "92", "timestamp_ms": t.to_string(), "content_type": "IMAGES", "text_body": "",
            "content": {"__typename": "SlideMessageImageContent", "attachments": [
                {"attachment_cdn_url": address, "preview_width": 640, "preview_height": 480}]}})
    }

    /// Fake site that always answers the same thing, and counts its visits.
    async fn wall(code: u16, body: &'static str) -> (String, Arc<Mutex<u32>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (url, n) = (format!("http://{}", l.local_addr().unwrap()), Arc::new(Mutex::new(0)));
        let seen_ones = n.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                *seen_ones.lock().unwrap() += 1;
                let _ = s.read(&mut [0; 4096]).await;
                let r = format!("HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(r.as_bytes()).await;
            }
        });
        (url, n)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tokens_and_refusals_explained() {
        let a = Access::read(COOKIE).unwrap();
        let state = Arc::new(Mutex::new(Site { items: vec![got("1", 1000, "a")], ..Default::default() }));
        let (mut api, b) = Api::open(&site(state.clone()).await, &a).await.ok().unwrap();
        assert_eq!((text(&b["inbox"]["threads"][0]["thread_id"]), api.tokens.name.as_str()), ("77".into(), "moi"));
        // Tokens expired during the session: a fresh page, then the same request goes through.
        state.lock().unwrap().token += 1;
        assert!(api.mailbox().await.is_ok());
        let views = |n: &str| state.lock().unwrap().views.iter().filter(|v| v.starts_with(n)).count();
        assert_eq!((views("/direct/inbox/"), views("PolarisDirectInboxQuery")), (2, 3));

        let failure = async |site: &str| Api::open(site, &a).await.err().unwrap();
        let (absent, _) = wall(404, "<html>").await;
        assert!(matches!(failure(&absent).await, Breakdown::Transient(t) if t.contains("404")));
        assert!(matches!(failure(&wall(302, "").await.0).await, Breakdown::Halt { erased: true, .. }));
        // Check requested: no other request follows.
        let (guard, visits) = wall(400, r#"{"message":"challenge_required"}"#).await;
        assert!(matches!(failure(&guard).await, Breakdown::Halt { erased: false, .. }));
        assert_eq!(*visits.lock().unwrap(), 1);

        // A refused cookie leads back to the question, with the reason.
        let d = std::env::temp_dir().join(format!("lazarus-ig-{:x}", u64::from_ne_bytes(chance())));
        let ig = Instagram { file: d.join("instagram.json"), site: absent, rhythm: Duration::from_secs(9), allowed: |_| false };
        let mut hub = Hub::new(Base::in_memory().unwrap(), Arc::new(|| {})).unwrap();
        hub.add(Box::new(Driver::new(ig, hub.emitter(Network::Instagram), &tokio::runtime::Handle::current())));
        hub.order(Network::Instagram, Command::Connect);
        let prompt = |h: &Hub, t: &str| matches!(h.state(Network::Instagram), ConnectionState::Awaits(d) if d.trouble.contains(t));
        await_it(&mut hub, "question", |h, _| prompt(h, "")).await;
        hub.order(Network::Instagram, Command::Reply("bonjour".into()));
        await_it(&mut hub, "not a cookie", |h, _| prompt(h, "%3A")).await;
        hub.order(Network::Instagram, Command::Reply(COOKIE.into()));
        await_it(&mut hub, "declined", |h, _| prompt(h, "The connection failed. Instagram refused the request (404)")).await;
        assert!(!d.exists());
    }

    /// Links an account to the fake site and waits for the connection.
    async fn link_to(url: &str) -> (Hub, PathBuf) {
        let d = std::env::temp_dir().join(format!("lazarus-ig-{:x}", u64::from_ne_bytes(chance())));
        std::fs::create_dir_all(&d).unwrap();
        let allowed = |u: &Url| u.host_str() == Some("127.0.0.1");
        let ig = Instagram { file: d.join("instagram.json"), site: url.into(), rhythm: Duration::from_millis(150), allowed };
        let mut hub = Hub::new(Base::in_memory().unwrap(), Arc::new(|| {})).unwrap();
        hub.add(Box::new(Driver::new(ig, hub.emitter(Network::Instagram), &tokio::runtime::Handle::current())));
        hub.order(Network::Instagram, Command::Connect);
        await_it(&mut hub, "question", |h, _| matches!(h.state(Network::Instagram), ConnectionState::Awaits(d) if d.secret)).await;
        hub.order(Network::Instagram, Command::Reply(COOKIE.into()));
        let linked = ConnectionState::Connected { account: "moi".into() };
        await_it(&mut hub, "connection", |h, r| h.state(Network::Instagram) == linked && r.new_ones.is_empty()).await;
        (hub, d)
    }

    async fn await_it(hub: &mut Hub, what_part: &str, f: impl Fn(&Hub, &PollResult) -> bool) {
        let mut everything = PollResult::default();
        for _ in 0..300 {
            let r = hub.poll();
            everything.new_ones.extend(r.new_ones);
            everything.notice.extend(r.notice);
            everything.medias_failed.extend(r.medias_failed);
            if f(hub, &everything) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("too long: {what_part} ({:?})", hub.state(Network::Instagram));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn full_journey() {
        let state = Arc::new(Mutex::new(Site { items: vec![got("1", 1000, "coucou")], ..Default::default() }));
        let (mut hub, d) = link_to(&site(state.clone()).await).await;
        let c = ConvId::new(Network::Instagram, "77");
        let l = hub.conversations().unwrap();
        assert_eq!((l[0].title.as_str(), l[0].unread, l[0].preview.as_str()), ("Noor", 1, "coucou"));

        state.lock().unwrap().items.insert(0, got("2", 2000, "are you there?"));
        await_it(&mut hub, "live message", |_, r| r.new_ones.len() == 1 && r.new_ones[0].text == "are you there?").await;
        hub.order(Network::Instagram, Command::MarkRead { conv: "77".into() });
        hub.send(&c, "salut & à toi").unwrap();
        await_it(&mut hub, "lu", |h, _| h.base().messages(&c, 9).unwrap().iter().any(|m| m.mine && m.state == State::ReadIt)).await;
        tokio::time::sleep(Duration::from_millis(400)).await; // several pollings: no duplicate
        hub.poll();
        assert_eq!(hub.base().messages(&c, 9).unwrap().len(), 3);

        state.lock().unwrap().blocked = true;
        await_it(
            &mut hub,
            "stop",
            |h, _| matches!(h.state(Network::Instagram), ConnectionState::Error(t) if t.contains("asks for a check")),
        )
        .await;
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn images_received_and_sent() {
        let state = Arc::new(Mutex::new(Site { images: ["neuve", "ancienne"].map(String::from).into(), ..Default::default() }));
        let url = site(state.clone()).await;
        state.lock().unwrap().items = vec![photo("2", 2000, &format!("{url}/img/neuve")), photo("1", 1000, &format!("{url}/img/perdue"))];
        let (mut hub, d) = link_to(&url).await;
        let c = ConvId::new(Network::Instagram, "77");
        await_it(&mut hub, "content of the images", |h, _| h.conversations().unwrap()[0].preview == "Photo").await;
        let media = |h: &Hub, id: &str| h.base().message(&c, id).unwrap().unwrap().media.unwrap();
        let load = |h: &Hub, id: &str, address: &str| {
            let media = Media { reference: format!("{url}/img/{address}"), ..media(h, "2") };
            h.order(Network::Instagram, Command::LoadMedia { conv: "77".into(), id: id.into(), media });
        };
        let content = |h: &Hub, f: &str| String::from_utf8(h.medias().read(f).unwrap()).unwrap();

        // Address kept too long: the conversation is read again, then the image arrives.
        load(&hub, "2", "expiree");
        await_it(&mut hub, "image", |h, _| media(h, "2").file.is_some()).await;
        assert_eq!(content(&hub, &media(&hub, "2").file.unwrap()), "GIF89a neuve");
        // Image from an older page: unknown to the database here, only the download counts.
        load(&hub, "0", "expiree");
        let view = |n: &str| state.lock().unwrap().views.iter().filter(|v| v.contains(n)).count();
        await_it(&mut hub, "image ancienne", |_, _| view("/img/ancienne") == 1).await;
        // Same new address: no relentlessness.
        load(&hub, "1", "perdue");
        await_it(&mut hub, "failure", |_, r| r.medias_failed == [(c.clone(), "1".to_string())]).await;
        // One reading at connection, one for the three images.
        assert_eq!((view("/img/perdue"), view("IGDThreadDetailQuery"), view("IGDMessageListOffMsysQuery")), (1, 2, 1));

        // Upload refused: nothing is sent, it can be sent again.
        let piece = |h: &Hub, o: &[u8]| {
            let file = Some(h.medias().put_away(Network::Instagram, o).unwrap());
            Some(Media { kind: MediaKind::Gif, width: 1, height: 1, reference: String::new(), file })
        };
        state.lock().unwrap().sent_back = vec!["drop"];
        hub.send_media(&c, "", piece(&hub, b"GIF89a")).unwrap();
        let my_ones = |h: &Hub| h.base().messages(&c, 20).unwrap().into_iter().filter(|m| m.mine).collect::<Vec<_>>();
        await_it(&mut hub, "upload failure", |h, r| r.notice.len() == 1 && my_ones(h)[0].state == State::Failure).await;
        assert_eq!((view("messenger_gif"), view("Mutation")), (1, 0));
        state.lock().unwrap().sent_back.clear();
        let id = my_ones(&hub)[0].id.clone();
        hub.send_again(&c, &id).unwrap();
        await_it(&mut hub, "image sent", |h, _| my_ones(h).iter().any(|m| m.id == "9" && m.state == State::Sent)).await;
        // A WebP animation is refused right here; the text attached to an image leaves separately.
        hub.send_media(&c, "regarde", piece(&hub, b"RIFF0000WEBP")).unwrap();
        await_it(&mut hub, "text apart", |h, _| my_ones(h).iter().any(|m| m.id == "10" && m.text == "regarde" && m.media.is_none())).await;
        tokio::time::sleep(Duration::from_millis(500)).await; // several pollings: no duplicate
        hub.poll();
        assert_eq!((my_ones(&hub).len(), view("messenger_"), view("Mutation")), (3, 2, 2));
        // A video goes through another upload, then is sent like an image.
        let film = Media { kind: MediaKind::Video, ..piece(&hub, b"\0\0\0\x08ftypisom").unwrap() };
        hub.send_media(&c, "", Some(film)).unwrap();
        await_it(&mut hub, "video uploaded", |_, _| view("messenger_video") == 1 && view("Mutation") == 3).await;
        // A voice message leaves as WAV, with its curve.
        let voice_note = lazarus_voice::encode(&[0.0; 9_600]).unwrap();
        let file = hub.medias().put_away(Network::Instagram, &voice_note).unwrap();
        hub.send_media(&c, "", Some(Media::voice_note(file, 200))).unwrap();
        await_it(&mut hub, "voice note uploaded", |_, _| view("messenger_audio") == 1 && view("Mutation") == 4).await;
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Several photos and videos in one message: all of them show, but Instagram only sees one message.
    #[tokio::test(flavor = "multi_thread")]
    async fn several_medias_in_one_message() {
        let state = Arc::new(Mutex::new(Site { images: ["un", "three"].map(String::from).into(), ..Default::default() }));
        let url = site(state.clone()).await;
        let piece = |kind: &str, x: &str| {
            json!({"__typename": kind, "preview_cdn_url": format!("{url}/img/{x}"),
            "attachment_cdn_url": format!("{url}/img/{x}"), "preview_width": 640, "preview_height": 480})
        };
        let mut batch = photo("4", 4000, "");
        batch["content"] = json!({"__typename": "SlideMessageMultiMediaContent", "ordered_photo_video_attachments":
            [piece("XFBSlideAttachment", "un"), piece("XFBSlideVideoAttachment", "deux"), piece("XFBSlideAttachment", "three")]});
        state.lock().unwrap().items = vec![got("5", 5000, "voilà"), batch, got("3", 3000, "attends")];
        let (mut hub, d) = link_to(&url).await;
        let c = ConvId::new(Network::Instagram, "77");
        let ids = |h: &Hub| h.base().messages(&c, 9).unwrap().into_iter().map(|m| m.id).collect::<Vec<_>>();
        await_it(&mut hub, "lot", |h, _| ids(h) == ["3", "4", "4#01", "4#02", "5"]).await;
        let media = |h: &Hub, id: &str| h.base().message(&c, id).unwrap().unwrap().media.unwrap();
        assert_eq!(["4", "4#01", "4#02"].map(|i| media(&hub, i).kind), [MediaKind::Image, MediaKind::Video, MediaKind::Image]);
        assert!(hub.base().message(&c, "4").unwrap().unwrap().text.is_empty());

        // Expired address: the right piece is found again.
        let old_man = Media { reference: format!("{url}/img/expiree"), ..media(&hub, "4#02") };
        hub.order(Network::Instagram, Command::LoadMedia { conv: "77".into(), id: "4#02".into(), media: old_man });
        await_it(&mut hub, "third image", |h, _| media(h, "4#02").file.is_some()).await;
        assert_eq!(hub.medias().read(&media(&hub, "4#02").file.unwrap()).unwrap(), b"GIF89a three");

        // A reaction on a piece goes to the whole message.
        hub.react_to(&c, "4#02", "😂").unwrap();
        let notes = |h: &Hub, id: &str| h.base().notes(&c).unwrap().remove(id).unwrap_or_default().reactions.len();
        await_it(&mut hub, "reaction", |h, _| (notes(h, "4"), notes(h, "4#02")) == (1, 0)).await;
        let at_theirs = || state.lock().unwrap().items[1]["reactions"].to_string().contains("😂");
        await_it(&mut hub, "reaction sent", |_, _| at_theirs()).await;

        // Taken back by the other person: everything goes.
        state.lock().unwrap().items.remove(1);
        await_it(&mut hub, "withdrawal", |h, _| ids(h) == ["3", "5"]).await;
        std::fs::remove_dir_all(d).unwrap();
    }

    /// The still image first, the video on request; a reel through its public page, and with the account only if
    /// needed.
    #[tokio::test(flavor = "multi_thread")]
    async fn videos_and_reels() {
        let state = Arc::new(Mutex::new(Site { images: vec!["fixe".into()], ..Default::default() }));
        let url = site(state.clone()).await;
        let video = |id: &str, film: &str| {
            json!({"id": id, "sender_fbid": "92", "timestamp_ms": "1000", "content_type": "VIDEOS", "text_body": "",
                "content": {"__typename": "SlideMessageVideosContent", "videos": [{"attachment_cdn_url": format!("{url}/film/{film}"),
                    "preview_cdn_url": format!("{url}/img/fixe"), "preview_width": 360, "preview_height": 640}]}})
        };
        let real = |id: &str, code: &str| {
            json!({"id": id, "sender_fbid": "92", "timestamp_ms": "2000", "content_type": "MESSAGE_INLINE_SHARE", "text_body": "",
                "content": {"__typename": "SlideMessageXMAContent", "xma": {"target_url": format!("https://www.instagram.com/reel/{code}/?id=1"),
                    "preview_image": {"url": format!("{url}/img/fixe"), "width": 360, "height": 640}, "header_title_text": "zoe"}}})
        };
        state.lock().unwrap().items = vec![real("4", "PRIVE001"), real("3", "PUBLIC01"), video("2", "directe"), video("1", "lost")];
        let (mut hub, d) = link_to(&url).await;
        let c = ConvId::new(Network::Instagram, "77");
        let media = |h: &Hub, id: &str| h.base().message(&c, id).unwrap().and_then(|m| m.media);
        await_it(&mut hub, "messages", |h, _| ["1", "2", "3", "4"].iter().all(|i| media(h, i).is_some())).await;
        let content = |h: &Hub, id: &str| media(h, id).unwrap().file.map(|f| String::from_utf8(h.medias().read(&f).unwrap()).unwrap());
        let ask_for = |h: &Hub, id: &str, film: bool| {
            let (conv, id, media) = ("77".to_string(), id.to_string(), media(h, id).unwrap());
            assert_eq!(media.kind, MediaKind::Video);
            h.order(Network::Instagram, if film { Command::LoadFilm { conv, id, media } } else { Command::LoadMedia { conv, id, media } });
        };
        for id in ["2", "3", "4"] {
            ask_for(&hub, id, false);
            await_it(&mut hub, "still image", |h, _| content(h, id).is_some_and(|t| t == "GIF89a fixe")).await;
        }
        let account = || state.lock().unwrap().views.iter().filter(|v| v.contains("PolarisPostRootQuery")).count();
        let still = media(&hub, "2").unwrap().file.unwrap();
        for (id, film, with_the_account) in [("2", "directe", 0), ("3", "public", 0), ("4", "prive", 1)] {
            ask_for(&hub, id, true);
            await_it(&mut hub, "vidéo", |h, _| content(h, id).is_some_and(|t| t.ends_with(&format!("ftyp /film/{film}")))).await;
            assert_eq!(account(), with_the_account, "{id}");
        }
        assert!(hub.medias().read(&still).is_err(), "the replaced still image is erased");
        ask_for(&hub, "1", true);
        await_it(&mut hub, "failure", |_, r| r.medias_failed == [(c.clone(), "1".to_string())]).await;
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A failed request leaves the session open; only a silent inbox or a real closing cuts it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_request_does_not_cut() {
        let state = Arc::new(Mutex::new(Site { images: vec!["neuve".into()], ..Default::default() }));
        let url = site(state.clone()).await;
        state.lock().unwrap().items = vec![photo("2", 2000, &format!("{url}/img/neuve"))];
        let (mut hub, d) = link_to(&url).await;
        let c = ConvId::new(Network::Instagram, "77");
        await_it(&mut hub, "image announced", |h, _| h.base().message(&c, "2").unwrap().is_some()).await;
        let pages = || state.lock().unwrap().views.iter().filter(|v| *v == "/direct/inbox/").count();
        let linked = |h: &Hub| matches!(h.state(Network::Instagram), ConnectionState::Connected { .. });
        let media = hub.base().message(&c, "2").unwrap().unwrap().media.unwrap();
        let load = |h: &Hub| {
            let media = Media { reference: format!("{url}/img/expiree"), ..media.clone() };
            h.order(Network::Instagram, Command::LoadMedia { conv: "77".into(), id: "2".into(), media });
        };

        // Unreadable conversation: the image fails, the session stays.
        state.lock().unwrap().empty_ones = vec!["IGDThreadDetailQuery"];
        load(&hub);
        await_it(&mut hub, "failure", |_, r| r.medias_failed.len() == 1).await;
        assert!(linked(&hub) && pages() == 1);
        // Isolated refusal that looks like a closed session: checked, and the cookie is kept.
        {
            let mut e = state.lock().unwrap();
            e.empty_ones.clear();
            e.sent_back = vec!["IGDThreadDetailQuery"];
        }
        load(&hub);
        await_it(&mut hub, "second failure", |_, r| r.medias_failed.len() == 1).await;
        assert!(linked(&hub) && pages() == 2 && d.join("instagram.json").exists());
        // The site answers again: “Try again” works in the same session.
        state.lock().unwrap().sent_back.clear();
        load(&hub);
        await_it(&mut hub, "image", |h, _| h.base().message(&c, "2").unwrap().unwrap().media.unwrap().file.is_some()).await;
        assert_eq!(pages(), 2);

        // Inbox silent for long: offline. Session really closed: cookie erased.
        state.lock().unwrap().empty_ones = vec!["PolarisDirectInboxQuery"];
        await_it(&mut hub, "offline", |h, _| matches!(h.state(Network::Instagram), ConnectionState::Offline(_))).await;
        state.lock().unwrap().closed = true;
        await_it(&mut hub, "closed", |h, _| matches!(h.state(Network::Instagram), ConnectionState::Error(_))).await;
        assert!(!d.join("instagram.json").exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn profile_photo() {
        let images = ["a.jpg", "b.jpg"].iter().flat_map(|n| (0..200).map(move |i| format!("{n}?signature={i}"))).collect();
        let state = Arc::new(Mutex::new(Site { images, photo: "a.jpg".into(), items: vec![got("1", 1000, "a")], ..Default::default() }));
        let (mut hub, d) = link_to(&site(state.clone()).await).await;
        let avatar = |h: &Hub| {
            let f = h.conversations().unwrap()[0].avatar.clone();
            f.map(|f| String::from_utf8(h.medias().read(&f).unwrap()).unwrap()).unwrap_or_default()
        };
        let views = || state.lock().unwrap().views.iter().filter(|v| v.contains("/img/")).count();
        assert_eq!(views(), 0, "nothing without asking");
        hub.order(Network::Instagram, Command::LoadAvatar { conv: "77".into() });
        await_it(&mut hub, "photo", |h, _| avatar(h).starts_with("GIF89a a.jpg")).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(views(), 1, "the signature changes, not the image");
        state.lock().unwrap().photo = "b.jpg".into();
        await_it(&mut hub, "photo changed", |h, _| avatar(h).starts_with("GIF89a b.jpg")).await;
        assert!(d.join("instagram-photos.json").exists());
        // Address missing: the site doesn't say that the photo was removed, we keep the last one.
        state.lock().unwrap().photo.clear();
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.poll();
        assert!(avatar(&hub).starts_with("GIF89a b.jpg"));
        hub.disconnect(Network::Instagram).unwrap();
        await_it(&mut hub, "disconnection", |h, _| h.state(Network::Instagram) == ConnectionState::Absent).await;
        assert!(!d.join("instagram-photos.json").exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn photo_of_a_group_member() {
        let images = (0..200).map(|i| format!("a.jpg?signature={i}")).collect();
        let items = vec![got("1", 1000, "a")];
        let state = Arc::new(Mutex::new(Site { images, photo: "a.jpg".into(), is_group: true, items, ..Default::default() }));
        let (mut hub, d) = link_to(&site(state).await).await;
        let g = ConvId::new(Network::Instagram, "77");
        await_it(&mut hub, "member", |h, _| h.base().members(&g).unwrap().contains_key("Noor")).await;
        let (address, photo) = hub.base().members(&g).unwrap().remove("Noor").unwrap();
        assert_eq!(photo, None, "nothing without asking");
        let l = hub.base().participants(&g).unwrap();
        assert_eq!(l.iter().map(|p| (p.who_is.name.as_str(), p.who_is.handle_name.as_str())).collect::<Vec<_>>(), [("Noor", "@noor")]);
        hub.order(Network::Instagram, Command::LoadAvatar { conv: address });
        await_it(&mut hub, "photo", |h, _| h.base().members(&g).unwrap()["Noor"].1.is_some()).await;
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reactions_edits_withdrawals() {
        let text = |id: &str, who_is: &str, x: &str| said(id, who_is, id.parse::<i64>().unwrap() * 1000, x);
        let journal = |id: &str, t: i64| {
            json!({"id": id, "sender_fbid": "92", "timestamp_ms": t.to_string(), "content_type": "REACTION_LOG_XMAT",
            "content": {"__typename": "SlideMessageAdminText"}})
        };
        let items = vec![text("5", "92", "e"), text("4", "91", "d"), text("3", "92", "c"), text("2", "91", "b"), text("1", "92", "a")];
        let state = Arc::new(Mutex::new(Site { items, ..Default::default() }));
        let (mut hub, d) = link_to(&site(state.clone()).await).await;
        let c = ConvId::new(Network::Instagram, "77");
        let ids = |h: &Hub| h.base().messages(&c, 9).unwrap().into_iter().map(|m| m.id).collect::<Vec<_>>();
        let notes = |h: &Hub, id: &str| h.base().notes(&c).unwrap().remove(id).unwrap_or_default();
        let views = |n: &str| state.lock().unwrap().views.iter().filter(|v| v.contains(n)).count();
        let heart = vec![(content::HEART.to_string(), 1, false)];
        assert_eq!(ids(&hub), ["1", "2", "3", "4", "5"]);

        // The log entry of a reaction signals that it must be read again; a different text does too.
        {
            let mut e = state.lock().unwrap();
            e.items[1]["reactions"] = json!([{"sender_fbid": "92", "reaction": "❤"}]);
            e.items.insert(0, journal("j1", 5100));
        }
        await_it(&mut hub, "reaction", |h, _| notes(h, "4").reactions == heart).await;
        {
            let mut e = state.lock().unwrap();
            e.items[3]["text_body"] = json!("c corrected");
            e.items[3]["slide_edit_history"] = json!([{"body": "c"}]);
        }
        await_it(&mut hub, "edited", |h, _| notes(h, "3").edited && h.base().message(&c, "3").unwrap().unwrap().text == "c corrected")
            .await;
        // Nothing has changed: the database is no longer touched. A reaction placed by hand shows it.
        hub.base().react_to(&c, "5", "witness", "👍").unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.poll();
        assert_eq!(notes(&hub, "5").reactions.len(), 1);

        // Editing is refused without a call.
        hub.order(Network::Instagram, Command::Edit { conv: "77".into(), id: "2".into(), text: "z".into() });
        await_it(&mut hub, "declined", |_, r| r.notice.len() == 1).await;
        assert_eq!(views("Mutation"), 0);
        // I react, I change my mind, I withdraw: the other reactions stay.
        let at_theirs = |m: &str| state.lock().unwrap().items.iter().find(|i| i["id"] == "4").unwrap()["reactions"].to_string().contains(m);
        hub.react_to(&c, "4", content::HEART).unwrap();
        await_it(&mut hub, "heart placed", |_, _| at_theirs(r#""91""#)).await;
        assert!(!at_theirs("\u{fe0f}"));
        hub.react_to(&c, "4", "😂").unwrap();
        await_it(&mut hub, "reaction changed", |_, _| at_theirs("😂")).await;
        hub.react_to(&c, "4", "").unwrap();
        await_it(&mut hub, "reaction taken off", |_, _| !at_theirs(r#""91""#)).await;
        assert_eq!(views("IGDirectReactionSendMutation"), 3);
        // Refused: Instagram's state comes back.
        state.lock().unwrap().empty_ones = vec!["IGDirectReactionSendMutation"];
        hub.react_to(&c, "4", "👍").unwrap();
        await_it(&mut hub, "reaction refused", |h, r| r.notice.len() == 1 && notes(h, "4").reactions == heart).await;
        let mutations = views("Mutation");
        {
            let mut e = state.lock().unwrap();
            e.items[2]["reactions"] = json!(null);
            e.items.insert(0, journal("j2", 5200));
        }
        await_it(&mut hub, "reaction withdrawn", |h, _| notes(h, "4").reactions.is_empty()).await;

        // Missing from the inbox but present in the conversation: kept, and read again only once.
        let before = views("IGDThreadDetailQuery");
        state.lock().unwrap().cache = "3".into();
        await_it(&mut hub, "second reading", |_, _| views("IGDThreadDetailQuery") == before + 1).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.poll();
        assert_eq!((ids(&hub).len(), views("IGDThreadDetailQuery")), (5, before + 1));
        // At both edges: no conclusion. In the middle: taken back.
        state.lock().unwrap().items.retain(|i| !["1", "5", "j1", "j2"].iter().any(|x| i["id"] == *x));
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.poll();
        assert_eq!(ids(&hub).len(), 5);
        {
            let mut e = state.lock().unwrap();
            e.items.retain(|i| i["id"] != "4");
            e.items.insert(0, text("6", "92", "f"));
        }
        // The 5 too: it is no longer at the edge since the 6 arrived.
        await_it(&mut hub, "withdrawals", |h, _| ids(h) == ["1", "2", "3", "6"]).await;

        // Deletion: say so, without sending or withdrawing anything.
        hub.order(Network::Instagram, Command::Delete { conv: "77".into(), id: "2".into() });
        await_it(&mut hub, "deletion refused", |_, r| r.notice.len() == 1).await;
        assert!(ids(&hub).contains(&"2".to_string()) && views("Mutation") == mutations);
        std::fs::remove_dir_all(d).unwrap();
    }
}
