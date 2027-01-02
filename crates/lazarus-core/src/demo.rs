//! Fake connector: brings the interface to life without any account (`lazarus --demo`).
use crate::connector::{Command, ConnectionState, Connector, Emitter, HubEvent};
use crate::invitation;
use crate::links::Preview;
use crate::model::{ConvId, Conversation, Media, MediaKind, Message, Network, Participant, State, id_local, now_ms};
use crate::ticket::Ticket;
use std::time::Duration;

pub struct Demo {
    e: Emitter,
    rt: tokio::runtime::Handle,
}

impl Demo {
    pub fn new(e: Emitter, rt: tokio::runtime::Handle) -> Self {
        Self { e, rt }
    }

    fn image(&self, conv: &str, kind: MediaKind, date: i64) {
        let (o, l, h): (&[u8], _, _) = match kind {
            MediaKind::Gif => (include_bytes!("../demo/anim.gif"), 160, 120),
            MediaKind::Audio => (include_bytes!("../demo/vocal.ogg"), 6000, 0),
            _ => (include_bytes!("../demo/photo.jpg"), 480, 320),
        };
        let file = self.e.medias().put_away(self.e.network, o).ok();
        self.message(conv, "Camille", "", date, false, Some(Media { kind, width: l, height: h, reference: String::new(), file }));
    }

    fn got(&self, conv: &str, author: &str, text: &str, date: i64, is_new: bool) {
        self.message(conv, author, text, date, is_new, None);
    }

    /// A message of mine, edited, and reactions.
    fn emoji_demo(&self, conv: &str) {
        let id = format!("demo:moi-{conv}");
        let msg = Message {
            conv: ConvId::new(self.e.network, conv),
            id: id.clone(),
            author: String::new(),
            mine: true,
            text: "I'll bring the caek".into(),
            date: now_ms() - 120_000,
            state: State::ReadIt,
            media: None,
        };
        let conv = conv.to_string();
        self.e.emit(HubEvent::Message { msg, is_new: false });
        self.e.emit(HubEvent::Edited { conv: conv.clone(), id: id.clone(), text: "I'll bring the cake".into() });
        let list = vec![("❤️".to_string(), 3, true), ("🔥".to_string(), 1, false)];
        self.e.emit(HubEvent::Reactions { conv, id, list });
    }

    fn message(&self, conv: &str, author: &str, text: &str, date: i64, is_new: bool, media: Option<Media>) {
        let msg = Message {
            conv: ConvId::new(self.e.network, conv),
            id: id_local().replace("local:", "demo:"),
            author: author.into(),
            mine: false,
            text: text.into(),
            date,
            state: State::Sent,
            media,
        };
        self.e.emit(HubEvent::Message { msg, is_new });
    }
}

impl crate::links::Web for Demo {
    fn preview(&self, e: Emitter, conv: String, id: String, url: String) {
        let real = url.contains("instagram");
        let image = e.medias().put_away(e.network, include_bytes!("../demo/photo.jpg")).ok();
        let (site, title) = if real { ("Instagram", "A demo reel") } else { ("Example", "A demo article") };
        let description = "What the site says about its page, in two lines at most so as not to drown the conversation.".into();
        let a = Preview {
            url,
            site: site.into(),
            title: title.into(),
            description,
            image,
            film: None,
            width: 480,
            height: 320,
            readable: real,
        };
        e.emit(HubEvent::Preview { conv, id, preview: Some(a) });
    }

    fn film(&self, e: Emitter, conv: String, id: String, _: String) {
        let file = e.medias().put_away(e.network, FILM).ok();
        e.emit(HubEvent::Film { conv, id, file });
    }
}

/// Six seconds, vertical, with sound.
const FILM: &[u8] = include_bytes!("../demo/film.mp4");

impl Connector for Demo {
    fn network(&self) -> Network {
        self.e.network
    }

