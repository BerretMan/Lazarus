//! State of the application and display loop.
use crate::notify::Notif;
use crate::ui::gallery::{But, Directive, Gallery};
use crate::ui::gifs::{self, Gifs};
use crate::ui::pictograms::{self, Pictogram};
use crate::ui::{accounts, call, chat, devices, emoji, extensions, fonts, list, profile, settings, theme, voice_note};
use crate::upgrade::Upgrade;
use crate::{clipboard, files, insets, keyboard, notify, sysprefs};
use eframe::egui::{self, Margin, RichText};
use lazarus_call::dictation::{Dictation, Stage};
use lazarus_call::{Exit, Phone};
use lazarus_core::base::{Contact, ContactState};
use lazarus_core::connector::Command;
use lazarus_core::extensions::{Extensions, Feature, network};
use lazarus_core::hub::Hub;
use lazarus_core::invitation;
use lazarus_core::links::Preview;
use lazarus_core::model::{ConvId, Media, Message, Network, Notes};
use lazarus_core::persons::Person;
use lazarus_core::platform;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

const MOBILE: f32 = 768.0;
const MAX_MESSAGES: u32 = 400;

/// What the large panel shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Chat,
    Accounts,
    Extensions,
    Settings,
}

const PAGES: [(Page, Pictogram, &str); 4] = [
    (Page::Chat, Pictogram::Messages, "Messages"),
    (Page::Accounts, Pictogram::Accounts, "Accounts"),
    (Page::Extensions, Pictogram::Extensions, "Extensions"),
    (Page::Settings, Pictogram::Settings, "Settings"),
];

pub struct App {
    hub: Hub,
    persons: Vec<Person>,
    active: Option<ConvId>,
    messages: Vec<Message>,
    notes: HashMap<String, Notes>,
    invitations: HashMap<String, chat::Invitation>,
    previews: HashMap<String, Preview>,
    extensions: Extensions,
    page_extensions: extensions::Page,
    dir: PathBuf,
    rt: tokio::runtime::Handle,
    /// Texts of the open messages, where an extension changes them.
    displayed: HashMap<String, String>,
    /// Draft already given to the extensions, and what they make of it.
    will_leave: (String, Option<String>),
    /// Read by the phone thread: calls are on.
    ring: Arc<AtomicBool>,
    members: HashMap<String, (String, Option<String>)>,
    /// Lazarus contact of the open conversation.
    contact: Option<Contact>,
    profile: bool,
    /// Read when the profile is open.
    attendees: profile::Attendees,
    /// Account searched for in the profile, to group it.
    search_query: String,
    block_out: bool,
    draft: String,
    /// Image ready to leave with the next message.
    piece: Option<Media>,
    /// Voice message being recorded; true: send it as soon as it is ready.
    dictation: Option<(Dictation, bool)>,
    /// Message being edited: the input contains its text, the draft waits in the database.
    edited: Option<String>,
    gallery: Gallery,
    filter: list::Filter,
    gifs: Gifs,
    /// Rank in `settings::APPEARANCES`.
    appearance: usize,
    accounts: accounts::Accounts,
    settings: settings::Settings,
    page: Page,
    upgrade: Upgrade,
    phone: Phone,
    /// What the phone leaves to the interface.
    calls: mpsc::Receiver<Exit>,
    /// Name and photo of each Lazarus contact, for call notifications.
    names: Arc<Mutex<Names>>,
    notice: Option<(String, f64)>,
    focus_input: bool,
    /// Show the bottom of the thread at the next image: a message has just left.
    scroll_down: bool,
    // Follows the system
    margins: ([f32; 4], f64),
    prefs_seen: Option<f64>,
    style_mobile: Option<bool>,
    field: Option<(egui::Id, f64)>,
    to_paste: Option<String>,
    #[cfg(not(target_os = "android"))]
    v_known: bool,
}

type Names = HashMap<String, (String, Option<String>)>;

fn contact(names: &Mutex<Names>, id: &str) -> (String, Option<String>) {
    names.lock().unwrap_or_else(PoisonError::into_inner).get(id).cloned().unwrap_or_else(|| ("Lazarus contact".into(), None))
}

type Calls = (Phone, mpsc::Receiver<Exit>, Arc<Mutex<Names>>, Arc<AtomicBool>);

/// Messages to contacts and notifications leave from the phone thread: the window may be hidden.
fn phone(hub: &Hub, rt: tokio::runtime::Handle, distort: bool, ring: bool) -> Calls {
    let (tx, rx) = mpsc::channel();
    let names = Arc::<Mutex<Names>>::default();
    let (n, order, medias) = (names.clone(), hub.commander(Network::Lazarus), hub.medias().clone());
    let announce = move |conv: String, text: &str, rings| {
        let (name, photo) = contact(&n, &conv);
        let photo = photo.and_then(|f| medias.read(&f).ok());
        let conv = ConvId::new(Network::Lazarus, conv);
        notify::notifier(Notif { title: name.clone(), text: text.into(), name, photo, conv, rings });
    };
    let t = Phone::new(rt, hub.wake(), distort, move |s| match s {
        Exit::Signal { conv, signal } => {
            if let Some(f) = &order {
                f(Command::SignalCall { conv, signal });
            }
        }
        Exit::Rings { conv } => announce(conv, notify::CALL, true),
        Exit::Missing { conv } => announce(conv, "Missed call", false),
        Exit::Mic(yes) => platform::keep_mic(yes),
        s => drop(tx.send(s)),
    });
    let standard = t.clone();
    let ring = Arc::new(AtomicBool::new(ring));
    let active = ring.clone();
    hub.listen_to_calls(move |n| {
        if active.load(Relaxed) {
            standard.receive(n);
        }
    });
    (t, rx, names, ring)
}

