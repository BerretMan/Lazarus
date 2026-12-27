use super::theme::regular;
use eframe::egui::{self, Color32};

/// Dessine un QR code (modules noirs sur fond blanc, avec marge blanche).
pub fn dessiner(ui: &mut egui::Ui, texte: &str, taille: f32) {
    use qrcode::{Color, EcLevel, QrCode};
    let (rect, _) = ui.allocate_exact_size(egui::vec2(taille, taille), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, egui::CornerRadius::same(4), Color32::WHITE);
    let Ok(code) = QrCode::with_error_correction_level(texte.as_bytes(), EcLevel::L) else {
        p.text(rect.center(), egui::Align2::CENTER_CENTER, "QR trop grand", regular(13.0), Color32::BLACK);
        return;
    };
    let (n, marge) = (code.width(), 3.0);
    // Côté d'un module en pixels entiers : flou, un code dense ne se scanne plus.
    let d = ui.ctx().pixels_per_point();
    let c = (taille * d / (n as f32 + 2.0 * marge)).floor().max(1.0) / d;
    let marge = (taille / c - n as f32) / 2.0;
    let coin = ((rect.min + egui::vec2(marge * c, marge * c)) * d).round() / d;
    for (i, _) in code.to_colors().iter().enumerate().filter(|(_, c)| **c == Color::Dark) {
        let min = coin + egui::vec2((i % n) as f32 * c, (i / n) as f32 * c);
        p.rect_filled(egui::Rect::from_min_size(min, egui::vec2(c, c)), 0.0, Color32::BLACK);
    }
}
