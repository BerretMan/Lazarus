//! Voice messages: the bubble people listen to, and the recording bar that replaces the input.
use super::{motion, theme};
use crate::player::Voice;
use eframe::egui::{self, Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2, WidgetInfo, WidgetType, pos2, vec2};
use lazarus_call::dictation::{Dictation, Stage};
use lazarus_core::medias::Medias;
use std::collections::HashMap;
use std::sync::{Arc, mpsc};

pub const TOP: f32 = 48.0;
const WIDE: f32 = 280.0;
/// Points kept to draw a curve, whatever its width.
const POINTS: usize = 64;
/// A bar and its space.
const STEP: f32 = 5.0;
/// Duration beyond which a sound waits for a gesture before being downloaded.
pub const LONG: u32 = 5 * 60_000;

enum Curve {
    InProgress,
    ReadyOne { wave: Vec<f32>, duration: f64 },
    Unreadable,
}

type Analysis = (String, Option<(Vec<f32>, f64)>);

pub struct VoiceNotes {
    medias: Arc<Medias>,
    curves: HashMap<String, Curve>,
    tx: mpsc::Sender<Analysis>,
    rx: mpsc::Receiver<Analysis>,
    /// Only one at a time.
    playback: Option<(String, Voice)>,
    pub notice: Option<String>,
}

pub fn place(max: f32) -> Vec2 {
    vec2(max.min(WIDE), TOP)
}

