//! Contract between the app and a network. The interface only knows these types.
use crate::call::{self, Signal};
use crate::links::Preview;
use crate::medias::Medias;
use crate::model::{ConvId, Conversation, Landmark, Media, Message, Network, Participant, State};
use std::sync::{Arc, OnceLock, mpsc};

/// Order given to a connector. Never blocking: the answer comes as a `HubEvent`.
#[derive(Clone, PartialEq, Eq)]
pub enum Command {
    /// Starts the connection, or resumes it with the stored session.
    Connect,
    /// Answer to a `Prompt`: sign in in a browser window instead of typing.
    ByBrowser,
    /// In front of a QR code: use the other way on offer (`ConnectionState::Qr::other`).
    OtherWay,
    /// Telegram: opens a session approved by another of my devices; the connector gives a `HubEvent::Token`.
    Twin,
    /// Telegram: approves the token of another of my devices.
    Approve(Vec<u8>),
    /// Answer to a `Prompt` (number, code, password, cookies…).
    Reply(String),
    Send {
        conv: String,
        /// Caption if `media` is present; can then be empty.
        text: String,
        local: String,
        /// Already on the disk: `file` is always filled in.
        media: Option<Media>,
    },
    /// Downloads the media of a message; answer: `MediaReady` or `MediaFailed`.
    LoadMedia {
        conv: String,
        id: String,
        media: Media,
    },
    /// The network only gave the still image of a video: downloads the video itself. Same answers as `LoadMedia`.
    LoadFilm {
        conv: String,
        id: String,
        media: Media,
    },
    /// A conversation, or a person (`HubEvent::Member`), is visible and their photo unknown; answer: `Avatar`.
    LoadAvatar {
        conv: String,
    },
    /// Lazarus: changes my profile photo (name given by `Medias::put_away`), `None` removes it.
    MyPhoto(Option<String>),
    MarkRead {
        conv: String,
    },
    /// My reaction to a message; an empty `emoji` withdraws it. The connector only answers on failure (`Notice`, then
    /// `Reaction`).
    ReactTo {
        conv: String,
        id: String,
        emoji: String,
    },
    /// Deletes one of my messages for everyone; answer: `Deleted`, or `Notice` if refused.
    Delete {
        conv: String,
        id: String,
    },
    /// Changes the text (or the caption) of one of my messages; answer: `Edited`, or `Notice` if refused.
    Edit {
        conv: String,
        id: String,
        text: String,
    },
    LoadHistory {
        conv: String,
    },
    /// The conversation's profile is being opened; answer: `Participants`, unless the network already gave it by
    /// itself.
    LoadParticipants {
        conv: String,
    },
    /// Known messages only have the label of their media (“[photo]”): ask again for the ones before each landmark;
    /// answer: the same `Message`s, this time with their media.
    FindMedias {
        conv: String,
        before: Vec<Landmark>,
    },
    /// Lazarus: adds a contact from their ticket. With the conversation it comes from, answer: `Linked`; otherwise:
    /// `Open`.
    AddContact(String, Option<ConvId>),
    /// WhatsApp: who has this number (digits, country code included)? Answer: `Number`.
    FindNumber(String),
    AcceptContact {
        conv: String,
    },
    BlockContact {
        conv: String,
    },
    /// Lazarus: opens or closes a call. An offer that doesn't leave gives `call::News::NotGone`.
    SignalCall {
        conv: String,
        signal: Signal,
    },
    /// Closes the session and erases the stored credentials.
    Disconnect,
}

