//! Matrix extension: the rooms of a Matrix account, next to the other networks.
//!
//! Encrypted rooms are listed, but their messages can't be read here: that would take the encryption of Matrix, with keys
//! this extension doesn't have. Lazarus never sends plain text to them either.
use lazarus_extension::json::{Value, from_str, json};
use lazarus_extension::network::url_encode;
use lazarus_extension::{Action, Attachment, Body, Event, Extension, Info, Kind, Media, Network, Request, export};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const ENCRYPTED: &str = "[encrypted message: read it in another Matrix app]";

/// Who, emoji, and identifier of the reaction itself.
type Reaction = (String, String, String);

#[derive(Default)]
pub struct Matrix {
    server: String,
    user: String,
    token: String,
    /// Position in the stream of events.
    since: String,
    /// Typed, waiting for the password.
    login: Option<String>,
    online: bool,
    encrypted: BTreeSet<String>,
    titles: BTreeMap<String, Title>,
    /// Display names, by user.
    names: HashMap<String, String>,
    /// Rooms whose history has been asked for.
    opened: HashSet<String>,
    /// By room and message.
    reactions: HashMap<(String, String), Vec<Reaction>>,
    /// Files being uploaded: room, caption and file, by local identifier.
    uploads: HashMap<String, (String, String, Attachment)>,
    counter: u64,
}

#[derive(Default, Clone, PartialEq)]
struct Title {
    /// Chosen for the room.
    name: String,
    /// Otherwise, the people in it.
    heroes: Vec<String>,
    group: bool,
}

impl Extension for Matrix {
    const INFO: Info = Info {
        name: "Matrix",
        description: "Adds your Matrix account: rooms and direct messages, with pictures and reactions. Encrypted rooms can't be read.",
        version: "1.0",
        author: "Lazarus",
        network: Some(Network { name: "Matrix", color: 0x0D7A5F, hosts: &[], asks_server: true, can_edit: true, can_delete: true }),
        ..Info::EMPTY
    };

    fn on_event(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::Start { store, server, .. } => self.start(&store, server),
            Event::Answer(t) => self.answer(t),
            Event::Http { id, status, body } => self.http(&id, status, &from_str(&body).unwrap_or_default()),
            Event::HttpFailed { id } => match id.split_once(' ').unwrap_or((id.as_str(), "")) {
                ("send" | "upload", local) => self.not_sent(local),
                ("login" | "sync", _) => vec![Action::Retry { reason: "Your Matrix server doesn't answer.".into() }],
                _ => vec![],
            },
            Event::Timer => vec![self.sync()],
            Event::Send { chat, local, text, attachment } => self.send(chat, local, text, attachment),
            Event::Open { chat } if self.opened.insert(chat.clone()) => {
                let u = format!("rooms/{}/messages?dir=b&limit=50", url_encode(&chat));
                vec![self.request(format!("history {chat}"), "GET", &u).into()]
            }
            Event::Open { .. } => vec![],
            Event::Read { chat } => {
                let u = format!("rooms/{}/messages?dir=b&limit=1", url_encode(&chat));
                vec![self.request(format!("last {chat}"), "GET", &u).into()]
            }
            Event::React { chat, id, emoji } => self.react(&chat, &id, &emoji),
            Event::Delete { chat, id } => vec![self.redact(&chat, &id)],
            Event::Edit { chat, id, text } => {
                let new = json!({"msgtype": "m.text", "body": text});
                let b = json!({
                    "msgtype": "m.text", "body": format!("* {text}"), "m.new_content": new,
                    "m.relates_to": {"rel_type": "m.replace", "event_id": id},
                });
                let n = self.unique();
                vec![self.put("edit", &chat, "m.room.message", &n, &b)]
            }
            Event::Stop if !self.token.is_empty() => vec![self.request("logout", "POST", "logout").json(&json!({})).into()],
            Event::Stop => vec![],
        }
    }
}

export!(Matrix);

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn ask_login(help: &str) -> Action {
    Action::Ask { title: "Username".into(), help: help.into(), secret: false }
}