pub fn minutes(s: f64) -> String {
    let s = s.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Centred vertical bars; `was_read`: share already listened to, from 0 to 1.
fn bars(ui: &egui::Ui, r: Rect, wave: &[f32], was_read: f32) {
    let n = (r.width() / STEP) as usize;
    for i in 0..n {
        let v = wave.get(i * wave.len() / n.max(1)).copied().unwrap_or(0.0);
        let x = r.min.x + (i as f32 + 0.5) * STEP;
        let h = (v * r.height()).max(3.0) / 2.0;
        let c = if (i as f32 + 0.5) / n as f32 <= was_read { theme::ACCENT() } else { theme::DIM() };
        ui.painter().rect_filled(Rect::from_min_max(pos2(x - 1.5, r.center().y - h), pos2(x + 1.5, r.center().y + h)), 1.5, c);
    }
}

impl VoiceNotes {
    pub fn new(medias: Arc<Medias>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self { medias, curves: HashMap::new(), tx, rx, playback: None, notice: None }
    }

    /// Cuts what is playing.
    pub fn hush(&mut self) {
        self.playback = None;
    }

    /// To be called once per pass, even when the bubble is no longer on screen.
    pub fn poll(&mut self, ctx: &egui::Context) {
        for (f, r) in self.rx.try_iter() {
            self.curves.insert(f, r.map_or(Curve::Unreadable, |(wave, duration)| Curve::ReadyOne { wave, duration }));
        }
        if let Some(heard) = self.playback.as_mut().and_then(|l| l.1.follow_up(ctx)) {
            self.playback = None;
            if !heard {
                self.notice = Some("No sound output available.".into());
            }
        }
    }

    /// `announcement`: duration in milliseconds given by the network, until the real one is known. True: save it to the
    /// disk.
    /// `queue`: where to do a long job.
    pub fn bubble(
        &mut self,
        ui: &mut egui::Ui,
        size: Vec2,
        f: &str,
        announcement: u32,
        file: impl FnOnce(Box<dyn FnOnce() + Send>),
    ) -> bool {
        let (r, _) = ui.allocate_exact_size(size, Sense::hover());
        if !ui.is_rect_visible(r) {
            return false;
        }
        if !self.curves.contains_key(f) {
            self.curves.insert(f.into(), Curve::InProgress);
            let (medias, tx, ctx, f) = (self.medias.clone(), self.tx.clone(), ui.ctx().clone(), f.to_string());
            file(Box::new(move || {
                let s = medias.read(&f).ok().and_then(|o| lazarus_voice::read(&o).ok());
                let _ = tx.send((f, s.map(|s| (s.wave(POINTS), f64::from(s.milliseconds()) / 1000.0))));
                ctx.request_repaint();
            }));
        }
        let empty = vec![];
        let (wave, duration) = match &self.curves[f] {
            Curve::ReadyOne { wave, duration } => (wave, *duration),
            Curve::InProgress => (&empty, f64::from(announcement) / 1000.0),
            Curve::Unreadable => {
                let c = r.left_center();
                ui.painter().text(c, egui::Align2::LEFT_CENTER, "The sound can't be read here", theme::regular(13.0), theme::MUTED());
                let mut u = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::right_to_left(egui::Align::Center)));
                return u.button("Save").clicked();
            }
        };
        let ready = !wave.is_empty();
        let here = self.playback.as_ref().filter(|l| l.0 == f).map(|l| &l.1);
        let (plays, awaits, position) = here.map_or((false, false, 0.0), |v| (v.plays(), v.awaits(), v.position()));

        let id = ui.id().with(("vocal", f, r.min.y as i32));
        let disc = Rect::from_min_size(r.min + vec2(0.0, 2.0), Vec2::splat(44.0));
        let b = ui.interact(disc, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let name = if plays { "Pause" } else { "Play the voice message" };
        b.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ready, format!("{name}, {}", minutes(duration))));
        let c = disc.center();
        let backdrop = if b.hovered() { theme::ACCENT().gamma_multiply(0.85) } else { theme::ACCENT() };
        ui.painter().circle_filled(c, 19.0, if ready { backdrop } else { theme::DIM() });
        if b.has_focus() {
            ui.painter().circle_stroke(c, 21.0, Stroke::new(2.0, theme::ACCENT()));
        }
        if awaits || !ready {
            egui::Spinner::new().color(theme::ON_FILL()).paint_at(ui, Rect::from_center_size(c, Vec2::splat(18.0)));
        } else if plays {
            for x in [-3.5, 3.5] {
                ui.painter().rect_filled(Rect::from_center_size(c + vec2(x, 0.0), vec2(4.0, 14.0)), 1.0, theme::ON_FILL());
            }
        } else {
            triangle(ui, c, theme::ON_FILL());
        }

        let right = 40.0;
        let wave_r = Rect::from_min_max(pos2(disc.max.x + 8.0, r.min.y + 10.0), pos2(r.max.x - right, r.max.y - 10.0));
        let w =
            ui.interact(wave_r.expand2(vec2(2.0, 10.0)), id.with("wave"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        w.widget_info(|| WidgetInfo::slider(ready, position, "Position in the voice message"));
        let was_read = if duration > 0.0 { (position / duration) as f32 } else { 0.0 };
        bars(ui, wave_r, wave, if here.is_some() { was_read } else { 0.0 });
        if w.has_focus() {
            ui.painter().rect_stroke(w.rect, 6.0, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
        }
        let t = minutes(if here.is_some() { position } else { duration.ceil() });
        ui.painter().text(r.right_center(), egui::Align2::RIGHT_CENTER, t, theme::regular(12.0), theme::MUTED());

        if !ready {
            return false;
        }
        // With the keyboard, five seconds per press.
        let mut toward =
            w.interact_pointer_pos().filter(|_| w.clicked()).map(|p| f64::from((p.x - wave_r.min.x) / wave_r.width()) * duration);
        if w.has_focus() {
            let arrows = egui::EventFilter { horizontal_arrows: true, ..Default::default() };
            ui.memory_mut(|m| m.set_focus_lock_filter(w.id, arrows));
            for (k, d) in [(egui::Key::ArrowLeft, -5.0), (egui::Key::ArrowRight, 5.0)] {
                if ui.input(|i| i.key_pressed(k)) {
                    toward = Some(position + d);
                }
            }
        }
        let toward = toward.map(|t| t.clamp(0.0, (duration - 0.05).max(0.0)));
        if toward.is_some() || b.clicked() {
            match &mut self.playback {
                Some((g, v)) if g == f => match toward {
                    Some(t) => v.go_there(t),
                    None => v.toggle(),
                },
                l => {
                    *l = self.medias.path(f).map(|p| (f.into(), Voice::open(p, toward.unwrap_or(0.0), duration, ui.ctx())));
                }
            }
            ui.ctx().request_repaint();
        }
        false
    }
}

fn triangle(ui: &egui::Ui, c: Pos2, k: Color32) {
    let t = vec![c + vec2(-5.0, -8.0), c + vec2(9.0, 0.0), c + vec2(-5.0, 8.0)];
    ui.painter().add(egui::Shape::convex_polygon(t, k, Stroke::NONE));
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gesture {
    Begin,
    Cancel,
    /// Keep the recording to listen to it again before sending it.
    HaltNow,
    Send,
}

/// Microphone button, next to the input.
pub fn button(ui: &mut egui::Ui, side: f32) -> bool {
    let (r, rep) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    let name = "Record a voice message";
    rep.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), name));
    let p = ui.painter();
    if rep.hovered() {
        p.rect_filled(r, theme::RADIUS, theme::CARD_HOVER());
    }
    if rep.has_focus() {
        p.rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    let k = if !ui.is_enabled() {
        theme::DIM()
    } else if rep.hovered() {
        theme::ACCENT()
    } else {
        theme::MUTED()
    };
    let (c, s) = (r.center(), Stroke::new(1.8, k));
    p.rect_filled(Rect::from_center_size(c + vec2(0.0, -4.0), vec2(8.0, 14.0)), 4.0, k);
    let arc = (0..=12).map(|i| {
        let t = std::f32::consts::PI * i as f32 / 12.0;
        c + vec2(7.5 * t.cos(), -2.0 + 7.5 * t.sin())
    });
    p.add(egui::Shape::line(arc.collect(), s));
    p.line_segment([c + vec2(0.0, 5.5), c + vec2(0.0, 10.0)], s);
    p.line_segment([c + vec2(-4.0, 10.0), c + vec2(4.0, 10.0)], s);
    rep.on_hover_text(name).on_disabled_hover_text("Not during a call").clicked()
}

