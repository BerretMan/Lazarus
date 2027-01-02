//! Linked accounts: connection, QR, codes, disconnection.
use super::gallery::But;
use super::gallery::Gallery;
use super::theme::{self, Role};
use super::{icon, qr};
use crate::keyboard;
use eframe::egui::{self, RichText};
use lazarus_core::connector::{Command, ConnectionState, Prompt};
use lazarus_core::hub::Hub;
use lazarus_core::model::Network;
use std::collections::HashMap;

/// Setting: name of the file of my Lazarus profile photo.
pub const MY_PHOTO: &str = "ma_photo";

#[derive(Default)]
pub struct Accounts {
    inputs: HashMap<Network, String>,
    /// Last question shown.
    question: Option<(Network, String)>,
    ticket_received: String,
    /// Number of the person to invite, and why it was refused.
    number: String,
    refusal: &'static str,
    /// My name and my number, according to WhatsApp.
    identity: Option<(String, String)>,
    photo: Option<String>,
    /// The Lazarus account is held by another of my devices.
    invite: bool,
    /// Moment of the last copy, to confirm it on the button.
    copy: Option<f64>,
    /// Network whose disconnection is still to be confirmed.
    confirm: Option<Network>,
}

pub enum Action {
    Order(Network, Command),
    Disconnect(Network),
    /// Give up a connection already started.
    Cancel(Network),
    /// Use the account linked on another of my devices.
    TakeOver(Network),
    /// Open a session of our own here, instead of going through the other device.
    LinkHere(Network),
    RemovePhoto,
    Invite(String),
}

fn risk_of(r: Network) -> Option<&'static str> {
    match r {
        Network::WhatsApp | Network::Instagram => Some(
            "Lazarus isn't an official client. This network can suspend your account if it notices. It is safer to start with a secondary account.",
        ),
        Network::GoogleMessages => Some(if cfg!(target_os = "android") {
            "Lazarus isn't an official client: Google can close this link. It goes through Google Messages, which must be installed on this phone. The connection to your Google account is kept encrypted by the phone."
        } else {
            "Lazarus isn't an official client: Google can close this link. SMS are sent by the phone, which must stay on and connected. The connection to your Google account is kept in the system keyring."
        }),
        _ => None,
    }
}

/// What a card needs to know about a network.
struct State<'a> {
    r: Network,
    state: ConnectionState,
    ticket: Option<&'a str>,
    /// Goes through another of my devices.
    relayed: bool,
    /// Other device where this network is linked, while it isn't here.
    elsewhere: Option<&'a str>,
}

impl Accounts {
    pub fn display(&mut self, ui: &mut egui::Ui, hub: &Hub, g: &mut Gallery) -> Option<Action> {
        let mut action = None;
        self.photo = hub.base().setting(MY_PHOTO).ok().flatten().filter(|f| !f.is_empty());
        self.invite = hub.is_guest();
        self.identity = hub.identity().map(|(n, t)| (n.to_string(), t.to_string()));
        if hub.networks().iter().all(|r| hub.state(*r) == ConnectionState::Absent) {
            theme::block(ui, |ui| {
                theme::title(ui, "Welcome to Lazarus");
                stages(
                    ui,
                    "Link a messaging app below: its conversations show up here\nDo the same for each one: everything ends up in a single list\nOn a second device, open Settings then Devices: your accounts follow",
                );
            });
        }
        for r in hub.networks() {
            let e = State { r, state: hub.state(r), ticket: hub.ticket(), relayed: hub.relayed(r), elsewhere: hub.available_elsewhere(r) };
            if let Some(a) = theme::block(ui, |ui| self.card_fill(ui, e, g)) {
                action = Some(a);
            }
        }
        action
    }

