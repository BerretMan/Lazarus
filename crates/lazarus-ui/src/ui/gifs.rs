//! “GIF” button of the input and its grid. The chosen GIF is attached to the message: nothing leaves without “Send”.
use super::{emoji, motion, theme};
use crate::decoding::{self, Piece};
use crate::keyboard;
use eframe::egui::{
    self, Color32, Id, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2,
};
use lazarus_core::gifs::{self, Error, Gif, Klipy};
use std::collections::HashMap;
use std::sync::{Arc, mpsc};
use tokio::task::AbortHandle;

/// Setting: KLIPY key typed by the user.
pub const KEY: &str = "klipy";
/// Wait after the last key press: a new key is only entitled to 100 requests per hour.
const TYPING: f64 = 0.6;
const SIDE: u32 = 200;
/// Thumbnails kept in video memory beyond those on screen.
const THUMBS: usize = 36;

type Frames = Vec<(TextureHandle, f32)>;

struct Thumb {
    /// `None`: on its way. Empty: unreadable.
    frames: Option<Frames>,
    view: f64,
}

enum Got {
    Page(u64, Result<(Vec<Gif>, bool), Error>),
    Thumb(String, Frames),
    Picked(u64, Result<Piece, String>),
}

#[derive(PartialEq)]
enum State {
    Idle,
    Searching,
    Failure(String),
}

pub struct Gifs {
    rt: tokio::runtime::Handle,
    client: Option<Klipy>,
    is_open: bool,
    /// Last pass shown: if the conversation was left in the meantime, we start closed again.
    seen: u64,
    mobile: bool,
    button: Option<Rect>,
    aim: bool,
    key: String,
    refused_one: bool,
    text: String,
    /// Search on screen; `None`: none yet.
    searching: Option<String>,
    typing: f64,
    page: u32,
    rest_part: bool,
    list: Vec<Gif>,
    state: State,
    top: bool,
    thumbs: HashMap<String, Thumb>,
    /// Chosen GIF, being downloaded.
    picked: Option<String>,
    /// Changes at each search or conversation: the answers of the previous ones are ignored.
    turn: u64,
    task_list: Vec<AbortHandle>,
    places: Arc<tokio::sync::Semaphore>,
    tx: mpsc::Sender<Got>,
    rx: mpsc::Receiver<Got>,
    /// Accepted key, to be stored by the app.
    pub to_keep: Option<String>,
}

fn client(key: &str) -> Option<Klipy> {
    #[cfg(debug_assertions)]
    if let Ok(site) = std::env::var("LAZARUS_KLIPY") {
        return Klipy::attempt(key, &site).ok();
    }
    Klipy::new(key).ok()
}

impl Gifs {
    /// `key`: the one the user stored; it goes before the program's.
    pub fn new(rt: tokio::runtime::Handle, key: Option<String>) -> Self {
        let (tx, rx) = mpsc::channel();
        let key = key.and_then(|c| gifs::clean_up(&c)).or_else(gifs::provided_key);
        Self {
            rt,
            client: key.and_then(|c| client(&c)),
            is_open: false,
            seen: 0,
            mobile: false,
            button: None,
            aim: false,
            key: String::new(),
            refused_one: false,
            text: String::new(),
            searching: None,
            typing: 0.0,
            page: 1,
            rest_part: false,
            list: vec![],
            state: State::Idle,
            top: false,
            thumbs: HashMap::new(),
            picked: None,
            turn: 0,
            task_list: vec![],
            places: Arc::new(tokio::sync::Semaphore::new(6)),
            tx,
            rx,
            to_keep: None,
        }
    }