impl App {
    /// `rt`: for updates; the rest of the network belongs to the connectors.
    /// `dir`: where the networks added by extensions keep their accounts.
    pub fn new(hub: Hub, rt: tokio::runtime::Handle, dir: PathBuf) -> Self {
        let read_it = |c: &str| hub.base().setting(c).ok().flatten().unwrap_or_default();
        let (key, th, app, sort) = (Some(read_it(gifs::KEY)), read_it(settings::THEME), read_it(settings::APPEARANCE), read_it(list::SORT));
        notify::set_wake(hub.wake());
        let extensions = Extensions::load(hub.base()).unwrap_or_else(|e| {
            log::error!("extensions: {e}");
            Extensions::default()
        });
        let (phone, calls, names, ring) = phone(&hub, rt.clone(), read_it(call::DISTORT) == "oui", extensions.has(Feature::Calls));
        let mut a = Self {
            extensions,
            page_extensions: extensions::Page::new(rt.clone()),
            dir,
            rt: rt.clone(),
            displayed: HashMap::new(),
            will_leave: Default::default(),
            ring,
            phone,
            calls,
            names,
            gallery: Gallery::new(hub.medias().clone()),
            piece: None,
            dictation: None,
            hub,
            persons: vec![],
            active: None,
            messages: vec![],
            notes: HashMap::new(),
            invitations: HashMap::new(),
            previews: HashMap::new(),
            members: HashMap::new(),
            edited: None,
            contact: None,
            profile: false,
            attendees: HashMap::new(),
            search_query: String::new(),
            block_out: false,
            draft: String::new(),
            filter: Default::default(),
            gifs: Gifs::new(rt.clone(), key),
            appearance: 0,
            accounts: Default::default(),
            settings: Default::default(),
            page: Page::Chat,
            upgrade: Upgrade::new(rt),
            notice: None,
            focus_input: false,
            scroll_down: false,
            margins: ([0.0; 4], -10.0),
            prefs_seen: None,
            style_mobile: None,
            field: None,
            to_paste: None,
            #[cfg(not(target_os = "android"))]
            v_known: false,
        };
        a.filter.sort = list::Sort::from_key(&sort);
        a.appearance = settings::APPEARANCES.iter().position(|x| x.0 == app).unwrap_or(0);
        a.apply_extensions(None);
        theme::set_theme(theme::rank(&th));
        let r = a.hub.poll();
        a.follow_links(&r.states);
        let r = a.hub.base().setting("emojis");
        emoji::load(a.signal_call(r));
        a.reload();
        if a.persons.is_empty() {
            a.page = Page::Accounts;
        }
        a
    }

    fn signal_call<T: Default>(&mut self, r: Result<T, impl std::fmt::Display>) -> T {
        r.unwrap_or_else(|e| {
            log::error!("local database: {e}");
            self.notice = Some(("Error in the local database".into(), 0.0));
            T::default()
        })
    }

    fn reload(&mut self) {
        let l = self.hub.base().persons();
        self.persons = self.signal_call(l);
        let lazarus = self.persons.iter().flat_map(|p| &p.accounts).filter(|c| c.key.network == Network::Lazarus);
        *self.names.lock().unwrap_or_else(PoisonError::into_inner) =
            lazarus.map(|c| (c.key.id.clone(), (c.title.clone(), c.avatar.clone()))).collect();
        if let Some(c) = &self.active {
            let m = self.hub.base().messages(c, MAX_MESSAGES);
            let n = self.hub.base().notes(c);
            let p = self.hub.base().previews(c);
            let g = self.hub.base().members(c);
            self.messages = self.signal_call(m);
            self.notes = self.signal_call(n);
            self.previews = self.signal_call(p);
            self.members = self.signal_call(g);
            self.invitations = self.read_invitations();
            self.displayed.clear();
            for m in self.messages.iter().filter(|m| !self.invitations.contains_key(&m.id)) {
                if let Some(t) = self.extensions.on_display(&m.text) {
                    self.displayed.insert(m.id.clone(), t);
                }
            }
            self.attendees.clear();
            let who_is = self.persons.iter().find(|p| self.profile && self.active.as_ref().is_some_and(|c| p.a(c)));
            for c in who_is.into_iter().flat_map(|p| p.accounts.iter().map(|c| c.key.clone())).collect::<Vec<_>>() {
                let l = self.hub.base().participants(&c);
                let l = self.signal_call(l);
                self.attendees.insert(c, l);
            }
            if let Some(c) = self.active.clone().filter(|c| c.network.encrypted()) {
                let k = self.hub.base().contact(&c.id);
                self.contact = self.signal_call(k);
            }
        }
    }

    /// Only in a one-to-one conversation: in a group, there would be no telling whom to answer.
    fn read_invitations(&mut self) -> HashMap<String, chat::Invitation> {
        let is_group = |c: &ConvId| self.persons.iter().any(|p| p.a(c) && p.accounts[0].is_group);
        if self.active.as_ref().is_none_or(|c| c.network.encrypted() || is_group(c)) {
            return HashMap::new();
        }
        let mut l = HashMap::new();
        for m in &self.messages {
            let Some((t, text)) = invitation::extract(&m.text) else { continue };
            let known = self.hub.base().contact(&t.contact()).ok().flatten().is_some_and(|k| k.state == ContactState::Accepted);
            l.insert(m.id.clone(), chat::Invitation { ticket: t.write(), name: t.name, text, known });
        }
        l
    }

    fn follow_links(&mut self, l: &[Network]) {
        for r in l {
            self.gallery.link_up(*r, &self.hub.state(*r));
        }
    }

    fn remove_piece(&mut self) {
        if let Some(f) = self.piece.take().and_then(|p| p.file) {
            self.hub.medias().delete(&f);
        }
    }

    fn dictate(&mut self, ctx: &egui::Context, g: voice_note::Gesture) {
        match g {
            voice_note::Gesture::Begin => {
                self.gallery.voice_notes.hush();
                self.gifs.quit();
                emoji::close(ctx);
                emoji::leave_field(ctx);
                let ctx = ctx.clone();
                self.dictation = Some((Dictation::begin(move || ctx.request_repaint()), false));
            }
            voice_note::Gesture::Cancel => self.dictation = None,
            voice_note::Gesture::HaltNow | voice_note::Gesture::Send => {
                if let Some((d, send)) = &mut self.dictation {
                    *send = g == voice_note::Gesture::Send;
                    d.finish();
                }
            }
        }
    }

