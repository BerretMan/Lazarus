//! “Lazarus” connector: links the vault, the relay and the app.
use crate::piece::{CHUNK, Piece};
use crate::relay::{Breakdown, PUBLIC_RELAY, Relay};
use crate::vault::{Account, Action, Error, Got, MAX_PHOTO, Repository, Vault, WhatPart};
use futures_util::{SinkExt, StreamExt};
use lazarus_core::call::{News, Signal};
use lazarus_core::connector::{Command, ConnectionState, Emitter, HubEvent};
use lazarus_core::driver::{End, Orders, Session, ask_for, failure};
use lazarus_core::model::{Media, State};
use lazarus_core::ticket::valid_relay;
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{Instant, sleep_until};

const NETWORK_DELAY: Duration = Duration::from_secs(10);
/// Fallback polling: spaced out if the WebSocket is watching, frequent otherwise.
const SLEEP_STATE: Duration = Duration::from_secs(300);
const WITHOUT_SLEEP: Duration = Duration::from_secs(30);
/// Simultaneous downloads: each keeps its whole file in memory.
const TOGETHER: usize = 3;

pub struct Lazarus {
    vault: Mutex<Vault>,
    /// Relay offered when signing up; `None`: ask for it.
    relay: Option<String>,
}

impl Lazarus {
    /// `file`: the app's own database.
    pub fn new(file: &Path) -> rusqlite::Result<Self> {
        Self::with_relay(file, default_relay())
    }

    /// Relay imposed, or asked for if `None`: this way tests never touch the public relay.
    pub fn with_relay(file: &Path, relay: Option<String>) -> rusqlite::Result<Self> {
        Ok(Self { vault: Mutex::new(Vault::open(file)?), relay })
    }

    /// Lock always brief: never held during a network call.
    fn c(&self) -> MutexGuard<'_, Vault> {
        self.vault.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Remembers my photo; it leaves at the next opportunity. Nothing here needs the network.
    fn my_photo(&self, name: Option<String>, e: &Emitter) {
        let photo = match &name {
            None => Ok(None),
            Some(n) => match e.medias().read(n) {
                Ok(b) if (1..=MAX_PHOTO).contains(&b.len()) => Ok(Some((n.as_str(), crate::hex(&Sha256::digest(&b))))),
                _ => Err(Error::Refusal("The photo can't be read or is too big.".into())),
            },
        };
        if let Err(x) = photo.and_then(|p| self.c().change_photo(p.as_ref().map(|(n, v)| (*n, v.as_str())))) {
            e.emit(HubEvent::Notice(x.to_string()));
        }
    }
}

fn refuse_reaction(e: &Emitter, conv: String, id: String, x: Error) {
    e.emit(HubEvent::Notice(x.to_string()));
    e.emit(HubEvent::Reaction { conv, id, author: String::new(), emoji: String::new() });
}

fn default_relay() -> Option<String> {
    pick_relay([&std::env::var("LAZARUS_RELAIS").unwrap_or_default(), option_env!("LAZARUS_RELAIS").unwrap_or_default(), PUBLIC_RELAY])
}

/// The first one filled in decides. If it is invalid the address will be asked for, rather than silently taking
/// another.
fn pick_relay(l: [&str; 3]) -> Option<String> {
    valid_relay(l.into_iter().find(|v| !v.trim().is_empty())?)
}

enum Stop {
    Breakdown(String),
    End(End),
}

impl From<Breakdown> for Stop {
    fn from(p: Breakdown) -> Self {
        match p {
            Breakdown::Transient(t) => Self::Breakdown(t),
            Breakdown::Refusal(StatusCode::UNAUTHORIZED) => Self::End(End::Halt {
                reason_text: "The relay no longer knows this account. Disconnect it to create another one.".into(),
                erased: false,
            }),
            Breakdown::Refusal(s) => Self::Breakdown(format!("The relay refused ({}).", s.as_u16())),
        }
    }
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        Self::Breakdown(e.to_string())
    }
}

