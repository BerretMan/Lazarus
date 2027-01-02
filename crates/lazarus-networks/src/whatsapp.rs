//! WhatsApp as a linked device (`whatsapp-rust`). Unofficial client: the account can be suspended.
mod content;
mod film;
mod find_again;
mod medias;
mod photos;
mod register;
mod sending;

use content::{Content, Effect, content, effect};
use lazarus_core::connector::{Command, ConnectionState, Emitter, HubEvent};
use lazarus_core::driver::{End, Orders, Session, ask_for};
use lazarus_core::folders::{private_file, write_private};
use lazarus_core::invitation::number;
use lazarus_core::model::{ConvId, Conversation, Message, Network, Participant, State};
use register::{Actor, Gesture, Profile, Register, Sharing};
use sending::{Sending, WhatPart};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use whatsapp_rust::pair_code::PairCodeOptions;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::types::events::{Event, EventHandler};
use whatsapp_rust::wacore::types::message::{EditAttribute, MessageSource};
use whatsapp_rust::wacore::types::presence::ReceiptType;
use whatsapp_rust::wacore_binary::JidExt;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::{Client, Jid};

const MAX_HISTORY: usize = 60;
const DELAY: Duration = Duration::from_secs(30);
/// Beyond that, WhatsApp ends up refusing to give more.
const MAX_CODES: u32 = 5;
/// Between the code being typed and WhatsApp's answer.
const GRACE: Duration = Duration::from_secs(60);
const EXPIRE: &str = "The code has expired. Start again when the phone is ready.";

pub struct WhatsApp {
    base: PathBuf,
    /// Known names; created once the account is linked, so it also serves as a marker.
    names: PathBuf,
    /// Author of each message (`register.rs`).
    register: PathBuf,
    /// In front of the QR code, the user preferred their number.
    by_number: AtomicBool,
}

impl WhatsApp {
    pub fn new(folder: &Path) -> Self {
        Self {
            base: folder.join("whatsapp.db"),
            names: folder.join("whatsapp-noms.json"),
            register: folder.join("whatsapp-registre.jsonl"),
            by_number: AtomicBool::new(false),
        }
    }
}

/// Passes on the events in order: the `Bot`'s callbacks may cross.
struct Relay(mpsc::UnboundedSender<Arc<Event>>);

impl EventHandler for Relay {
    fn handle_event(&self, e: Arc<Event>) {
        let _ = self.0.send(e);
    }
}

impl Session for WhatsApp {
    fn stored_one(&self) -> bool {
        self.names.exists() && self.base.exists()
    }

    fn erase(&self) {
        let base = self.base.display();
        for f in [self.names.clone(), self.register.clone(), self.base.clone(), format!("{base}-wal").into(), format!("{base}-shm").into()]
        {
            let _ = std::fs::remove_file(f);
        }
    }

    async fn live(self: Arc<Self>, mut orders: Orders, e: Emitter) -> Result<End, String> {
        loop {
            let r = self.session(&mut orders, &e).await;
            // Another link is starting: the one of the QR code is closed.
            if !self.by_number.load(Ordering::SeqCst) || r.is_err() {
                return r;
            }
            e.state(ConnectionState::InProgress);
        }
    }
}

impl WhatsApp {
    async fn session(&self, orders: &mut Orders, e: &Emitter) -> Result<End, String> {
        let e = e.clone();
        let by_number = self.by_number.swap(false, Ordering::SeqCst);
        let mut number = None;
        if !self.stored_one() {
            self.erase(); // left over from an unfinished pairing
            // On the phone, it is impossible to scan its own screen: we go through a code.
            if cfg!(target_os = "android") || by_number {
                let help = match lazarus_core::invitation::local_dialling_code() {
                    Some(_) => "The one of your WhatsApp account, for example 06 12 34 56 78.",
                    None => "The one of your WhatsApp account, with the country code, for example +33 6 12 34 56 78.",
                };
                let mut title = "Phone number";
                while number.is_none() {
                    let Some(n) = ask_for(orders, &e, title, help, false).await else { return Ok(End::Disconnected) };
                    number = international(&n, lazarus_core::invitation::local_dialling_code());
                    title = "The number is incomplete: add the country code";
                }
            }
        }
        private_file(&self.base).map_err(|x| x.to_string())?;
        let base = SqliteStore::open(&self.base.to_string_lossy()).await.map_err(|x| format!("WhatsApp database: {x}"))?;
        let (tx, evts) = mpsc::unbounded_channel();
        let mut b = Bot::builder().with_backend(base).with_event_handler(Relay(tx));
        if let Some(n) = &number {
            b = b.with_pair_code(PairCodeOptions { phone_number: n.clone(), ..Default::default() });
        }
        let bot = b.build().await.map_err(|x| x.to_string())?;
        let client = bot.client();
        let handle_bar = bot.spawn(); // dropped, it stops the client
        let names = std::fs::read(&self.names).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let medias = Arc::new(medias::Medias::new(client.clone(), e.clone()));
        let register = Sharing::new(Register::open(&self.register));
        let (sendings, to_send) = mpsc::unbounded_channel();
        let (photos, to_show) = mpsc::unbounded_channel();
        let mut task_list = JoinSet::new();
        task_list.spawn(sending::dispatch(medias.clone(), register.clone(), to_send));
        task_list.spawn(photos::serve(medias.clone(), e.clone(), to_show));
        let mut v = Life {
            client,
            e,
            file: self.names.clone(),
            names,
            names_changed: false,
            to_read: HashMap::new(),
            pairing: number.map(|number| Pairing { number, codes: 0, expire: None }),
            medias,
            prompts: Arc::default(),
            sendings,
            photos,
            register,
            task_list,
            other_way: false,
        };
        let r = v.loop_run(evts, orders).await;
        if v.other_way {
            self.by_number.store(true, Ordering::SeqCst);
        }
        lazarus_core::platform::keep_active(None);
        v.save_names();
        // Before the client stops: an interrupted sending is marked as failed, no file is written any more.
        v.task_list.shutdown().await;
        v.register.take().write();
        if tokio::time::timeout(Duration::from_secs(10), handle_bar.shutdown()).await.is_err() {
            log::warn!("whatsapp: stopping took too long");
        }
        r
    }
}

