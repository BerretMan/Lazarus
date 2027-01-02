//! Images on screen: background decoding, bounded textures, animations, profile photos, enlarged view.
use super::voice_note::{self, VoiceNotes, minutes};
use super::{icon, motion, theme};
use crate::decoding::{self, Piece};
use crate::player::Player;
use eframe::egui::{self, Color32, Id, Rect, Sense, Stroke, TextureHandle, Vec2, pos2, vec2};
use lazarus_core::base::Attendee;
use lazarus_core::connector::{Command, ConnectionState};
use lazarus_core::links::{Link, Preview};
use lazarus_core::medias::Medias;
use lazarus_core::model::{ConvId, Conversation, Media, MediaKind, Message, Network};
use lazarus_core::persons::Person;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

/// Video memory kept for images that are off screen.
const RESERVE: usize = 160 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Size {
    Avatar,
    Bubble,
    /// First image of a video, in a bubble.
    Still,
    Big,
}

impl Size {
    fn de(g: MediaKind) -> Self {
        if g == MediaKind::Video { Size::Still } else { Size::Bubble }
    }

    fn side(self) -> u32 {
        match self {
            Size::Avatar => 160,
            Size::Bubble | Size::Still => 1024,
            Size::Big => 2560,
        }
    }
}

type Key = (String, Size);
/// Result of a decoding: frames and durations, `None` if unreadable.
type Decoded = (Key, Option<Vec<(TextureHandle, f32)>>);

struct ReadyOne {
    frames: Vec<(TextureHandle, f32)>,
    total: f32,
    bytes: usize,
    view: f64,
}

enum Entry {
    InProgress,
    ReadyOne(ReadyOne),
    Unreadable,
}

/// Request to pass on to the hub.
pub enum Directive {
    Connector(Network, Command),
    /// Preview of the link of a message, or the video of that preview.
    Link {
        conv: ConvId,
        id: String,
        url: String,
        film: bool,
    },
}

/// Where a piece chosen by the user goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum But {
    Message,
    ProfileInfo,
}

/// Name → (address, photo) in a group.
pub type Members = HashMap<String, (String, Option<String>)>;

type Work = Box<dyn FnOnce() + Send>;

pub struct Gallery {
    medias: Arc<Medias>,
    cache: HashMap<Key, Entry>,
    file: mpsc::Sender<Work>,
    tx: mpsc::Sender<Decoded>,
    rx: mpsc::Receiver<Decoded>,
    pieces_tx: mpsc::Sender<(But, Result<Piece, String>)>,
    pieces: mpsc::Receiver<(But, Result<Piece, String>)>,
    /// Collected by the app at each image.
    pub orders: Vec<Directive>,
    prompts: HashSet<(ConvId, String)>,
    avatars: HashSet<ConvId>,
    failures: HashSet<(ConvId, String)>,
    relies: HashSet<Network>,
    /// Why a network isn't linked; absent: no account.
    cutoffs: HashMap<Network, &'static str>,
    /// Videos asked for; true: not found.
    films: HashMap<(ConvId, String), bool>,
    /// Video to play as soon as it is there: the last one tapped.
    expected: Option<(ConvId, String)>,
    /// Files that are videos, and not their still image.
    are_films: HashMap<String, bool>,
    previews: HashSet<(ConvId, String, String)>,
    big: Option<String>,
    player: Option<Player>,
    silent: bool,
    pub voice_notes: VoiceNotes,
    pub notice: Option<String>,
}

impl Gallery {
    pub fn new(medias: Arc<Medias>) -> Self {
        let (tx, rx) = mpsc::channel();
        let (pieces_tx, pieces) = mpsc::channel();
        let (file, jobs) = mpsc::channel::<Work>();
        // Two threads are enough: a big GIF doesn't block the photos, and the app stays smooth.
        let jobs = Arc::new(Mutex::new(jobs));
        for _ in 0..2 {
            let t = jobs.clone();
            std::thread::spawn(move || {
                loop {
                    let Ok(f) = t.lock().unwrap_or_else(|e| e.into_inner()).recv() else { return };
                    // A decoder panicking on a booby-trapped file only costs this file.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
                }
            });
        }
        Self {
            voice_notes: VoiceNotes::new(medias.clone()),
            medias,
            cache: HashMap::new(),
            file,
            tx,
            rx,
            pieces_tx,
            pieces,
            orders: vec![],
            prompts: HashSet::new(),
            avatars: HashSet::new(),
            failures: HashSet::new(),
            relies: HashSet::new(),
            cutoffs: HashMap::new(),
            films: HashMap::new(),
            expected: None,
            are_films: HashMap::new(),
            previews: HashSet::new(),
            big: None,
            player: None,
            silent: false,
            notice: None,
        }
    }

