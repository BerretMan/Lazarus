//! Adding a network. The extension never touches the Internet itself: it receives events and answers with actions.
//! Lazarus carries them out, and sends requests only to the servers declared in `Info::network`.
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct Network {
    /// Shown in the list of accounts.
    pub name: &'static str,
    /// Colour of the icon, 0xRRGGBB.
    pub color: u32,
    /// Servers the extension may reach, always over HTTPS: `api.example.org`, or `*.example.org` for its subdomains.
    /// Shown before installing.
    pub hosts: &'static [&'static str],
    /// The person chooses a server (Matrix, Mastodon…): Lazarus asks for it, then gives it in `Event::Start`.
    pub asks_server: bool,
    /// My messages can be changed (`Event::Edit`) or deleted for everyone (`Event::Delete`).
    pub can_edit: bool,
    pub can_delete: bool,
}

/// What happens on the network, in the order Lazarus sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Event {
    /// The connection starts: first event of a fresh instance, including after every loss of connection.
    Start {
        /// Last `Action::Store`, empty for a new account.
        store: String,
        /// Server chosen by the person, without `https://`. Empty unless `Network::asks_server`.
        server: String,
        /// Now, in milliseconds since 1970.
        now: i64,
    },
    /// Answer to `Action::Ask`.
    Answer(String),
    /// Answer to `Action::Http`, whatever the status.
    Http {
        id: String,
        status: u16,
        body: String,
    },
    /// The request got no answer: no network, or too slow.
    HttpFailed {
        id: String,
    },
    /// The delay of `Action::Timer` has passed.
    Timer,
    /// Send this message, then answer `Sent` or `NotSent` with the same `local`.
    Send {
        chat: String,
        local: String,
        text: String,
        attachment: Option<Attachment>,
    },
    /// The chat has been opened: its older messages are welcome.
    Open {
        chat: String,
    },
    Read {
        chat: String,
    },
    /// An empty `emoji` removes my reaction.
    React {
        chat: String,
        id: String,
        emoji: String,
    },
    Delete {
        chat: String,
        id: String,
    },
    Edit {
        chat: String,
        id: String,
        text: String,
    },
    /// The person signs out: last chance to close the session on the server.
    Stop,
}

/// File to send. Its bytes stay with Lazarus: `Body::Attachment` puts them in a request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub kind: Kind,
    pub mime: String,
    pub size: u64,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Image,
    Gif,
    Video,
    /// `Media::width` is then its length in milliseconds.
    Audio,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Action {
    /// Ask the person something (login, password, code). The answer comes back as `Event::Answer`.
    Ask {
        title: String,
        help: String,
        secret: bool,
    },
    Http(Request),
    /// One timer at a time: a new one replaces the previous one.
    Timer {
        ms: u64,
    },
    /// Keep this for the next start, in place of what was there: token, position in the stream…
    Store(String),
    /// The account works. Its name is shown in the list of accounts.
    Connected {
        account: String,
    },
    /// Connection lost: Lazarus starts again later, with a fresh instance.
    Retry {
        reason: String,
    },
    /// Only the person can solve this. `forget` also erases the store (expired session).
    Fail {
        reason: String,
        forget: bool,
    },
    /// Show something without closing the connection.
    Notice(String),
    /// To give before the first message of a chat, then whenever it changes.
    Chat {
        id: String,
        title: String,
        group: bool,
        unread: Option<u32>,
    },
    Message {
        chat: String,
        id: String,
        /// Empty if it is mine, or in a chat with one person.
        author: String,
        mine: bool,
        text: String,
        /// Milliseconds since 1970.
        date: i64,
        media: Option<Media>,
        /// It has just arrived: count it as unread and notify. False for history.
        new: bool,
    },
    Sent {
        local: String,
        id: String,
    },
    NotSent {
        local: String,
    },
    Edited {
        chat: String,
        id: String,
        text: String,
    },
    Deleted {
        chat: String,
        id: String,
    },
    /// All the reactions of a message: emoji, number of people, and whether I am one of them.
    Reactions {
        chat: String,
        id: String,
        list: Vec<(String, u32, bool)>,
    },
    /// Read on another device.
    ReadElsewhere {
        chat: String,
    },
    /// Headers that Lazarus adds when it downloads files (`Media`, `Avatar`): put the token here rather than in each
    /// request, which is kept with the message.
    FileHeaders(Vec<(String, String)>),
    /// Picture of a chat.
    Avatar {
        chat: String,
        request: Request,
    },
}

/// File received. Lazarus downloads it with this request when it is needed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Media {
    pub kind: Kind,
    /// Size in pixels, 0 if unknown.
    pub width: u32,
    pub height: u32,
    pub request: Request,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Returned in `Event::Http`, to recognise the answer.
    pub id: String,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
    /// Two minutes at most.
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Body {
    #[default]
    Empty,
    Text(String),
    /// Bytes of the attachment given in `Event::Send` with this `local`.
    Attachment {
        local: String,
    },
}

impl Request {
    pub fn new(id: impl Into<String>, method: &str, url: impl Into<String>) -> Self {
        Self { id: id.into(), method: method.into(), url: url.into(), headers: vec![], body: Body::Empty, timeout_ms: 30_000 }
    }

    pub fn get(id: impl Into<String>, url: impl Into<String>) -> Self {
        Self::new(id, "GET", url)
    }

    pub fn post(id: impl Into<String>, url: impl Into<String>, json: &serde_json::Value) -> Self {
        Self::new(id, "POST", url).json(json)
    }

    pub fn json(mut self, v: &serde_json::Value) -> Self {
        self.body = Body::Text(v.to_string());
        self.header("Content-Type", "application/json")
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn bearer(self, token: &str) -> Self {
        self.header("Authorization", format!("Bearer {token}"))
    }

    pub fn timeout(mut self, ms: u64) -> Self {
        self.timeout_ms = ms;
        self
    }
}

impl From<Request> for Action {
    fn from(r: Request) -> Self {
        Action::Http(r)
    }
}

/// Writes a text as one piece of a URL path or query.
pub fn url_encode(t: &str) -> String {
    t.bytes().fold(String::new(), |mut s, o| {
        if o.is_ascii_alphanumeric() || b"-_.~".contains(&o) {
            s.push(o as char);
        } else {
            s.push_str(&format!("%{o:02X}"));
        }
        s
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn encoded() {
        assert_eq!(super::url_encode("!a:b.c/é"), "%21a%3Ab.c%2F%C3%A9");
    }
}
