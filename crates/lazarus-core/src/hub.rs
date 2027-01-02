//! Connects the connectors to the database: only entry point of the interface.
use crate::base::{self, Base, Res};
use crate::call;
use crate::connector::{Command, Commander, ConnectionState, Connector, Emitter, HubEvent, Standard};
use crate::invitation;
use crate::links::Web;
use crate::medias::Medias;
use crate::model::{ConvId, Conversation, Media, MediaKind, Message, Network, State, id_local, now_ms};
use crate::sync::DeviceSync;
use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};

/// Messages asked for again at once to find media, and number of requests per opening.
pub const PAGE: usize = 50;
const PAGES: usize = 4;

/// What the interface must know after `Hub::poll`.
#[derive(Default)]
pub struct PollResult {
    /// Conversation to show.
    pub open: Option<ConvId>,
    /// The database has changed: read the lists again.
    pub change: bool,
    /// Messages that arrived live, to notify.
    pub new_ones: Vec<Message>,
    pub notice: Vec<(Network, String)>,
    /// Media the connector couldn't download.
    pub medias_failed: Vec<(ConvId, String)>,
    /// Networks whose connection state has changed.
    pub states: Vec<Network>,
    /// To tell the user about their other devices.
    pub sync: Vec<String>,
}

pub struct Hub {
    base: Base,
    connectors: BTreeMap<Network, Box<dyn Connector>>,
    states: BTreeMap<Network, ConnectionState>,
    pub(crate) ticket: Option<String>,
    /// My name and my number, according to WhatsApp.
    identity: Option<(String, String)>,
    /// Conversation whose invitation I have just accepted: show the contact as soon as they are added.
    accepted_one: Option<ConvId>,
    /// Number looked up, whose answer will trigger an invitation.
    searching: bool,
    web: Option<Box<dyn Web>>,
    tx: mpsc::Sender<(Network, HubEvent)>,
    rx: mpsc::Receiver<(Network, HubEvent)>,
    pub(crate) wake: Arc<dyn Fn() + Send + Sync>,
    pub(crate) sync: DeviceSync,
    standard: Standard,
}

impl Hub {
    pub fn new(base: Base, wake: Arc<dyn Fn() + Send + Sync>) -> Res<Self> {
        base.interrupted_sendings()?;
        let (tx, rx) = mpsc::channel();
        Ok(Self {
            base,
            connectors: BTreeMap::new(),
            states: BTreeMap::new(),
            ticket: None,
            identity: None,
            accepted_one: None,
            searching: false,
            web: None,
            tx,
            rx,
            wake,
            sync: DeviceSync::default(),
            standard: Standard::default(),
        })
    }

    /// To be called from another thread when there is something new to poll.
    pub fn wake(&self) -> Arc<dyn Fn() + Send + Sync> {
        self.wake.clone()
    }

    pub fn emitter(&self, r: Network) -> Emitter {
        Emitter::with_medias(r, self.tx.clone(), self.base.medias.clone(), self.wake.clone()).at_switchboard(self.standard.clone())
    }

    /// `f`: receives the news of calls, from a network thread. Only once.
    pub fn listen_to_calls(&self, f: impl Fn(call::News) + Send + Sync + 'static) {
        let _ = self.standard.set(Box::new(f));
    }

    pub fn commander(&self, r: Network) -> Option<Commander> {
        self.connectors.get(&r)?.commander()
    }

    pub fn medias(&self) -> &Arc<Medias> {
        &self.base.medias
    }

    pub fn add(&mut self, c: Box<dyn Connector>) {
        self.connectors.insert(c.network(), c);
    }

    /// Removes a network added by an extension. Its conversations stay in the database until `Base::forget_network`.
    pub(crate) fn remove(&mut self, r: Network) {
        self.connectors.remove(&r);
        self.states.remove(&r);
        self.sync.primaries.remove(&r);
    }

    pub fn set_web(&mut self, w: Box<dyn Web>) {
        self.web = Some(w);
    }