    fn follow_dictation(&mut self, ctx: &egui::Context) {
        let on_line = self.phone.view().is_some_and(|v| v.stage != lazarus_call::Stage::Rings);
        if on_line {
            self.gallery.voice_notes.hush();
        }
        let Some((d, send)) = &self.dictation else { return };
        // The microphone would hear it.
        self.gallery.voice_notes.hush();
        let stage = d.stage();
        // Android cuts the microphone of an app that is no longer in front: the rest would be silent.
        let gone = cfg!(target_os = "android") && ctx.input(|i| i.viewport().focused == Some(false));
        if stage == Stage::Stored && (on_line || gone || self.page != Page::Chat || self.profile) {
            d.finish();
        }
        let send = *send;
        match stage {
            Stage::Wait | Stage::Stored => return,
            Stage::Failure(t) => self.notice = Some((t, 0.0)),
            Stage::Finished(_, ms) if ms < 500 => self.notice = Some(("Too short: nothing was sent.".into(), 0.0)),
            Stage::Finished(o, ms) => {
                if let Some(c) = self.active.clone() {
                    let r = self.hub.medias().put_away(c.network, &o);
                    if let Some(f) = self.signal_call(r.map(Some)) {
                        let k = Media::voice_note(f, ms);
                        if send {
                            let r = self.hub.send_media(&c, "", Some(k));
                            self.signal_call(r);
                            self.scroll_down = true;
                            self.reload();
                        } else {
                            self.finish_edit();
                            self.remove_piece();
                            self.piece = Some(k);
                        }
                    }
                }
            }
        }
        self.dictation = None;
    }

    /// Images chosen, dropped or pasted; download requests to the networks.
    fn follow_images(&mut self, ctx: &egui::Context) {
        self.gallery.poll(ctx);
        if let Some(p) = self.gifs.poll(ctx) {
            self.gallery.put_down(p);
        }
        for (but, p) in self.gallery.pieces() {
            let network = match (but, &self.active) {
                (But::ProfileInfo, _) => Network::Lazarus,
                (But::Message, Some(c)) => c.network,
                (But::Message, None) => continue,
            };
            let (p, name) = match p.and_then(|p| self.hub.medias().put_away(network, &p.bytes).map(|n| (p, n)).map_err(|e| e.to_string())) {
                Ok(x) => x,
                Err(e) => {
                    self.notice = Some((e, 0.0));
                    continue;
                }
            };
            match but {
                But::Message => {
                    self.finish_edit();
                    self.remove_piece();
                    let (kind, width, height) = (p.kind, p.width, p.height);
                    self.piece = Some(Media { kind, width, height, reference: String::new(), file: Some(name) });
                    self.focus_input = true;
                }
                But::ProfileInfo => self.change_photo(Some(name)),
            }
        }
        if let Some(t) = files::prompt() {
            if self.hub.read_request(&t) {
                // This is where the code is typed.
                self.page = Page::Settings;
                self.settings.to_devices();
            } else {
                self.notice = Some(("The request can't be read or has expired. Create a new one.".into(), 0.0));
            }
        }
        for f in files::received() {
            self.gallery.receive(ctx, f, self.active.is_some() && self.page == Page::Chat);
        }
        for f in ctx.input(|i| i.raw.dropped_files.clone()).into_iter().filter_map(|f| f.path) {
            if f.extension().is_some_and(|e| e.eq_ignore_ascii_case("wasm")) {
                // Dropped anywhere: nothing gets installed without an agreement.
                self.page = Page::Extensions;
                self.page_extensions.drop_file(ctx, f);
            } else if self.active.is_some() && self.page == Page::Chat {
                self.gallery.drop_off(ctx, But::Message, f);
            }
        }
        // egui only passes on pasted text, and swallows the press on V of Ctrl+V. A V released without a known press or
        // pasted text is therefore an image being pasted, even if Ctrl was released first.
        #[cfg(not(target_os = "android"))]
        for e in ctx.input(|i| i.raw.events.clone()) {
            match e {
                egui::Event::Paste(_) | egui::Event::Key { key: egui::Key::V, pressed: true, .. } => self.v_known = true,
                egui::Event::Key { key: egui::Key::V, pressed: false, .. } => {
                    let known = std::mem::take(&mut self.v_known);
                    if !known && self.active.is_some() && self.page == Page::Chat {
                        self.gallery.paste(ctx);
                    }
                }
                _ => {}
            }
        }
        for o in std::mem::take(&mut self.gallery.orders) {
            match o {
                Directive::Connector(r, c) => self.hub.order(r, c),
                Directive::Link { conv, id, url, film } => self.hub.ask_link(&conv, &id, &url, film),
            }
        }
        if let Some(t) = self.gallery.notice.take() {
            self.notice = Some((t, 0.0));
        }
    }

    fn change_photo(&mut self, name: Option<String>) {
        let before = self.hub.base().setting(accounts::MY_PHOTO);
        if let Some(f) = self.signal_call(before).filter(|f| !f.is_empty()) {
            self.hub.medias().delete(&f);
        }
        let r = self.hub.base().set_setting(accounts::MY_PHOTO, name.as_deref().unwrap_or_default());
        self.signal_call(r);
        self.hub.order(Network::Lazarus, Command::MyPhoto(name));
    }

    /// Gives the draft from before the edit back to the input.
    fn finish_edit(&mut self) {
        if self.edited.take().is_some()
            && let Some(c) = &self.active
        {
            let b = self.hub.base().draft(c);
            self.draft = self.signal_call(b);
        }
    }

    fn keep_draft(&mut self) {
        if let Some(c) = self.active.as_ref().filter(|_| self.edited.is_none()) {
            let r = self.hub.base().keep_draft(c, &self.draft);
            self.signal_call(r);
        }
    }

    fn pick(&mut self, c: Option<ConvId>) {
        self.keep_draft();
        self.edited = None;
        // The microphone never stays open outside the screen where the recording is made.
        self.dictation = None;
        self.remove_piece();
        self.notice = None;
        self.page = Page::Chat;
        self.messages.clear();
        self.draft.clear();
        self.search_query.clear();
        (self.contact, self.profile, self.block_out, self.scroll_down) = (None, false, false, false);
        self.gallery.quit();
        self.gifs.quit();
        self.active = c;
        if let Some(c) = self.active.clone() {
            let (o, b) = (self.hub.open(&c), self.hub.base().draft(&c));
            self.signal_call(o);
            self.draft = self.signal_call(b);
            // On a phone, opening a conversation must not bring up the keyboard.
            self.focus_input = self.style_mobile != Some(true);
        }
        self.reload();
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let r = self.hub.poll();
        self.follow_links(&r.states);
        for (c, id) in r.medias_failed {
            self.gallery.failure(c, id);
        }
        let in_front = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        for m in &r.new_ones {
            if in_front && self.active.as_ref() == Some(&m.conv) && self.page == Page::Chat {
                let l = self.hub.read(&m.conv);
                self.signal_call(l);
            } else {
                self.announce(m);
            }
        }
        // Back on the open conversation: what arrived in the meantime is in sight.
        let in_sight = self.active.clone().filter(|_| in_front && self.page == Page::Chat);
        if let Some(c) = in_sight.filter(|c| self.persons.iter().flat_map(|p| &p.accounts).any(|x| x.key == *c && x.unread > 0)) {
            let l = self.hub.read(&c);
            self.signal_call(l);
            self.reload();
        }
        // Before the notice: changing conversation erases the one on screen.
        if r.open.is_some() {
            self.pick(r.open);
        }
        if let Some((res, t)) = r.notice.last() {
            self.notice = Some((format!("{}: {t}", res.name()), 0.0));
        }
        if let Some(t) = r.sync.last() {
            self.notice = Some((t.clone(), 0.0));
        }
        if r.change {
            self.reload();
        }
    }