/// No `derive(Debug)`: an answer can be a password, it must never end up in a log.
impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Command::Connect => "Connect",
            Command::Reply(_) => "Reply(…)",
            Command::Send { .. } => "Send(…)",
            Command::LoadMedia { .. } => "LoadMedia(…)",
            Command::LoadFilm { .. } => "LoadFilm(…)",
            Command::LoadAvatar { .. } => "LoadAvatar",
            Command::MyPhoto(_) => "MyPhoto",
            Command::ReactTo { .. } => "ReactTo(…)",
            Command::Delete { .. } => "Delete",
            Command::Edit { .. } => "Edit(…)",
            Command::MarkRead { .. } => "MarkRead",
            Command::LoadHistory { .. } => "LoadHistory",
            Command::LoadParticipants { .. } => "LoadParticipants",
            Command::FindMedias { .. } => "FindMedias",
            Command::AddContact(..) => "AddContact(…)",
            Command::FindNumber(_) => "FindNumber(…)",
            Command::AcceptContact { .. } => "AcceptContact",
            Command::BlockContact { .. } => "BlockContact",
            Command::SignalCall { .. } => "SignalCall(…)",
            Command::ByBrowser => "ByBrowser",
            Command::OtherWay => "OtherWay",
            Command::Twin => "Twin",
            Command::Approve(_) => "Approve(…)",
            Command::Disconnect => "Disconnect",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub title: String,
    pub help: String,
    /// Hide what is typed.
    pub secret: bool,
    /// Also offer `Command::ByBrowser`.
    pub browser: bool,
    /// Why the previous attempt failed; empty the first time.
    pub trouble: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ConnectionState {
    /// No account linked.
    #[default]
    Absent,
    InProgress,
    /// The user must scan this content (QR), with a help text.
    Qr {
        content: String,
        /// One step per line.
        help: String,
        /// Other way to connect (`Command::OtherWay`), not available if empty.
        other: String,
    },
    /// Code to copy into the official app.
    Code {
        code: String,
        help: String,
    },
    Awaits(Prompt),
    /// The rest happens in another window.
    Elsewhere {
        help: String,
    },
    Connected {
        account: String,
    },
    /// Passing cutoff: the connector tries again by itself.
    Offline(String),
    /// Stopped: the user has to do something.
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubEvent {
    State(ConnectionState),
    /// `unread` = `None`: the network doesn't say, keep the local counter.
    Conversation {
        conv: Conversation,
        unread: Option<u32>,
    },
    /// In this group, `name` is this person. `address` is given to `LoadAvatar` to get their photo.
    Member {
        conv: String,
        name: String,
        address: String,
    },
    /// All members except me; replaces the previous list.
    Participants {
        conv: String,
        list: Vec<Participant>,
    },
    /// Name learnt afterwards; no effect if the conversation doesn't exist yet.
    Name {
        conv: String,
        name: String,
    },
    /// `is_new` = arrived live (unread counter, notification); false for history.
    Message {
        msg: Message,
        is_new: bool,
    },
    /// Message received that the connector has already written in the database (same transaction as the encryption
    /// state).
    AlreadyStored(Message),
    /// To be approved by another of my devices (`Command::Twin`).
    Token(Vec<u8>),
    /// My Lazarus contact ticket, to show or to copy.
    Ticket(String),
    /// My name and my number (digits, country code included) on this network.
    Identity {
        name: String,
        number: String,
    },
    /// Answer to `FindNumber`; `Ok(None)`: nobody has this number.
    Number(Result<Option<String>, ()>),
    /// Lazarus contact added from a conversation of another network: it is the same person.
    Linked {
        conv: String,
        origin: ConvId,
    },
    /// The database changed, without further detail.
    Refresh,
    /// Show this conversation (contact added).
    Open {
        conv: String,
    },
    /// Outcome of a sending: `remote` replaces the local identifier.
    Receipt {
        conv: String,
        local: String,
        remote: Option<String>,
        state: State,
    },
    /// Message taken back by its author: it also disappears from here, with its media.
    /// `conv` = `None`: the network doesn't say where (Telegram, outside channels and supergroups).
    Deleted {
        conv: Option<String>,
        id: String,
    },
    /// New text of a known message; no effect if it isn't known or if the text is the same.
    Edited {
        conv: String,
        id: String,
        text: String,
    },
    /// Reaction of a person, only one at a time; an empty `emoji` withdraws it. Empty `author`: it is mine.
    Reaction {
        conv: String,
        id: String,
        author: String,
        emoji: String,
    },
    /// Replaces all the reactions of a message (networks that give totals): emoji, count, whether mine is among them.
    Reactions {
        conv: String,
        id: String,
        list: Vec<(String, u32, bool)>,
    },
    /// Media downloaded and stored.
    MediaReady {
        conv: String,
        id: String,
        file: String,
    },
    MediaFailed {
        conv: String,
        id: String,
    },
    /// Preview of the link of a message; `None`: the site gives none.
    Preview {
        conv: String,
        id: String,
        preview: Option<Preview>,
    },
    /// Video of a preview, stored; `None`: not found.
    Film {
        conv: String,
        id: String,
        file: Option<String>,
    },
    /// Profile photo stored; `None`: the person has none.
    Avatar {
        conv: String,
        file: Option<String>,
    },
    /// Read elsewhere (official phone app…).
    ReadElsewhere {
        conv: String,
    },
    /// My messages read by the other person up to and including this identifier (networks with numeric identifiers).
    ReadUpTo {
        conv: String,
        id: i64,
    },
    /// Goes straight to the `Switchboard`.
    Call(call::News),
    /// One-off problem to show without cutting the connection.
    Notice(String),
}

pub type Commander = Box<dyn Fn(Command) + Send + Sync>;

pub trait Connector: Send {
    fn network(&self) -> Network;
    fn order(&self, c: Command);
    /// What it takes to give orders from a thread other than the interface's.
    fn commander(&self) -> Option<Commander> {
        None
    }
}

/// The one who listens to calls. They don't go through `Hub::poll`: a hidden window wouldn't run it, and a call must
/// ring all the same.
pub type Standard = Arc<OnceLock<Box<dyn Fn(call::News) + Send + Sync>>>;

/// Sending end given to each connector; wakes the interface at each event.
#[derive(Clone)]
pub struct Emitter {
    pub network: Network,
    tx: mpsc::Sender<(Network, HubEvent)>,
    medias: Arc<Medias>,
    wake: Arc<dyn Fn() + Send + Sync>,
    standard: Standard,
}

impl Emitter {
    /// Media in a disposable folder: for tests. The app goes through `Hub::emitter`.
    pub fn new(network: Network, tx: mpsc::Sender<(Network, HubEvent)>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::with_medias(network, tx, Arc::new(Medias::temporary()), wake)
    }

    pub fn with_medias(
        network: Network,
        tx: mpsc::Sender<(Network, HubEvent)>,
        medias: Arc<Medias>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self { network, tx, medias, wake, standard: Standard::default() }
    }

    pub(crate) fn at_switchboard(self, standard: Standard) -> Self {
        Self { standard, ..self }
    }

    pub fn medias(&self) -> &Arc<Medias> {
        &self.medias
    }

    /// Stores a downloaded media and announces it.
    pub fn media_ready(&self, conv: String, id: String, bytes: &[u8]) {
        self.emit(match self.medias.put_away(self.network, bytes) {
            Ok(file) => HubEvent::MediaReady { conv, id, file },
            Err(e) => {
                log::warn!("{}: media: {e}", self.network.key());
                HubEvent::MediaFailed { conv, id }
            }
        });
    }

    /// Stores a profile photo and announces it.
    pub fn avatar(&self, conv: String, bytes: &[u8]) {
        if let Ok(f) = self.medias.put_away(self.network, bytes) {
            self.emit(HubEvent::Avatar { conv, file: Some(f) });
        }
    }

    pub fn emit(&self, e: HubEvent) {
        // Only Lazarus can make calls.
        if let HubEvent::Call(n) = e {
            if let Some(f) = self.standard.get().filter(|_| self.network == Network::Lazarus) {
                f(n);
            }
            return;
        }
        if self.tx.send((self.network, e)).is_ok() {
            (self.wake)();
        }
    }

    pub fn state(&self, e: ConnectionState) {
        self.emit(HubEvent::State(e));
    }
}