    fn card_fill(&mut self, ui: &mut egui::Ui, e: State, g: &mut Gallery) -> Option<Action> {
        let (r, k) = (e.r, theme::ACCENT());
        // Nothing is linked yet: giving up destroys nothing, hence no confirmation.
        let started = matches!(
            e.state,
            ConnectionState::Awaits(_) | ConnectionState::Elsewhere { .. } | ConnectionState::Qr { .. } | ConnectionState::Code { .. }
        );
        let (resume, tone) = match &e.state {
            ConnectionState::Absent if r.encrypted() => ("End-to-end encrypted. All it takes is a name.".into(), theme::MUTED()),
            ConnectionState::Absent => ("Not linked yet".into(), theme::MUTED()),
            ConnectionState::InProgress => ("Connecting…".into(), theme::MUTED()),
            ConnectionState::Connected { account } => (format!("Linked: {account}"), theme::OK()),
            ConnectionState::Offline(_) => ("Offline, retrying automatically".into(), theme::WARN()),
            ConnectionState::Error(_) => ("Needs linking again".into(), theme::NOW()),
            _ => ("One more step".into(), theme::ACCENT()),
        };
        let button = match &e.state {
            ConnectionState::Absent | ConnectionState::Error(_) => {
                Some((if r.encrypted() { "Create my account" } else { "Link" }, Role::Primary))
            }
            _ if started => Some(("Cancel", Role::Normal)),
            _ => Some(("Disconnect…", Role::Normal)),
        };
        let mut key_press = false;
        ui.horizontal(|ui| {
            let (z, _) = ui.allocate_exact_size(egui::vec2(42.0, 42.0), egui::Sense::hover());
            icon::draw(ui.painter(), z.center(), 42.0, r);
            ui.add_space(4.0);
            let wide = (ui.available_width() - 168.0).max(90.0);
            ui.allocate_ui_with_layout(egui::vec2(wide, 42.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(wide);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new(r.name()).font(theme::bold(17.0)).color(if r.encrypted() {
                    theme::SEAL_COLOR()
                } else {
                    theme::TEXT()
                }));
                ui.add(egui::Label::new(RichText::new(resume).font(theme::regular(13.5)).color(tone)).wrap());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some((t, role)) = button.filter(|_| self.confirm != Some(r)) {
                    key_press = theme::button(ui, t, role, k, false);
                }
            });
        });
        if key_press {
            if started {
                self.inputs.remove(&r);
                return Some(Action::Cancel(r));
            }
            if matches!(e.state, ConnectionState::Absent | ConnectionState::Error(_)) {
                return Some(Action::Order(r, Command::Connect));
            }
            self.confirm = Some(r);
        }
        if self.confirm == Some(r) {
            return self.confirmation(ui, r);
        }
        if let Some(a) = self.stage(ui, r, &e.state) {
            return Some(a);
        }
        match &e.state {
            ConnectionState::Absent | ConnectionState::Error(_) => {
                if let Some(name) = e.elsewhere {
                    ui.add_space(6.0);
                    note(ui, &format!("This account is linked on “{name}”. You can use it here without typing anything."));
                    if theme::button(ui, "Use it here", Role::Normal, k, false) {
                        return Some(Action::TakeOver(r));
                    }
                }
                if let Some(t) = risk_of(r) {
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new(t).font(theme::regular(12.5)).color(theme::MUTED())).wrap());
                }
            }
            ConnectionState::Connected { .. } | ConnectionState::Offline(_) if e.relayed && !r.encrypted() => {
                ui.add_space(6.0);
                note(
                    ui,
                    "This account comes from another of your devices. Your messages go through it: they leave when Lazarus is open there.",
                );
                if theme::button(ui, "Link this device too", Role::Normal, k, false) {
                    return Some(Action::LinkHere(r));
                }
            }
            ConnectionState::Connected { .. } => {
                if let Some(t) = e.ticket.filter(|_| r.encrypted()) {
                    ui.add_space(8.0);
                    return self.contacts(ui, t, g);
                }
            }
            _ => {}
        }
        None
    }

    fn confirmation(&mut self, ui: &mut egui::Ui, r: Network) -> Option<Action> {
        ui.add_space(6.0);
        ui.label("Disconnect this account and erase its conversations from this device?");
        ui.horizontal(|ui| {
            if theme::button(ui, "Cancel", Role::Normal, theme::ACCENT(), false) {
                self.confirm = None;
            }
            theme::button(ui, "Disconnect", Role::Destructive, theme::ACCENT(), false).then(|| {
                self.confirm = None;
                self.inputs.remove(&r);
                Action::Disconnect(r)
            })
        })
        .inner
    }

    /// What is left to do to link this network.
    fn stage(&mut self, ui: &mut egui::Ui, r: Network, state: &ConnectionState) -> Option<Action> {
        let k = theme::ACCENT();
        if !matches!(state, ConnectionState::Absent | ConnectionState::InProgress | ConnectionState::Connected { .. }) {
            ui.add_space(8.0);
        }
        match state {
            ConnectionState::Qr { content, help, other } => {
                let instructions = |ui: &mut egui::Ui| {
                    stages(ui, help);
                    ui.add_space(8.0);
                    !other.is_empty() && theme::button(ui, other, Role::Normal, k, false)
                };
                let wide = ui.available_width();
                // Side by side when there is room: people read the steps while looking at the code.
                let other_way = if wide > 520.0 {
                    ui.horizontal_top(|ui| {
                        qr::draw(ui, content, 290.0);
                        ui.add_space(14.0);
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width());
                            instructions(ui)
                        })
                        .inner
                    })
                    .inner
                } else {
                    qr::draw(ui, content, wide.min(260.0));
                    ui.add_space(8.0);
                    instructions(ui)
                };
                return other_way.then_some(Action::Order(r, Command::OtherWay));
            }
            ConnectionState::Code { code, help } => {
                if code.is_ascii() {
                    // Grouped by four and large: it is copied from one screen to another.
                    let readable = code.as_bytes().chunks(4).map(String::from_utf8_lossy).collect::<Vec<_>>().join(" ");
                    ui.add(egui::Label::new(RichText::new(readable).font(theme::bold(30.0)).color(theme::TEXT())).selectable(true));
                    let t = ui.input(|i| i.time);
                    let copy = self.copy.is_some_and(|c| t - c < 2.0);
                    if theme::button(ui, if copy { "Code copied" } else { "Copy the code" }, Role::Normal, k, false) {
                        ui.ctx().copy_text(code.clone());
                        self.copy = Some(t);
                        ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
                    }
                } else {
                    // Emoji to find on the phone.
                    let cut = egui::text::TextWrapping::default();
                    super::emoji::text(ui.ctx(), code, theme::bold(48.0), theme::TEXT(), cut).display(ui, false);
                }
                ui.add_space(6.0);
                stages(ui, help);
            }
            ConnectionState::Awaits(d) => {
                ui.label(RichText::new(&d.title).font(theme::bold(15.0)));
                if !d.trouble.is_empty() {
                    ui.label(RichText::new(&d.trouble).color(theme::WARN()));
                }
                if d.browser {
                    note(ui, "The network's sign-in page opens. Lazarus doesn't see your password.");
                    if theme::button(ui, "Sign in", Role::Primary, k, false) {
                        return Some(Action::Order(r, Command::ByBrowser));
                    }
                    ui.add_space(4.0);
                    // The other way is long: it only shows to whoever looks for it.
                    let title = RichText::new("Another way").font(theme::regular(14.0));
                    return egui::CollapsingHeader::new(title).id_salt(r).show(ui, |ui| self.question(ui, r, d)).body_returned.flatten();
                }
                return self.question(ui, r, d);
            }
            ConnectionState::Elsewhere { help } => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Waiting for you to sign in…");
                });
                note(ui, help);
            }
            ConnectionState::Offline(t) => note(ui, t),
            ConnectionState::Error(t) => {
                ui.add(egui::Label::new(RichText::new(t).color(theme::NOW())).wrap());
            }
            ConnectionState::Absent | ConnectionState::InProgress | ConnectionState::Connected { .. } => {}
        }
        None
    }

    fn question(&mut self, ui: &mut egui::Ui, r: Network, d: &Prompt) -> Option<Action> {
        note(ui, &d.help);
        let s = self.inputs.entry(r).or_default();
        let rep = ui.add(egui::TextEdit::singleline(s).password(d.secret).desired_width(320.0).margin(egui::vec2(12.0, 10.0)));
        let kind = match d {
            _ if d.secret => keyboard::Purpose::Secret,
            _ if d.title.contains("umber") => keyboard::Purpose::Number,
            _ => keyboard::Purpose::Line,
        };
        keyboard::follow_up(&rep, s, kind);
        // A new question takes the keyboard, only once.
        if self.question.as_ref() != Some(&(r, d.title.clone())) {
            self.question = Some((r, d.title.clone()));
            // Lazarus only asks for a name: WhatsApp's will do, it is left to confirm.
            if let Some((name, _)) = self.identity.as_ref().filter(|_| r.encrypted() && s.is_empty() && d.title == "Your name") {
                s.clone_from(name);
            }
            rep.request_focus();
        }
        let entry = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let role = if d.browser { Role::Normal } else { Role::Primary };
        let valid = theme::button_ex(ui, "Confirm", role, theme::ACCENT(), false, !s.trim().is_empty()) || entry;
        (valid && !s.trim().is_empty()).then(|| Action::Order(r, Command::Reply(std::mem::take(s).trim().to_string())))
    }
}