    fn order(&self, c: Command) {
        match c {
            Command::Connect => {
                let t = now_ms();
                let (id, title, is_group, age) = match self.e.network {
                    Network::Lazarus => ("camille", "Camille", false, 1),
                    Network::WhatsApp => ("projet", "S2 project, Tuesday afternoon group", true, 3),
                    Network::Telegram => ("sacha", "Sacha", false, 26),
                    Network::Instagram => ("camille.b", "camille.b", false, 60),
                    Network::GoogleMessages | Network::Extension(_) => ("maman", "Mum", false, 80),
                };
                let conv = Conversation {
                    key: ConvId::new(self.e.network, id),
                    title: title.into(),
                    is_group,
                    unread: 0,
                    last: 0,
                    preview: String::new(),
                    avatar: None,
                };
                self.e.emit(HubEvent::Conversation { conv, unread: None });
                let t = t - 3_600_000 * age;
                self.got(id, "Camille", "Hi! Did you make progress on the report?", t, false);
                self.got(id, "Sacha", "I'll read part 2 again tonight, with the diagrams and the full bibliography.", t + 60_000, true);
                self.image(id, MediaKind::Image, t + 120_000);
                self.image(id, MediaKind::Gif, t + 180_000);
                self.image(id, MediaKind::Audio, t + 190_000);
                self.got(id, "Camille", "So good 😂🔥 shall we celebrate? 🎉👍🏽 ❤️ 🇫🇷 👩‍💻", t + 240_000, true);
                if self.e.network == Network::Instagram {
                    self.image(id, MediaKind::Video, t + 200_000);
                }
                if self.e.network == Network::Telegram {
                    self.got(id, "Sacha", "Look at this https://www.instagram.com/reel/DEMO12345/", t + 200_000, true);
                    self.got(id, "Sacha", "and also https://example.com/article", t + 210_000, true);
                }
                self.emoji_demo(id);
                if self.e.network != Network::Telegram {
                    self.e.avatar(id.into(), include_bytes!("../demo/profil.png"));
                }
                if is_group {
                    // Handles as they are seen: decorated letters, other scripts.
                    let people_list = [
                        ("camille@demo", "Camille", "+33 6 00 00 00 01"),
                        ("33611111111@s.whatsapp.net", "Noé", "+33611111111"),
                        ("3", "𝐌𝐚𝐫𝐢𝐧 ⛓️", ""),
                        ("4", "𝓜𝓲𝓷𝓪 🅰🅻🅸 ⓩ", ""),
                        ("5", "ᴊᴜʟᴇs 𝕯𝖊𝖛 ꜱ", ""),
                        ("6", "Юлия", ""),
                        ("7", "美咲 유나", ""),
                        ("8", "سارة", ""),
                        ("9", "", "+33 6 00 00 00 09"),
                    ];
                    let p = |(a, n, x): (&str, &str, &str)| Participant { address: a.into(), name: n.into(), handle_name: x.into() };
                    self.e.emit(HubEvent::Participants { conv: id.into(), list: people_list.map(p).into() });
                    let address = "camille@demo".to_string();
                    self.e.emit(HubEvent::Member { conv: id.into(), name: "Camille".into(), address: address.clone() });
                    self.e.avatar(address, include_bytes!("../demo/profil.png"));
                }
                if self.e.network == Network::Instagram {
                    let p = Participant { address: "u/1".into(), name: title.into(), handle_name: "@camille.b".into() };
                    self.e.emit(HubEvent::Participants { conv: id.into(), list: vec![p] });
                }
                if self.e.network == Network::WhatsApp {
                    self.e.emit(HubEvent::Identity { name: "Alix".into(), number: "33600000000".into() });
                    let t = Ticket {
                        relay: "https://relais.example".into(),
                        mailbox: [1; 16],
                        repository: [2; 32],
                        fingerprint: [3; 32],
                        name: "Noé".into(),
                    };
                    self.got("33611111111@s.whatsapp.net", "Noé", &invitation::propose(&t.write()), now_ms(), true);
                }
                if self.e.network == Network::Lazarus {
                    self.e.emit(HubEvent::Ticket(format!("lazarus1:{}", "demonstration".repeat(12))));
                }
                self.e.state(ConnectionState::Connected { account: "demo".into() });
            }
            Command::Send { conv, text, local, .. } => {
                let d = Demo { e: self.e.clone(), rt: self.rt.clone() };
                self.rt.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let failure = text == "failure";
                    let state = if failure { State::Failure } else { State::Sent };
                    d.e.emit(HubEvent::Receipt { conv: conv.clone(), local, remote: None, state });
                    if !failure {
                        tokio::time::sleep(Duration::from_millis(700)).await;
                        d.got(&conv, "Camille", &format!("Received: {text}"), now_ms(), true);
                    }
                });
            }
            Command::FindNumber(n) => self.e.emit(HubEvent::Number(Ok(Some(format!("{n}@s.whatsapp.net"))))),
            Command::AddContact(t, Some(origin)) => {
                let Some(t) = Ticket::read(&t) else { return };
                let id = t.contact();
                self.got(&id, &t.name, "Hi, here I am on Lazarus!", now_ms(), false);
                self.e.emit(HubEvent::Linked { conv: id, origin });
            }
            Command::LoadFilm { conv, id, .. } => {
                let e = self.e.clone();
                self.rt.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    e.media_ready(conv, id, FILM);
                });
            }
            Command::Delete { conv, id } => self.e.emit(HubEvent::Deleted { conv: Some(conv), id }),
            Command::Edit { conv, id, text } => self.e.emit(HubEvent::Edited { conv, id, text }),
            Command::Disconnect => self.e.state(ConnectionState::Absent),
            _ => {}
        }
    }
}