    /// Notification of a message: who is writing, their photo, and the group if there is one.
    fn announce(&mut self, m: &Message) {
        let text = m.media.as_ref().filter(|_| m.text.is_empty()).map_or(m.text.as_str(), |k| k.kind.name());
        // An invitation ticket is unreadable.
        let text = invitation::extract(&m.text).map_or_else(|| text.to_string(), |(_, t)| t);
        // Read in the database: the lists on screen aren't up to date yet.
        let l = self.hub.base().persons();
        let l = self.signal_call(l);
        let who_is = l.iter().find(|p| p.a(&m.conv));
        let c = who_is.and_then(|p| p.accounts.iter().find(|c| c.key == m.conv));
        let title = c.map_or("", |c| c.title.as_str());
        let author = [m.author.as_str(), title, m.conv.network.name()].into_iter().find(|t| !t.is_empty()).unwrap_or_default();
        let (name, title, photo) = if c.is_some_and(|c| c.is_group) {
            let members = self.hub.base().members(&m.conv);
            let member = self.signal_call(members).remove(&m.author);
            if let Some((address, None)) = &member {
                self.gallery.plan_photo(&ConvId::new(m.conv.network, address.as_str()));
            }
            (author, format!("{author} · {title}"), member.and_then(|x| x.1))
        } else {
            let name = who_is.map(Person::name).filter(|n| !n.is_empty()).unwrap_or(author);
            // Failing that, the photo the same person has on another network.
            let photo = c.into_iter().chain(who_is.into_iter().flat_map(|p| &p.accounts)).find_map(|c| c.avatar.clone());
            if photo.is_none() {
                self.gallery.plan_photo(&m.conv);
            }
            (name, name.to_string(), photo)
        };
        let photo = photo.and_then(|f| self.hub.medias().read(&f).ok());
        notify::notifier(Notif { title, text, name: name.into(), photo, conv: m.conv.clone(), rings: false });
    }

    /// A tapped notification leads back to its conversation.
    fn follow_notifications(&mut self, ctx: &egui::Context) {
        let Some(c) = notify::touched() else { return };
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        if self.persons.iter().any(|p| p.a(&c)) && self.active.as_ref() != Some(&c) {
            self.pick(Some(c));
        }
        self.page = Page::Chat;
    }

    fn distort(&mut self, yes: bool) {
        self.phone.distort(yes);
        let r = self.hub.base().set_setting(call::DISTORT, if yes { "oui" } else { "" });
        self.signal_call(r);
    }

    /// Stores the finished calls in their conversation.
    fn follow_calls(&mut self) {
        let l: Vec<Exit> = self.calls.try_iter().collect();
        for s in l {
            match s {
                Exit::Trace { conv, id, mine, text, date, missing } => {
                    let r = self.hub.note_call(&ConvId::new(Network::Lazarus, conv), &id, mine, &text, date, missing);
                    self.signal_call(r);
                    self.reload();
                }
                Exit::Notice(t) => self.notice = Some((t.into(), 0.0)),
                _ => {}
            }
        }
    }

    fn act_on_call(&mut self, a: call::Action) {
        match a {
            call::Action::Reply => self.phone.reply(),
            call::Action::HangUp => self.phone.hang_up(),
            call::Action::Silent(yes) => self.phone.mute_mic(yes),
            call::Action::Distort(yes) => self.distort(yes),
            call::Action::Show(conv) => self.pick(Some(ConvId::new(Network::Lazarus, conv))),
        }
    }

    /// Appearance, text size and touch targets follow the system.
    fn follow_system(&mut self, ctx: &egui::Context, mobile: bool) {
        let t = ctx.input(|i| i.time);
        let mut redo = self.style_mobile != Some(mobile);
        if self.prefs_seen.is_none_or(|p| t - p > 2.0) {
            self.prefs_seen = Some(t);
            let p = sysprefs::current();
            // `LAZARUS_THEME` is used for trials: it goes before the setting.
            let choice = [None, Some(true), Some(false)][self.appearance].filter(|_| std::env::var_os("LAZARUS_THEME").is_none());
            redo |= theme::set_appearance(choice.unwrap_or(!p.dark.unwrap_or(true)), p.high_contrast);
            if clipboard::native() {
                ctx.set_zoom_factor(p.font_scale.clamp(0.8, 2.0));
            }
        }
        if redo {
            theme::restyle(ctx, mobile);
            ctx.options_mut(|o| o.input_options.max_click_duration = chat::LONG_PRESS);
            ctx.global_style_mut(|s| s.spacing.interact_size.y = if mobile { 44.0 } else { 28.0 });
            self.style_mobile = Some(mobile);
            ctx.request_repaint();
        }
    }