/// One step per line, numbered if there are several.
fn stages(ui: &mut egui::Ui, t: &str) {
    if !t.contains('\n') {
        return note(ui, t);
    }
    for (i, l) in t.lines().enumerate() {
        ui.horizontal_top(|ui| {
            let (z, _) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::hover());
            ui.painter().circle_filled(z.center(), 12.0, theme::accent_wash());
            ui.painter().text(z.center(), egui::Align2::CENTER_CENTER, (i + 1).to_string(), theme::bold(12.5), theme::ACCENT());
            ui.vertical(|ui| {
                ui.add_space(2.0);
                ui.add(egui::Label::new(l).wrap());
            });
        });
    }
}

/// My Lazarus photo. Returns `true` to remove it.
fn my_photo(ui: &mut egui::Ui, photo: Option<&str>, g: &mut Gallery) -> bool {
    let mut withdraw = false;
    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.horizontal(|ui| {
            if let Some(f) = photo {
                g.disc(ui, f, 56.0);
            }
            let t = if photo.is_some() { "Change my photo" } else { "Add my photo" };
            if theme::button(ui, t, Role::Normal, theme::ACCENT(), false) {
                g.pick(ui.ctx(), But::ProfileInfo);
            }
            withdraw = photo.is_some() && theme::button(ui, "Remove", Role::Normal, theme::ACCENT(), false);
        });
        note(ui, "Only the contacts you accepted will see your photo. The relay can't read it.");
        ui.add_space(8.0);
    });
    withdraw
}