impl Matrix {
    fn start(&mut self, store: &str, server: String) -> Vec<Action> {
        *self = Self { server, ..Default::default() };
        let v: Value = from_str(store).unwrap_or_default();
        self.token = text(&v["token"]);
        if self.token.is_empty() {
            return vec![ask_login("The one of your Matrix account, for example alice.")];
        }
        (self.user, self.since) = (text(&v["user"]), text(&v["since"]));
        self.encrypted = v["encrypted"].as_array().into_iter().flatten().map(text).collect();
        vec![self.file_headers(), self.sync()]
    }

    fn answer(&mut self, t: String) -> Vec<Action> {
        let Some(user) = self.login.take() else {
            self.login = Some(t);
            return vec![Action::Ask { title: "Password".into(), help: "It goes only to your server.".into(), secret: true }];
        };
        let b = json!({
            "type": "m.login.password", "password": t, "initial_device_display_name": "Lazarus",
            "identifier": {"type": "m.id.user", "user": user},
        });
        vec![self.request("login", "POST", "login").json(&b).into()]
    }

    fn file_headers(&self) -> Action {
        Action::FileHeaders(vec![("Authorization".into(), format!("Bearer {}", self.token))])
    }

    fn request(&self, id: impl Into<String>, method: &str, path: &str) -> Request {
        let r = Request::new(id, method, format!("https://{}/_matrix/client/v3/{path}", self.server));
        if self.token.is_empty() { r } else { r.bearer(&self.token) }
    }

    fn unique(&mut self) -> String {
        self.counter += 1;
        // The position changes at every start: two sessions never use the same name.
        format!("{}-{}", self.since.len() as u64 + self.counter, self.since)
    }

    fn put(&self, tag: &str, room: &str, kind: &str, txn: &str, b: &Value) -> Action {
        self.request(tag, "PUT", &format!("rooms/{}/send/{kind}/{}", url_encode(room), url_encode(txn))).json(b).into()
    }

    fn redact(&mut self, room: &str, id: &str) -> Action {
        let n = self.unique();
        let u = format!("rooms/{}/redact/{}/{}", url_encode(room), url_encode(id), url_encode(&n));
        self.request("redact", "PUT", &u).json(&json!({})).into()
    }

    fn store(&self) -> Action {
        Action::Store(json!({"token": self.token, "user": self.user, "since": self.since, "encrypted": self.encrypted}).to_string())
    }

    /// The server keeps this request open until something happens.
    fn sync(&self) -> Action {
        let f = json!({
            "room": {"timeline": {"limit": 30}, "state": {"lazy_load_members": true}, "ephemeral": {"types": ["m.receipt"]}, "account_data": {"types": []}},
            "presence": {"types": []}, "account_data": {"types": []},
        });
        let mut u = format!("sync?filter={}", url_encode(&f.to_string()));
        if !self.since.is_empty() {
            // The first answer comes at once: it says that the account works.
            u += &format!("&since={}&timeout={}", url_encode(&self.since), if self.online { 30_000 } else { 0 });
        }
        self.request("sync", "GET", &u).timeout(90_000).into()
    }

    fn send(&mut self, chat: String, local: String, body: String, attachment: Option<Attachment>) -> Vec<Action> {
        if self.encrypted.contains(&chat) {
            let t = "This room is encrypted: Lazarus can't write in it.";
            return vec![Action::NotSent { local }, Action::Notice(t.into())];
        }
        if let Some(a) = attachment {
            let u = format!("https://{}/_matrix/media/v3/upload", self.server);
            let mut r =
                Request::new(format!("upload {local}"), "POST", u).bearer(&self.token).header("Content-Type", &a.mime).timeout(120_000);
            r.body = Body::Attachment { local: local.clone() };
            self.uploads.insert(local, (chat, body, a));
            return vec![r.into()];
        }
        vec![self.put(&format!("send {local}"), &chat, "m.room.message", &local, &json!({"msgtype": "m.text", "body": body}))]
    }

    fn not_sent(&mut self, local: &str) -> Vec<Action> {
        self.uploads.remove(local);
        vec![Action::NotSent { local: local.into() }]
    }