    /// Fetches the preview of the link of a message, or the video of that preview.
    pub fn ask_link(&self, c: &ConvId, id: &str, url: &str, film: bool) {
        let Some(w) = &self.web else { return };
        let (e, conv, id, url) = (self.emitter(c.network), c.id.clone(), id.to_string(), url.to_string());
        if film { w.film(e, conv, id, url) } else { w.preview(e, conv, id, url) }
    }

    pub fn networks(&self) -> Vec<Network> {
        self.connectors.keys().copied().collect()
    }

    pub fn state(&self, r: Network) -> ConnectionState {
        self.relayed_state(r).unwrap_or_else(|| self.own_state(r))
    }

    /// What the connector here says, even if the network goes through another device.
    pub(crate) fn own_state(&self, r: Network) -> ConnectionState {
        self.states.get(&r).cloned().unwrap_or_default()
    }

    pub(crate) fn force_state(&mut self, r: Network, e: ConnectionState) {
        self.states.insert(r, e);
    }

    pub fn ticket(&self) -> Option<&str> {
        self.ticket.as_deref()
    }

    pub fn base(&self) -> &Base {
        &self.base
    }

    pub fn order(&self, r: Network, c: Command) {
        if self.relayed(r) {
            if let Err(e) = self.entrust(r, c) {
                log::error!("sync: {e}");
            }
            return;
        }
        // For Lazarus, the refusal stands: creating an account of one's own here means no longer going through the
        // other device.
        if c == Command::Connect && r != Network::Lazarus {
            let _ = self.refuse_account(r, false);
        }
        if let Some(k) = self.connectors.get(&r) {
            k.order(c);
        }
    }

    /// Stores the message before sending it: it stays visible even if the app stops right after.
    pub fn send(&self, conv: &ConvId, text: &str) -> Res<()> {
        self.send_media(conv, text, None)
    }

    /// `media.file` must already be stored (`medias().put_away`).
    pub fn send_media(&self, conv: &ConvId, text: &str, media: Option<Media>) -> Res<()> {
        let text = text.trim();
        let media = media.filter(|m| m.file.is_some());
        if (text.is_empty() && media.is_none()) || !self.connectors.contains_key(&conv.network) {
            return Ok(());
        }
        // A voice message has no caption on any network.
        let alone = !conv.network.captions() || media.as_ref().is_some_and(|k| k.kind == MediaKind::Audio);
        if alone && media.is_some() && !text.is_empty() {
            let date = now_ms();
            self.send_one(conv, "", media, date)?;
            return self.send_one(conv, text, None, date + 1);
        }
        self.send_one(conv, text, media, now_ms())
    }

    fn send_one(&self, conv: &ConvId, text: &str, media: Option<Media>, date: i64) -> Res<()> {
        let m = Message {
            conv: conv.clone(),
            id: id_local(),
            author: String::new(),
            mine: true,
            text: text.into(),
            date,
            state: State::InProgress,
            media,
        };
        base::store_message(&self.base.cx, &m, false)?;
        self.order(conv.network, Command::Send { conv: m.conv.id, text: m.text, local: m.id, media: m.media });
        Ok(())
    }

    /// Sending again, asked for by the user after a failure.
    pub fn send_again(&self, conv: &ConvId, id: &str) -> Res<()> {
        let Some(m) = self.base.message(conv, id)?.filter(|m| m.mine && m.state == State::Failure) else { return Ok(()) };
        self.base.delete_message(conv, id)?;
        self.withdraw_at_primary(conv, id)?;
        self.send_media(conv, &m.text, m.media)
    }

    /// Keeps a trace of a call in the conversation. `missing`: it counts as unread.
    pub fn note_call(&self, conv: &ConvId, id: &str, mine: bool, text: &str, date: i64, missing: bool) -> Res<()> {
        let author = if mine { String::new() } else { self.base.contact(&conv.id)?.map(|c| c.name).unwrap_or_default() };
        let id = format!("{}{id}", call::LINE);
        let m = Message { conv: conv.clone(), id, author, mine, text: text.into(), date, state: State::Sent, media: None };
        base::store_message(&self.base.cx, &m, missing)?;
        Ok(())
    }