    /// To be called once per image. Returns the chosen GIF, once downloaded.
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<Result<Piece, String>> {
        let t = ctx.input(|i| i.time);
        let mut piece = None;
        for r in self.rx.try_iter() {
            match r {
                Got::Page(n, _) | Got::Picked(n, _) if n != self.turn => {}
                Got::Page(_, Ok((l, rest_part))) => {
                    self.list.extend(l);
                    (self.rest_part, self.state, self.refused_one) = (rest_part, State::Idle, false);
                    if !self.key.is_empty() {
                        self.to_keep = Some(std::mem::take(&mut self.key));
                    }
                }
                Got::Page(_, Err(Error::Key)) => {
                    (self.client, self.searching, self.state) = (None, None, State::Idle);
                    (self.refused_one, self.aim) = (true, !self.mobile);
                }
                Got::Page(_, Err(Error::Other(e))) => self.state = State::Failure(e),
                Got::Thumb(u, frames) => {
                    if let Some(v) = self.thumbs.get_mut(&u) {
                        v.frames = Some(frames);
                    }
                }
                Got::Picked(_, r) => {
                    (self.picked, self.is_open) = (None, false);
                    piece = Some(r);
                }
            }
        }
        if self.thumbs.len() > THUMBS {
            self.thumbs.retain(|_, v| v.frames.is_none() || t - v.view < 2.0);
        }
        piece
    }

    /// Another conversation opens: a GIF still on its way must not land there.
    pub fn quit(&mut self) {
        self.is_open = false;
        if self.picked.take().is_some() {
            self.turn += 1;
        }
    }

    /// Escape and Back. False if the grid wasn't open.
    pub fn close(&mut self, ctx: &egui::Context) -> bool {
        let is_open = self.is_open;
        self.quit();
        if is_open && !self.mobile {
            emoji::aim(ctx);
        }
        is_open
    }

    fn ask_for(&mut self, ctx: &egui::Context, page: u32) {
        let Some(k) = self.client.clone() else { return };
        if page == 1 {
            self.task_list.drain(..).for_each(|t| t.abort());
            self.list.clear();
            self.thumbs.clear();
            self.searching = Some(self.text.trim().to_string());
            (self.rest_part, self.top, self.picked) = (false, true, None);
            self.turn += 1;
        }
        (self.page, self.state) = (page, State::Searching);
        let (q, n, tx, ctx) = (self.searching.clone().unwrap_or_default(), self.turn, self.tx.clone(), ctx.clone());
        let t = self.rt.spawn(async move {
            let _ = tx.send(Got::Page(n, k.search(&q, page).await));
            ctx.request_repaint();
        });
        self.task_list.push(t.abort_handle());
    }

    fn pick(&mut self, ctx: &egui::Context, g: &Gif) {
        let Some(k) = self.client.clone() else { return };
        self.picked = Some(g.url.clone());
        let (url, n, tx, ctx) = (g.url.clone(), self.turn, self.tx.clone(), ctx.clone());
        self.rt.spawn(async move {
            let r = match k.load(&url, gifs::MAX_GIF).await {
                Ok(o) => {
                    let p = tokio::task::spawn_blocking(move || decoding::prepare(&o, None)).await;
                    p.unwrap_or_else(|_| Err("This GIF can't be read.".into()))
                }
                Err(Error::Other(e)) => Err(e),
                Err(Error::Key) => Err("This GIF is no longer available.".into()),
            };
            let _ = tx.send(Got::Picked(n, r));
            ctx.request_repaint();
        });
    }