    /// To be called once per image: receives finished decodings and frees what is no longer seen.
    pub fn poll(&mut self, ctx: &egui::Context) {
        self.voice_notes.poll(ctx);
        if let Some(t) = self.voice_notes.notice.take() {
            self.notice = Some(t);
        }
        let t = ctx.input(|i| i.time);
        for (key, r) in self.rx.try_iter() {
            let e = match r {
                Some(frames) => Entry::ReadyOne(ReadyOne {
                    total: frames.iter().map(|x| x.1).sum(),
                    bytes: frames.iter().map(|x| x.0.byte_size()).sum(),
                    frames,
                    view: t,
                }),
                None => Entry::Unreadable,
            };
            self.cache.insert(key, e);
        }
        let mut out_of: Vec<_> = self
            .cache
            .iter()
            .filter_map(|(k, e)| match e {
                Entry::ReadyOne(p) if t - p.view > 1.0 => Some((p.view, p.bytes, k.clone())),
                _ => None,
            })
            .collect();
        let mut total: usize = out_of.iter().map(|h| h.1).sum();
        if total > RESERVE {
            out_of.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, o, k) in out_of {
                if total <= RESERVE {
                    break;
                }
                total -= o;
                self.cache.remove(&k);
            }
        }
    }

    /// The connection of a network has changed: once it is back, we ask again for what was missing.
    pub fn link_up(&mut self, r: Network, state: &ConnectionState) {
        if matches!(state, ConnectionState::Connected { .. }) {
            self.relies.insert(r);
        } else {
            self.relies.remove(&r);
        }
        self.cutoffs.insert(r, cutoff(state));
        self.prompts.retain(|d| d.0.network != r);
        self.avatars.retain(|d| d.network != r);
        self.failures.retain(|d| d.0.network != r);
        self.films.retain(|d, _| d.0.network != r);
    }

    pub fn failure(&mut self, conv: ConvId, id: String) {
        let key = (conv, id);
        match self.films.get_mut(&key) {
            Some(rate) => {
                *rate = true;
                self.expected.take_if(|a| *a == key);
            }
            None => {
                self.failures.insert(key);
            }
        }
    }

    /// Piece prepared elsewhere, to attach to the message.
    pub fn put_down(&self, p: Result<Piece, String>) {
        let _ = self.pieces_tx.send((But::Message, p));
    }

    /// Another conversation is shown: a video that finishes arriving must no longer open by itself.
    pub fn quit(&mut self) {
        self.expected = None;
        self.voice_notes.hush();
    }

    fn is_film(&mut self, f: &str) -> bool {
        if let Some(x) = self.are_films.get(f) {
            return *x;
        }
        let x = self.medias.path(f).is_some_and(|p| mp4_beginning(&p));
        self.are_films.insert(f.into(), x);
        x
    }

    fn show(&mut self, ctx: &egui::Context, f: &str) {
        self.player = None;
        self.voice_notes.hush();
        if self.is_film(f)
            && let Some(p) = self.medias.path(f)
        {
            self.player = Some(Player::open(p, self.silent, ctx));
        }
        self.big = Some(f.into());
    }

    /// “Play” triangle on the image of a video. A click downloads it if needed (`prompt`), then plays it.
    fn film(
        &mut self,
        ui: &egui::Ui,
        r: Rect,
        click: bool,
        key: &(ConvId, String),
        film: Option<&str>,
        prompt: impl FnOnce() -> Directive,
    ) {
        if let Some(f) = film {
            playback(ui, r);
            self.films.remove(key);
            if self.expected.take_if(|a| a == key).is_some() || click {
                self.show(ui.ctx(), f);
            }
            return;
        }
        match self.films.get(key) {
            Some(false) => {
                ui.painter().circle_filled(r.center(), 24.0, Color32::from_black_alpha(150));
                egui::Spinner::new().color(Color32::WHITE).paint_at(ui, Rect::from_center_size(r.center(), Vec2::splat(24.0)));
                return;
            }
            Some(true) => {
                ui.painter().rect_filled(r, 10.0, Color32::from_black_alpha(150));
                for (t, dy) in [("Video not found or too big", -10.0), ("Try again", 12.0)] {
                    ui.painter().text(r.center() + vec2(0.0, dy), egui::Align2::CENTER_CENTER, t, theme::regular(13.0), Color32::WHITE);
                }
            }
            None => playback(ui, r),
        }
        if click {
            self.films.insert(key.clone(), false);
            self.expected = Some(key.clone());
            self.orders.push(prompt());
        }
    }

    fn load(&mut self, ctx: &egui::Context, name: &str, size: Size) -> Option<&mut ReadyOne> {
        let key = (name.to_owned(), size);
        if !self.cache.contains_key(&key) {
            self.cache.insert(key.clone(), Entry::InProgress);
            let (medias, tx, ctx, key) = (self.medias.clone(), self.tx.clone(), ctx.clone(), key.clone());
            let _ = self.file.send(Box::new(move || {
                // Announces a failure even if the decoding panics.
                struct End(Option<Key>, mpsc::Sender<Decoded>, egui::Context);
                impl Drop for End {
                    fn drop(&mut self) {
                        if let Some(c) = self.0.take() {
                            let _ = self.1.send((c, None));
                        }
                        self.2.request_repaint();
                    }
                }
                let mut end = End(Some(key.clone()), tx.clone(), ctx.clone());
                let animated = !matches!(key.1, Size::Avatar | Size::Still) && !motion::reduced();
                let Ok(v) = medias.read(&key.0).map_err(|e| e.to_string()).and_then(|o| decoding::decoder(&o, key.1.side(), animated))
                else {
                    return;
                };
                let frames = v.images.into_iter().enumerate().map(|(n, (i, d))| {
                    let c = egui::ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], &i);
                    (ctx.load_texture(format!("{}#{n}", key.0), c, egui::TextureOptions::LINEAR), d)
                });
                let frames = frames.collect();
                end.0 = None;
                let _ = tx.send((key, Some(frames)));
            }));
        }
        match self.cache.get_mut(&key) {
            Some(Entry::ReadyOne(p)) => {
                p.view = ctx.input(|i| i.time);
                Some(p)
            }
            _ => None,
        }
    }

    /// Image to show now, and its original size.
    fn frame(&mut self, ctx: &egui::Context, name: &str, size: Size) -> Option<(egui::TextureId, Vec2)> {
        let t = ctx.input(|i| i.time);
        let p = self.load(ctx, name, size)?;
        let mut remainder = if p.frames.len() > 1 { (t % f64::from(p.total.max(0.01))) as f32 } else { 0.0 };
        let mut i = 0;
        while i + 1 < p.frames.len() && remainder >= p.frames[i].1 {
            remainder -= p.frames[i].1;
            i += 1;
        }
        let (x, d) = &p.frames[i];
        if p.frames.len() > 1 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f32((d - remainder).max(0.005)));
        }
        Some((x.id(), x.size_vec2()))
    }

    fn unreadable(&self, name: &str, size: Size) -> bool {
        matches!(self.cache.get(&(name.to_owned(), size)), Some(Entry::Unreadable))
    }

    /// Profile photo, with the network's icon as a medallion. Without a photo: the network's icon alone.
    pub fn avatar(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, c: &Conversation, backdrop: Color32) {
        self.face(ui, centre, d, c, Some(backdrop));
    }

    /// Photo of a grouped person: the first one known. Their networks are shown next to it, hence no medallion.
    pub fn person_avatar(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, p: &Person, backdrop: Color32) {
        if let [c] = &p.accounts[..] {
            return self.avatar(ui, centre, d, c, backdrop);
        }
        p.accounts.iter().for_each(|c| self.ask_avatar(c));
        let c = p.accounts.iter().find(|c| c.avatar.is_some()).unwrap_or(&p.accounts[0]);
        self.face(ui, centre, d, c, None);
    }

    /// For the next notification from this person, if their photo is missing from this one.
    pub fn plan_photo(&mut self, key: &ConvId) {
        self.ask_photo(key, false);
    }

    fn ask_avatar(&mut self, c: &Conversation) {
        self.ask_photo(&c.key, c.avatar.is_some());
    }

    /// `key`: a conversation, or a person in a group.
    fn ask_photo(&mut self, key: &ConvId, known_one: bool) {
        if known_one {
            // If it disappears later (changed or removed), we will ask for it once more.
            self.avatars.remove(key);
        } else if self.relies.contains(&key.network) && self.avatars.insert(key.clone()) {
            self.orders.push(Directive::Connector(key.network, Command::LoadAvatar { conv: key.id.clone() }));
        }
    }

    /// `medallion`: colour of the background, if the network's icon must stand out from it.
    fn face(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, c: &Conversation, medallion: Option<Color32>) {
        self.ask_avatar(c);
        let r = c.key.network;
        if !self.photo(ui, centre, d, c.avatar.as_deref()) {
            return icon::draw(ui.painter(), centre, d, r);
        }
        let Some(backdrop) = medallion else { return };
        let b = (d * 0.46).max(14.0);
        let p = centre + Vec2::splat(d / 2.0 - b * 0.36);
        ui.painter().circle_filled(p, b / 2.0 + 2.0, backdrop);
        icon::draw(ui.painter(), p, b, r);
    }

    /// Who wrote this message: their photo, or their initials.
    pub fn author(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, c: &Conversation, m: &Message, members: &Members) {
        let photo = if !c.is_group {
            self.ask_avatar(c);
            c.avatar.as_deref()
        } else if let Some((address, photo)) = members.get(&m.author) {
            self.ask_photo(&ConvId::new(c.key.network, address.as_str()), photo.is_some());
            photo.as_deref()
        } else {
            None
        };
        if self.photo(ui, centre, d, photo) {
            return;
        }
        badge(ui, centre, d, if c.is_group { &m.author } else { &c.title });
    }

    /// Member of a group, in its profile: their photo, or their initials.
    pub fn participant(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, r: Network, p: &Attendee, name: &str) {
        self.ask_photo(&ConvId::new(r, p.who_is.address.as_str()), p.photo.is_some());
        if !self.photo(ui, centre, d, p.photo.as_deref()) {
            badge(ui, centre, d, name);
        }
    }

    /// False: no photo, or not ready yet.
    fn photo(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, file: Option<&str>) -> bool {
        let view = file.and_then(|a| self.frame(ui.ctx(), a, Size::Avatar));
        let Some((id, t)) = view else { return false };
        // Centred crop: a photo isn't always square.
        let m = Vec2::splat(t.x.min(t.y) / 2.0) / t;
        egui::Image::new((id, t))
            .uv(Rect::from_min_max(pos2(0.5 - m.x, 0.5 - m.y), pos2(0.5 + m.x, 0.5 + m.y)))
            .corner_radius(d / 2.0)
            .paint_at(ui, Rect::from_center_size(centre, Vec2::splat(d)));
        true
    }

    /// Place of a media in a bubble at most `max` wide.
    pub fn place(&self, k: &Media, max: f32) -> Vec2 {
        if k.kind == MediaKind::Audio {
            return voice_note::place(max);
        }
        let max = vec2(max.min(340.0), 360.0);
        let known_one = k.file.as_ref().and_then(|f| match self.cache.get(&(f.clone(), Size::de(k.kind))) {
            Some(Entry::ReadyOne(p)) => p.frames.first().map(|t| t.0.size_vec2()),
            _ => None,
        });
        let t = match known_one {
            Some(t) => t,
            None if k.width > 0 && k.height > 0 => vec2(k.width as f32, k.height as f32),
            None => vec2(240.0, 180.0),
        };
        // A small image grows until it is comfortable to tap, a very thin strip stays visible.
        let t = t * (max / t).min_elem().min(2.0);
        vec2(t.x.max(120.0).min(max.x), t.y.max(60.0))
    }

    /// Draws the media of a message: image, animation, or what it takes to download it.
    pub fn media(&mut self, ui: &mut egui::Ui, m: &Message, k: &Media, place: Vec2) {
        if k.kind == MediaKind::Audio && k.file.is_some() {
            return self.voice_note(ui, k, place);
        }
        let (r, rep) = ui.allocate_exact_size(place, Sense::click());
        let mut name = k.kind.name().to_string();
        if !m.text.is_empty() {
            name = format!("{name}, {}", m.text);
        }
        rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
        if !ui.is_rect_visible(r) {
            return;
        }
        let click = rep.clicked();
        let rep = rep.on_hover_cursor(egui::CursorIcon::PointingHand);
        let p = ui.painter();
        p.rect_filled(r, 10.0, theme::PANEL());
        let key = (m.conv.clone(), m.id.clone());
        let text = |t: &str, dy: f32, c: Color32| {
            p.text(r.center() + vec2(0.0, dy), egui::Align2::CENTER_CENTER, t, theme::regular(13.0), c);
        };
        match &k.file {
            Some(f) => {
                if let Some((id, t)) = self.frame(ui.ctx(), f, Size::de(k.kind)) {
                    // Whole if its proportions allow it, otherwise cropped at the centre.
                    let uv = r.size() / (t * (r.size() / t).max_elem()) / 2.0;
                    egui::Image::new((id, t))
                        .uv(Rect::from_min_max(pos2(0.5 - uv.x, 0.5 - uv.y), pos2(0.5 + uv.x, 0.5 + uv.y)))
                        .corner_radius(10)
                        .paint_at(ui, r);
                    if k.kind == MediaKind::Video {
                        let ready = self.is_film(f).then_some(f.as_str());
                        let here = self.relies.contains(&m.conv.network);
                        if click && !here && ready.is_none() {
                            self.notice = Some(format!("{}: the video will load once the connection is back.", m.conv.network.name()));
                        }
                        self.film(ui, r, click && (here || ready.is_some()), &key, ready, || {
                            Directive::Connector(
                                m.conv.network,
                                Command::LoadFilm { conv: m.conv.id.clone(), id: m.id.clone(), media: k.clone() },
                            )
                        });
                    } else if click {
                        self.show(ui.ctx(), f);
                    }
                } else if self.unreadable(f, Size::de(k.kind)) {
                    text(&format!("{} can't be read here", k.kind.name()), -10.0, theme::MUTED());
                    text("Save", 12.0, theme::ACCENT());
                    if click {
                        self.store(f);
                    }
                } else {
                    egui::Spinner::new().color(theme::MUTED()).paint_at(ui, Rect::from_center_size(r.center(), Vec2::splat(22.0)));
                }
            }
            None if self.failures.contains(&key) => {
                text(
                    match k.kind {
                        MediaKind::Image => "Photo not downloaded",
                        MediaKind::Gif => "Animation not downloaded",
                        MediaKind::Video => "Video not downloaded",
                        MediaKind::Audio => "Voice message not downloaded",
                    },
                    -10.0,
                    theme::MUTED(),
                );
                text("Try again", 12.0, theme::ACCENT());
                if click {
                    self.failures.remove(&key);
                    self.prompts.remove(&key);
                }
            }
            None if !self.relies.contains(&m.conv.network) => {
                text(k.kind.name(), -10.0, theme::MUTED());
                text(self.cutoffs.get(&m.conv.network).copied().unwrap_or(TO_CONNECT), 12.0, theme::MUTED());
            }
            // A video can be heavy: it waits for a gesture.
            None if k.kind == MediaKind::Video && !m.conv.network.still_image() && !self.prompts.contains(&key) && !click => {
                text("Video", -10.0, theme::MUTED());
                text("Download", 12.0, theme::ACCENT());
            }
            None if k.kind == MediaKind::Audio && k.width > voice_note::LONG && !self.prompts.contains(&key) && !click => {
                text(&format!("Sound of {}", minutes(f64::from(k.width) / 1000.0)), -10.0, theme::MUTED());
                text("Download", 12.0, theme::ACCENT());
            }
            None => {
                if self.prompts.insert(key.clone()) {
                    let c = Command::LoadMedia { conv: m.conv.id.clone(), id: m.id.clone(), media: k.clone() };
                    self.orders.push(Directive::Connector(m.conv.network, c));
                    if click && k.kind == MediaKind::Video && !m.conv.network.still_image() {
                        self.expected = Some(key);
                    }
                }
                egui::Spinner::new().color(theme::MUTED()).paint_at(ui, Rect::from_center_size(r.center(), Vec2::splat(22.0)));
            }
        }
        if rep.has_focus() {
            ui.painter().rect_stroke(r, 10.0, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
        }
    }

    /// Voice message to listen to: in a bubble, or before sending it.
    pub fn voice_note(&mut self, ui: &mut egui::Ui, k: &Media, place: Vec2) {
        let Some(f) = &k.file else { return };
        let file = |t| drop(self.file.send(t));
        if self.voice_notes.bubble(ui, place, f, k.width, file) {
            self.store(f);
        }
    }

    /// Thumbnail of the piece ready to leave.
    pub fn miniature(&mut self, ui: &mut egui::Ui, k: &Media) {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
        ui.painter().rect_filled(r, 8.0, theme::PANEL());
        if let Some((id, t)) = k.file.as_ref().and_then(|f| self.frame(ui.ctx(), f, Size::Bubble)) {
            let m = Vec2::splat(t.x.min(t.y) / 2.0) / t;
            egui::Image::new((id, t))
                .uv(Rect::from_min_max(pos2(0.5 - m.x, 0.5 - m.y), pos2(0.5 + m.x, 0.5 + m.y)))
                .corner_radius(8)
                .paint_at(ui, r);
        }
    }

    /// Simple round photo (my profile photo).
    pub fn disc(&mut self, ui: &mut egui::Ui, name: &str, d: f32) {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(d), Sense::hover());
        if let Some((id, t)) = self.frame(ui.ctx(), name, Size::Avatar) {
            egui::Image::new((id, t)).corner_radius(d / 2.0).paint_at(ui, r);
        }
    }

    pub fn enlarge(&mut self, file: String) {
        self.close();
        self.big = Some(file);
    }

    pub fn enlarged(&self) -> bool {
        self.big.is_some()
    }

    pub fn close(&mut self) {
        self.big = None;
        self.player = None;
    }

    /// Enlarged view on top of everything. Escape, “Close” or a click around it leave it.
    pub fn enlargement(&mut self, ctx: &egui::Context, mobile: bool) {
        let Some(f) = self.big.clone() else { return };
        let mut player = self.player.take();
        let mut close = false;
        let screen = ctx.content_rect();
        egui::Area::new(Id::new("enlarged")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            let (r, backdrop) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(ctx.viewport_rect(), 0.0, Color32::from_black_alpha(235));
            let h = if mobile { 44.0 } else { 32.0 };
            let rows = if r.width() < NARROW { 2.0 } else { 1.0 };
            let bottom = if player.is_some() { h * rows + 28.0 } else { 16.0 };
            let frame_box = Rect::from_min_max(r.min + vec2(12.0, h + 24.0), r.max - vec2(12.0, bottom));
            let failure = player.as_ref().is_some_and(|l| l.failure);
            let quarters = player.as_ref().map_or(0, |l| l.quarters);
            let view = match &mut player {
                Some(l) => l.image(ctx),
                None => self.frame(ctx, &f, Size::Big),
            };
            let mut image = Rect::NOTHING;
            if let Some((id, t)) = view {
                let t = player.as_ref().map_or(t, |l| l.standing(t));
                image = Rect::from_center_size(frame_box.center(), t * (frame_box.size() / t).min_elem().min(3.0));
                paint(ui, id, image, quarters);
            } else if failure {
                ui.painter().text(
                    frame_box.center(),
                    egui::Align2::CENTER_CENTER,
                    "This video format can't be played here.",
                    theme::regular(15.0),
                    Color32::WHITE,
                );
            } else {
                egui::Spinner::new().color(Color32::WHITE).paint_at(ui, Rect::from_center_size(frame_box.center(), Vec2::splat(28.0)));
            }
            let bar = Rect::from_min_size(r.min + vec2(12.0, 12.0), vec2(r.width() - 24.0, h));
            let mut u = ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::right_to_left(egui::Align::Center)));
            if u.add(white("Close", h)).clicked() {
                close = true;
            }
            if cfg!(not(target_os = "android")) && u.add(white("Save", h)).clicked() {
                self.store(&f);
            }
            let within = backdrop.interact_pointer_pos().is_some_and(|p| image.contains(p));
            if let Some(l) = player.as_mut().filter(|l| !l.failure) {
                let bar = Rect::from_min_max(pos2(r.min.x + 12.0, r.max.y - h * rows - 14.0), r.max - vec2(12.0, 14.0));
                let free = ui.memory(|m| m.focused().is_none());
                if (backdrop.clicked() && within) || (free && ui.input(|i| i.key_pressed(egui::Key::Space))) {
                    l.toggle();
                }
                commands(ui, bar, l, h, rows > 1.0);
                self.silent = l.silent();
            }
            if backdrop.clicked() && !within {
                close = true;
            }
        });
        if close {
            self.close();
        } else {
            self.player = player;
        }
    }

    /// Card of a link under the text of a message: image, site, title. `large`: width of the bubble.
    pub fn card_fill(&mut self, ui: &mut egui::Ui, m: &Message, l: &Link, a: Option<&Preview>, wide: f32) {
        let key = (m.conv.clone(), m.id.clone());
        let prompt = (m.conv.clone(), m.id.clone(), l.url.clone());
        let directive = |film| Directive::Link { conv: m.conv.clone(), id: m.id.clone(), url: l.url.clone(), film };
        let a = a.filter(|a| a.url == l.url);
        if a.is_none() && l.known && ui.is_rect_visible(ui.max_rect().intersect(ui.clip_rect())) && self.previews.insert(prompt.clone()) {
            self.orders.push(directive(false));
        }
        ui.add_space(4.0);
        let mut open = false;
        if let Some((a, i)) = a.and_then(|a| Some((a, a.image.as_ref()?))) {
            let k = Media { kind: MediaKind::Image, width: a.width, height: a.height, reference: String::new(), file: Some(i.clone()) };
            let place = self.place(&k, wide);
            let (r, rep) = ui.allocate_exact_size(vec2(wide.min(340.0), place.y), Sense::click());
            let tell = if a.readable { "Play the video" } else { "Open the link" };
            rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{tell}: {}", a.title)));
            if ui.is_rect_visible(r) {
                ui.painter().rect_filled(r, 10.0, theme::PANEL());
                if let Some((id, t)) = self.frame(ui.ctx(), i, Size::Bubble) {
                    let uv = r.size() / (t * (r.size() / t).max_elem()) / 2.0;
                    egui::Image::new((id, t))
                        .uv(Rect::from_min_max(pos2(0.5 - uv.x, 0.5 - uv.y), pos2(0.5 + uv.x, 0.5 + uv.y)))
                        .corner_radius(10)
                        .paint_at(ui, r);
                }
                if a.readable {
                    self.film(ui, r, rep.clicked(), &key, a.film.as_deref(), || directive(true));
                } else {
                    open |= rep.clicked();
                }
                if rep.has_focus() {
                    ui.painter().rect_stroke(r, 10.0, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
                }
            }
            rep.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        let line = |ui: &egui::Ui, t: &str, f: egui::FontId, c: Color32, lines: usize| {
            let mut j = egui::text::LayoutJob::simple(t.into(), f, c, wide);
            j.wrap.max_rows = lines;
            ui.fonts_mut(|x| x.layout_job(j))
        };
        let (site, title, description) =
            a.map_or((l.host.as_str(), "", ""), |a| (a.site.as_str(), a.title.as_str(), a.description.as_str()));
        let mut texts = vec![line(ui, site, theme::regular(12.0), theme::MUTED(), 1)];
        if !title.is_empty() {
            texts.push(line(ui, title, theme::bold(14.0), theme::TEXT(), 2));
        }
        if !description.is_empty() {
            texts.push(line(ui, description, theme::regular(13.0), theme::MUTED(), 2));
        }
        // The real server, always: a site chooses its own name and title.
        let rest_part = if site.eq_ignore_ascii_case(&l.host) { "Open".to_string() } else { format!("Open {}", l.host) };
        texts.push(line(ui, &rest_part, theme::regular(13.0), theme::ACCENT(), 1));
        let top = texts.iter().map(|t| t.size().y + 2.0).sum::<f32>();
        let (r, rep) = ui.allocate_exact_size(vec2(wide, top), Sense::click());
        rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, true, format!("{rest_part}, {title}")));
        if rep.has_focus() {
            ui.painter().rect_stroke(r.expand(2.0), 6.0, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Outside);
        }
        let mut y = r.min.y;
        for t in texts {
            let dy = t.size().y + 2.0;
            ui.painter().galley(pos2(r.min.x, y), t, theme::TEXT());
            y += dy;
        }
        open |= rep.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(&l.url).clicked();
        if open {
            ui.ctx().open_url(egui::OpenUrl::new_tab(&l.url));
        }
        if a.is_none() && !l.known && l.url.starts_with("https://") {
            // Going to look reveals the IP address to that site: it is up to the user to decide.
            if self.failures.contains(&key) {
                ui.label(egui::RichText::new("No preview.").font(theme::regular(12.0)).color(theme::MUTED()));
            } else if self.previews.contains(&prompt) {
                ui.spinner();
            } else if ui.link(egui::RichText::new("Show the preview").font(theme::regular(13.0))).clicked() {
                self.previews.insert(prompt);
                self.orders.push(directive(false));
            }
        }
    }

    /// Copy into Downloads, without ever replacing a file.
    fn store(&mut self, name: &str) {
        let r = (|| {
            let o = self.medias.read(name)?;
            let d = lazarus_core::platform::downloads().ok_or_else(|| std::io::Error::other("folder not found"))?;
            let t = chrono::Local::now().format("%Y-%m-%d_%H%M%S");
            for n in 0..100 {
                let rest_part = if n == 0 { String::new() } else { format!("-{n}") };
                let p = d.join(format!("Lazarus_{t}{rest_part}.{}", decoding::extension(&o)));
                match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                    Ok(mut f) => return std::io::Write::write_all(&mut f, &o).map(|()| p),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
            Err(std::io::Error::other("too many files with the same name"))
        })();
        self.notice = Some(match r {
            Ok(p) => format!("Saved: {}", p.display()),
            Err(e) => format!("Saving failed: {e}"),
        });
    }

    fn prepare(&self, ctx: &egui::Context, but: But, read: impl FnOnce() -> Option<Result<Vec<u8>, String>> + Send + 'static) {
        let (tx, ctx) = (self.pieces_tx.clone(), ctx.clone());
        // Separate thread: the file picker stays open for as long as the user wants.
        std::thread::spawn(move || {
            let Some(o) = read() else { return };
            let square = (but == But::ProfileInfo).then_some(512);
            let _ = tx.send((but, o.and_then(|o| decoding::prepare(&o, square))));
            ctx.request_repaint();
        });
    }

    pub fn drop_off(&self, ctx: &egui::Context, but: But, p: PathBuf) {
        self.prepare(ctx, but, move || Some(read_file(&p)));
    }

    #[cfg(not(target_os = "android"))]
    pub fn pick(&self, ctx: &egui::Context, but: But) {
        self.prepare(ctx, but, move || {
            let d = rfd::FileDialog::new();
            let images = ["jpg", "jpeg", "png", "webp", "gif"];
            let d = match but {
                But::Message => {
                    d.set_title("Choose a photo or a video").add_filter("Photos and videos", &[&images[..], &["mp4", "m4v"]].concat())
                }
                But::ProfileInfo => d.set_title("Choose an image").add_filter("Images", &images),
            };
            d.pick_file().map(|p| read_file(&p))
        });
    }

    #[cfg(target_os = "android")]
    pub fn pick(&self, ctx: &egui::Context, but: But) {
        use crate::files::WhatPart;
        let what_part = if but == But::Message { WhatPart::ImagesAndVideos } else { WhatPart::Images };
        self.prepare(ctx, but, move || crate::files::pick(what_part).map(read_copy));
    }

    /// Image sent by Android's keyboard. Without an open conversation (`keep` false), it is only erased.
    pub fn receive(&self, ctx: &egui::Context, f: Result<PathBuf, String>, keep: bool) {
        self.prepare(ctx, But::Message, move || {
            let o = read_copy(f);
            keep.then_some(o)
        });
    }

    /// Image from the clipboard, if there is one.
    #[cfg(not(target_os = "android"))]
    pub fn paste(&self, ctx: &egui::Context) {
        self.prepare(ctx, But::Message, || {
            let i = arboard::Clipboard::new().and_then(|mut c| c.get_image()).ok()?;
            let i = image::RgbaImage::from_raw(i.width as u32, i.height as u32, i.bytes.into_owned())?;
            let mut o = std::io::Cursor::new(vec![]);
            Some(i.write_to(&mut o, image::ImageFormat::Png).map(|()| o.into_inner()).map_err(|e| e.to_string()))
        });
    }

    pub fn pieces(&self) -> Vec<(But, Result<Piece, String>)> {
        self.pieces.try_iter().collect()
    }
}

