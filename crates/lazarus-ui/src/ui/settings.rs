//! “Settings” page: appearance, version, updates, credits.
use super::devices;
use super::theme::{self, Role};
use crate::upgrade::{State, Upgrade};
use eframe::egui::{self, Color32, Margin, RichText, TextureHandle, vec2};
use lazarus_core::hub::Hub;
use lazarus_core::upgrade::{REPOSITORY, VERSION, published};

/// Setting: “non” if the user doesn't want automatic updates.
pub const AUTO_UPGRADE: &str = "maj_auto";

const SIDE: usize = 128;
/// Name, role, address, portrait in RGBA.
const AUTHORS: [(&str, &str, &str, &[u8]); 2] = [
    ("Lucas", "Idea, design and testing", "https://github.com/BerretMan", include_bytes!("../../assets/avatar.rgba")),
    ("Claude", "AI assistant by Anthropic: development", "https://claude.ai", include_bytes!("../../assets/claude.rgba")),
];
const LIBRARIES: [(&str, &str); 8] = [
    ("libsignal", "https://github.com/signalapp/libsignal"),
    ("whatsapp-rust", "https://github.com/oxidezap/whatsapp-rust"),
    ("grammers", "https://codeberg.org/Lonami/grammers"),
    ("gmessages-proto", "https://github.com/louisrubet/gmessages-tui"),
    ("iroh", "https://github.com/n0-computer/iroh"),
    ("Opus", "https://opus-codec.org"),
    ("sonora", "https://github.com/dignifiedquire/sonora"),
    ("egui", "https://github.com/emilk/egui"),
];

/// Settings: name of the theme; `clair`, `sombre`, or empty to follow the system.
pub const THEME: &str = "theme";
pub const APPEARANCE: &str = "apparence";
pub const APPEARANCES: [(&str, &str); 3] = [("", "System"), ("clair", "Light"), ("sombre", "Dark")];

pub enum Action {
    Theme(usize),
    /// Rank in `APPEARANCES`.
    Appearance(usize),
    Devices(devices::Action),
    Verify,
    Installer,
    Reboot,
    Auto(bool),
    /// Distort my voice in calls.
    Distort(bool),
}

/// Current settings.
#[derive(Clone, Copy)]
pub struct Choice {
    /// The feature isn't switched off.
    pub calls: bool,
    /// Automatic updates.
    pub auto: bool,
    /// Rank in `APPEARANCES`.
    pub appearance: usize,
    /// Distort my voice in calls.
    pub distort: bool,
}

#[derive(Default)]
pub struct Settings {
    portraits: Vec<TextureHandle>,
    pub devices: devices::Devices,
    section: usize,
}

/// At the top of the list, only when the user has something to do.
pub fn banner(ui: &mut egui::Ui, m: &Upgrade) -> Option<Action> {
    let (t, b, a) = match m.state() {
        State::ReadyOne(v, _) => (format!("Lazarus {} is ready", v.name), "Restart", Action::Reboot),
        State::Available(v) => (format!("Lazarus {} is available", v.name), "Install", Action::Installer),
        _ => return None,
    };
    let click = theme::card(ui, Margin::same(10), |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(t).font(theme::bold(13.0)));
        theme::button(ui, b, Role::Primary, theme::ACCENT(), false)
    });
    ui.add_space(4.0);
    click.inner.then_some(a)
}

fn grey(ui: &mut egui::Ui, t: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(t).color(theme::MUTED())).wrap());
}

impl Settings {
    /// Shows the section where devices are linked.
    pub fn to_devices(&mut self) {
        self.section = 1;
    }

    pub fn display(&mut self, ui: &mut egui::Ui, hub: &Hub, m: &Upgrade, c: Choice) -> Option<Action> {
        theme::segments(ui, &mut self.section, &["Appearance", "Devices", "Calls", "About"], theme::ACCENT());
        ui.add_space(10.0);
        match self.section {
            0 => theme::block(ui, |ui| style(ui, c.appearance)),
            1 => theme::block(ui, |ui| self.devices.display(ui, hub).map(Action::Devices)),
            2 if c.calls => theme::block(ui, |ui| calls(ui, c.distort)),
            2 => {
                theme::block(ui, |ui| grey(ui, "Calls are off. Turn them back on in “Extensions”."));
                None
            }
            _ => {
                let a = theme::block(ui, |ui| upgrade_section(ui, m, c.auto));
                theme::block(ui, |ui| self.credits(ui));
                a
            }
        }
    }

    fn credits(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Credits").font(theme::bold(16.0)));
        ui.add_space(6.0);
        if self.portraits.is_empty() {
            self.portraits = AUTHORS
                .iter()
                .map(|(name, .., o)| {
                    let i = egui::ColorImage::from_rgba_unmultiplied([SIDE, SIDE], o);
                    ui.ctx().load_texture(*name, i, egui::TextureOptions::LINEAR)
                })
                .collect();
        }
        for ((name, role, url, _), t) in AUTHORS.iter().zip(&self.portraits) {
            ui.horizontal(|ui| {
                ui.add(egui::Image::new(t).fit_to_exact_size(vec2(48.0, 48.0)).corner_radius(24));
                ui.vertical(|ui| {
                    ui.label(RichText::new(*name).font(theme::bold(15.0)));
                    grey(ui, *role);
                    ui.hyperlink_to(url.trim_start_matches("https://"), url);
                });
            });
            ui.add_space(8.0);
        }
        grey(ui, "Lazarus builds on this free software, and much more:");
        ui.horizontal_wrapped(|ui| {
            for (name, url) in LIBRARIES {
                ui.hyperlink_to(name, url);
            }
        });
        ui.add_space(8.0);
        grey(
            ui,
            "Free software under the AGPL-3.0 licence, provided without warranty. Not affiliated with WhatsApp, Telegram, Instagram or Signal.",
        );
        ui.hyperlink_to("Source code", REPOSITORY);
    }
}