    fn react(&mut self, room: &str, id: &str, emoji: &str) -> Vec<Action> {
        let l = self.reactions.entry((room.into(), id.into())).or_default();
        // One reaction per person, as everywhere in Lazarus.
        let old: Vec<_> = l.iter().filter(|r| r.0 == self.user && r.1 != emoji).map(|r| r.2.clone()).collect();
        let mut out: Vec<_> = old.iter().map(|r| self.redact(room, r)).collect();
        if !emoji.is_empty() {
            let n = self.unique();
            let b = json!({"m.relates_to": {"rel_type": "m.annotation", "event_id": id, "key": emoji}});
            out.push(self.put("react", room, "m.reaction", &n, &b));
        }
        out
    }

    fn http(&mut self, id: &str, status: u16, v: &Value) -> Vec<Action> {
        let (tag, rest) = id.split_once(' ').unwrap_or((id, ""));
        let ok = (200..300).contains(&status);
        if status == 401 && tag != "login" {
            return vec![Action::Fail { reason: "Your Matrix session has expired. Sign in again.".into(), forget: true }];
        }
        match tag {
            "login" if ok => {
                (self.token, self.user) = (text(&v["access_token"]), text(&v["user_id"]));
                vec![self.store(), self.file_headers(), self.sync()]
            }
            "login" if status == 403 => vec![ask_login("Wrong username or password. Try again.")],
            "login" if status == 404 => {
                vec![Action::Fail { reason: "There is no Matrix server at this address.".into(), forget: true }]
            }
            "login" => vec![Action::Fail { reason: format!("Your server refused to sign you in (answer {status})."), forget: true }],
            "sync" if ok => self.synced(v),
            // Too many requests, or a server being restarted.
            "sync" if self.online => vec![Action::Timer { ms: v["retry_after_ms"].as_u64().unwrap_or(10_000).clamp(1_000, 300_000) }],
            "sync" => vec![Action::Retry { reason: format!("Your Matrix server isn't working properly (answer {status}).") }],
            "send" if ok => vec![Action::Sent { local: rest.into(), id: text(&v["event_id"]) }],
            "send" => self.not_sent(rest),
            "upload" => match self.uploads.remove(rest).filter(|_| ok && v["content_uri"].is_string()) {
                Some((room, caption, a)) => {
                    vec![self.put(&format!("send {rest}"), &room, "m.room.message", rest, &file(&a, &caption, &v["content_uri"]))]
                }
                None => self.not_sent(rest),
            },
            "history" if ok => {
                let mut out = vec![];
                // Newest first: reactions and edits come before what they change.
                let l: Vec<_> = v["chunk"].as_array().into_iter().flatten().collect();
                self.learn(rest, v["state"].as_array().into_iter().flatten());
                l.iter().rev().for_each(|e| self.event(rest, e, false, &mut out));
                out
            }
            "last" if ok => match v["chunk"][0]["event_id"].as_str() {
                Some(e) => {
                    let u = format!("rooms/{}/receipt/m.read/{}", url_encode(rest), url_encode(e));
                    vec![self.request("receipt", "POST", &u).json(&json!({})).into()]
                }
                None => vec![],
            },
            "edit" | "react" | "redact" if !ok => vec![Action::Notice("Your Matrix server refused this change.".into())],
            _ => vec![],
        }
    }

    fn synced(&mut self, v: &Value) -> Vec<Action> {
        let mut out = vec![];
        if !std::mem::replace(&mut self.online, true) {
            out.push(Action::Connected { account: self.user.clone() });
        }
        let first = self.since.is_empty();
        for (id, r) in v["rooms"]["join"].as_object().into_iter().flatten() {
            self.room(id, r, first, &mut out);
        }
        for (_, r) in v["rooms"]["invite"].as_object().into_iter().flatten().filter(|_| !first) {
            let l = || r["invite_state"]["events"].as_array().into_iter().flatten();
            let name = l().find(|e| e["type"] == "m.room.name").map(|e| text(&e["content"]["name"])).unwrap_or_default();
            let t = if name.is_empty() { "You have a new invitation.".into() } else { format!("You are invited to {name}.") };
            out.push(Action::Notice(format!("{t} Accept it in another Matrix app.")));
        }
        self.since = text(&v["next_batch"]);
        out.push(self.store());
        out.push(self.sync());
        out
    }