/// Replaces the input during the recording.
pub fn registration(ui: &mut egui::Ui, d: &Dictation, gesture: &mut Option<Gesture>) -> egui::Response {
    let stage = d.stage();
    let in_progress = stage == Stage::Stored;
    ui.horizontal(|ui| {
        ui.set_min_height(44.0);
        if ui.add(egui::Button::new("Cancel").min_size(vec2(0.0, 40.0))).clicked() {
            *gesture = Some(Gesture::Cancel);
        }
        let (r, _) = ui.allocate_exact_size(vec2(12.0, 40.0), Sense::hover());
        // The red dot beats once per second; still if the system asks for fewer animations.
        let loud = !in_progress || motion::reduced() || d.duration().as_millis() % 1000 < 600;
        ui.painter().circle_filled(r.center(), 5.0, if loud { theme::NOW() } else { theme::NOW().gamma_multiply(0.35) });
        let t = if stage == Stage::Wait { "Microphone…".to_string() } else { minutes(d.duration().as_secs_f64()) };
        ui.label(RichText::new(t).font(theme::bold(14.0)).color(theme::TEXT()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let b = egui::Button::new(RichText::new("Send").color(theme::ON_FILL())).fill(theme::ACCENT()).min_size(vec2(88.0, 40.0));
            let entry = ui.memory(|m| m.focused().is_none()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.add_enabled(in_progress, b).clicked() || (entry && in_progress) {
                *gesture = Some(Gesture::Send);
            }
            if halt_now(ui, in_progress) {
                *gesture = Some(Gesture::HaltNow);
            }
            let r = ui.available_rect_before_wrap();
            let r = Rect::from_center_size(r.center(), vec2((r.width() - 8.0).max(0.0), 30.0));
            let n = (r.width() / STEP) as usize;
            // The curve comes in from the right.
            let l = d.levels(n);
            let mut wave = vec![0.0; n.saturating_sub(l.len())];
            wave.extend(l);
            bars(ui, r, &wave, 1.0);
        });
    })
    .response
}

fn halt_now(ui: &mut egui::Ui, active: bool) -> bool {
    let (r, rep) = ui.allocate_exact_size(Vec2::splat(40.0), if active { Sense::click() } else { Sense::hover() });
    let name = "Stop to listen again";
    rep.widget_info(|| WidgetInfo::labeled(WidgetType::Button, active, name));
    if rep.hovered() && active {
        ui.painter().rect_filled(r, theme::RADIUS, theme::CARD_HOVER());
    }
    if rep.has_focus() {
        ui.painter().rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    ui.painter().rect_filled(Rect::from_center_size(r.center(), Vec2::splat(14.0)), 2.0, if active { theme::TEXT() } else { theme::DIM() });
    rep.on_hover_text(name).clicked()
}
