//! Pictograms of the interface, drawn with vectors like the networks' icons.
use super::theme;
use eframe::egui::{self, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2, pos2, vec2};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pictogram {
    Messages,
    Accounts,
    Extensions,
    Settings,
    Search,
    Send,
    DropOff,
}

/// Centred on `c`, in a square of side `d`.
pub fn draw(p: &Painter, x: Pictogram, c: Pos2, d: f32, k: Color32) {
    let u = d / 24.0;
    let s = Stroke::new(1.9 * u, k);
    let a = |x: f32, y: f32| pos2(c.x + x * u, c.y + y * u);
    let arc = |o: (f32, f32), r: f32, de: f32, toward: f32| -> Vec<Pos2> {
        let angle = |i: i32| (de + (toward - de) * i as f32 / 14.0).to_radians();
        (0..=14).map(|i| a(o.0 + r * angle(i).cos(), o.1 + r * angle(i).sin())).collect()
    };
    match x {
        Pictogram::Messages => {
            p.rect_stroke(Rect::from_min_max(a(-9.5, -8.5), a(9.5, 5.5)), 4.5 * u, s, StrokeKind::Middle);
            p.add(Shape::convex_polygon(vec![a(-5.0, 5.0), a(0.5, 5.0), a(-5.0, 10.0)], k, Stroke::NONE));
            p.line_segment([a(-4.5, -3.5), a(4.5, -3.5)], s);
            p.line_segment([a(-4.5, 0.5), a(1.5, 0.5)], s);
        }
        Pictogram::Accounts => {
            p.circle_stroke(a(0.0, -4.5), 4.2 * u, s);
            p.add(Shape::line(arc((0.0, 10.0), 8.5, 190.0, 350.0), s));
        }
        Pictogram::Extensions => {
            for (x, y) in [(-5.2, -5.2), (-5.2, 5.2), (5.2, 5.2)] {
                p.rect_stroke(Rect::from_center_size(a(x, y), Vec2::splat(7.4 * u)), 2.0 * u, s, StrokeKind::Middle);
            }
            p.line_segment([a(5.2, -9.2), a(5.2, -1.2)], s);
            p.line_segment([a(1.2, -5.2), a(9.2, -5.2)], s);
        }
        Pictogram::Settings => {
            for (y, x) in [(-6.5, 3.5), (0.0, -4.0), (6.5, 1.5)] {
                p.line_segment([a(-9.5, y), a(x - 2.8, y)], s);
                p.line_segment([a(x + 2.8, y), a(9.5, y)], s);
                p.circle_stroke(a(x, y), 2.6 * u, s);
            }
        }
        Pictogram::Search => {
            p.circle_stroke(a(-1.8, -1.8), 6.4 * u, s);
            p.line_segment([a(3.0, 3.0), a(8.5, 8.5)], s);
        }
        Pictogram::Send => {
            // Two triangles: a concave polygon can't be filled.
            p.add(Shape::convex_polygon(vec![a(-8.5, -8.0), a(10.0, 0.0), a(-5.0, 0.0)], k, Stroke::NONE));
            p.add(Shape::convex_polygon(vec![a(-8.5, 8.0), a(-5.0, 0.0), a(10.0, 0.0)], k, Stroke::NONE));
        }
        Pictogram::DropOff => {
            p.line_segment([a(0.0, -9.0), a(0.0, 3.0)], s);
            p.line(vec![a(-4.5, -1.5), a(0.0, 3.2), a(4.5, -1.5)], s);
            p.line(vec![a(-9.0, 3.5), a(-9.0, 9.0), a(9.0, 9.0), a(9.0, 3.5)], s);
        }
    }
}

/// Navigation entry: pictogram, name below, and the count of what is waiting.
pub fn entry(ui: &mut egui::Ui, x: Pictogram, name: &str, here: bool, awaits: u32, size: Vec2) -> bool {
    let (r, rep) = ui.allocate_exact_size(size, egui::Sense::click());
    let said = if awaits > 0 { format!("{name}, {awaits} unread") } else { name.to_string() };
    rep.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, here, &said));
    let t = ui.ctx().animate_bool_with_time(rep.id, here, if super::motion::reduced() { 0.0 } else { 0.15 });
    let p = ui.painter();
    let c = pos2(r.center().x, r.top() + size.y * 0.38);
    // A badge stretches behind the pictogram of the open page.
    let backdrop = Rect::from_center_size(c, vec2(30.0 + 24.0 * t, 30.0));
    if t > 0.0 {
        p.rect_filled(backdrop, 15.0, theme::accent_wash().gamma_multiply(t));
    } else if rep.hovered() {
        p.rect_filled(Rect::from_center_size(c, vec2(54.0, 30.0)), 15.0, theme::CARD_HOVER());
    }
    if rep.has_focus() {
        p.rect_stroke(r.shrink(2.0), theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), StrokeKind::Inside);
    }
    let k = if here { theme::ACCENT() } else { theme::MUTED() };
    draw(p, x, c, 20.0, k);
    let tone = if here { theme::TEXT() } else { theme::MUTED() };
    let font = if here { theme::bold(11.5) } else { theme::regular(11.5) };
    p.text(pos2(c.x, c.y + 18.0), egui::Align2::CENTER_TOP, name, font, tone);
    if awaits > 0 {
        let g = p.layout_no_wrap(if awaits > 99 { "99+".into() } else { awaits.to_string() }, theme::bold(10.5), theme::ON_FILL());
        let b = Rect::from_center_size(c + vec2(18.0, -10.0), vec2((g.size().x + 9.0).max(17.0), 17.0));
        p.rect_filled(b.expand(2.0), CornerRadius::same(11), theme::CARBON());
        p.rect_filled(b, CornerRadius::same(9), theme::ACCENT());
        p.galley(b.center() - g.size() / 2.0, g, theme::ON_FILL());
    }
    rep.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Filled round button (send, confirm an edit).
pub fn disc(ui: &mut egui::Ui, x: Pictogram, name: &str, side: f32, active: bool) -> bool {
    let direction = if active { egui::Sense::click() } else { egui::Sense::hover() };
    let (r, rep) = ui.allocate_exact_size(Vec2::splat(side), direction);
    rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, active, name));
    let t = ui.ctx().animate_bool_with_time(rep.id, active, if super::motion::reduced() { 0.0 } else { 0.12 });
    let (p, c) = (ui.painter(), r.center());
    let full_shape = if rep.is_pointer_button_down_on() {
        theme::ACCENT().gamma_multiply(0.8)
    } else if rep.hovered() && active {
        theme::ACCENT().lerp_to_gamma(Color32::WHITE, 0.14)
    } else {
        theme::ACCENT()
    };
    p.circle_filled(c, side / 2.0 - 2.0, theme::CARD_HOVER().lerp_to_gamma(full_shape, t));
    if rep.has_focus() {
        p.circle_stroke(c, side / 2.0, Stroke::new(2.0, theme::ACCENT()));
    }
    draw(p, x, c + vec2(1.0, 0.0), side * 0.46, theme::DIM().lerp_to_gamma(theme::ON_FILL(), t));
    let rep = rep.on_hover_text(name);
    if active { rep.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() } else { false }
}