fn style(ui: &mut egui::Ui, appearance: usize) -> Option<Action> {
    let mut action = None;
    ui.label(RichText::new("Appearance").font(theme::bold(16.0)));
    ui.add_space(4.0);
    let mut a = appearance;
    theme::segments(ui, &mut a, &APPEARANCES.map(|a| a.1), theme::ACCENT());
    if a != appearance {
        action = Some(Action::Appearance(a));
    }
    ui.add_space(10.0);
    ui.label(RichText::new("Theme").font(theme::bold(13.0)));
    // As many samples per line as possible, all of the same width.
    let (l, gap) = (ui.available_width(), 10.0);
    let all = theme::themes().len();
    let place = (((l + gap) / (104.0 + gap)) as usize).clamp(2, all);
    // Full rows when the count works out.
    let n = (2..=place).rev().find(|n| all.is_multiple_of(*n)).unwrap_or(place);
    let wide = ((l - gap * (n - 1) as f32) / n as f32).floor().min(140.0);
    egui::Grid::new("themes").spacing(vec2(gap, 8.0)).min_col_width(0.0).show(ui, |ui| {
        for i in 0..all {
            if theme::sample(ui, i, vec2(wide, 96.0)) {
                action = Some(Action::Theme(i));
            }
            if (i + 1) % n == 0 {
                ui.end_row();
            }
        }
    });
    action
}

fn calls(ui: &mut egui::Ui, distort: bool) -> Option<Action> {
    ui.label(RichText::new("Calls").font(theme::bold(16.0)));
    ui.add_space(6.0);
    let mut yes = distort;
    let detail = "Your contacts hear an artificial voice. Your words, your accent and the way you talk stay recognisable. Can also be changed during a call.";
    let change = theme::setting(ui, &mut yes, "Distort my voice", Some(detail), theme::ACCENT());
    grey(ui, "A call connects the two devices directly: your contact can see your IP address.");
    change.then_some(Action::Distort(yes))
}

fn upgrade_section(ui: &mut egui::Ui, m: &Upgrade, auto: bool) -> Option<Action> {
    let mut action = None;
    ui.label(RichText::new(format!("Lazarus {VERSION}")).font(theme::bold(16.0)));
    ui.add_space(4.0);
    let state = m.state();
    let line = |ui: &mut egui::Ui, t: String, c: Color32| {
        ui.add(egui::Label::new(RichText::new(t).color(c)).wrap());
        ui.add_space(6.0);
    };
    let button = |ui: &mut egui::Ui, t: &str, r: Role| theme::button(ui, t, r, theme::ACCENT(), false);
    if !published() {
        line(ui, "Version built by hand: it doesn't update itself.".into(), theme::MUTED());
    }
    match &state {
        State::Idle => {}
        State::Searching => line(ui, "Checking…".into(), theme::MUTED()),
        State::AJour => line(ui, "Lazarus is up to date.".into(), theme::OK()),
        State::Available(v) => line(ui, format!("Version {} is available.", v.name), theme::TEXT()),
        State::Charge(v, a, t) => {
            let mo = |o: u64| o as f64 / 1e6;
            let part = t.filter(|t| *t > 0).map(|t| *a as f32 / t as f32);
            line(ui, format!("Downloading version {}: {:.0} MB", v.name, mo(*a)), theme::MUTED());
            ui.add(egui::ProgressBar::new(part.unwrap_or(0.0)).desired_height(6.0));
            ui.add_space(6.0);
        }
        State::ReadyOne(v, _) => {
            line(ui, format!("Version {} is installed. It will be used the next time Lazarus starts.", v.name), theme::TEXT())
        }
        State::Installer(v) => line(ui, format!("Android asks you to confirm version {}.", v.name), theme::TEXT()),
        State::Failure(e, _) => line(ui, e.clone(), theme::WARN()),
    }
    match state {
        State::Searching | State::Charge(..) => {}
        State::ReadyOne(..) => action = button(ui, "Restart", Role::Primary).then_some(Action::Reboot),
        State::Available(_) => action = button(ui, "Install", Role::Primary).then_some(Action::Installer),
        State::Installer(_) | State::Failure(_, Some(_)) => action = button(ui, "Try again", Role::Normal).then_some(Action::Installer),
        _ => action = button(ui, "Check for updates", Role::Normal).then_some(Action::Verify),
    }
    ui.add_space(10.0);
    let mut yes = auto;
    let detail = if cfg!(target_os = "android") {
        "At start, then every 6 hours, Lazarus asks GitHub whether there is a new version."
    } else {
        "At start, then every 6 hours, Lazarus looks for a new version on GitHub and installs it. It is used at the next start."
    };
    if theme::setting(ui, &mut yes, "Automatic updates", Some(detail), theme::ACCENT()) {
        action = Some(Action::Auto(yes));
    }
    action
}