struct Pairing {
    number: String,
    codes: u32,
    expire: Option<Instant>,
}

/// The number must be complete: otherwise WhatsApp would give a code that leads to no account.
fn international(typed_input: &str, dialling_code: Option<&str>) -> Option<String> {
    let s = typed_input.trim();
    number(s, dialling_code.unwrap_or_default()).or_else(|| (!s.starts_with(['0', '+'])).then(|| number(&format!("+{s}"), ""))?)
}

struct Life {
    client: Arc<Client>,
    e: Emitter,
    file: PathBuf,
    names: BTreeMap<String, String>,
    names_changed: bool,
    /// Messages received whose read receipt hasn't left: (author, identifier).
    to_read: HashMap<String, Vec<(Jid, String)>>,
    /// Link by code in progress.
    pairing: Option<Pairing>,
    medias: Arc<medias::Medias>,
    prompts: Arc<find_again::Prompts>,
    sendings: mpsc::UnboundedSender<Sending>,
    photos: mpsc::UnboundedSender<photos::Directive>,
    register: Sharing,
    /// Stopped with the session.
    task_list: JoinSet<()>,
    /// Start the link again, by number this time.
    other_way: bool,
}

fn tracking(j: &Jid) -> bool {
    j.is_group() || j.is_pn() || j.is_lid()
}

async fn key(client: &Client, j: &Jid, other: Option<&Jid>) -> String {
    if !j.is_lid() {
        return j.to_non_ad_string();
    }
    if let Some(a) = other.filter(|a| a.is_pn()) {
        return a.to_non_ad_string();
    }
    match client.get_lid_pn_entry(j).await {
        Ok(Some(x)) => Jid::pn(&*x.phone_number).to_non_ad_string(),
        _ => j.to_non_ad_string(),
    }
}

/// Number of an address; empty if WhatsApp only gives the “LID”.
fn number_of(address: &str) -> String {
    address.strip_suffix("@s.whatsapp.net").map(|n| format!("+{n}")).unwrap_or_default()
}

async fn participants(client: Arc<Client>, e: Emitter, conv: String, names: BTreeMap<String, String>) {
    let Ok(j) = conv.parse::<Jid>() else { return };
    let profile = |address: String, handle_name: Option<String>| {
        let handle_name = Some(number_of(&address)).filter(|n| !n.is_empty()).or(handle_name).unwrap_or_default();
        // A contact without a name carries their number.
        let name = names.get(&address).filter(|n| **n != handle_name).cloned().unwrap_or_default();
        Participant { address, name, handle_name }
    };
    let mut list = vec![];
    if j.is_group() {
        let Ok(Ok(g)) = tokio::time::timeout(DELAY, client.groups().fetch_metadata(&j)).await else {
            log::warn!("whatsapp: members not received");
            return;
        };
        let my_ones: Vec<String> = [client.pn(), client.lid()].into_iter().flatten().map(|j| j.to_non_ad_string()).collect();
        for p in &g.participants {
            let address = key(&client, &p.jid, p.phone_number.as_ref()).await;
            if !my_ones.contains(&address) && !my_ones.contains(&p.jid.to_non_ad_string()) {
                list.push(profile(address, p.username.as_ref().map(|u| format!("@{u}"))));
            }
        }
    } else {
        list.push(profile(conv.clone(), None));
    }
    e.emit(HubEvent::Participants { conv, list });
}

fn remote(r: &whatsapp_rust::SendResult) -> String {
    r.message_id.as_str().to_string()
}

/// A conversation extracted from the history sent by the phone.
#[derive(Debug, PartialEq)]
struct Archive {
    jid: String,
    number: Option<String>,
    name: Option<String>,
    unread: u32,
    messages: Vec<Former>,
    /// Deletions and edits stored apart from the messages: (target, author of the gesture, from me, gesture).
    gestures: Vec<(String, String, bool, Gesture)>,
    /// Messages the phone knows to be deleted.
    withdrawn_ones: Vec<String>,
}