    /// Reacts at once on the screen; the connector corrects on failure.
    pub fn react_to(&self, conv: &ConvId, id: &str, emoji: &str) -> Res<()> {
        self.base.react_to(conv, id, "", emoji)?;
        self.order(conv.network, Command::ReactTo { conv: conv.id.clone(), id: id.into(), emoji: emoji.into() });
        Ok(())
    }

    /// For everyone; a message that never left is only erased here.
    pub fn delete(&self, m: &Message) -> Res<()> {
        let (conv, id) = (m.conv.id.clone(), m.id.clone());
        if m.state == State::Failure {
            self.withdraw_at_primary(&m.conv, &id)?;
            return self.base.withdraw(m.conv.network, Some(&conv), &id);
        }
        self.order(m.conv.network, Command::Delete { conv, id });
        Ok(())
    }

    pub fn open(&self, conv: &ConvId) -> Res<()> {
        self.read(conv)?;
        self.order(conv.network, Command::LoadHistory { conv: conv.id.clone() });
        // The other networks return media with their history; WhatsApp has none, the phone has to be asked.
        if conv.network == Network::WhatsApp {
            let before = self.base.lost_medias(conv, PAGE, PAGES)?;
            if !before.is_empty() {
                self.order(conv.network, Command::FindMedias { conv: conv.id.clone(), before });
            }
        }
        Ok(())
    }

    pub fn read(&self, conv: &ConvId) -> Res<()> {
        self.base.mark_read(conv)?;
        self.order(conv.network, Command::MarkRead { conv: conv.id.clone() });
        Ok(())
    }

    /// Disconnects and erases the local conversations of this network.
    pub fn disconnect(&mut self, r: Network) -> Res<()> {
        self.refuse_account(r, true)?;
        if self.relayed(r) {
            return self.leave_primary(r);
        }
        self.order(r, Command::Disconnect);
        self.forget_position(r)?;
        self.base.forget_network(r)
    }

    /// Gives up a connection already started. Another device's account can then take its place again.
    pub fn cancel_connection(&self, r: Network) {
        self.order(r, Command::Disconnect);
    }

    /// My name and my number, if WhatsApp is linked.
    pub fn identity(&self) -> Option<(&str, &str)> {
        let i = self.identity.as_ref().filter(|_| matches!(self.state(Network::WhatsApp), ConnectionState::Connected { .. }))?;
        Some((&i.0, &i.1))
    }

