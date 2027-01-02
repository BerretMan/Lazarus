//! Types shared by all networks.
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Network {
    Lazarus,
    WhatsApp,
    Telegram,
    Instagram,
    GoogleMessages,
    /// Added by an extension: its key, see `add_network`.
    Extension(&'static str),
}

/// A network added by an extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Added {
    pub key: &'static str,
    pub name: &'static str,
    /// 0xRRGGBB
    pub color: u32,
    pub can_edit: bool,
    pub can_delete: bool,
}

/// Those of the active extensions. The others are unknown to the base, which then skips their conversations.
static ADDED: RwLock<Vec<Added>> = RwLock::new(vec![]);

/// Names live as long as the process: there are a handful of them, and `Network` stays `Copy`.
pub(crate) fn permanent(t: &str) -> &'static str {
    static KNOWN: RwLock<Vec<&'static str>> = RwLock::new(vec![]);
    let mut l = KNOWN.write().unwrap_or_else(|e| e.into_inner());
    if let Some(k) = l.iter().find(|k| **k == t) {
        return k;
    }
    l.push(Box::leak(t.to_string().into_boxed_str()));
    l[l.len() - 1]
}

/// Makes a network known, or updates it.
pub(crate) fn add_network(key: &str, name: &str, color: u32, can_edit: bool, can_delete: bool) -> Network {
    let a = Added { key: permanent(key), name: permanent(name), color, can_edit, can_delete };
    let mut l = ADDED.write().unwrap_or_else(|e| e.into_inner());
    l.retain(|x| x.key != a.key);
    l.push(a);
    l.sort_by_key(|x| x.key);
    Network::Extension(a.key)
}

pub(crate) fn remove_network(key: &str) {
    ADDED.write().unwrap_or_else(|e| e.into_inner()).retain(|x| x.key != key);
}

impl Network {
    /// What the extension says of its network.
    pub fn added(self) -> Option<Added> {
        let Network::Extension(k) = self else { return None };
        ADDED.read().unwrap_or_else(|e| e.into_inner()).iter().find(|a| a.key == k).copied()
    }

    /// Built in, then added by the active extensions.
    pub fn all() -> Vec<Network> {
        let l = ADDED.read().unwrap_or_else(|e| e.into_inner());
        Self::ALL.into_iter().chain(l.iter().map(|a| Network::Extension(a.key))).collect()
    }

    pub const ALL: [Network; 5] = [Network::Lazarus, Network::WhatsApp, Network::Telegram, Network::Instagram, Network::GoogleMessages];

    /// Stable key in the database: never change it.
    pub fn key(self) -> &'static str {
        match self {
            Network::Lazarus => "lazarus",
            Network::WhatsApp => "whatsapp",
            Network::Telegram => "telegram",
            Network::Instagram => "instagram",
            Network::GoogleMessages => "google-messages",
            Network::Extension(k) => k,
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        Self::all().into_iter().find(|r| r.key() == s)
    }

    pub fn name(self) -> &'static str {
        match self {
            Network::Lazarus => "Lazarus",
            Network::WhatsApp => "WhatsApp",
            Network::Telegram => "Telegram",
            Network::Instagram => "Instagram",
            Network::GoogleMessages => "SMS",
            Network::Extension(k) => self.added().map_or(k, |a| a.name),
        }
    }

    /// Otherwise, the text that goes with an image leaves in a second message.
    pub fn captions(self) -> bool {
        self != Network::Instagram
    }

    /// Only gives the still image of a video at first, light enough to be loaded automatically.
    pub fn still_image(self) -> bool {
        matches!(self, Network::Instagram | Network::Telegram)
    }

    /// Lazarus can edit a message already sent there.
    pub fn edited(self) -> bool {
        !matches!(self, Network::Instagram | Network::GoogleMessages) && self.added().is_none_or(|a| a.can_edit)
    }

    /// Maximum age, in milliseconds, of a message that can still be edited. WhatsApp ignores later changes.
    pub fn edit_delay(self) -> Option<i64> {
        (self == Network::WhatsApp).then_some(15 * 60_000)
    }

    /// An SMS that was sent can't be taken back.
    pub fn deleted(self) -> bool {
        self != Network::GoogleMessages && self.added().is_none_or(|a| a.can_delete)
    }

    /// Maximum age, in milliseconds, of a message that can still be deleted for the others.
    pub fn delete_delay(self) -> Option<i64> {
        (self == Network::WhatsApp).then_some(60 * 3_600_000)
    }

    /// Only Lazarus is presented as encrypted by the app: no padlock elsewhere.
    pub fn encrypted(self) -> bool {
        self == Network::Lazarus
    }
}