    fn room(&mut self, id: &str, r: &Value, first: bool, out: &mut Vec<Action>) {
        let (state, timeline) = (&r["state"]["events"], &r["timeline"]["events"]);
        let all = || state.as_array().into_iter().chain(timeline.as_array()).flatten();
        self.learn(id, all());
        let mut t = self.titles.get(id).cloned().unwrap_or_default();
        if let Some(e) = all().rfind(|e| e["type"] == "m.room.name") {
            t.name = text(&e["content"]["name"]);
        }
        if let Some(l) = r["summary"]["m.heroes"].as_array() {
            t.heroes = l.iter().map(text).collect();
        }
        if let Some(n) = r["summary"]["m.joined_member_count"].as_u64() {
            t.group = n > 2;
        }
        let unread = r["unread_notifications"]["notification_count"].as_u64().map(|n| n as u32);
        // After a restart, what the server leaves out is already in Lazarus: an empty title changes nothing there.
        let known = self.titles.insert(id.into(), t.clone());
        if known.as_ref() != Some(&t) || unread.is_some_and(|n| n > 0) {
            let people = t.heroes.iter().map(|u| self.name(u)).collect::<Vec<_>>().join(", ");
            let title = if t.name.is_empty() { people } else { t.name };
            out.push(Action::Chat { id: id.into(), title, group: t.group, unread: if first { unread } else { None } });
        }
        if let Some(e) = all().rfind(|e| e["type"] == "m.room.avatar")
            && let Some(u) = e["content"]["url"].as_str().and_then(|u| self.content(u))
        {
            out.push(Action::Avatar { chat: id.into(), request: Request::get("", u) });
        }
        for e in timeline.as_array().into_iter().flatten() {
            self.event(id, e, !first, out);
        }
        // My receipt, sent by another app.
        let receipts = r["ephemeral"]["events"].as_array().into_iter().flatten().filter_map(|e| e["content"].as_object()).flatten();
        if receipts.into_iter().any(|(_, r)| r["m.read"][&self.user].is_object() || r["m.read.private"][&self.user].is_object()) {
            out.push(Action::ReadElsewhere { chat: id.into() });
        }
    }

