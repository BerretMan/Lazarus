//! Icône de provenance d'une conversation, dessinée en vecteurs : nette à toute taille, sans image à charger.
use super::theme;
use eframe::egui::{self, Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};
use lazarus_core::modele::Reseau;

/// Teinte du réseau, assombrie au besoin pour que le dessin blanc tienne 3:1.
pub fn fond(r: Reseau) -> Color32 {
    match r {
        Reseau::Lazarus => theme::SCEAU(),
        Reseau::WhatsApp => Color32::from_rgb(0x12, 0x8C, 0x4A),
        Reseau::Telegram => Color32::from_rgb(0x1C, 0x84, 0xBD),
        Reseau::Instagram => Color32::from_rgb(0xC1, 0x35, 0x84),
        Reseau::GoogleMessages => Color32::from_rgb(0x4A, 0x6F, 0xD6),
    }
}

pub fn trait_(r: Reseau) -> Color32 {
    if r.chiffre() { theme::ON_FILL() } else { Color32::WHITE }
}

/// Disque de diamètre `d`. Le nom du réseau doit rester lisible ou annoncé à côté.
pub fn dessiner(p: &Painter, c: Pos2, d: f32, reseau: Reseau) {
    let u = d / 40.0;
    let (k, s) = (trait_(reseau), Stroke::new(2.4 * u, trait_(reseau)));
    // Repère de 40 × 40 centré sur le disque.
    let a = |x: f32, y: f32| pos2(c.x + x * u, c.y + y * u);
    let plein = |pts: &[(f32, f32)]| {
        p.add(Shape::convex_polygon(pts.iter().map(|&(x, y)| a(x, y)).collect(), k, Stroke::NONE));
    };
    p.circle_filled(c, d / 2.0, fond(reseau));
    match reseau {
        Reseau::Lazarus => {
            p.rect_filled(Rect::from_center_size(a(0.0, 4.0), vec2(17.0, 13.0) * u), 2.5 * u, k);
            // Anse : deux montants et un demi-cercle.
            let mut anse = vec![a(-5.5, -2.0)];
            anse.extend((0..=12).map(|i| {
                let t = std::f32::consts::PI * (1.0 + i as f32 / 12.0);
                a(5.5 * t.cos(), -5.5 + 5.5 * t.sin())
            }));
            anse.push(a(5.5, -2.0));
            p.add(Shape::line(anse, s));
        }
        Reseau::WhatsApp => {
            p.circle_stroke(a(0.5, -0.5), 11.0 * u, s);
            plein(&[(-9.8, 3.6), (-4.4, 9.2), (-12.0, 11.8)]);
            // Combiné : un arc fin entre deux bouts épais.
            let arc = (0..=10).map(|i| {
                let t = i as f32 / 10.0;
                let (g, h) = ((1.0 - t) * (1.0 - t), 2.0 * t * (1.0 - t));
                a(g * -4.0 + h * -3.2 + t * t * 5.0, g * -4.4 + h * 3.6 + t * t * 3.8)
            });
            p.add(Shape::line(arc.collect(), Stroke::new(2.6 * u, k)));
            p.line_segment([a(-4.4, -5.2), a(-3.2, -2.4)], Stroke::new(4.0 * u, k));
            p.line_segment([a(3.0, 3.0), a(5.8, 4.4)], Stroke::new(4.0 * u, k));
        }
        Reseau::Telegram => {
            plein(&[(-12.5, -0.6), (11.0, -9.6), (-4.6, 3.0)]);
            plein(&[(11.0, -9.6), (7.0, 10.0), (-2.0, 3.6)]);
            plein(&[(-4.6, 3.0), (-1.2, 5.2), (-3.6, 9.4)]);
        }
        Reseau::Instagram => {
            p.rect_stroke(Rect::from_center_size(c, vec2(21.0, 21.0) * u), 6.0 * u, s, StrokeKind::Middle);
            p.circle_stroke(c, 5.0 * u, s);
            p.circle_filled(a(6.0, -6.0), 1.6 * u, k);
        }
        Reseau::GoogleMessages => {
            // Bulle et ses lignes de texte.
            p.rect_filled(Rect::from_center_size(a(0.0, -1.5), vec2(23.0, 17.0) * u), 4.0 * u, k);
            plein(&[(-9.0, 5.0), (-1.0, 5.0), (-9.0, 12.0)]);
            for (y, x) in [(-4.5, 7.0), (0.5, 3.0)] {
                p.line_segment([a(-7.0, y), a(x, y)], Stroke::new(2.2 * u, fond(reseau)));
            }
        }
    }
}

/// Côté du bouton d'appel : 44 pt au doigt, comme le reste.
pub const BOUTON: f32 = 44.0;

/// Combiné de téléphone, `d` de large ; `raccroche` : couché.
pub fn dessiner_combine(p: &Painter, c: Pos2, d: f32, k: Color32, raccroche: bool) {
    let u = d / 24.0;
    // Dessiné couché, creux vers le bas ; décroché, il se redresse.
    let r = egui::emath::Rot2::from_angle(if raccroche { 0.0 } else { -0.75 * std::f32::consts::PI });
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

/// Bouton rond à combiné. `raccroche` : plein et rouge.
pub fn combine(ui: &mut egui::Ui, nom: &str, actif: bool, raccroche: bool) -> egui::Response {
    let (r, rep) = ui.allocate_exact_size(vec2(BOUTON, BOUTON), if actif { egui::Sense::click() } else { egui::Sense::hover() });
    rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, actif, nom));
    let (p, survol) = (ui.painter(), actif && (rep.hovered() || rep.is_pointer_button_down_on()));
    let k = if raccroche {
        p.circle_filled(r.center(), BOUTON / 2.0, if survol { theme::NOW().gamma_multiply(0.85) } else { theme::NOW() });
        theme::ON_FILL()
    } else {
        if survol {
            p.circle_filled(r.center(), BOUTON / 2.0, theme::PRESS());
        }
        if actif { theme::ACCENT() } else { theme::DIM() }
    };
    if rep.has_focus() {
        p.circle_stroke(r.center(), BOUTON / 2.0 + 1.0, Stroke::new(2.0, theme::ACCENT()));
    }
    dessiner_combine(p, r.center(), 20.0, k, raccroche);
    let rep = rep.on_hover_text(nom);
    if actif { rep.on_hover_cursor(egui::CursorIcon::PointingHand) } else { rep }
}