/// A conversation is always named with its network: impossible to send to the wrong place.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConvId {
    pub network: Network,
    pub id: String,
}

impl ConvId {
    pub fn new(network: Network, id: impl Into<String>) -> Self {
        Self { network, id: id.into() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversation {
    pub key: ConvId,
    pub title: String,
    pub is_group: bool,
    pub unread: u32,
    /// Date of the last message (ms since 1970), 0 if none.
    pub last: i64,
    pub preview: String,
    /// Profile photo: name given by `Medias::put_away`. Filled in by the database; a connector goes through
    /// `HubEvent::Avatar`.
    pub avatar: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Failure = 0,
    InProgress = 1,
    Sent = 2,
    ReadIt = 3,
}

impl State {
    pub(crate) fn from(n: i64) -> Self {
        match n {
            0 => State::Failure,
            1 => State::InProgress,
            3 => State::ReadIt,
            _ => State::Sent,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image = 1,
    /// Silent looping animation: real GIF, animated WebP, or small MP4 (WhatsApp, Telegram).
    Gif = 2,
    /// `file` may only be its still image (Telegram, Instagram): `Command::LoadFilm` fetches the video.
    Video = 3,
    /// Voice message, or another sound. `Media::width` is then its duration in milliseconds.
    Audio = 4,
}

impl MediaKind {
    pub fn from(n: i64) -> Option<Self> {
        match n {
            1 => Some(MediaKind::Image),
            2 => Some(MediaKind::Gif),
            3 => Some(MediaKind::Video),
            4 => Some(MediaKind::Audio),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            MediaKind::Image => "Photo",
            MediaKind::Gif => "GIF",
            MediaKind::Video => "Video",
            MediaKind::Audio => "Voice message",
        }
    }
}

/// Media attached to a message. The text of the message is then its caption, empty if there is none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Media {
    pub kind: MediaKind,
    /// Size in pixels, 0 if unknown: it reserves the room before the download. For a sound, see `MediaKind::Audio`.
    pub width: u32,
    pub height: u32,
    /// What it takes to download it again. Opaque: only the connector that wrote it reads it. May contain a key.
    pub reference: String,
    /// Name given by `Medias::put_away`; `None` as long as it isn't on the disk.
    pub file: Option<String>,
}

impl Media {
    /// Voice message to send, already stored.
    pub fn voice_note(file: String, milliseconds: u32) -> Self {
        Self { kind: MediaKind::Audio, width: milliseconds, height: 0, reference: String::new(), file: Some(file) }
    }
}

/// Someone other than me in a conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Participant {
    /// Given to `LoadAvatar` to get their photo.
    pub address: String,
    /// Empty: the network doesn't give it.
    pub name: String,
    /// “@handle” or number, as it reads on the network; empty if unknown.
    pub handle_name: String,
}

/// Known message from which to go back in history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landmark {
    pub id: String,
    pub mine: bool,
    pub date: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub conv: ConvId,
    /// Identifier given by the network, or `local:…` as long as the sending isn't confirmed.
    pub id: String,
    pub author: String,
    pub mine: bool,
    pub text: String,
    pub date: i64,
    pub state: State,
    pub media: Option<Media>,
}

/// What gets added to a message afterwards.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notes {
    pub edited: bool,
    /// Emoji, number of people, and whether I am one of them; the most numerous first.
    pub reactions: Vec<(String, u32, bool)>,
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn id_local() -> String {
    let mut b = [0u8; 12];
    getrandom::fill(&mut b).expect("system random generator");
    b.iter().fold("local:".to_string(), |s, o| s + &format!("{o:02x}"))
}