    fn load(&mut self, ctx: &egui::Context, url: &str) {
        let Some(k) = self.client.clone() else { return };
        let t = ctx.input(|i| i.time);
        self.thumbs.insert(url.into(), Thumb { frames: None, view: t });
        let (url, places, tx, ctx) = (url.to_string(), self.places.clone(), self.tx.clone(), ctx.clone());
        let task = self.rt.spawn(async move {
            let _place = places.acquire_owned().await;
            let mut frames = vec![];
            if let Ok(o) = k.load(&url, gifs::MAX_THUMB).await {
                let c = ctx.clone();
                let r = tokio::task::spawn_blocking(move || {
                    let v = decoding::decoder(&o, SIDE, !motion::reduced()).ok()?;
                    let frames = v.images.into_iter().map(|(i, d)| {
                        let p = egui::ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], &i);
                        (c.load_texture("gif", p, egui::TextureOptions::LINEAR), d)
                    });
                    Some(frames.collect::<Frames>())
                });
                frames = r.await.ok().flatten().unwrap_or_default();
            }
            let _ = tx.send(Got::Thumb(url, frames));
            ctx.request_repaint();
        });
        self.task_list.push(task.abort_handle());
    }

    /// “GIF” button, in the input line.
    pub fn button(&mut self, ui: &mut Ui, size: Vec2, mobile: bool) {
        let (r, rep) = ui.allocate_exact_size(size, Sense::click());
        self.is_open &= self.seen + 2 >= ui.ctx().cumulative_pass_nr();
        let name = if self.is_open { "Close the GIFs" } else { "Send a GIF" };
        rep.widget_info(|| WidgetInfo::selected(WidgetType::Button, ui.is_enabled(), self.is_open, name));
        let p = ui.painter();
        if rep.hovered() || self.is_open {
            p.rect_filled(r, theme::RADIUS, if self.is_open { theme::accent_wash() } else { theme::CARD_HOVER() });
        }
        if rep.has_focus() {
            p.rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), StrokeKind::Inside);
        }
        let c = if self.is_open || rep.hovered() { theme::ACCENT() } else { theme::MUTED() };
        p.rect_stroke(Rect::from_center_size(r.center(), vec2(30.0, 21.0)), 5.0, Stroke::new(1.8, c), StrokeKind::Middle);
        p.text(r.center(), egui::Align2::CENTER_CENTER, "GIF", theme::bold(12.0), c);
        self.button = Some(r);
        if rep.clicked() {
            if self.is_open {
                self.close(ui.ctx());
            } else {
                emoji::close(ui.ctx());
                (self.is_open, self.mobile, self.aim) = (true, mobile, !mobile);
                self.seen = ui.ctx().cumulative_pass_nr();
                if mobile {
                    emoji::leave_field(ui.ctx());
                }
            }
        }
        rep.on_hover_text(name);
    }

    /// To be called under the input line: bubble above the button, or panel in the keyboard's place on a phone.
    pub fn panel_fill(&mut self, ui: &mut Ui, mobile: bool) {
        if !self.is_open {
            return;
        }
        self.seen = ui.ctx().cumulative_pass_nr();
        let screen = ui.ctx().content_rect();
        if mobile {
            if emoji::busy(ui.ctx()) {
                self.quit();
                return;
            }
            ui.add_space(6.0);
            self.content(ui, (screen.height() * 0.5 - 110.0).clamp(96.0, 380.0));
        } else if let Some(b) = self.button {
            let h = (b.top() - screen.top() - 110.0).clamp(80.0, 360.0);
            let area = egui::Area::new(Id::new("gifs"))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::RIGHT_BOTTOM)
                .fixed_pos(pos2((b.center().x + 60.0).min(screen.right() - 8.0), b.top() - 8.0))
                .show(ui.ctx(), |ui| {
                    theme::card_ex(ui, theme::WINDOW(), Stroke::new(1.0, theme::LINE()), 12, egui::Margin::same(10), |ui| {
                        ui.set_width(372.0);
                        self.content(ui, h);
                    });
                });
            let outside = |p: egui::Pos2| !area.response.rect.contains(p) && !b.contains(p);
            if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(outside)) {
                self.quit();
            }
        }
    }

    fn content(&mut self, ui: &mut Ui, top: f32) {
        if self.client.is_none() {
            return self.ask_key(ui);
        }
        let t = ui.input(|i| i.time);
        let h = if self.mobile { 44.0 } else { 36.0 };
        let margin = vec2(10.0, if self.mobile { 12.0 } else { 9.0 });
        // Text imposed as it is by KLIPY on those who use its service.
        let field = egui::TextEdit::singleline(&mut self.text).id(Id::new("gif-search")).hint_text("Search KLIPY").margin(margin);
        let rep = ui.add_sized([ui.available_width(), h], field);
        keyboard::follow_up(&rep, &self.text, keyboard::Purpose::Line);
        rep.widget_info(|| WidgetInfo::labeled(WidgetType::TextEdit, true, "Search for a GIF"));
        if self.aim && !ui.is_sizing_pass() {
            rep.request_focus();
            self.aim = false;
        }
        if rep.changed() {
            self.typing = t;
        }
        if self.searching.as_deref() != Some(self.text.trim()) {
            let valid = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let remainder = self.typing + TYPING - t;
            if self.searching.is_none() || valid || remainder <= 0.0 {
                self.ask_for(ui.ctx(), 1);
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(remainder));
            }
        }
        ui.add_space(4.0);
        let mut area =
            egui::ScrollArea::vertical().id_salt("gif-grid").max_height(top).min_scrolled_height(top).auto_shrink([false, false]);
        if std::mem::take(&mut self.top) {
            area = area.vertical_scroll_offset(0.0);
        }
        area.show(ui, |ui| {
            self.grid(ui);
            let said = |ui: &mut Ui, t: &str| ui.vertical_centered(|ui| ui.label(RichText::new(t).color(theme::MUTED())));
            match &self.state {
                State::Searching => {
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| ui.add(egui::Spinner::new().color(theme::MUTED())));
                }
                State::Failure(e) => {
                    ui.add_space(12.0);
                    said(ui, e);
                    if ui.vertical_centered(|ui| ui.button("Try again").clicked()).inner {
                        self.ask_for(ui.ctx(), self.page);
                    }
                }
                State::Idle if self.list.is_empty() => {
                    ui.add_space(12.0);
                    said(ui, "No GIF found. Try another word.");
                }
                State::Idle if self.rest_part => {
                    ui.add_space(6.0);
                    if ui.vertical_centered(|ui| ui.button("Show more GIFs").clicked()).inner {
                        self.ask_for(ui.ctx(), self.page + 1);
                    }
                }
                State::Idle => {}
            }
        });
    }

    /// Columns of equal width; each GIF goes under the shortest and keeps its proportions.
    fn grid(&mut self, ui: &mut Ui) {
        const GAP: f32 = 6.0;
        let wide = ui.available_width() - 10.0;
        let n = if wide > 520.0 { 3 } else { 2 };
        let l = (wide - GAP * (n - 1) as f32) / n as f32;
        let mut bottom = vec![0.0f32; n];
        let places: Vec<Rect> = self
            .list
            .iter()
            .map(|g| {
                let c = (0..n).fold(0, |a, b| if bottom[b] < bottom[a] { b } else { a });
                let h = l * (g.height as f32 / g.width as f32).clamp(0.4, 1.8);
                let r = Rect::from_min_size(pos2(c as f32 * (l + GAP), bottom[c]), vec2(l, h));
                bottom[c] += h + GAP;
                r
            })
            .collect();
        let (zone, _) = ui.allocate_exact_size(vec2(wide, bottom.iter().copied().fold(0.0, f32::max)), Sense::hover());
        let (view, t) = (ui.clip_rect(), ui.input(|i| i.time));
        let mut choice = None;
        for (i, r) in places.into_iter().enumerate() {
            let r = r.translate(zone.min.to_vec2());
            let rep = ui.interact(r, Id::new(("gif", self.turn, i)), Sense::click());
            if rep.gained_focus() {
                rep.scroll_to_me(None);
            }
            if !view.intersects(r) {
                continue;
            }
            let g = self.list[i].clone();
            let name = if g.title.is_empty() { "GIF" } else { &g.title };
            rep.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, name));
            ui.painter().rect_filled(r, theme::RADIUS, theme::PRESS());
            if !self.thumbs.contains_key(&g.thumb) {
                self.load(ui.ctx(), &g.thumb);
            }
            if let Some(v) = self.thumbs.get_mut(&g.thumb) {
                v.view = t;
                match &v.frames {
                    Some(l) if l.is_empty() => {
                        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "Unreadable", theme::regular(12.0), theme::MUTED());
                    }
                    Some(l) => image(ui, l, r, t),
                    None => {}
                }
            }
            if self.picked.as_ref() == Some(&g.url) {
                ui.painter().rect_filled(r, theme::RADIUS, Color32::from_black_alpha(150));
                egui::Spinner::new().color(Color32::WHITE).paint_at(ui, Rect::from_center_size(r.center(), Vec2::splat(26.0)));
            } else if rep.has_focus() || rep.hovered() {
                ui.painter().rect_stroke(r, theme::RADIUS, Stroke::new(3.0, theme::ACCENT()), StrokeKind::Inside);
            }
            if rep.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && self.picked.is_none() {
                choice = Some(g);
            }
        }
        if let Some(g) = choice {
            self.pick(ui.ctx(), &g);
        }
    }

    fn ask_key(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Turn on GIFs").font(theme::bold(16.0)));
        let grey = |ui: &mut Ui, t: &str| ui.add(egui::Label::new(RichText::new(t).color(theme::MUTED())).wrap());
        grey(ui, "GIFs come from KLIPY, which asks for a free key. Create it on its website, under “API Keys”, then paste it here.");
        ui.hyperlink_to("Create a key on partner.klipy.com", gifs::PARTNER);
        ui.add_space(4.0);
        let field = egui::TextEdit::singleline(&mut self.key).id(Id::new("klipy-key")).hint_text("KLIPY key").password(true);
        let rep = ui.add(field.desired_width(f32::INFINITY).margin(vec2(10.0, if self.mobile { 12.0 } else { 9.0 })));
        keyboard::follow_up(&rep, &self.key, keyboard::Purpose::Secret);
        if self.aim && !ui.is_sizing_pass() {
            rep.request_focus();
            self.aim = false;
        }
        if rep.changed() {
            self.refused_one = false;
        }
        if self.refused_one {
            ui.colored_label(theme::NOW(), "KLIPY doesn't recognise this key. Check that all of it was copied.");
        }
        let entry = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let good_one = gifs::clean_up(&self.key);
        if (theme::button_ex(ui, "Turn on", theme::Role::Primary, theme::ACCENT(), false, good_one.is_some()) || entry)
            && let Some(c) = good_one
        {
            self.client = client(&c);
            (self.key, self.searching, self.aim) = (c, None, !self.mobile);
        }
        grey(ui, "KLIPY gets the words you search for and your IP address, never your messages.");
    }
}

fn image(ui: &Ui, l: &[(TextureHandle, f32)], r: Rect, t: f64) {
    let total: f32 = l.iter().map(|x| x.1).sum();
    let mut remainder = if l.len() > 1 { (t % f64::from(total.max(0.01))) as f32 } else { 0.0 };
    let mut i = 0;
    while i + 1 < l.len() && remainder >= l[i].1 {
        remainder -= l[i].1;
        i += 1;
    }
    if l.len() > 1 {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f32((l[i].1 - remainder).max(0.005)));
    }
    // Fills the cell without distortion: what sticks out is cropped.
    let (s, v) = (l[i].0.size_vec2(), r.size());
    let k = (v.x / s.x).max(v.y / s.y);
    let uv = Rect::from_center_size(pos2(0.5, 0.5), vec2(v.x / (s.x * k), v.y / (s.y * k)));
    egui::Image::new(&l[i].0).uv(uv).corner_radius(theme::RADIUS).paint_at(ui, r);
}