impl Accounts {
    /// Adding someone: by their number, or by exchanging tickets.
    fn contacts(&mut self, ui: &mut egui::Ui, ticket: &str, g: &mut Gallery) -> Option<Action> {
        // Guest device: the photo is changed on the one that has the account.
        if !self.invite && my_photo(ui, self.photo.as_deref(), g) {
            return Some(Action::RemovePhoto);
        }
        let k = theme::ACCENT();
        ui.add_space(8.0);
        ui.label(RichText::new("Add a contact").font(theme::bold(15.0)));
        match &self.identity {
            None => note(ui, "Link WhatsApp below: your number will be recognised, and you will be able to add someone with theirs."),
            Some((_, mine_one)) => {
                note(ui, &format!("Your number, taken from WhatsApp: +{mine_one}"));
                let rep = ui.add(
                    egui::TextEdit::singleline(&mut self.number)
                        .hint_text("Phone number")
                        .desired_width(320.0)
                        .margin(egui::vec2(10.0, 8.0)),
                );
                keyboard::follow_up(&rep, &self.number, keyboard::Purpose::Number);
                if rep.changed() {
                    self.refusal = "";
                }
                let entry = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                note(
                    ui,
                    "The person gets an invitation in WhatsApp. They are added here as soon as they accept it from their own Lazarus.",
                );
                if !self.refusal.is_empty() {
                    ui.label(RichText::new(self.refusal).color(theme::WARN()));
                }
                let ok = !self.number.trim().is_empty();
                if (theme::button_ex(ui, "Invite", Role::Primary, k, false, ok) || entry) && ok {
                    return Some(Action::Invite(self.number.trim().to_string()));
                }
            }
        }
        ui.add_space(12.0);
        let title = RichText::new("Without WhatsApp: exchange a ticket").font(theme::regular(14.0));
        egui::CollapsingHeader::new(title).show(ui, |ui| self.tickets(ui, ticket)).body_returned.flatten()
    }

    /// Answer to `Action::Invite`.
    pub fn invite(&mut self, r: Result<(), &'static str>) {
        match r {
            Ok(()) => self.number.clear(),
            Err(t) => self.refusal = t,
        }
    }

    fn tickets(&mut self, ui: &mut egui::Ui, ticket: &str) -> Option<Action> {
        let k = theme::ACCENT();
        ui.label(RichText::new("My ticket").font(theme::bold(15.0)));
        note(ui, "Anyone who has it can write to you. Show it, or send it to the person in a safe way.");
        qr::draw(ui, ticket, ui.available_width().min(240.0));
        let t = ui.input(|i| i.time);
        let copy = self.copy.is_some_and(|c| t - c < 2.0);
        if theme::button(ui, if copy { "Ticket copied" } else { "Copy my ticket" }, Role::Normal, k, false) {
            ui.ctx().copy_text(ticket.to_owned());
            self.copy = Some(t);
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Their ticket").font(theme::bold(15.0)));
        note(ui, "Paste here the ticket the person gave you.");
        let rep = ui.add(
            egui::TextEdit::singleline(&mut self.ticket_received)
                .hint_text("lazarus1:…")
                .desired_width(320.0)
                .margin(egui::vec2(10.0, 8.0)),
        );
        keyboard::follow_up(&rep, &self.ticket_received, keyboard::Purpose::Line);
        // Checked while typing: the button only comes alive on a plausible ticket.
        let ok = self.ticket_received.trim().starts_with("lazarus1:");
        if !ok && !self.ticket_received.trim().is_empty() {
            ui.label(RichText::new("A ticket starts with “lazarus1:”.").color(theme::WARN()));
        }
        let added = theme::button_ex(ui, "Add the contact", Role::Primary, k, false, ok) && ok;
        ui.add_space(8.0);
        added.then(|| Action::Order(Network::Lazarus, Command::AddContact(std::mem::take(&mut self.ticket_received), None)))
    }
}

fn note(ui: &mut egui::Ui, t: &str) {
    if !t.is_empty() {
        ui.label(RichText::new(t).color(theme::MUTED()));
    }
}