const TO_CONNECT: &str = "Account to link";

/// What prevents a download: “offline” mends itself, an account to link asks for a gesture.
fn cutoff(e: &ConnectionState) -> &'static str {
    match e {
        ConnectionState::Offline(_) => "Offline",
        ConnectionState::InProgress | ConnectionState::Elsewhere { .. } | ConnectionState::Connected { .. } => "Connecting…",
        _ => TO_CONNECT,
    }
}

fn mp4_beginning(p: &std::path::Path) -> bool {
    let mut b = [0; 12];
    std::fs::File::open(p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)).is_ok() && decoding::is_mp4(&b)
}

fn read_copy(p: Result<PathBuf, String>) -> Result<Vec<u8>, String> {
    let p = p?;
    let o = read_file(&p);
    let _ = std::fs::remove_file(p);
    o
}

fn read_file(p: &std::path::Path) -> Result<Vec<u8>, String> {
    let readable = std::fs::metadata(p).map_err(|_| "The file can't be read.".to_string())?;
    if !readable.is_file() || readable.len() > lazarus_core::medias::MAX_SENDING as u64 {
        return Err("The file is too big: 100 MB at most.".into());
    }
    std::fs::read(p).map_err(|_| "The file can't be read.".into())
}

/// “Play” triangle on the thumbnail of a video.
fn playback(ui: &egui::Ui, r: Rect) {
    let c = r.center();
    ui.painter().circle_filled(c, 24.0, Color32::from_black_alpha(150));
    let t = vec![c + vec2(-7.0, -11.0), c + vec2(12.0, 0.0), c + vec2(-7.0, 11.0)];
    ui.painter().add(egui::Shape::convex_polygon(t, Color32::WHITE, Stroke::NONE));
}