impl From<rusqlite::Error> for Stop {
    fn from(e: rusqlite::Error) -> Self {
        Self::Breakdown(format!("local database: {e}"))
    }
}

impl Session for Lazarus {
    fn stored_one(&self) -> bool {
        self.c().account().is_ok_and(|c| c.is_some())
    }

    fn erase(&self) {
        if let Err(e) = self.c().erase() {
            log::error!("deleting the Lazarus account: {e}");
        }
    }

    /// Encrypting doesn't need the network once the session is established: the gesture waits in the queue.
    fn offline(&self, c: Command, e: &Emitter) -> Option<Command> {
        let (conv, message, action) = match &c {
            Command::MyPhoto(name) => {
                self.my_photo(name.clone(), e);
                return None;
            }
            // Nothing to ask the relay: the answer to an invitation can come through the other network before it. The
            // person doesn't need to be told: they already have my ticket.
            Command::AddContact(t, Some(origin)) if self.stored_one() => {
                let r = self.c().add(t);
                e.emit(match r {
                    Ok((conv, _)) => HubEvent::Linked { conv, origin: origin.clone() },
                    Err(x) => HubEvent::Notice(x.to_string()),
                });
                return None;
            }
            // The end of a call waits in the queue; an offer doesn't: it would no longer make sense later.
            Command::SignalCall { conv, signal } if signal.offer.is_none() => {
                if let Err(x) = self.c().encrypt(conv, WhatPart::Call(signal), None, None) {
                    log::info!("end of call not sent: {x}");
                }
                return None;
            }
            Command::ReactTo { conv, id, emoji } => (conv, id, Action::ReactTo(emoji)),
            Command::Delete { conv, id } => (conv, id, Action::Delete),
            Command::Edit { conv, id, text } => (conv, id, Action::Edit(text)),
            _ => return Some(c),
        };
        let r = self.c().encrypt(conv, WhatPart::Gesture { message, action }, None, None);
        match r {
            // Keys would have to be asked of the relay: same answer as for the other networks.
            Err(Error::NoSession) => return Some(c),
            Err(x) if matches!(action, Action::ReactTo(_)) => refuse_reaction(e, conv.clone(), message.clone(), x),
            Err(x) => e.emit(HubEvent::Notice(x.to_string())),
            Ok(_) if matches!(action, Action::ReactTo(_)) => {}
            Ok(_) => e.emit(HubEvent::Notice("Offline. This will be done when the connection is back.".into())),
        }
        None
    }

    async fn live(self: Arc<Self>, mut orders: Orders, e: Emitter) -> Result<End, String> {
        let life = Life { l: self, r: Relay::new()?, e, dead_ones: Arc::default(), places: Arc::new(Semaphore::new(TOGETHER)) };
        let r = life.live(&mut orders).await;
        match r {
            Ok(f) | Err(Stop::End(f)) => Ok(f),
            Err(Stop::Breakdown(t)) => Err(t),
        }
    }
}

#[derive(Clone)]
struct Life {
    l: Arc<Lazarus>,
    r: Relay,
    e: Emitter,
    /// Relays of other people that can't be reached: left aside until the next fallback polling.
    dead_ones: Arc<Mutex<HashSet<String>>>,
    places: Arc<Semaphore>,
}

/// The event is emitted by the loop, once the slot is free: otherwise a new request, made right after a failure, would
/// pass for a duplicate and stay unanswered.
type Finished = Result<Option<HubEvent>, Stop>;

/// File transfers, alongside the main loop: a big sending doesn't delay messages. All of them stop with the session;
/// those that matter resume from the database.
#[derive(Default)]
struct Jobs {
    task_list: JoinSet<(String, Finished)>,
    /// What is in progress or not to be retried right away, and the answer to give if the session stops before the end.
    running: HashMap<String, Option<HubEvent>>,
}

const REPOSITORY: &str = "depot";