    /// Android: the system's “Paste” menu doesn't exist here. A long press in a field shows this badge.
    fn clipboard_text(&mut self, ctx: &egui::Context) {
        if !clipboard::native() {
            return;
        }
        let copies: Vec<String> = ctx.output(|o| {
            o.commands.iter().filter_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t.clone()) } else { None }).collect()
        });
        copies.iter().for_each(|t| clipboard::set(t));
        let t = ctx.input(|i| i.time);
        if keyboard::long_press()
            && let Some(id) = ctx.memory(|m| m.focused())
        {
            self.field = Some((id, t));
        }
        let Some((id, seen)) = self.field else { return };
        if t - seen > 4.0 {
            self.field = None;
            return;
        }
        let rep = egui::Area::new(egui::Id::new("coller"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, [-14.0, -72.0])
            .show(ctx, |ui| {
                let b = egui::Button::new(RichText::new("Paste").font(theme::bold(14.0)).color(theme::ON_FILL()));
                ui.add(b.fill(theme::ACCENT()).corner_radius(22).min_size(egui::vec2(110.0, 44.0)))
            })
            .inner;
        if rep.contains_pointer() && ctx.input(|i| i.pointer.any_pressed()) {
            self.to_paste = clipboard::get();
            ctx.memory_mut(|m| m.request_focus(id));
            self.field = None;
            ctx.request_repaint();
        }
    }

    fn list_panel(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Messages").font(theme::bold(24.0)));
        });
        ui.add_space(4.0);
        if let Some(a) = settings::banner(ui, &self.upgrade) {
            self.act_on_upgrade(ui.ctx(), a);
        }
        if let Some(a) = self.settings.devices.banner(ui, &self.hub) {
            self.act_on_devices(a);
        }
        // A filter without a conversation would lead to nothing.
        let mut networks = self.hub.networks();
        networks.retain(|r| self.persons.iter().flat_map(|p| &p.accounts).any(|c| c.key.network == *r));
        let sort = self.filter.sort;
        let choice = list::display(ui, &mut self.filter, &networks, &self.persons, self.active.as_ref(), &mut self.gallery);
        if self.filter.sort != sort {
            let r = self.hub.base().set_setting(list::SORT, self.filter.sort.key());
            self.signal_call(r);
        }
        if choice.is_some() {
            self.pick(choice);
        }
    }

    fn toggle(&mut self, p: Page) {
        self.page = if self.page == p { Page::Chat } else { p };
    }

    fn act_on_upgrade(&mut self, ctx: &egui::Context, a: settings::Action) {
        match a {
            settings::Action::Devices(a) => self.act_on_devices(a),
            settings::Action::Theme(i) => {
                theme::set_theme(i);
                let r = self.hub.base().set_setting(settings::THEME, theme::themes()[i].key);
                self.signal_call(r);
                // Redoes the styles at the next image.
                self.style_mobile = None;
                ctx.request_repaint();
            }
            settings::Action::Appearance(i) => {
                self.appearance = i;
                let r = self.hub.base().set_setting(settings::APPEARANCE, settings::APPEARANCES[i].0);
                self.signal_call(r);
                self.prefs_seen = None;
                ctx.request_repaint();
            }
            settings::Action::Verify => self.upgrade.verify(ctx, true),
            settings::Action::Installer => self.upgrade.installer(ctx),
            settings::Action::Reboot => self.upgrade.reboot(ctx),
            settings::Action::Distort(yes) => self.distort(yes),
            settings::Action::Auto(yes) => {
                let r = self.hub.base().set_setting(settings::AUTO_UPGRADE, if yes { "" } else { "non" });
                self.signal_call(r);
            }
        }
    }

    /// Networks and themes of the active extensions. `changed`: one whose module has just been replaced.
    fn apply_extensions(&mut self, changed: Option<&str>) {
        network::apply(&self.extensions, &mut self.hub, &self.dir, &self.rt, changed);
        let l: Vec<_> = self.extensions.themes().map(|t| (t.name.clone(), t.name.clone(), t.surface, t.accent)).collect();
        theme::set_extra(&l);
        self.style_mobile = None;
    }

    fn act_on_extensions(&mut self, ctx: &egui::Context, a: extensions::Action) {
        let (b, e, page) = (self.hub.base(), &mut self.extensions, &mut self.page_extensions);
        let (mut changed, mut gone) = (None, None);
        let r = match a {
            extensions::Action::Feature(f, on) => {
                if f == Feature::Calls {
                    self.ring.store(on, Relaxed);
                    if !on {
                        self.phone.hang_up();
                    }
                }
                e.set_feature(b, f, on)
            }
            extensions::Action::Switch(id, on) => e.set_active(b, &id, on),
            extensions::Action::Remove(id) => {
                gone = e.all().iter().find(|u| u.id == id).and_then(|u| u.network());
                e.remove(b, &id)
            }
            extensions::Action::Choose => {
                page.candidate = None;
                page.choose(ctx);
                return;
            }
            extensions::Action::Link => return page.download(ctx),
            extensions::Action::Cancel => {
                page.candidate = None;
                return;
            }
            extensions::Action::Accounts => {
                self.page = Page::Accounts;
                return;
            }
            extensions::Action::Install => match page.candidate.take() {
                Some(Ok(c)) => {
                    changed = Some(c.id());
                    e.install(b, c)
                }
                _ => return,
            },
        };
        self.signal_call(r);
        self.apply_extensions(changed.as_deref());
        if let Some(r) = gone {
            let r = network::forget(self.hub.base(), &self.dir, r);
            self.signal_call(r);
        }
        // The open conversation may belong to a network that has just gone.
        if self.active.as_ref().is_some_and(|c| !self.hub.networks().contains(&c.network)) {
            self.pick(None);
        }
        self.will_leave = Default::default();
        self.reload();
        ctx.request_repaint();
    }

    /// What the extensions make of the draft. Computed at each change, not at each image.
    fn prepare_sending(&mut self) {
        if self.will_leave.0 != self.draft {
            self.will_leave = (self.draft.clone(), self.extensions.on_send(self.draft.trim()));
        }
    }

    fn follow_extensions(&mut self) {
        self.page_extensions.poll(&self.extensions);
        let r = self.extensions.failures(self.hub.base());
        let l = self.signal_call(r);
        if !l.is_empty() {
            self.notice = Some((format!("{} isn't working properly: extension switched off.", l.join(", ")), 0.0));
        }
    }

    fn act_on_devices(&mut self, a: devices::Action) {
        match a {
            devices::Action::Search(by_whatsapp) => self.hub.search_devices(by_whatsapp),
            devices::Action::Cancel => self.hub.cancel_search(),
            devices::Action::Reply(code) => self.hub.answer_request(code.as_deref()),
            devices::Action::Read(t) => {
                let ok = self.hub.read_request(&t);
                self.settings.devices.was_read(ok);
            }
            devices::Action::Adopt => {
                let r = self.hub.adopt_account();
                self.signal_call(r);
                self.account_closed(Network::Lazarus);
            }
            devices::Action::Forget(id) => {
                let r = self.hub.forget_device(&id);
                self.signal_call(r);
                self.reload();
            }
        }
    }

    /// The conversations of this network have just been erased.
    fn account_closed(&mut self, r: Network) {
        if r == Network::Lazarus {
            self.phone.hang_up();
            // These lines would go into conversations that no longer exist.
            self.calls.try_iter().for_each(drop);
            let x = self.hub.base().set_setting(accounts::MY_PHOTO, "");
            self.signal_call(x);
        }
        if self.active.as_ref().is_some_and(|c| c.network == r) {
            self.active = None;
            self.edited = None;
            self.draft.clear();
            self.messages.clear();
        }
        self.reload();
    }

    fn auto_upgrade(&self) -> bool {
        self.hub.base().setting(settings::AUTO_UPGRADE).ok().flatten().as_deref() != Some("non")
    }

    fn page_panel(&mut self, ui: &mut egui::Ui, mobile: bool) {
        match self.page {
            Page::Chat => self.chat_panel(ui, mobile),
            Page::Accounts => self.accounts_panel(ui),
            Page::Extensions => {
                let a = column(ui, "Extensions", |ui| self.page_extensions.show(ui, &self.extensions));
                if let Some(a) = a {
                    self.act_on_extensions(ui.ctx(), a);
                }
            }
            Page::Settings => {
                let c = settings::Choice {
                    calls: self.extensions.has(Feature::Calls),
                    auto: self.auto_upgrade(),
                    appearance: self.appearance,
                    distort: self.phone.distorted(),
                };
                let a = column(ui, "Settings", |ui| self.settings.display(ui, &self.hub, &self.upgrade, c));
                if let Some(a) = a {
                    self.act_on_upgrade(ui.ctx(), a);
                }
            }
        }
    }

    fn accounts_panel(&mut self, ui: &mut egui::Ui) {
        let action = column(ui, "Accounts", |ui| self.accounts.display(ui, &self.hub, &mut self.gallery));
        match action {
            Some(accounts::Action::Cancel(r)) => self.hub.cancel_connection(r),
            Some(accounts::Action::TakeOver(r)) => {
                let x = self.hub.take_over(r);
                self.signal_call(x);
                self.reload();
            }
            Some(accounts::Action::LinkHere(r)) => {
                let x = self.hub.link_here(r);
                self.signal_call(x);
                self.account_closed(r);
            }
            Some(accounts::Action::Order(r, c)) => self.hub.order(r, c),
            Some(accounts::Action::Disconnect(r)) => {
                let x = self.hub.disconnect(r);
                self.signal_call(x);
                self.account_closed(r);
            }
            Some(accounts::Action::Invite(n)) => {
                let r = self.hub.invite_number(&n);
                self.accounts.invite(r);
            }
            Some(accounts::Action::RemovePhoto) => self.change_photo(None),
            None => {}
        }
    }

    /// To the right of the list, as long as no conversation is open.
    fn welcome(&mut self, ui: &mut egui::Ui) {
        let empty = self.persons.is_empty();
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() / 2.0 - 110.0).max(0.0));
            let (r, _) = ui.allocate_exact_size(egui::vec2(88.0, 88.0), egui::Sense::hover());
            ui.painter().circle_filled(r.center(), 44.0, theme::accent_wash());
            pictograms::draw(ui.painter(), Pictogram::Messages, r.center(), 40.0, theme::ACCENT());
            ui.add_space(10.0);
            ui.label(
                RichText::new(if empty { "It all starts with an account" } else { "Your messages, in one place" }).font(theme::bold(19.0)),
            );
            let t = if empty { "Link a messaging app to see its conversations here." } else { "Choose a conversation from the list." };
            ui.label(RichText::new(t).color(theme::MUTED()));
            ui.add_space(10.0);
            if empty && theme::button(ui, "Link an account", theme::Role::Primary, theme::ACCENT(), false) {
                self.page = Page::Accounts;
            }
        });
    }

    /// The four pages: on the left on PC, at the bottom on a phone.
    fn navigation(&mut self, ui: &mut egui::Ui, mobile: bool) {
        let unread = self.persons.iter().map(Person::unread).sum();
        let wide = if mobile { ui.available_width() / PAGES.len() as f32 } else { ui.available_width() };
        ui.spacing_mut().item_spacing = egui::vec2(0.0, 6.0);
        let mut entries = |ui: &mut egui::Ui| {
            for (p, x, name) in PAGES {
                let n = if p == Page::Chat { unread } else { 0 };
                if pictograms::entry(ui, x, name, self.page == p, n, egui::vec2(wide, if mobile { 56.0 } else { 58.0 })) {
                    self.page = p;
                }
            }
        };
        if mobile { ui.horizontal(entries).inner } else { entries(ui) }
    }

    fn chat_panel(&mut self, ui: &mut egui::Ui, mobile: bool) {
        let opened = self.active.as_ref().and_then(|a| {
            let p = self.persons.iter().find(|p| p.a(a))?;
            Some((p.accounts.iter().find(|c| c.key == *a)?.clone(), p.clone()))
        });
        let Some((c, who_is)) = opened else {
            self.welcome(ui);
            return;
        };
        let mut a = chat::Actions::default();
        // The Lazarus keys are here: a guest device can't call.
        let reachable = self.extensions.has(Feature::Calls)
            && c.key.network.encrypted()
            && !c.is_group
            && !self.hub.is_guest()
            && self.contact.as_ref().is_some_and(|k| k.state == ContactState::Accepted);
        let call = reachable.then(|| self.phone.view().is_none());
        chat::header(
            ui,
            chat::Header { c: &c, contact: self.contact.as_ref(), profile: self.profile, call, mobile },
            &mut a,
            &mut self.gallery,
        );
        chat::tabs(ui, &c, &who_is, &mut a);
        ui.separator();
        if self.profile {
            let f = profile::Profile {
                c: &c,
                contact: self.contact.as_ref(),
                who_is: &who_is,
                attendees: &self.attendees,
                all: &self.persons,
                search_query: &mut self.search_query,
                block_out: &mut self.block_out,
            };
            profile::display(ui, f, &mut a, &mut self.gallery);
        } else {
            self.prepare_sending();
            let mic = self.phone.view().is_none();
            let prompt = self.contact.as_ref().is_some_and(|k| k.state == ContactState::Prompt);
            egui::Panel::bottom("input").frame(egui::Frame::new().inner_margin(Margin::symmetric(0, 8))).show_separator_line(false).show(
                ui,
                |ui| {
                    if prompt {
                        return chat::prompt(ui, &c.title, &mut a);
                    }
                    let r = chat::typed_input(
                        ui,
                        chat::TypedInput {
                            draft: &mut self.draft,
                            piece: self.piece.as_ref(),
                            edited: self.edited.is_some(),
                            network: c.key.network,
                            mobile,
                            gifs: &mut self.gifs,
                            dictation: self.dictation.as_ref().map(|d| &d.0),
                            mic,
                            with_gifs: self.extensions.has(Feature::Gifs),
                            with_voice_notes: self.extensions.has(Feature::Voice),
                            will_leave: self.will_leave.1.as_deref(),
                        },
                        &mut a,
                        &mut self.gallery,
                    );
                    if let Some(v) = emoji::to_keep() {
                        let r = self.hub.base().set_setting("emojis", &v);
                        self.signal_call(r);
                    }
                    if let Some(k) = self.gifs.to_keep.take() {
                        let r = self.hub.base().set_setting(gifs::KEY, &k);
                        self.signal_call(r);
                    }
                    if std::mem::take(&mut self.focus_input) {
                        r.request_focus();
                    }
                    if r.lost_focus() {
                        self.keep_draft();
                    }
                },
            );
            let v = chat::View {
                c: &c,
                notes: &self.notes,
                invitations: &self.invitations,
                previews: &self.previews,
                members: &self.members,
                displayed: &self.displayed,
                links: self.extensions.has(Feature::Links),
                mobile,
                scroll_down: std::mem::take(&mut self.scroll_down),
            };
            chat::messages(ui, &v, &self.messages, &mut a, &mut self.gallery);
        }

        self.scroll_down |= a.scroll_down;
        if let Some(g) = a.dictate {
            self.dictate(ui.ctx(), g);
        }
        if a.place_call {
            self.phone.place_call(&c.key.id);
        }
        if a.details {
            (self.profile, self.block_out) = (!self.profile, false);
            if self.profile {
                for x in &who_is.accounts {
                    self.hub.order(x.key.network, Command::LoadParticipants { conv: x.key.id.clone() });
                }
                self.reload();
            }
        }
        if let Some(x) = a.go_there {
            self.pick(Some(x));
            return;
        }
        if let Some(x) = a.attach {
            let r = self.hub.base().group_with(&c.key, &x);
            self.signal_call(r);
            self.search_query.clear();
            self.reload();
        }
        if let Some(t) = a.invite {
            let r = self.hub.accept_invitation(&c.key, &t);
            if !self.signal_call(r) {
                self.page = Page::Accounts;
                self.notice = Some(("Create your Lazarus account, then come back to accept the invitation.".into(), 0.0));
            }
            self.reload();
        }
        if let Some(x) = a.separate {
            let r = self.hub.base().separate(&x);
            self.signal_call(r);
            self.reload();
        }
        if let Some(v) = a.verified {
            let r = self.hub.verify_contact(&c.key.id, v);
            self.signal_call(r);
            self.reload();
        }
        if a.accept {
            self.hub.order(c.key.network, Command::AcceptContact { conv: c.key.id.clone() });
        }
        if a.block_out {
            self.phone.forget(&c.key.id);
            self.hub.order(c.key.network, Command::BlockContact { conv: c.key.id.clone() });
            self.pick(None);
            return;
        }
        if a.withdraw {
            self.remove_piece();
        }
        if a.cancel {
            self.finish_edit();
            self.focus_input = true;
        }
        if let Some((id, emoji)) = a.react_to {
            let r = self.hub.react_to(&c.key, &id, &emoji);
            self.signal_call(r);
            self.reload();
        }
        let mut quit = false;
        if let Some(m) = a.delete.and_then(|id| self.messages.iter().find(|m| m.id == id)) {
            if self.edited.as_ref() == Some(&m.id) {
                quit = true;
            }
            let r = self.hub.delete(m);
            self.signal_call(r);
            self.reload();
        }
        if quit {
            self.finish_edit();
        }
        if let Some(m) = a.edit.and_then(|id| self.messages.iter().find(|m| m.id == id)).cloned() {
            self.keep_draft();
            self.remove_piece();
            self.edited = Some(m.id);
            self.draft = m.text;
            self.focus_input = true;
        }
        if a.send && self.edited.is_some() {
            // The last letter may have been typed during this image.
            self.prepare_sending();
            let text = self.will_leave.1.clone().unwrap_or_else(|| self.draft.trim().to_string());
            if let Some(id) = self.edited.clone().filter(|_| !text.is_empty()) {
                if self.messages.iter().any(|m| m.id == id && m.text != text) {
                    self.hub.order(c.key.network, Command::Edit { conv: c.key.id.clone(), id, text });
                }
                self.finish_edit();
                self.focus_input = true;
            }
        } else if a.send && (self.piece.is_some() || !self.draft.trim().is_empty()) {
            self.prepare_sending();
            let text = self.will_leave.1.as_deref().unwrap_or(&self.draft);
            let r = self.hub.send_media(&c.key, text, self.piece.clone());
            let ok = r.is_ok();
            self.signal_call(r);
            if ok {
                self.piece = None;
                self.draft.clear();
                self.keep_draft();
                self.scroll_down = true;
            }
            self.focus_input = true;
            self.reload();
        }
        if let Some(id) = a.send_again {
            let r = self.hub.send_again(&c.key, &id);
            self.signal_call(r);
            self.scroll_down = true;
            self.reload();
        }
        if self.scroll_down {
            // The message sent only shows at the next image.
            ui.ctx().request_repaint();
        }
        if a.back_button {
            if std::mem::take(&mut self.profile) {
                return;
            }
            self.pick(None);
        }
    }

    fn banner(&mut self, ctx: &egui::Context) {
        let t = ctx.input(|i| i.time);
        let Some((text, end)) = &mut self.notice else { return };
        if *end == 0.0 {
            *end = t + 6.0;
        }
        if t > *end {
            self.notice = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Area::new(egui::Id::new("avis")).order(egui::Order::Foreground).anchor(egui::Align2::CENTER_BOTTOM, [0.0, -72.0]).show(
            ctx,
            |ui| {
                theme::card_ex(ui, theme::CARD(), egui::Stroke::new(1.0, theme::WARN()), 4, Margin::same(12), |ui| {
                    ui.set_max_width(360.0);
                    ui.label(text.as_str());
                });
            },
        );
    }
}