/// Two letters at most; for a number, its last two digits.
fn badge(ui: &egui::Ui, centre: egui::Pos2, d: f32, name: &str) {
    let t = initials(name);
    super::fonts::see(&t);
    ui.painter().circle_filled(centre, d / 2.0, hue(name));
    ui.painter().text(centre, egui::Align2::CENTER_CENTER, t, theme::bold(d * 0.4), Color32::WHITE);
}

pub(crate) fn initials(name: &str) -> String {
    let mut l = name.split_whitespace().filter_map(|m| m.chars().find(|c| c.is_alphabetic()));
    if let Some(a) = l.next() {
        return [Some(a), l.next_back()].into_iter().flatten().flat_map(char::to_uppercase).collect();
    }
    let n: Vec<char> = name.chars().filter(char::is_ascii_digit).collect();
    if n.is_empty() { "?".into() } else { n[n.len().saturating_sub(2)..].iter().collect() }
}

/// Always the same for a name. Dark enough for white letters, and never the hue of the seal.
pub(crate) fn hue(name: &str) -> Color32 {
    const T: [(u8, u8, u8); 6] =
        [(0x1F, 0x5F, 0x8B), (0x2E, 0x6B, 0x4F), (0x7A, 0x4E, 0x1D), (0x8A, 0x3B, 0x2E), (0x3F, 0x55, 0x63), (0x1D, 0x6B, 0x70)];
    let n = name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
    let (r, v, b) = T[n as usize % T.len()];
    Color32::from_rgb(r, v, b)
}