    fn learn<'a>(&mut self, room: &str, l: impl Iterator<Item = &'a Value>) {
        for e in l {
            match e["type"].as_str() {
                Some("m.room.encryption") => drop(self.encrypted.insert(room.into())),
                Some("m.room.member") => {
                    if let Some(n) = e["content"]["displayname"].as_str().filter(|n| !n.trim().is_empty()) {
                        self.names.insert(text(&e["state_key"]), n.into());
                    }
                }
                _ => {}
            }
        }
    }

    /// Display name, or `alice` for `@alice:example.org`.
    fn name(&self, user: &str) -> String {
        let short = || user.trim_start_matches('@').split(':').next().unwrap_or(user).to_string();
        self.names.get(user).cloned().unwrap_or_else(short)
    }

    /// `mxc://server/id`, as an address where the file can be downloaded.
    fn content(&self, mxc: &str) -> Option<String> {
        let (server, id) = mxc.strip_prefix("mxc://")?.split_once('/')?;
        Some(format!("https://{}/_matrix/client/v1/media/download/{}/{}", self.server, url_encode(server), url_encode(id)))
    }

    fn event(&mut self, room: &str, e: &Value, new: bool, out: &mut Vec<Action>) {
        let (c, sender, id) = (&e["content"], text(&e["sender"]), text(&e["event_id"]));
        let relates = &c["m.relates_to"];
        let chat = room.to_string();
        match e["type"].as_str() {
            Some("m.reaction") => {
                let (Some(to), Some(k)) = (relates["event_id"].as_str(), relates["key"].as_str()) else { return };
                let l = self.reactions.entry((chat, to.into())).or_default();
                if l.iter().all(|r| r.2 != id) {
                    l.push((sender, k.into(), id));
                    out.push(self.totals(room, to));
                }
            }
            Some("m.room.redaction") => {
                let gone = e["redacts"].as_str().or(c["redacts"].as_str()).unwrap_or_default();
                let of = self.reactions.iter().find(|(k, l)| k.0 == room && l.iter().any(|r| r.2 == gone)).map(|(k, _)| k.clone());
                match of {
                    Some(k) => {
                        self.reactions.get_mut(&k).into_iter().for_each(|l| l.retain(|r| r.2 != gone));
                        out.push(self.totals(room, &k.1));
                    }
                    None => out.push(Action::Deleted { chat, id: gone.into() }),
                }
            }
            Some("m.room.message") if relates["rel_type"] == "m.replace" => {
                let (to, t) = (text(&relates["event_id"]), text(&c["m.new_content"]["body"]));
                if !t.is_empty() {
                    out.push(Action::Edited { chat, id: to, text: t });
                }
            }
            Some(k @ ("m.room.message" | "m.sticker" | "m.room.encrypted")) => {
                let mine = sender == self.user;
                // Mine, seen in the stream before the answer to my request.
                if let Some(local) = e["unsigned"]["transaction_id"].as_str().filter(|t| mine && t.starts_with("local:")) {
                    out.push(Action::Sent { local: local.into(), id });
                    return;
                }
                let (t, media) = if k == "m.room.encrypted" { (ENCRYPTED.into(), None) } else { self.read(k, c) };
                if t.is_empty() && media.is_none() {
                    return;
                }
                let (author, date) = (self.name(&sender), e["origin_server_ts"].as_i64().unwrap_or_default());
                out.push(Action::Message { chat, id, author, mine, text: t, date, media, new });
            }
            _ => {}
        }
    }

    /// Text and file of a message.
    fn read(&self, event: &str, c: &Value) -> (String, Option<Media>) {
        let body = text(&c["body"]);
        let kind = match (event, c["msgtype"].as_str().unwrap_or_default()) {
            ("m.sticker", _) | (_, "m.image") => Kind::Image,
            (_, "m.video") => Kind::Video,
            (_, "m.audio") => Kind::Audio,
            (_, "m.file") => return (format!("[file] {body}"), None),
            (_, "m.emote") => return (format!("* {body}"), None),
            _ => return (body, None),
        };
        let Some(u) = c["url"].as_str().and_then(|u| self.content(u)) else { return (body, None) };
        let i = &c["info"];
        let size = |k: &str| i[k].as_u64().unwrap_or_default() as u32;
        let (width, height) = if kind == Kind::Audio { (size("duration"), 0) } else { (size("w"), size("h")) };
        let kind = if i["mimetype"] == "image/gif" { Kind::Gif } else { kind };
        // Without `filename`, the body is only the name of the file.
        let caption = if c["filename"].as_str().is_some_and(|f| f != body) { body } else { String::new() };
        (caption, Some(Media { kind, width, height, request: Request::get("", u).timeout(120_000) }))
    }

    fn totals(&self, room: &str, id: &str) -> Action {
        let mut list: Vec<(String, u32, bool)> = vec![];
        for (who, k, _) in self.reactions.get(&(room.to_string(), id.to_string())).into_iter().flatten() {
            let mine = *who == self.user;
            match list.iter_mut().find(|r| r.0 == *k) {
                Some(r) => (r.1, r.2) = (r.1 + 1, r.2 || mine),
                None => list.push((k.clone(), 1, mine)),
            }
        }
        Action::Reactions { chat: room.into(), id: id.into(), list }
    }
}

/// Message carrying an uploaded file.
fn file(a: &Attachment, caption: &str, uri: &Value) -> Value {
    let (kind, name) = match a.kind {
        Kind::Image | Kind::Gif => ("m.image", "picture"),
        Kind::Video => ("m.video", "video"),
        Kind::Audio => ("m.audio", "voice message"),
    };
    let info = match a.kind {
        Kind::Audio => json!({"mimetype": a.mime, "size": a.size, "duration": a.width}),
        _ => json!({"mimetype": a.mime, "size": a.size, "w": a.width, "h": a.height}),
    };
    json!({"msgtype": kind, "body": if caption.is_empty() { name } else { caption }, "filename": name, "url": uri, "info": info})
}
