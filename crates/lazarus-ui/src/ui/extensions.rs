//! "Extensions" page: add a module, switch a feature off, and the guide to write one.
use super::markdown::Document;
use super::pictograms::{self, Pictogram};
use super::theme::{self, Role};
use crate::keyboard;
use eframe::egui::{self, Margin, RichText, Stroke, vec2};
use lazarus_core::extensions::{self, Candidate, Extensions, Feature, Manifest};
use lazarus_core::upgrade::REPOSITORY;
use std::path::PathBuf;
use std::sync::mpsc;

pub enum Action {
    Feature(Feature, bool),
    Switch(String, bool),
    Remove(String),
    Choose,
    /// Download from the address typed.
    Link,
    /// The candidate on screen.
    Install,
    Cancel,
    /// Show the page where the new network is connected.
    Accounts,
}

type Loaded = Result<Vec<u8>, String>;

pub struct Page {
    /// Read, waiting for an agreement; or why it is refused.
    pub candidate: Option<Result<Candidate, String>>,
    guide: Document,
    /// 0: the extensions; 1: the guide.
    tab: usize,
    link: String,
    downloading: bool,
    /// Removal waiting to be confirmed: it also erases an account.
    removing: Option<String>,
    rt: tokio::runtime::Handle,
    tx: mpsc::Sender<Loaded>,
    rx: mpsc::Receiver<Loaded>,
}

fn describe(f: Feature) -> (&'static str, &'static str) {
    match f {
        Feature::Gifs => ("GIFs", "Search for a GIF and send it."),
        Feature::Voice => ("Voice messages", "Record a message. The ones you receive can always be played."),
        Feature::Calls => ("Calls", "Call your Lazarus contacts. When off, calls no longer ring here: the caller gets no answer."),
        Feature::Links => ("Link previews", "Show the picture and title of the page."),
    }
}

fn grey(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).color(theme::MUTED())).wrap());
}