#[derive(Debug, PartialEq)]
struct Former {
    id: String,
    /// Empty in a one-to-one conversation.
    author: String,
    mine: bool,
    content: Content,
    joint: bool,
    /// The phone gives the text already edited.
    edited: bool,
    /// (author, from me, emoji); empty author in a one-to-one conversation.
    reactions: Vec<(String, bool, String)>,
    date: i64,
    read_it: bool,
}

fn archives(h: &wa::HistorySync) -> Vec<Archive> {
    h.conversations
        .iter()
        .map(|c| {
            let (mut gestures, mut withdrawn_ones) = (vec![], vec![]);
            let mut messages: Vec<_> = c
                .messages
                .iter()
                .filter_map(|m| {
                    let w = m.message.as_option()?;
                    let key = w.key.as_option()?;
                    let author = w.participant.as_ref().or(key.participant.as_ref()).cloned().unwrap_or_default();
                    let read_it = matches!(w.status, Some(wa::web_message_info::Status::READ | wa::web_message_info::Status::PLAYED));
                    let mine = key.from_me == Some(true);
                    let id = key.id.clone()?;
                    if w.message_stub_type == Some(wa::web_message_info::StubType::REVOKE) {
                        withdrawn_ones.push(id);
                        return None;
                    }
                    let mut m = w.message.as_option()?;
                    let mut edited = false;
                    match effect(m) {
                        // An edited message may replace the original under the same identifier.
                        Some((target_one, Effect::Gesture(Gesture::Text(_)))) if target_one == id => {
                            (m, edited) = (content::edited(m)?, true)
                        }
                        Some((target_one, Effect::Gesture(g))) => {
                            gestures.push((target_one, author, mine, g));
                            return None;
                        }
                        _ => {}
                    }
                    let reactions = w.reactions.iter().filter_map(|r| {
                        let k = r.key.as_option()?;
                        let emoji = content::emoji(r.text.as_deref()).filter(|e| !e.is_empty())?;
                        Some((k.participant.clone().unwrap_or_default(), k.from_me == Some(true), emoji))
                    });
                    Some(Former {
                        id,
                        content: content(m, mine, &author)?,
                        joint: content::joint(m),
                        edited,
                        reactions: reactions.collect(),
                        author,
                        mine,
                        date: w.message_timestamp? as i64 * 1000,
                        read_it,
                    })
                })
                .collect();
            messages.sort_by_key(|m| std::cmp::Reverse(m.date));
            messages.truncate(MAX_HISTORY);
            Archive {
                jid: c.id.clone(),
                number: c.pn_jid.clone(),
                name: c.name.clone().or(c.display_name.clone()).filter(|n| !n.is_empty()),
                unread: c.unread_count.unwrap_or(0),
                messages,
                gestures,
                withdrawn_ones,
            }
        })
        .collect()
}

impl Life {
    /// A person has two addresses (number and “LID”): we keep the number when it is known.
    async fn key(&self, j: &Jid, other: Option<&Jid>) -> String {
        key(&self.client, j, other).await
    }

    async fn key_source(&self, s: &MessageSource) -> String {
        let other = if s.is_group {
            None
        } else if s.is_from_me {
            s.recipient_alt.as_ref()
        } else {
            s.sender_alt.as_ref()
        };
        self.key(&s.chat, other).await
    }

    fn learn_from(&mut self, key: &str, name: &str) {
        if !name.is_empty() && self.names.get(key).is_none_or(|n| n != name) {
            self.names.insert(key.into(), name.into());
            self.names_changed = true;
            self.e.emit(HubEvent::Name { conv: key.into(), name: name.into() });
        }
    }

    fn save_names(&mut self) {
        if !std::mem::take(&mut self.names_changed) {
            return;
        }
        let r = serde_json::to_vec(&self.names).map_err(Into::into).and_then(|b| write_private(&self.file, &b));
        if let Err(x) = r {
            log::error!("WhatsApp names: {x}");
        }
    }

    fn conversation(&self, key: &str, is_group: bool, unread: Option<u32>) {
        let conv = Conversation {
            key: ConvId::new(Network::WhatsApp, key),
            // Empty = the database keeps the known title, or puts a temporary one.
            title: self.names.get(key).cloned().unwrap_or_default(),
            is_group,
            unread: 0,
            last: 0,
            preview: String::new(),
            avatar: None,
        };
        self.e.emit(HubEvent::Conversation { conv, unread });
    }

    async fn group_name(&mut self, j: &Jid) {
        if let Ok(Ok(g)) = tokio::time::timeout(Duration::from_secs(10), self.client.groups().fetch_metadata(j)).await {
            self.learn_from(&j.to_non_ad_string(), g.subject.as_deref().unwrap_or_default());
        }
    }