impl Jobs {
    /// No effect if the same job is already in progress.
    fn launch(&mut self, key: String, if_cut: Option<HubEvent>, f: impl Future<Output = Finished> + Send + 'static) {
        if let Entry::Vacant(place) = self.running.entry(key.clone()) {
            place.insert(if_cut);
            self.task_list.spawn(async move { (key, f.await) });
        }
    }
}

impl Life {
    /// Other people's relays can go down without cutting me off from mine.
    fn breakdown(&self, a: &str, mine: &Account, t: String) -> Result<(), Stop> {
        if a == mine.relay {
            return Err(Stop::Breakdown(t));
        }
        self.dead_ones().insert(a.to_string());
        Ok(())
    }

    fn dead_ones(&self) -> MutexGuard<'_, HashSet<String>> {
        self.dead_ones.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn sign_up(&self, o: &mut Orders) -> Result<Option<Account>, Stop> {
        let relay = match self.l.relay.clone() {
            Some(r) => r,
            None => {
                let mut help = "The one of the server that carries the messages, for example https://relay.example.";
                loop {
                    let Some(r) = ask_for(o, &self.e, "Relay address", help, false).await else { return Ok(None) };
                    match valid_relay(&r) {
                        Some(r) => break r,
                        None => help = "Address refused: it must start with https:// and contain only the server's name.",
                    }
                }
            }
        };
        let Some(name) = ask_for(o, &self.e, "Your name", "Only your contacts will see it.", false).await else {
            return Ok(None);
        };
        let body = self.l.c().create(&name, &relay)?;
        let mailbox = self.r.sign_up(&relay, &body).await?;
        let mut c = self.l.c();
        c.signed_up(&mailbox)?;
        c.renewed()?;
        Ok(c.account()?)
    }

    async fn live(&self, o: &mut Orders) -> Result<End, Stop> {
        let existing = self.l.c().account()?;
        let account = match existing {
            Some(c) => c,
            None => match self.sign_up(o).await? {
                Some(c) => c,
                None => return Ok(End::Disconnected),
            },
        };
        let ticket = self.l.c().ticket()?;
        self.e.emit(HubEvent::Ticket(ticket.write()));
        self.poll(&account).await?;
        self.maintain(&account).await?;
        self.clear_out(&account).await?;
        self.e.state(ConnectionState::Connected { account: account.name.clone() });
        self.take_over(&account).await?;

        let mut jobs = Jobs::default();
        let end = self.loop_run(o, &account, &mut jobs).await;
        // Otherwise the interface would wait forever for an interrupted download.
        jobs.running.into_values().flatten().for_each(|e| self.e.emit(e));
        end
    }