#[cfg(test)]
#[test]
fn initials_of_a_name() {
    for (name, expected) in
        [("Camille", "C"), ("noé de la Tour", "NT"), ("🔥 élise 🔥", "É"), ("+33 6 12 34 56 78", "78"), ("7", "7"), ("🔥", "?"), ("", "?")]
    {
        assert_eq!(initials(name), expected, "{name}");
    }
}

fn white(t: &str, h: f32) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(t).color(Color32::WHITE)).fill(Color32::from_gray(60)).min_size(vec2(0.0, h))
}

/// Paints an image turned by `quarters` quarter turns to the right.
fn paint(ui: &egui::Ui, id: egui::TextureId, r: Rect, quarters: u8) {
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()];
    let uv = [pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0)];
    let mut m = egui::Mesh::with_texture(id);
    for (n, p) in corners.into_iter().enumerate() {
        m.vertices.push(egui::epaint::Vertex { pos: p, uv: uv[(n + 4 - usize::from(quarters % 4)) % 4], color: Color32::WHITE });
    }
    m.indices = vec![0, 1, 2, 0, 2, 3];
    ui.painter().add(egui::Shape::mesh(m));
}

/// Below that, the position bar has its own line.
const NARROW: f32 = 520.0;

/// Playback, position and sound.
fn commands(ui: &mut egui::Ui, r: Rect, l: &mut Player, h: f32, narrow: bool) {
    let mut u = ui.new_child(egui::UiBuilder::new().max_rect(r));
    let sound = l.audible();
    let line = vec2(r.width(), h);
    let left = egui::Layout::left_to_right(egui::Align::Center);
    if narrow {
        u.spacing_mut().item_spacing.y = 0.0;
        u.allocate_ui_with_layout(line, left, |u| position(u, l, r.width()));
        u.allocate_ui_with_layout(line, left, |u| {
            read(u, l, h);
            time(u, l);
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| cut_off(u, l, h, sound));
        });
    } else {
        u.allocate_ui_with_layout(line, left, |u| {
            read(u, l, h);
            let wide = u.available_width() - if sound { 215.0 } else { 100.0 };
            position(u, l, wide);
            time(u, l);
            cut_off(u, l, h, sound);
        });
    }
}