fn origin(i: &Manifest) -> String {
    [("Version ", &i.version), ("by ", &i.author)]
        .iter()
        .filter(|x| !x.1.is_empty())
        .map(|(a, b)| format!("{a}{b}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What it will be able to do, and what it won't.
fn permissions(i: &Manifest) -> (Vec<String>, String) {
    let mut l = vec![];
    if i.text {
        l.push("Read and change the text of your messages, including encrypted conversations.".to_string());
    }
    if let Some(n) = &i.network {
        let mut h = n.hosts.clone();
        if n.asks_server {
            h.push("the server you choose".into());
        }
        l.push(format!("Add the network {}, and exchange data with: {}.", n.name, h.join(", ")));
        l.push(format!("See what you write and receive on {}, and the password or code you give it.", n.name));
    }
    if !i.themes.is_empty() {
        l.push(format!("Add themes: {}.", i.themes.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", ")));
    }
    if l.is_empty() {
        l.push("Nothing: it declares no feature.".into());
    }
    let never = match (&i.network, i.text) {
        (None, _) => "It can't reach the Internet, your files or your accounts.",
        (Some(_), false) => "It can't reach your files, your other accounts or other servers.",
        // Each part runs in its own instance.
        (Some(_), true) => {
            "It can't reach your files, your other accounts or other servers. The part that reads your messages has no access to the Internet."
        }
    };
    (l, never.into())
}

impl Page {
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        let (tx, rx) = mpsc::channel();
        let guide = Document::read(include_str!("../../../../extensions/README.md"), &format!("{REPOSITORY}/tree/main/extensions/"));
        Self { candidate: None, guide, tab: 0, link: String::new(), downloading: false, removing: None, rt, tx, rx }
    }

    /// Opens the system's file picker, on its own thread.
    pub fn choose(&self, ctx: &egui::Context) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            if let Some(r) = crate::files::extension() {
                let _ = tx.send(r);
                ctx.request_repaint();
            }
        });
    }

    /// File dropped on the window.
    pub fn drop_file(&mut self, ctx: &egui::Context, p: PathBuf) {
        // Back to the list, where the candidate is shown.
        (self.tab, self.candidate) = (0, None);
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(extensions::read_module(&p));
            ctx.request_repaint();
        });
    }

    pub fn download(&mut self, ctx: &egui::Context) {
        if std::mem::replace(&mut self.downloading, true) {
            return;
        }
        self.candidate = None;
        let (tx, ctx, link) = (self.tx.clone(), ctx.clone(), self.link.clone());
        self.rt.spawn(async move {
            let _ = tx.send(extensions::download(&link).await);
            ctx.request_repaint();
        });
    }

    pub fn poll(&mut self, e: &Extensions) {
        if let Some(r) = self.rx.try_iter().last() {
            if std::mem::take(&mut self.downloading) && r.is_ok() {
                self.link.clear();
            }
            self.candidate = Some(r.and_then(|m| e.read(m)));
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, e: &Extensions) -> Option<Action> {
        theme::segments(ui, &mut self.tab, &["My extensions", "Guide"], theme::ACCENT());
        ui.add_space(10.0);
        if self.tab == 1 {
            self.guide.display(ui);
            ui.add_space(24.0);
            return None;
        }
        let mut action = theme::block(ui, |ui| match &self.candidate {
            Some(Ok(c)) => agree(ui, c),
            _ => self.add(ui),
        });
        theme::block(ui, |ui| {
            theme::title(ui, "Installed extensions");
            for u in e.all() {
                ui.push_id(&u.id, |ui| {
                    if let Some(a) = self.installed(ui, u) {
                        action = Some(a);
                    }
                });
                ui.add_space(6.0);
            }
        });
        theme::block(ui, |ui| {
            theme::title(ui, "Lazarus features");
            grey(ui, "Switch off what you don't use.");
            ui.add_space(6.0);
            for f in Feature::ALL {
                let (name, detail) = describe(f);
                let mut on = e.has(f);
                if theme::setting(ui, &mut on, name, Some(detail), theme::ACCENT()) {
                    action = Some(Action::Feature(f, on));
                }
            }
        });
        action
    }

    fn installed(&mut self, ui: &mut egui::Ui, u: &extensions::Installed) -> Option<Action> {
        let mut action = None;
        let mut on = u.active;
        let from = if u.bundled { "Comes with Lazarus".to_string() } else { origin(&u.info) };
        let detail = format!("{}\n{from}", u.info.description);
        if theme::setting(ui, &mut on, &u.info.name, Some(&detail), theme::ACCENT()) {
            action = Some(Action::Switch(u.id.clone(), on));
        }
        let connect = u.active && u.info.network.is_some();
        if self.removing.as_ref() == Some(&u.id) {
            let t = if u.info.network.is_some() {
                "Remove this extension, and erase its account and conversations from this device?"
            } else {
                "Remove this extension?"
            };
            ui.add(egui::Label::new(t).wrap());
            ui.horizontal(|ui| {
                if theme::button(ui, "Cancel", Role::Normal, theme::ACCENT(), false) {
                    self.removing = None;
                }
                if theme::button(ui, "Remove", Role::Destructive, theme::ACCENT(), false) {
                    self.removing = None;
                    action = Some(Action::Remove(u.id.clone()));
                }
            });
        } else if connect || !u.bundled {
            ui.horizontal(|ui| {
                if connect && theme::button(ui, "Connect an account", Role::Normal, theme::ACCENT(), false) {
                    action = Some(Action::Accounts);
                }
                if !u.bundled && theme::button(ui, "Remove…", Role::Normal, theme::ACCENT(), false) {
                    self.removing = Some(u.id.clone());
                }
            });
        }
        action
    }

    fn add(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        theme::title(ui, "Add an extension");
        // Android has no window to drop a file on.
        let drop = !cfg!(target_os = "android");
        if drop {
            let over = ui.input(|i| !i.raw.hovered_files.is_empty());
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 96.0), egui::Sense::hover());
            let k = if over { theme::ACCENT() } else { theme::MUTED() };
            let p = ui.painter();
            p.rect_filled(r, theme::RADIUS, if over { theme::accent_wash() } else { theme::CARBON() });
            let b = r.shrink(1.0);
            let edge = [b.left_top(), b.right_top(), b.right_bottom(), b.left_bottom(), b.left_top()];
            p.extend(egui::Shape::dashed_line(&edge, Stroke::new(1.5, k), 7.0, 5.0));
            pictograms::draw(p, Pictogram::DropOff, r.center() - vec2(0.0, 14.0), 26.0, k);
            p.text(
                r.center() + vec2(0.0, 20.0),
                egui::Align2::CENTER_CENTER,
                "Drop a .wasm file here",
                theme::regular(14.0),
                theme::TEXT(),
            );
            ui.add_space(4.0);
        }
        if theme::button(ui, "Choose a file…", if drop { Role::Normal } else { Role::Primary }, theme::ACCENT(), false) {
            action = Some(Action::Choose);
        }
        ui.add_space(8.0);
        grey(ui, "Or paste the link of a module, for example on GitHub:");
        ui.horizontal(|ui| {
            let field = egui::TextEdit::singleline(&mut self.link).hint_text("https://…/extension.wasm").margin(vec2(12.0, 9.0));
            let rep = ui.add(field.desired_width((ui.available_width() - 180.0).clamp(120.0, 460.0)));
            keyboard::follow_up(&rep, &self.link, keyboard::Purpose::Line);
            let enter = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let ready = !self.link.trim().is_empty() && !self.downloading;
            let name = if self.downloading { "Downloading…" } else { "Download" };
            if (theme::button_ex(ui, name, Role::Normal, theme::ACCENT(), false, ready) || enter) && ready {
                action = Some(Action::Link);
            }
        });
        if let Some(Err(t)) = &self.candidate {
            ui.add(egui::Label::new(RichText::new(t).color(theme::WARN())).wrap());
        }
        ui.add_space(4.0);
        grey(ui, "Lazarus always shows what an extension will be able to do before installing it. To write your own, open the guide.");
        action
    }
}

fn agree(ui: &mut egui::Ui, c: &Candidate) -> Option<Action> {
    let mut action = None;
    let t = match &c.replaces {
        Some(v) if v.is_empty() => format!("Replace {}?", c.info.name),
        Some(v) => format!("Replace {} {v}?", c.info.name),
        None => format!("Install {}?", c.info.name),
    };
    ui.add(egui::Label::new(RichText::new(t).font(theme::bold(18.0))).wrap());
    ui.add(egui::Label::new(&c.info.description).wrap());
    grey(ui, &origin(&c.info));
    ui.add_space(6.0);
    egui::Frame::new().fill(theme::CARBON()).corner_radius(theme::RADIUS).inner_margin(Margin::same(12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let (can, never) = permissions(&c.info);
        ui.label(RichText::new("It will be able to:").font(theme::bold(14.0)));
        for t in can {
            ui.add(egui::Label::new(format!("•  {t}")).wrap());
        }
        ui.add_space(4.0);
        grey(ui, &never);
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let go = if c.replaces.is_some() { "Replace" } else { "Install" };
        if theme::button(ui, go, Role::Primary, theme::ACCENT(), false) {
            action = Some(Action::Install);
        }
        if theme::button(ui, "Cancel", Role::Normal, theme::ACCENT(), false) {
            action = Some(Action::Cancel);
        }
    });
    action
}