/// Page without a list next to it: a centred column, its title, and a single scroll area.
fn column<R>(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::ScrollArea::vertical()
        .id_salt(title)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let (everything, wide) = (ui.available_width(), ui.available_width().min(760.0));
            let coin = ui.cursor().min + egui::vec2(((everything - wide) / 2.0).floor(), 0.0);
            let r = egui::Rect::from_min_size(coin, egui::vec2(wide, ui.available_height()));
            let here = egui::UiBuilder::new().max_rect(r).layout(egui::Layout::top_down(egui::Align::Min));
            ui.scope_builder(here, |ui| {
                ui.label(RichText::new(title).font(theme::bold(26.0)));
                ui.add_space(8.0);
                let x = add(ui);
                ui.add_space(12.0);
                x
            })
            .inner
        })
        .inner
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if let Some(t) = self.to_paste.take() {
            raw.events.push(egui::Event::Paste(t));
        }
        keyboard::before(ctx, &mut raw.events);
        if let Some(m) = insets::current_px() {
            if self.margins.0 != m {
                self.margins = (m, ctx.input(|i| i.time));
            }
            let k = ctx.pixels_per_point().max(0.5);
            raw.safe_area_insets =
                Some(egui::SafeAreaInsets(egui::epaint::MarginF32 { top: m[0] / k, right: m[1] / k, bottom: m[2] / k, left: m[3] / k }));
        }
    }

    fn on_exit(&mut self) {
        self.keep_draft();
        if self.phone.view().is_some() {
            self.phone.hang_up();
            self.follow_calls();
            // Time for the goodbye to leave.
            std::thread::sleep(Duration::from_millis(400));
        }
    }

    /// Also when the window is minimised, where the system allows it.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll(ctx);
        self.follow_notifications(ctx);
        self.follow_calls();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.follow_images(&ctx);
        self.follow_dictation(&ctx);
        self.follow_extensions();
        if self.upgrade.to_check() && self.auto_upgrade() {
            self.upgrade.verify(&ctx, false);
        }
        let t = ctx.input(|i| i.time);
        if t - self.margins.1 < 0.6 {
            ctx.request_repaint(); // keyboard moving
        }
        ctx.request_repaint_after(Duration::from_secs(if insets::current_px().is_some() { 1 } else { 5 }));
        let screen = ctx.content_rect();
        let mobile = screen.width() < MOBILE;
        self.follow_system(&ctx, mobile);
        fonts::follow_up(&ctx);
        if ctx.input(|i| i.key_pressed(egui::Key::BrowserBack) || i.key_pressed(egui::Key::Escape))
            && !chat::close_menu(&ctx)
            && !emoji::close(&ctx)
            && !self.gifs.close(&ctx)
        {
            if self.gallery.enlarged() {
                self.gallery.close();
            } else if self.dictation.take().is_some() {
                // Recording abandoned.
            } else if self.edited.is_some() && self.page == Page::Chat {
                self.finish_edit();
            } else if self.page != Page::Chat {
                self.page = Page::Chat;
            } else if self.profile {
                self.profile = false;
            } else if mobile && self.active.is_some() {
                self.pick(None);
            }
        }
        // Ctrl+F: search; Ctrl+,: accounts.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("search")));
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)) {
            self.toggle(Page::Accounts);
        }
        // System margins (notch, navigation bar, keyboard).
        let view = ctx.viewport_rect();
        let margin = Margin {
            left: 12i8.saturating_add((screen.left() - view.left()).clamp(0.0, 100.0) as i8),
            right: 12i8.saturating_add((view.right() - screen.right()).clamp(0.0, 100.0) as i8),
            top: 10i8.saturating_add((screen.top() - view.top()).clamp(0.0, 100.0) as i8),
            bottom: 4,
        };
        let bottom = (view.bottom() - screen.bottom()).max(0.0);
        if bottom > 0.0 {
            // The keyboard exceeds what `Margin` (i8) can express: an empty panel takes its place.
            egui::Panel::bottom("bas").exact_size(bottom).show_separator_line(false).show(ui, |_| {});
        }
        let mut margin = margin;
        if let Some(v) = self.phone.view() {
            // Time passing, and a connection getting worse.
            ctx.request_repaint_after(Duration::from_millis(500));
            let name = contact(&self.names, &v.conv).0;
            let frame_box = egui::Frame::new().fill(theme::CARD()).inner_margin(Margin { bottom: 10, ..margin });
            let distort = self.phone.distorted();
            let a = egui::Panel::top("appel").frame(frame_box).show(ui, |ui| call::bar(ui, &v, &name, distort, mobile)).inner;
            margin.top = 10;
            if let Some(a) = a {
                self.act_on_call(a);
            }
        }
        let frame_box = egui::Frame::new().fill(theme::CARBON()).inner_margin(margin);
        if mobile {
            // An open conversation takes the whole screen.
            if self.page != Page::Chat || self.active.is_none() {
                let m = Margin { top: 4, bottom: 2, left: 0, right: 0 };
                let f = egui::Frame::new().fill(theme::PANEL()).inner_margin(m);
                egui::Panel::bottom("navigation").frame(f).show_separator_line(false).show(ui, |ui| self.navigation(ui, true));
            }
            egui::CentralPanel::default().frame(frame_box).show(ui, |ui| match self.page {
                Page::Chat if self.active.is_none() => self.list_panel(ui),
                _ => self.page_panel(ui, true),
            });
        } else {
            let m = Margin { left: margin.left - 10, right: 2, top: margin.top + 4, bottom: 8 };
            let f = egui::Frame::new().fill(theme::CARBON()).inner_margin(m);
            egui::Panel::left("navigation").exact_size(84.0).resizable(false).frame(f).show_separator_line(false).show(ui, |ui| {
                self.navigation(ui, false);
            });
            margin.left = 14;
            if self.page != Page::Chat {
                egui::CentralPanel::default().frame(frame_box).show(ui, |ui| self.page_panel(ui, false));
            } else {
                egui::Panel::left("liste")
                    .default_size(330.0)
                    .size_range(260.0..=460.0)
                    .frame(egui::Frame::new().fill(theme::PANEL()).inner_margin(margin))
                    .show(ui, |ui| self.list_panel(ui));
                egui::CentralPanel::default().frame(frame_box).show(ui, |ui| self.page_panel(ui, false));
            }
        }
        self.gallery.enlargement(&ctx, mobile);
        self.banner(&ctx);
        self.clipboard_text(&ctx);
        keyboard::after(&ctx);
    }
}