fn read(u: &mut egui::Ui, l: &mut Player, h: f32) {
    if u.add(white(if l.plays() { "Pause" } else { "Play" }, h).min_size(vec2(64.0, h))).clicked() {
        l.toggle();
    }
}

fn position(u: &mut egui::Ui, l: &mut Player, wide: f32) {
    let mut t = l.position();
    u.spacing_mut().slider_width = wide.max(60.0);
    u.visuals_mut().widgets.inactive.bg_fill = Color32::from_gray(90);
    let rep = u.add(egui::Slider::new(&mut t, 0.0..=l.duration.max(0.1)).show_value(false).trailing_fill(true));
    rep.widget_info(|| egui::WidgetInfo::slider(true, l.position(), "Position in the video"));
    if rep.changed() {
        l.go_there(t);
    }
}

fn time(u: &mut egui::Ui, l: &Player) {
    let t = format!("{} / {}", minutes(l.position()), minutes(l.duration));
    u.label(egui::RichText::new(t).font(theme::regular(13.0)).color(Color32::WHITE));
}

fn cut_off(u: &mut egui::Ui, l: &Player, h: f32, sound: bool) {
    if sound && u.add(white(if l.silent() { "Turn the sound on" } else { "Turn the sound off" }, h)).clicked() {
        l.cut_off(!l.silent());
    }
}