    async fn loop_run(&mut self, mut evts: mpsc::UnboundedReceiver<Arc<Event>>, orders: &mut Orders) -> Result<End, String> {
        let mut clock = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                x = evts.recv() => match x {
                    None => return Err("WhatsApp client stopped".into()),
                    Some(x) => if let Some(end) = self.hub_event(x).await {
                        return Ok(end);
                    },
                },
                _ = clock.tick() => {
                    self.save_names();
                    self.register.take().write();
                    while self.task_list.try_join_next().is_some() {}
                    if self.pairing.as_ref().and_then(|a| a.expire).is_some_and(|t| Instant::now() > t) {
                        return Ok(End::Halt { reason_text: EXPIRE.into(), erased: true });
                    }
                }
                c = orders.recv() => match c {
                    None => return Err("app closed".into()),
                    Some(Command::OtherWay) => {
                        if self.pairing.is_none() && !self.file.exists() {
                            self.other_way = true;
                            return Ok(End::Disconnected);
                        }
                    }
                    Some(Command::Disconnect) => {
                        // Removes Lazarus from the linked devices; without a network, erasing locally is enough.
                        let _ = tokio::time::timeout(Duration::from_secs(10), self.client.logout()).await;
                        return Ok(End::Disconnected);
                    }
                    Some(Command::Send { conv, text, local, media }) => {
                        self.dispatch(conv, WhatPart::Message { text, local, media });
                    }
                    Some(Command::ReactTo { conv, id, emoji }) => self.dispatch(conv, WhatPart::ReactTo { id, emoji }),
                    Some(Command::Delete { conv, id }) => self.dispatch(conv, WhatPart::Delete { id }),
                    Some(Command::Edit { conv, id, text }) => self.dispatch(conv, WhatPart::Edit { id, text }),
                    Some(Command::LoadMedia { conv, id, media }) => {
                        self.task_list.spawn(self.medias.clone().load(conv, id, media.reference));
                    }
                    Some(Command::LoadAvatar { conv }) => {
                        let _ = self.photos.send(photos::Directive::See(conv));
                    }
                    Some(Command::MarkRead { conv }) => self.mark_read(&conv),
                    Some(Command::LoadParticipants { conv }) => {
                        self.task_list.spawn(participants(self.client.clone(), self.e.clone(), conv, self.names.clone()));
                    }
                    Some(Command::FindMedias { conv, before }) => {
                        self.task_list.spawn(find_again::ask_for(self.medias.clone(), self.prompts.clone(), conv, before));
                    }
                    Some(Command::FindNumber(n)) => {
                        let (client, e) = (self.client.clone(), self.e.clone());
                        self.task_list.spawn(async move {
                            let j = Jid::pn(&*n);
                            let r = tokio::time::timeout(DELAY, client.contacts().is_on_whatsapp(std::slice::from_ref(&j))).await;
                            let r = match r {
                                // WhatsApp may correct the number (ninth digit in Brazil).
                                Ok(Ok(l)) => Ok(l.iter().find(|x| x.is_registered).map(|x| if x.jid.is_pn() { &x.jid } else { &j }.to_non_ad_string())),
                                _ => Err(()),
                            };
                            e.emit(HubEvent::Number(r));
                        });
                    }
                    // The history comes by itself after pairing.
                    Some(_) => {}
                }
            }
        }
    }

    /// A code doesn't outlive the connection that gave it: the former one would leave WhatsApp waiting endlessly.
    fn other_code(&mut self) -> Option<End> {
        let a = self.pairing.as_mut().filter(|a| a.codes > 0)?;
        if a.codes >= MAX_CODES {
            return Some(End::Halt { reason_text: "The link can't be made. Try again in a few minutes.".into(), erased: true });
        }
        a.expire = None;
        self.e.state(ConnectionState::InProgress);
        let (client, e) = (self.client.clone(), self.e.clone());
        let o = PairCodeOptions { phone_number: a.number.clone(), ..Default::default() };
        self.task_list.spawn(async move {
            while client.wait_for_socket_ready(DELAY).await.is_err() {
                e.state(ConnectionState::Offline("No connection".into()));
            }
            // A failure comes back through `PairingCodeError`.
            let _ = client.pair_with_code(o).await;
        });
        None
    }

    fn dispatch(&self, conv: String, what_part: WhatPart) {
        let _ = self.sendings.send(Sending::new(self.e.clone(), conv, what_part));
    }

    fn mark_read(&mut self, conv: &str) {
        let (Some(reads), Ok(chat)) = (self.to_read.remove(conv), conv.parse::<Jid>()) else { return };
        let mut by_author: HashMap<Jid, Vec<String>> = HashMap::new();
        for (j, id) in reads {
            by_author.entry(j).or_default().push(id);
        }
        let client = self.client.clone();
        tokio::spawn(async move {
            for (j, ids) in by_author {
                let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
                let author = chat.is_group().then_some(&j);
                let _ = tokio::time::timeout(DELAY, client.mark_as_read(&chat, author, &ids)).await;
            }
        });
    }

    async fn hub_event(&mut self, x: Arc<Event>) -> Option<End> {
        let halt = |reason_text: String, erased| Some(End::Halt { reason_text, erased });
        match &*x {
            Event::PairingQrCode(q) if self.pairing.is_none() => self.e.state(ConnectionState::Qr {
                content: q.code.clone(),
                help: "Open WhatsApp on your phone\nMenu or Settings, then Linked devices\nTap “Link a device” and scan this code".into(),
                other: "Use my number".into(),
            }),
            Event::PairingCode(c) => {
                let mut help =
                    "Tap WhatsApp's notification, or open Linked devices then Link a device\nChoose “Link with phone number instead”\nType this code, valid for three minutes"
                        .to_string();
                if let Some(a) = &mut self.pairing {
                    if a.codes > 0 {
                        help.insert_str(0, "Here is a new code: the old one no longer works\n");
                    }
                    a.codes += 1;
                    a.expire = Some(Instant::now() + c.timeout + GRACE);
                }
                lazarus_core::platform::keep_active(Some(&c.code));
                self.e.state(ConnectionState::Code { code: c.code.clone(), help });
            }
            Event::PairingCodeRefresh(_) => return self.other_code(),
            Event::PairingCodeError(_) => return halt("WhatsApp gave no code. Check the number and start again.".into(), true),
            // QR codes run out before the code to type, which holds on the same connection.
            Event::PairingQrCodesExhausted(x) if x.disconnected => return halt(EXPIRE.into(), true),
            Event::PairSuccess(_) => {
                self.pairing = None;
                self.e.state(ConnectionState::InProgress);
            }
            Event::Connected(_) => {
                self.pairing = None;
                lazarus_core::platform::keep_active(None);
                self.names_changed = true; // creates the “account linked” marker
                self.save_names();
                if let Some(j) = self.client.pn() {
                    self.e.emit(HubEvent::Identity { name: self.client.push_name(), number: j.user_base().to_string() });
                }
                let account = match (self.client.push_name(), self.client.pn()) {
                    (n, _) if !n.is_empty() => n,
                    (_, Some(j)) => format!("+{}", j.user_base()),
                    _ => "WhatsApp".into(),
                };
                self.e.state(ConnectionState::Connected { account });
                if let Ok(Ok(l)) = tokio::time::timeout(DELAY, self.client.groups().list_participating()).await {
                    for g in l {
                        self.learn_from(&g.id.to_non_ad_string(), g.subject.as_deref().unwrap_or_default());
                    }
                }
            }
            Event::Disconnected(_) if self.file.exists() => self.e.state(ConnectionState::Offline(String::new())),
            Event::Disconnected(_) => return self.other_code(),
            Event::LoggedOut(_) => return halt("WhatsApp unlinked this device. Link the account again.".into(), true),
            Event::TemporaryBan(b) => {
                let h = b.expire.as_secs().div_ceil(3600);
                return halt(format!("WhatsApp suspended this account for about {h} h. Don't insist before then."), false);
            }
            Event::ClientOutdated(_) => return halt("WhatsApp requires a newer version. Update Lazarus.".into(), false),
            Event::StreamReplaced(_) => return halt("This session is open elsewhere.".into(), false),
            Event::ContactUpdate(c) => {
                let number = c.action.pn_jid.as_deref().and_then(|j| j.parse().ok());
                let key = self.key(&c.jid, number.as_ref()).await;
                let name = c.action.full_name.as_deref().or(c.action.first_name.as_deref()).unwrap_or_default();
                self.learn_from(&key, name);
            }
            Event::PictureUpdate(p) if tracking(&p.jid) => {
                let conv = self.key(&p.jid, None).await;
                let _ = self.photos.send(photos::Directive::ChangedOne { conv, withdrawn_one: p.removed });
            }
            Event::GroupUpdate(g)
                if matches!(*g.action, whatsapp_rust::wacore::stanza::groups::GroupNotificationAction::Subject { .. }) =>
            {
                self.group_name(&g.group_jid).await;
            }
            Event::Messages(batch) => {
                for m in batch.messages.iter() {
                    self.message(m).await;
                }
            }
            Event::Receipt(r) if tracking(&r.source.chat) => {
                let conv = self.key_source(&r.source).await;
                match r.r#type {
                    ReceiptType::ReadSelf | ReceiptType::PlayedSelf => {
                        self.to_read.remove(&conv);
                        self.e.emit(HubEvent::ReadElsewhere { conv });
                    }
                    // In a group, a single reader doesn't mean “read by everyone”.
                    ReceiptType::Read | ReceiptType::Played if !r.source.is_group => {
                        for id in &r.message_ids {
                            let (conv, local) = (conv.clone(), id.to_string());
                            self.e.emit(HubEvent::Receipt { conv, local, remote: None, state: State::ReadIt });
                        }
                    }
                    _ => {}
                }
            }
            Event::HistorySync(_) => {
                let y = x.clone();
                // A few old messages asked for again: their number of unread ones is worth nothing.
                let complement = matches!(&*x, Event::HistorySync(h) if h.sync_type() == find_again::ON_DEMAND);
                // Heavy decompression and reading: outside the task thread.
                let read_it = tokio::task::spawn_blocking(move || match &*y {
                    Event::HistorySync(h) => h.get().map(|h| {
                        let names =
                            h.pushnames.iter().filter_map(|p| Some((p.id.clone()?, p.pushname.clone()?))).collect::<HashMap<_, _>>();
                        (archives(h), names)
                    }),
                    _ => None,
                });
                if let Ok(Some((l, handles))) = read_it.await {
                    if complement {
                        let received = l.iter().flat_map(|a| &a.messages);
                        let (n, k) = received.fold((0, 0), |(n, k), m| (n + 1, k + usize::from(m.content.media.is_some())));
                        log::info!("whatsapp: {n} old messages given back by the phone, {k} of them with media");
                    }
                    for a in l {
                        self.archive(a, &handles, complement).await;
                    }
                }
            }
            _ => {}
        }
        None
    }

    async fn message(&mut self, m: &whatsapp_rust::wacore::types::events::InboundMessage) {
        let s = &m.info.source;
        if m.info.is_status_stanza || !tracking(&s.chat) {
            return;
        }
        if let Some((target_one, x)) = effect(&m.message) {
            // Without an origin, the library couldn't check the edit.
            if !matches!(x, Effect::Gesture(Gesture::Text(_))) || m.edit_origin.is_some() {
                self.effect(s, &m.info.edit, &target_one, x).await;
            }
            return;
        }
        let Some(Content { text, media }) = content(&m.message, s.is_from_me, &s.sender.to_non_ad_string()) else { return };
        let conv = self.key_source(s).await;
        let id = m.info.id.to_string();
        let mut profile = Profile { joint: content::joint(&m.message), date: m.info.timestamp.as_millis() / 1000, ..Default::default() };
        if !s.is_from_me {
            profile.author = s.sender.to_non_ad_string();
            profile.person = self.key(&s.sender, s.sender_alt.as_ref()).await;
        }
        {
            let mut r = self.register.take();
            if s.is_from_me && profile.joint {
                r.keep_media(&id, (*m.message).clone());
            }
            if !r.note_down(&conv, &id, profile) {
                return;
            }
        }
        if s.is_group && !self.names.contains_key(&conv) {
            self.group_name(&s.chat).await;
        }
        self.conversation(&conv, s.is_group, None);
        let aims = (conv.clone(), id.clone());
        let author = if s.is_from_me {
            String::new()
        } else {
            self.to_read.entry(conv.clone()).or_default().push((s.sender.to_non_ad(), id.clone()));
            let key = self.key(&s.sender, s.sender_alt.as_ref()).await;
            let name = self.names.get(&key).cloned().unwrap_or_else(|| m.info.push_name.to_string());
            if s.is_group {
                self.e.emit(HubEvent::Member { conv: conv.clone(), name: name.clone(), address: key });
            }
            name
        };
        self.e.emit(HubEvent::Message {
            msg: Message {
                conv: ConvId::new(Network::WhatsApp, conv),
                id,
                author,
                mine: s.is_from_me,
                text,
                date: m.info.timestamp.as_millis(),
                state: State::Sent,
                media,
            },
            is_new: !s.is_from_me,
        });
        self.take_over(&aims.0, &aims.1);
    }

    fn take_over(&self, conv: &str, id: &str) {
        let l = self.register.take().take_over(conv, id);
        l.into_iter().for_each(|x| self.e.emit(x));
    }

    /// Reaction, deletion or edit received live.
    async fn effect(&mut self, s: &MessageSource, attribute: &EditAttribute, target_one: &str, x: Effect) {
        let conv = self.key_source(s).await;
        let who_is = self.key(&s.sender, s.sender_alt.as_ref()).await;
        let gesture = match x {
            Effect::Reaction(emoji) => {
                let author = if s.is_from_me { String::new() } else { who_is };
                return self.e.emit(HubEvent::Reaction { conv, id: target_one.into(), author, emoji });
            }
            Effect::Gesture(g) => g,
        };
        let admin = gesture == Gesture::Withdrawal && *attribute == EditAttribute::AdminRevoke && s.is_group;
        let actor = if s.is_from_me || (admin && self.is_admin(s).await) {
            Actor::Safe
        } else {
            let addresses = [Some(&s.sender), s.sender_alt.as_ref()];
            Actor::Person(addresses.into_iter().flatten().map(Jid::to_non_ad_string).chain([who_is]).collect())
        };
        let r = self.register.take().act(&conv, target_one, actor, gesture);
        if let Some(x) = r {
            self.e.emit(x);
        }
    }

    /// Asked of the server: the announcement “deleted by an administrator” isn't enough.
    async fn is_admin(&self, s: &MessageSource) -> bool {
        let g = tokio::time::timeout(Duration::from_secs(10), self.client.groups().fetch_metadata(&s.chat)).await;
        let Ok(Ok(g)) = g else { return false };
        let who_is = [Some(s.sender.to_non_ad()), s.sender_alt.as_ref().map(Jid::to_non_ad)];
        g.participants.iter().filter(|p| p.is_admin()).any(|p| {
            let p = [Some(&p.jid), p.phone_number.as_ref(), p.lid.as_ref()];
            p.into_iter().flatten().any(|j| who_is.contains(&Some(j.to_non_ad())))
        })
    }

    async fn archive(&mut self, a: Archive, handles: &HashMap<String, String>, complement: bool) {
        let Ok(j) = a.jid.parse::<Jid>() else { return };
        if !tracking(&j) {
            return;
        }
        let number = a.number.as_deref().and_then(|n| n.parse().ok());
        let conv = self.key(&j, number.as_ref()).await;
        for id in a.withdrawn_ones {
            let r = self.register.take().act(&conv, &id, Actor::Safe, Gesture::Withdrawal);
            r.into_iter().for_each(|x| self.e.emit(x));
        }
        if a.messages.is_empty() && a.gestures.is_empty() {
            return;
        }
        if let Some(n) = &a.name {
            self.learn_from(&conv, n);
        }
        if !a.messages.is_empty() {
            self.conversation(&conv, j.is_group(), (!complement).then_some(a.unread));
        }
        for Former { id, author, mine, content: Content { text, media }, joint, edited, reactions, date, read_it } in a.messages {
            let raw_data = if author.is_empty() { a.jid.clone() } else { author };
            let person = self.address(&raw_data).await;
            let de = |x: &str| if mine { String::new() } else { x.to_string() };
            let profile = Profile { author: de(&raw_data), person: de(&person), joint, date: date / 1000, withdrawn: false };
            if !self.register.take().note_down(&conv, &id, profile) {
                continue;
            }
            let author = match raw_data.parse::<Jid>() {
                Ok(_) if !mine => self.names.get(&person).or(handles.get(&raw_data)).or(handles.get(&person)).cloned().unwrap_or_default(),
                _ => String::new(),
            };
            if j.is_group() && !mine {
                self.e.emit(HubEvent::Member { conv: conv.clone(), name: author.clone(), address: person });
            }
            let state = if mine && read_it { State::ReadIt } else { State::Sent };
            let (key, aims) = (ConvId::new(Network::WhatsApp, conv.clone()), id.clone());
            // The database doesn't change the text of a message it knows: it has to be told.
            let corrected = edited.then(|| HubEvent::Edited { conv: conv.clone(), id: id.clone(), text: text.clone() });
            let msg = Message { conv: key, id, author, mine, text, date, state, media };
            self.e.emit(HubEvent::Message { msg, is_new: false });
            corrected.into_iter().for_each(|x| self.e.emit(x));
            self.take_over(&conv, &aims);
            for (author, mine, emoji) in reactions {
                let author = match (mine, author.is_empty()) {
                    (true, _) => String::new(),
                    (_, true) => conv.clone(),
                    _ => self.address(&author).await,
                };
                self.e.emit(HubEvent::Reaction { conv: conv.clone(), id: aims.clone(), author, emoji });
            }
        }
        for (target_one, author, mine, gesture) in a.gestures {
            let raw_data = if author.is_empty() { a.jid.clone() } else { author };
            let actor = if mine { Actor::Safe } else { Actor::Person(vec![self.address(&raw_data).await, raw_data]) };
            let r = self.register.take().act(&conv, &target_one, actor, gesture);
            r.into_iter().for_each(|x| self.e.emit(x));
        }
    }

    /// Preferred address of a person named in the history.
    async fn address(&self, raw_data: &str) -> String {
        match raw_data.parse::<Jid>() {
            Ok(j) => self.key(&j, None).await,
            Err(_) => raw_data.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_for_the_code() {
        for (s, expected) in [
            ("+33 6 12 34 56 78", Some("33612345678")),
            ("+33 06 12 34 56 78", Some("33612345678")),
            (" 33612345678 ", Some("33612345678")),
            ("0033612345678", Some("33612345678")),
            ("06 12 34 56 78", None),
            ("", None),
        ] {
            assert_eq!(international(s, None).as_deref(), expected, "{s}");
        }
        // The country set in the system completes a national number.
        assert_eq!(international("06 12 34 56 78", Some("33")).as_deref(), Some("33612345678"));
        assert_eq!(international("+32 470 12 34 56", Some("33")).as_deref(), Some("32470123456"));
    }

    /// WhatsApp structures can't be built field by field outside their crate.
    pub fn done<T: Default>(f: impl FnOnce(&mut T)) -> T {
        let mut m = T::default();
        f(&mut m);
        m
    }

    /// Complete photo, as WhatsApp announces it.
    pub fn photo() -> wa::message::ImageMessage {
        done(|i: &mut wa::message::ImageMessage| {
            i.direct_path = Some("/v/t62/a.enc?oh=1".into());
            (i.media_key, i.file_sha256, i.file_enc_sha256) = (Some(vec![1; 32]), Some(vec![2; 32]), Some(vec![3; 32]));
            (i.file_length, i.width, i.height) = (Some(1234), Some(1600), Some(1200));
            i.caption = Some("la mer".into());
        })
    }

    fn text(m: &wa::Message) -> Option<String> {
        content(m, false, "").map(|c| c.text)
    }

    #[test]
    fn displayed_text() {
        assert_eq!(text(&done(|m: &mut wa::Message| m.conversation = Some("salut".into()))).as_deref(), Some("salut"));
        // Photo without an address or a key: impossible to get back, we say so in text.
        let photo = done(|i: &mut wa::message::ImageMessage| i.caption = Some("la mer".into()));
        assert_eq!(text(&done(|m: &mut wa::Message| m.image_message = photo.into())).as_deref(), Some("[photo] la mer"));
        let voice_note = done(|a: &mut wa::message::AudioMessage| a.ptt = Some(true));
        assert_eq!(text(&done(|m: &mut wa::Message| m.audio_message = voice_note.into())).as_deref(), Some("[voice message]"));
        assert_eq!(text(&done(|m: &mut wa::Message| m.reaction_message = wa::message::ReactionMessage::default().into())), None);
    }

    #[test]
    fn history_sorted_and_bounded() {
        let un = |i: u64| {
            let key = done(|k: &mut wa::MessageKey| (k.id, k.from_me) = (Some(i.to_string()), Some(i == 1)));
            let info = done(|w: &mut wa::WebMessageInfo| {
                w.key = key.into();
                w.message = done(|m: &mut wa::Message| m.conversation = Some(format!("m{i}"))).into();
                w.message_timestamp = Some(i);
            });
            done(|h: &mut wa::HistorySyncMsg| h.message = info.into())
        };
        let c = done(|c: &mut wa::Conversation| {
            c.id = "33600000000@s.whatsapp.net".into();
            c.messages = (1..=80).map(un).collect();
        });
        let l = archives(&done(|h: &mut wa::HistorySync| h.conversations = vec![c]));
        assert_eq!(l[0].messages.len(), MAX_HISTORY);
        assert_eq!((l[0].messages[0].id.as_str(), l[0].messages[0].date), ("80", 80_000));
    }

    #[test]
    fn history_with_media() {
        let key = done(|k: &mut wa::MessageKey| (k.id, k.participant) = (Some("A".into()), Some("7@lid".into())));
        let info = done(|w: &mut wa::WebMessageInfo| {
            w.key = key.into();
            w.message = done(|m: &mut wa::Message| m.image_message = photo().into()).into();
            w.message_timestamp = Some(5);
        });
        let c = done(|c: &mut wa::Conversation| {
            c.id = "1203@g.us".into();
            c.messages = vec![done(|h: &mut wa::HistorySyncMsg| h.message = info.into())];
        });
        let l = archives(&done(|h: &mut wa::HistorySync| h.conversations = vec![c]));
        let c = &l[0].messages[0].content;
        let r = content::Reference::read(&c.media.as_ref().unwrap().reference).unwrap();
        // The author serves to ask the phone again for an expired group media.
        assert_eq!((c.text.as_str(), r.author.as_str(), r.mine), ("la mer", "7@lid", false));
    }

    #[test]
    fn history_gestures_and_reactions() {
        let said = |t: &str| done(|m: &mut wa::Message| m.conversation = Some(t.into()));
        let protocol = |target_one: &str, f: &dyn Fn(&mut wa::message::ProtocolMessage)| {
            let p = done(|p: &mut wa::message::ProtocolMessage| {
                p.key = done(|k: &mut wa::MessageKey| k.id = Some(target_one.into())).into();
                f(p);
            });
            done(|m: &mut wa::Message| m.protocol_message = p.into())
        };
        use wa::message::protocol_message::Type;
        let corrected = |p: &mut wa::message::ProtocolMessage| {
            (p.r#type, p.edited_message) = (Some(Type::MESSAGE_EDIT), said("corrected").into());
        };
        let info = |id: &str, m: Option<wa::Message>| {
            done(|w: &mut wa::WebMessageInfo| {
                w.key = done(|k: &mut wa::MessageKey| k.id = Some(id.into())).into();
                w.message_timestamp = Some(5);
                match m {
                    Some(m) => w.message = m.into(),
                    None => w.message_stub_type = Some(wa::web_message_info::StubType::REVOKE),
                }
            })
        };
        let mut likes = info("A", Some(said("salut")));
        let reaction = |mine, t: &str| {
            done(|r: &mut wa::Reaction| {
                r.key = done(|k: &mut wa::MessageKey| k.from_me = Some(mine)).into();
                r.text = Some(t.into());
            })
        };
        likes.reactions = vec![reaction(true, "👍"), reaction(false, "❤"), reaction(false, "")];
        let withdrawal = protocol("Z", &|p| p.r#type = Some(Type::REVOKE));
        let l = [
            likes,
            info("B", Some(protocol("B", &corrected))),
            info("C", Some(protocol("A", &corrected))),
            info("D", None),
            info("E", Some(withdrawal)),
        ];
        let c = done(|c: &mut wa::Conversation| {
            c.id = "33600000000@s.whatsapp.net".into();
            c.messages = l.into_iter().map(|i| done(|h: &mut wa::HistorySyncMsg| h.message = i.into())).collect();
        });
        let a = archives(&done(|h: &mut wa::HistorySync| h.conversations = vec![c])).remove(0);
        let seen_ones: Vec<_> = a.messages.iter().map(|m| (m.id.as_str(), m.content.text.as_str(), m.edited)).collect();
        assert_eq!(seen_ones, [("A", "salut", false), ("B", "corrected", true)]);
        assert_eq!(a.messages[0].reactions, [(String::new(), true, "👍".into()), (String::new(), false, "❤".into())]);
        assert_eq!(a.withdrawn_ones, ["D"]);
        let gesture = |c: &str, g| (c.to_string(), String::new(), false, g);
        assert_eq!(a.gestures, [gesture("A", Gesture::Text("corrected".into())), gesture("Z", Gesture::Withdrawal)]);
    }

    #[test]
    fn sources_kept() {
        for (j, ok) in [
            ("33600000000@s.whatsapp.net", true),
            ("123@lid", true),
            ("1203@g.us", true),
            ("status@broadcast", false),
            ("55@newsletter", false),
        ] {
            assert_eq!(tracking(&j.parse().unwrap()), ok, "{j}");
        }
    }
}