    /// Invites someone to Lazarus by their number. The error is to be shown as it is.
    pub fn invite_number(&mut self, typed_input: &str) -> Result<(), &'static str> {
        let Some((_, mine_one)) = self.identity() else { return Err("Link WhatsApp first: the invitation goes through it.") };
        let Some(n) = invitation::number(typed_input, mine_one) else {
            return Err("The number is incomplete. Add the country code, for example +33 6 12 34 56 78.");
        };
        if n == mine_one {
            return Err("This is your own number.");
        }
        if self.ticket.is_none() {
            return Err("Create your Lazarus account first.");
        }
        if !std::mem::replace(&mut self.searching, true) {
            self.order(Network::WhatsApp, Command::FindNumber(n));
        }
        Ok(())
    }

    /// Accepts the invitation received in `conv`, and answers with my ticket. False if I don't have a Lazarus account
    /// yet.
    pub fn accept_invitation(&mut self, conv: &ConvId, ticket: &str) -> Res<bool> {
        let Some(mine_one) = self.ticket.clone() else { return Ok(false) };
        // I was the one who invited: the person already has my ticket.
        if !self.base.pending_invitation(conv)? {
            self.send(conv, &invitation::reply(&mine_one))?;
        }
        self.accepted_one = Some(conv.clone());
        self.order(Network::Lazarus, Command::AddContact(ticket.into(), Some(conv.clone())));
        Ok(true)
    }

    /// Rest of `invite_number`, once the person has been found.
    fn invite(&self, conv: ConvId, rel: &mut PollResult) -> Res<()> {
        let known = self.base.persons()?.into_iter().find(|p| p.a(&conv));
        if let Some(c) = known.iter().flat_map(|p| &p.accounts).find(|c| c.key.network == Network::Lazarus) {
            rel.notice.push((Network::Lazarus, "this person is already in your contacts.".into()));
            rel.open = Some(c.key.clone());
            return Ok(());
        }
        let Some(mine_one) = &self.ticket else { return Ok(()) };
        self.send(&conv, &invitation::propose(mine_one))?;
        self.base.note_invitation(&conv)?;
        rel.notice.push((Network::Lazarus, "invitation sent through WhatsApp. The contact is added as soon as the person accepts.".into()));
        rel.open = Some(conv);
        Ok(())
    }

    /// Applies the pending events.
    pub fn poll(&mut self) -> PollResult {
        let mut rel = PollResult::default();
        self.poll_networks(&mut rel);
        // Afterwards: what the networks have just brought leaves at once for the other devices.
        if let Err(e) = self.poll_sync(&mut rel) {
            log::error!("sync: {e}");
        }
        rel
    }

    fn poll_networks(&mut self, rel: &mut PollResult) {
        let batch: Vec<_> = self.rx.try_iter().take(2000).collect();
        if batch.is_empty() {
            return;
        }
        rel.change = true;
        // A single transaction per batch: a big history doesn't freeze the interface.
        let is_group = self.base.cx.execute_batch("BEGIN IMMEDIATE").is_ok();
        for (r, e) in batch {
            // Last words of an extension that has just been switched off.
            if matches!(r, Network::Extension(_)) && !self.connectors.contains_key(&r) {
                continue;
            }
            if let Err(err) = self.apply_to(r, e, rel) {
                log::error!("local database ({}): {err}", r.key());
                rel.notice.push((r, "Can't write to the local database".into()));
            }
        }
        if is_group && let Err(err) = self.base.cx.execute_batch("COMMIT") {
            log::error!("local database: {err}");
        }
    }

    /// Message received and unknown until now, from the network or from another of my devices.
    pub(crate) fn arrived(&self, msg: Message, is_new: bool, rel: &mut PollResult) -> Res<()> {
        // Answer to my invitation: add the person without asking anything. A ticket I am not waiting for does ask for a
        // gesture.
        if msg.conv.network != Network::Lazarus
            && let Some((t, _)) = invitation::extract(&msg.text)
            && self.base.pending_invitation(&msg.conv)?
        {
            self.order(Network::Lazarus, Command::AddContact(t.write(), Some(msg.conv.clone())));
        }
        if is_new {
            rel.new_ones.push(msg);
        }
        Ok(())
    }

    fn apply_to(&mut self, r: Network, e: HubEvent, rel: &mut PollResult) -> Res<()> {
        let b = &self.base;
        // A connector only writes in its own network.
        let key = |id: String| ConvId::new(r, id);
        match e {
            HubEvent::State(s) => {
                if self.relayed(r) {
                    if r == Network::Lazarus || s == ConnectionState::Absent {
                        return Ok(());
                    }
                    self.stop_relaying(r)?;
                }
                match &s {
                    ConnectionState::Absent => self.note_session(r, false)?,
                    ConnectionState::Connected { .. } => self.note_session(r, true)?,
                    _ => {}
                }
                let b = &self.base;
                if s == ConnectionState::Absent {
                    if r == Network::Lazarus {
                        self.ticket = None;
                    }
                    // A message may have arrived between the request to disconnect and its execution.
                    b.forget_network(r)?;
                    self.forget_position(r)?;
                }
                if r == Network::WhatsApp && !matches!(s, ConnectionState::Connected { .. }) {
                    self.searching = false;
                }
                match &s {
                    ConnectionState::Absent => self.note_account(r, "")?,
                    // WhatsApp: the number is what counts, see `Identity`. Google Messages doesn't say which phone it
                    // links.
                    ConnectionState::Connected { account }
                        if !matches!(r, Network::WhatsApp | Network::Lazarus | Network::GoogleMessages) =>
                    {
                        self.note_account(r, account)?
                    }
                    _ => {}
                }
                self.states.insert(r, s);
                rel.states.push(r);
            }
            HubEvent::Conversation { mut conv, unread } => {
                conv.key.network = r;
                base::store_conversation(&b.cx, &conv, unread)?;
            }
            HubEvent::Message { mut msg, is_new } => {
                msg.conv.network = r;
                if self.request_received(&msg) {
                    return Ok(());
                }
                let b = &self.base;
                let unknown = base::store_message(&b.cx, &msg, is_new)?;
                if unknown && !msg.mine {
                    self.arrived(msg, is_new, rel)?;
                }
            }
            HubEvent::AlreadyStored(msg) => rel.new_ones.push(msg),
            HubEvent::Ticket(t) => self.ticket = Some(t),
            HubEvent::Identity { name, number } => {
                self.note_account(Network::WhatsApp, &number)?;
                self.identity = Some((name, number));
            }
            HubEvent::Number(x) => {
                if std::mem::take(&mut self.searching) {
                    match x {
                        Ok(Some(conv)) => self.invite(key(conv), rel)?,
                        Ok(None) => rel.notice.push((r, "nobody has this number. Nothing was sent.".into())),
                        Err(()) => rel.notice.push((r, "the number couldn't be looked up. Nothing was sent.".into())),
                    }
                }
            }
            HubEvent::Linked { conv, origin } => {
                let conv = key(conv);
                b.group_with(&origin, &conv)?;
                b.forget_invitation(&origin)?;
                if self.accepted_one.take_if(|a| *a == origin).is_some() {
                    rel.open = Some(conv);
                } else {
                    rel.notice.push((r, "your invitation was accepted. The contact has been added.".into()));
                }
            }
            HubEvent::Refresh => {}
            HubEvent::Open { conv } => rel.open = Some(key(conv)),
            HubEvent::Receipt { conv, local, remote, state } => {
                if self.announcement_sent(&local, remote.as_deref(), state, rel) {
                    return Ok(());
                }
                let (b, c) = (&self.base, key(conv));
                b.acknowledge(&c, &local, remote.as_deref(), state)?;
                self.relayed_receipt(&c, &local, remote.as_deref())?;
            }
            HubEvent::Deleted { conv, id } => b.withdraw(r, conv.as_deref(), &id)?,
            HubEvent::Edited { conv, id, text } => b.edit(&key(conv), &id, &text)?,
            HubEvent::Reaction { conv, id, author, emoji } => b.react_to(&key(conv), &id, &author, &emoji)?,
            HubEvent::Reactions { conv, id, list } => b.reactions(&key(conv), &id, &list)?,
            HubEvent::MediaReady { conv, id, file } => {
                let c = key(conv);
                b.media_ready(&c, &id, &file)?;
                self.hand_over(&c, &id, Some(&file));
            }
            HubEvent::Token(j) => self.get_approved(r, j),
            // The network no longer has it: another of my devices may have kept it.
            HubEvent::MediaFailed { conv, id } => {
                let c = key(conv);
                self.hand_over(&c, &id, None);
                if !self.ask_file(&c, &id) {
                    rel.medias_failed.push((c, id));
                }
            }
            HubEvent::Preview { conv, id, preview: Some(a) } => b.keep_preview(&key(conv), &id, &a)?,
            HubEvent::Film { conv, id, file: Some(f) } => b.keep_film(&key(conv), &id, &f)?,
            HubEvent::Preview { conv, id, .. } | HubEvent::Film { conv, id, .. } => rel.medias_failed.push((key(conv), id)),
            HubEvent::Avatar { conv, file } => {
                b.change_photo(&key(conv), file.as_deref())?;
            }
            HubEvent::Participants { conv, list } => b.note_participants(&key(conv), &list)?,
            HubEvent::Member { conv, name, address } => b.note_member(&key(conv), &name, &address)?,
            HubEvent::Name { conv, name } => b.name_it(&key(conv), &name)?,
            HubEvent::ReadElsewhere { conv } => b.mark_read(&key(conv))?,
            HubEvent::ReadUpTo { conv, id } => b.read_up_to(&key(conv), id)?,
            HubEvent::Call(_) => {}
            HubEvent::Notice(t) => rel.notice.push((r, t)),
        }
        Ok(())
    }

    pub fn conversations(&self) -> Res<Vec<Conversation>> {
        self.base.conversations()
    }
}