    async fn loop_run(&self, o: &mut Orders, account: &Account, jobs: &mut Jobs) -> Result<End, Stop> {
        let mut ws = None;
        let mut upcoming = Instant::now();
        let mut maintenance = Instant::now() + Duration::from_secs(3600);
        loop {
            self.launch(account, jobs)?;
            if ws.is_none() && upcoming <= Instant::now() {
                ws = self.r.listen(account).await.ok();
                // A message may have arrived between the last polling and the moment we started listening.
                self.poll(account).await?;
                self.clear_out(account).await?;
                upcoming = Instant::now() + if ws.is_some() { SLEEP_STATE } else { WITHOUT_SLEEP };
            }
            let ringtone = async {
                match &mut ws {
                    Some(w) => w.next().await.is_some_and(|r| r.is_ok()),
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                alive = ringtone => {
                    if alive {
                        self.poll(account).await?;
                    } else {
                        ws = None;
                        upcoming = Instant::now() + Duration::from_secs(2);
                    }
                }
                Some(finished) = jobs.task_list.join_next() => {
                    let (key, r) = finished.map_err(|_| Stop::Breakdown("The file transfer was interrupted.".into()))?;
                    // A profile photo that fails keeps its place: it waits for the next fallback polling.
                    if r.is_ok() || !key.starts_with("photo:") {
                        let e = r?;
                        jobs.running.remove(&key);
                        if let Some(e) = e {
                            self.e.emit(e);
                        }
                    }
                    if key == REPOSITORY {
                        self.clear_out(account).await?;
                    }
                    self.clean_up(account).await?;
                }
                _ = sleep_until(upcoming) => {
                    self.dead_ones().clear();
                    if jobs.task_list.is_empty() {
                        jobs.running.clear();
                    }
                    self.poll(account).await?;
                    self.clear_out(account).await?;
                    self.clean_up(account).await?;
                    if let Some(w) = &mut ws {
                        // Keeps the connection alive, and reveals whether it died without warning.
                        if w.send(tokio_websockets::Message::text("ping")).await.is_err() {
                            ws = None;
                        }
                        upcoming = Instant::now() + SLEEP_STATE;
                    }
                    if maintenance <= Instant::now() {
                        self.maintain(account).await?;
                        maintenance = Instant::now() + Duration::from_secs(3600);
                    }
                }
                c = o.recv() => match c {
                    None => return Err(Stop::Breakdown("app closed".into())),
                    Some(Command::Disconnect) => {
                        let _ = tokio::time::timeout(NETWORK_DELAY, self.r.unsubscribe(account)).await;
                        return Ok(End::Disconnected);
                    }
                    Some(c) => self.directive(account, jobs, c).await?,
                }
            }
        }
    }

    async fn directive(&self, mine: &Account, jobs: &mut Jobs, c: Command) -> Result<(), Stop> {
        match c {
            Command::Send { conv, text, local, media } => self.send(mine, conv, text, local, media).await?,
            Command::LoadMedia { conv, id, .. } => {
                let (piece, attendee) = {
                    let c = self.l.c();
                    (c.media_to_load(&conv, &id)?, c.media_present(&conv, &id)?)
                };
                match (piece, attendee) {
                    (Some(p), _) => {
                        let (v, mine) = (self.clone(), mine.clone());
                        let failure = HubEvent::MediaFailed { conv: conv.clone(), id: id.clone() };
                        jobs.launch(format!("media:{conv}:{id}"), Some(failure), async move { v.load_media(&mine, conv, id, p).await });
                    }
                    (_, Some(file)) => self.e.emit(HubEvent::MediaReady { conv, id, file }),
                    _ => self.e.emit(HubEvent::MediaFailed { conv, id }),
                }
            }
            // A photo received is downloaded automatically: there is nobody to ask.
            Command::LoadAvatar { .. } => {}
            Command::MyPhoto(name) => {
                self.l.my_photo(name, &self.e);
                self.send_photos(mine).await?;
            }
            Command::ReactTo { conv, id, emoji } => {
                if let Err(x) = self.encrypt(&conv, WhatPart::Gesture { message: &id, action: Action::ReactTo(&emoji) }, None).await {
                    refuse_reaction(&self.e, conv, id, x);
                }
                self.clear_out(mine).await?;
            }
            Command::Delete { conv, id } => self.change(mine, &conv, &id, Action::Delete).await?,
            Command::Edit { conv, id, text } => self.change(mine, &conv, &id, Action::Edit(&text)).await?,
            Command::SignalCall { conv, signal } => self.signal_call(mine, &conv, &signal).await?,
            Command::MarkRead { conv } => {
                self.acknowledge(&conv).await?;
                self.clear_out(mine).await?;
            }
            Command::AddContact(t, origin) => {
                let r = self.l.c().add(&t);
                match r {
                    Ok((id, warn_of)) => {
                        self.e.emit(match origin {
                            Some(origin) => HubEvent::Linked { conv: id.clone(), origin },
                            None => HubEvent::Open { conv: id.clone() },
                        });
                        if warn_of {
                            self.greet(mine, &id).await?;
                        }
                    }
                    Err(x) => self.e.emit(HubEvent::Notice(x.to_string())),
                }
            }
            Command::AcceptContact { conv } => {
                let r = self.l.c().accept(&conv);
                self.e.emit(HubEvent::Refresh);
                match r {
                    Ok(()) => self.greet(mine, &conv).await?,
                    Err(x) => self.e.emit(HubEvent::Notice(x.to_string())),
                }
            }
            Command::BlockContact { conv } => {
                let files = self.l.c().block_out(&conv)?;
                files.iter().for_each(|f| self.e.medias().delete(f));
                self.e.emit(HubEvent::Refresh);
                self.clean_up(mine).await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn signal_call(&self, mine: &Account, conv: &str, s: &Signal) -> Result<(), Stop> {
        if let Err(x) = self.encrypt(conv, WhatPart::Call(s), None).await {
            if s.offer.is_some() {
                self.e.emit(HubEvent::Call(News::NotGone { id: s.id.clone() }));
                self.e.emit(HubEvent::Notice(x.to_string()));
            }
            return Ok(());
        }
        self.clear_out(mine).await
    }

    async fn greet(&self, mine: &Account, id: &str) -> Result<(), Stop> {
        if let Err(x) = self.encrypt(id, WhatPart::Hello, None).await {
            // Not serious: the first message will carry my ticket too.
            self.e.emit(HubEvent::Notice(x.to_string()));
        }
        self.clear_out(mine).await?;
        self.send_photos(mine).await
    }

    async fn send(&self, mine: &Account, conv: String, text: String, local: String, media: Option<Media>) -> Result<(), Stop> {
        let r = match &media {
            None => self.encrypt(&conv, WhatPart::Text(&text), Some(&local)).await,
            Some(m) => match self.prepare(m.file.clone().unwrap_or_default(), None).await {
                Ok((_, piece)) => self.encrypt(&conv, WhatPart::File { caption: &text, media: m, piece: &piece }, Some(&local)).await,
                Err(x) => Err(x),
            },
        };
        match r {
            Ok(_) => self.clear_out(mine).await,
            Err(x) => {
                failure(&self.e, conv, local);
                self.e.emit(HubEvent::Notice(x.to_string()));
                Ok(())
            }
        }
    }

    /// Fingerprint and piece of a local file. Outside the loop: encrypting 25 MiB takes a moment.
    async fn prepare(&self, file: String, max: Option<usize>) -> Result<(String, Piece), Error> {
        let medias = self.e.medias().clone();
        let read_it = spawn_blocking(move || {
            let b = medias.read(&file).ok()?;
            let piece = Piece::prepare(&b).filter(|_| max.is_none_or(|m| b.len() <= m))?;
            Some((crate::hex(&Sha256::digest(&b)), piece))
        });
        read_it.await.ok().flatten().ok_or_else(|| Error::Refusal("The file can't be read or is too big.".into()))
    }

    /// The result is only shown once the relay has been told (`Vault::withdraw`).
    async fn change(&self, mine: &Account, conv: &str, id: &str, action: Action<'_>) -> Result<(), Stop> {
        if let Err(x) = self.encrypt(conv, WhatPart::Gesture { message: id, action }, None).await {
            self.e.emit(HubEvent::Notice(x.to_string()));
        }
        self.clear_out(mine).await
    }

    /// Sends my photo, or its withdrawal, to the accepted contacts that don't have it. A new key for each.
    async fn send_photos(&self, mine: &Account) -> Result<(), Stop> {
        let (contacts, photo) = {
            let c = self.l.c();
            (c.contacts_without_my_photo()?, c.my_photo()?)
        };
        for contact in contacts {
            let r = match &photo {
                None => self.encrypt(&contact, WhatPart::Photo { version: "", photo: None }, None).await,
                Some((f, version)) => match self.prepare(f.clone(), Some(MAX_PHOTO)).await {
                    Ok((v, piece)) if v == *version => {
                        self.encrypt(&contact, WhatPart::Photo { version, photo: Some((f, &piece)) }, None).await
                    }
                    // File gone: nothing to send to anyone.
                    _ => break,
                },
            };
            match r {
                Err(Error::Base(t)) => return Err(Stop::Breakdown(format!("local database: {t}"))),
                // Another attempt at the next connection.
                Err(x) => log::info!("profile photo not sent: {x}"),
                Ok(_) => {}
            }
        }
        self.clear_out(mine).await
    }

    /// Tells the other person what I have read. Refused by the vault for a stranger: they will know nothing of it.
    async fn acknowledge(&self, conv: &str) -> Result<(), Stop> {
        loop {
            match self.encrypt(conv, WhatPart::Reads, None).await {
                Ok(true) => {}
                Err(Error::Base(t)) => return Err(Stop::Breakdown(format!("local database: {t}"))),
                _ => return Ok(()),
            }
        }
    }

    /// What a stop or a cutoff left unfinished.
    async fn take_over(&self, mine: &Account) -> Result<(), Stop> {
        let (orphans, reads) = {
            let c = self.l.c();
            (c.orphans()?, c.reads_to_acknowledge()?)
        };
        for o in orphans {
            self.send(mine, o.contact, o.text, o.local, o.media).await?;
        }
        for conv in reads {
            self.acknowledge(&conv).await?;
        }
        self.send_photos(mine).await?;
        self.clean_up(mine).await
    }

    async fn encrypt(&self, conv: &str, what_part: WhatPart<'_>, local: Option<&str>) -> Result<bool, Error> {
        let r = self.l.c().encrypt(conv, what_part, local, None);
        match r {
            Err(Error::NoSession) => {}
            r => return r,
        }
        let a = self.l.c().address(conv)?;
        let p = self.r.keys(&a).await.map_err(|p| match p {
            Breakdown::Transient(t) => Error::Refusal(t),
            Breakdown::Refusal(_) => Error::Refusal("This contact no longer has an account on their relay.".into()),
        })?;
        self.l.c().encrypt(conv, what_part, local, Some(&p))
    }

    /// Drops the queue, in order. An envelope already dropped carries the same identifier: no duplicate.
    async fn clear_out(&self, mine: &Account) -> Result<(), Stop> {
        loop {
            let mut l = self.l.c().sendings()?;
            l.retain(|x| !self.dead_ones().contains(&x.address.relay));
            if l.is_empty() {
                return Ok(());
            }
            for x in l {
                if self.dead_ones().contains(&x.address.relay) {
                    continue;
                }
                let state = match self.r.drop_off(&x.address, &x.envelope, &x.body).await {
                    Ok(()) => State::Sent,
                    Err(Breakdown::Refusal(s)) => {
                        if x.gesture {
                            self.e.emit(HubEvent::Notice("The contact's relay refused this change.".into()));
                        } else if x.call {
                            self.e.emit(HubEvent::Notice("The contact's relay refused the call.".into()));
                        } else if !x.muted {
                            self.refusal_notice(s);
                        }
                        State::Failure
                    }
                    Err(Breakdown::Transient(t)) => {
                        self.breakdown(&x.address.relay, mine, t)?;
                        continue;
                    }
                };
                self.finish(x.n, x.contact, x.local, state)?;
                if x.gesture {
                    self.e.emit(HubEvent::Refresh);
                    // Deleting a message may free its file.
                    self.clean_up(mine).await?;
                }
            }
        }
    }

    fn refusal_notice(&self, s: StatusCode) {
        self.e.emit(HubEvent::Notice(match s {
            StatusCode::INSUFFICIENT_STORAGE => "This contact's mailbox is full.".into(),
            _ => "The contact's relay refused the message.".into(),
        }));
    }

    fn finish(&self, n: i64, conv: String, local: Option<String>, state: State) -> Result<(), Stop> {
        self.l.c().withdraw(n, state)?;
        if let Some(local) = local {
            self.e.emit(HubEvent::Receipt { conv, local, remote: None, state });
        }
        Ok(())
    }

    /// Starts the waiting transfers: a single sending at a time, and the announced profile photos.
    fn launch(&self, mine: &Account, jobs: &mut Jobs) -> Result<(), Stop> {
        let (repository, photos) = {
            let (c, dead_ones) = (self.l.c(), self.dead_ones());
            (c.next_drop(&dead_ones)?, c.photos_to_load()?)
        };
        if let Some(d) = repository {
            let (v, mine) = (self.clone(), mine.clone());
            jobs.launch(REPOSITORY.into(), None, async move { v.drop_off(&mine, d).await.map(|()| None) });
        }
        for (contact, p) in photos {
            let (v, mine) = (self.clone(), mine.clone());
            jobs.launch(format!("photo:{contact}:{}", p.id), None, async move { v.load_photo(&mine, contact, p).await });
        }
        Ok(())
    }

    /// Drops a file, resuming at the first missing chunk.
    async fn drop_off(&self, mine: &Account, d: Repository) -> Result<(), Stop> {
        let (medias, file, piece) = (self.e.medias().clone(), d.file.clone(), d.piece.clone());
        let encrypted = spawn_blocking(move || piece.encrypt(&medias.read(&file).ok()?)).await.ok().flatten();
        let Some(encrypted) = encrypted else {
            // The local file disappeared or changed.
            return self.finish(d.n, d.contact, d.local, State::Failure);
        };
        for (i, m) in encrypted.chunks(CHUNK).enumerate().skip(d.done_ones) {
            match self.r.drop_chunk(&d.address, &d.piece.id, i, m).await {
                Ok(()) => {}
                Err(Breakdown::Transient(t)) => return self.breakdown(&d.address.relay, mine, t),
                Err(Breakdown::Refusal(s)) => {
                    if d.local.is_some() {
                        self.refusal_notice(s);
                    }
                    return self.finish(d.n, d.contact, d.local, State::Failure);
                }
            }
            if !self.l.c().chunk_dropped(d.n, i + 1)? {
                // Abandoned while this chunk was being dropped: the erasure may have gone ahead of it.
                self.l.c().plan_withdrawal(&d.contact, &d.piece.id)?;
                return Ok(());
            }
        }
        Ok(self.l.c().dropped_file(d.n)?)
    }

    /// `Ok(None)`: file absent, or not the announced one.
    async fn download_file(&self, mine: &Account, p: &Piece) -> Result<Option<Vec<u8>>, Breakdown> {
        let _place = self.places.acquire().await;
        let mut b = vec![];
        for (i, n) in p.chunks().enumerate() {
            match self.r.chunk(mine, &p.id, i).await {
                Ok(m) if m.len() == n => b.extend(m),
                Ok(_) | Err(Breakdown::Refusal(_)) => return Ok(None),
                Err(x) => return Err(x),
            }
        }
        let p = p.clone();
        Ok(spawn_blocking(move || p.open(b)).await.ok().flatten())
    }

    async fn load_media(&self, mine: &Account, conv: String, id: String, p: Piece) -> Finished {
        let b = self.download_file(mine, &p).await.ok().flatten();
        let Some(file) = b.and_then(|b| self.e.medias().put_away(self.e.network, &b).ok()) else {
            return Ok(Some(HubEvent::MediaFailed { conv, id }));
        };
        // In the database first: the relay only erases its copy afterwards.
        let guard = self.l.c().media_charge(&conv, &id, &p, &file);
        if !matches!(guard, Ok(true)) {
            // Contact blocked during the download, or database failing.
            self.e.medias().delete(&file);
            guard?;
            return Ok(None);
        }
        Ok(Some(HubEvent::MediaReady { conv, id, file }))
    }

    async fn load_photo(&self, mine: &Account, contact: String, p: Piece) -> Finished {
        let b = self.download_file(mine, &p).await?;
        let file = match b {
            Some(b) => Some(self.e.medias().put_away(self.e.network, &b).map_err(|_| Stop::Breakdown("Can't write to the disk.".into()))?),
            None => None,
        };
        let useless = self.l.c().photo_loaded(&contact, &p, file.as_deref())?;
        useless.iter().for_each(|f| self.e.medias().delete(f));
        Ok(Some(HubEvent::Refresh))
    }

    /// Erases from the relays the files received, refused or deleted. No hurry: they expire there anyway.
    async fn clean_up(&self, mine: &Account) -> Result<(), Stop> {
        let l = self.l.c().erasures()?;
        for id in l {
            match self.r.erase_file(mine, &id).await {
                Err(Breakdown::Transient(_)) => return Ok(()),
                _ => self.l.c().erased(&id)?,
            }
        }
        let l = self.l.c().withdrawals()?;
        for (contact, id, a) in l {
            if self.dead_ones().contains(&a.relay) {
                continue;
            }
            match self.r.take_up_file(&a, &id).await {
                Err(Breakdown::Transient(_)) => return Ok(()),
                _ => self.l.c().withdrawal_done(&contact, &id)?,
            }
        }
        Ok(())
    }

    async fn poll(&self, c: &Account) -> Result<(), Stop> {
        // Bounded: a faulty relay that kept serving the same envelope doesn't make us loop forever.
        for i in 0..100 {
            let l = self.r.poll(c).await?;
            if l.is_empty() {
                // A deleted message frees its file.
                return if i > 0 { self.clean_up(c).await } else { Ok(()) };
            }
            for x in l {
                let r = self.l.c().receive(&x.body);
                match r {
                    Ok(Got::Message(m)) => self.e.emit(HubEvent::AlreadyStored(m)),
                    Ok(Got::Prompt(name)) => {
                        self.e.emit(HubEvent::Refresh);
                        self.e.emit(HubEvent::Notice(format!("{name} wants to write to you.")));
                    }
                    Ok(Got::NoPhoto(former_one)) => {
                        former_one.iter().for_each(|f| self.e.medias().delete(f));
                        self.e.emit(HubEvent::Refresh);
                    }
                    Ok(Got::Call(conv, signal, age)) => {
                        self.e.emit(HubEvent::Call(News::Got { conv, signal, age }));
                        self.e.emit(HubEvent::Refresh);
                    }
                    Ok(Got::Nothing) => self.e.emit(HubEvent::Refresh),
                    // Nothing was stored: keep the envelope on the relay.
                    Err(Error::Base(b)) => return Err(Stop::Breakdown(format!("local database: {b}"))),
                    Err(b) => {
                        log::warn!("envelope refused: {b}");
                        self.e.emit(HubEvent::Notice("A message you received couldn't be decrypted. It was set aside.".into()));
                    }
                }
                self.r.acknowledge(c, &x.id).await?;
            }
        }
        Err(Stop::Breakdown("The relay keeps sending the same messages.".into()))
    }

    async fn maintain(&self, c: &Account) -> Result<(), Stop> {
        let (ec, kyber) = self.r.reserve(c).await?;
        let keys = self.l.c().renew(ec, kyber)?;
        if let Some(v) = keys {
            self.r.publish(c, &v).await?;
            self.l.c().renewed()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_of_relays() {
        let (a, b, c) = ("https://a.example", "https://b.example", "https://c.example");
        assert_eq!(pick_relay([a, b, c]).as_deref(), Some(a));
        assert_eq!(pick_relay(["", b, c]).as_deref(), Some(b));
        assert_eq!(pick_relay(["", " ", c]).as_deref(), Some(c));
        assert_eq!(pick_relay(["", "", ""]), None);
        assert_eq!(pick_relay(["http://a.example", b, c]), None, "never another relay silently");
        assert!(PUBLIC_RELAY.is_empty() || valid_relay(PUBLIC_RELAY).is_some());
    }
}
