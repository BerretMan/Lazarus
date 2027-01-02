//! Icon of where a conversation comes from, drawn with vectors: sharp at any size, without an image to load.
use super::theme;
use eframe::egui::{self, Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};
use lazarus_core::model::Network;

/// Hue of the network, darkened if needed so that the white drawing holds 3:1.
pub fn backdrop(r: Network) -> Color32 {
    match r {
        Network::Lazarus => theme::SEAL_COLOR(),
        Network::WhatsApp => Color32::from_rgb(0x12, 0x8C, 0x4A),
        Network::Telegram => Color32::from_rgb(0x1C, 0x84, 0xBD),
        Network::Instagram => Color32::from_rgb(0xC1, 0x35, 0x84),
        Network::GoogleMessages => Color32::from_rgb(0x4A, 0x6F, 0xD6),
        Network::Extension(_) => theme::under_white(r.added().map_or(0x5B6772, |a| a.color)),
    }
}

pub fn border(r: Network) -> Color32 {
    if r.encrypted() { theme::ON_FILL() } else { Color32::WHITE }
}

/// Disc of diameter `d`. The network's name must stay readable or be announced next to it.
pub fn draw(p: &Painter, c: Pos2, d: f32, network: Network) {
    let u = d / 40.0;
    let (k, s) = (border(network), Stroke::new(2.4 * u, border(network)));
    // 40 × 40 frame of reference centred on the disc.
    let a = |x: f32, y: f32| pos2(c.x + x * u, c.y + y * u);
    let full_shape = |pts: &[(f32, f32)]| {
        p.add(Shape::convex_polygon(pts.iter().map(|&(x, y)| a(x, y)).collect(), k, Stroke::NONE));
    };
    p.circle_filled(c, d / 2.0, backdrop(network));
    match network {
        Network::Lazarus => {
            p.rect_filled(Rect::from_center_size(a(0.0, 4.0), vec2(17.0, 13.0) * u), 2.5 * u, k);
            // Shackle: two uprights and a half-circle.
            let mut shackle = vec![a(-5.5, -2.0)];
            shackle.extend((0..=12).map(|i| {
                let t = std::f32::consts::PI * (1.0 + i as f32 / 12.0);
                a(5.5 * t.cos(), -5.5 + 5.5 * t.sin())
            }));
            shackle.push(a(5.5, -2.0));
            p.add(Shape::line(shackle, s));
        }
        Network::WhatsApp => {
            p.circle_stroke(a(0.5, -0.5), 11.0 * u, s);
            full_shape(&[(-9.8, 3.6), (-4.4, 9.2), (-12.0, 11.8)]);
            // Handset: a thin arc between two thick ends.
            let arc = (0..=10).map(|i| {
                let t = i as f32 / 10.0;
                let (g, h) = ((1.0 - t) * (1.0 - t), 2.0 * t * (1.0 - t));
                a(g * -4.0 + h * -3.2 + t * t * 5.0, g * -4.4 + h * 3.6 + t * t * 3.8)
            });
            p.add(Shape::line(arc.collect(), Stroke::new(2.6 * u, k)));
            p.line_segment([a(-4.4, -5.2), a(-3.2, -2.4)], Stroke::new(4.0 * u, k));
            p.line_segment([a(3.0, 3.0), a(5.8, 4.4)], Stroke::new(4.0 * u, k));
        }
        Network::Telegram => {
            full_shape(&[(-12.5, -0.6), (11.0, -9.6), (-4.6, 3.0)]);
            full_shape(&[(11.0, -9.6), (7.0, 10.0), (-2.0, 3.6)]);
            full_shape(&[(-4.6, 3.0), (-1.2, 5.2), (-3.6, 9.4)]);
        }
        Network::Instagram => {
            p.rect_stroke(Rect::from_center_size(c, vec2(21.0, 21.0) * u), 6.0 * u, s, StrokeKind::Middle);
            p.circle_stroke(c, 5.0 * u, s);
            p.circle_filled(a(6.0, -6.0), 1.6 * u, k);
        }
        Network::GoogleMessages => {
            // Bubble and its lines of text.
            p.rect_filled(Rect::from_center_size(a(0.0, -1.5), vec2(23.0, 17.0) * u), 4.0 * u, k);
            full_shape(&[(-9.0, 5.0), (-1.0, 5.0), (-9.0, 12.0)]);
            for (y, x) in [(-4.5, 7.0), (0.5, 3.0)] {
                p.line_segment([a(-7.0, y), a(x, y)], Stroke::new(2.2 * u, backdrop(network)));
            }
        }
        // First letter of its name.
        Network::Extension(_) => {
            let t = network.name().chars().next().unwrap_or('?').to_uppercase().to_string();
            p.text(c, egui::Align2::CENTER_CENTER, t, egui::FontId::new(22.0 * u, egui::FontFamily::Name("bold".into())), k);
        }
    }
}

/// Side of the call button: 44 pt for the finger, like the rest.
pub const BUTTON: f32 = 44.0;

/// Telephone handset, `d` wide; `hung_up`: lying down.
pub fn draw_handset(p: &Painter, c: Pos2, d: f32, k: Color32, hung_up: bool) {
    let u = d / 24.0;
    // Drawn lying down, hollow side below; off the hook, it stands up.
    let r = egui::emath::Rot2::from_angle(if hung_up { 0.0 } else { -0.75 * std::f32::consts::PI });
    let a = |x: f32, y: f32| c + r * vec2(x * u, y * u);
    let arc = (0..=14).map(|i| {
        let t = std::f32::consts::PI * (1.18 + 0.64 * i as f32 / 14.0);
        a(11.0 * t.cos(), 5.5 + 10.0 * t.sin())
    });
    p.add(Shape::line(arc.collect(), Stroke::new(4.2 * u, k)));
    for s in [-1.0, 1.0] {
        p.add(Shape::convex_polygon(
            [(5.6, -0.8), (11.6, 0.6), (11.2, 5.0), (5.8, 3.8)].iter().map(|(x, y)| a(s * x, *y)).collect(),
            k,
            Stroke::new(1.4 * u, k),
        ));
    }
}

/// Round button with a handset. `hung_up`: filled and red.
pub fn combine(ui: &mut egui::Ui, name: &str, active: bool, hung_up: bool) -> egui::Response {
    let (r, rep) = ui.allocate_exact_size(vec2(BUTTON, BUTTON), if active { egui::Sense::click() } else { egui::Sense::hover() });
    rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, active, name));
    let (p, hover_fill) = (ui.painter(), active && (rep.hovered() || rep.is_pointer_button_down_on()));
    let k = if hung_up {
        p.circle_filled(r.center(), BUTTON / 2.0, if hover_fill { theme::NOW().gamma_multiply(0.85) } else { theme::NOW() });
        theme::ON_FILL()
    } else {
        if hover_fill {
            p.circle_filled(r.center(), BUTTON / 2.0, theme::PRESS());
        }
        if active { theme::ACCENT() } else { theme::DIM() }
    };
    if rep.has_focus() {
        p.circle_stroke(r.center(), BUTTON / 2.0 + 1.0, Stroke::new(2.0, theme::ACCENT()));
    }
    draw_handset(p, r.center(), 20.0, k, hung_up);
    let rep = rep.on_hover_text(name);
    if active { rep.on_hover_cursor(egui::CursorIcon::PointingHand) } else { rep }
}
