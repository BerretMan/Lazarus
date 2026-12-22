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
    let c = taille / (n as f32 + 2.0 * marge);
    for (i, _) in code.to_colors().iter().enumerate().filter(|(_, c)| **c == Color::Dark) {
        let min = rect.min + egui::vec2(((i % n) as f32 + marge) * c, ((i / n) as f32 + marge) * c);
        // +0,5 px : évite les fines lignes blanches entre modules.
        p.rect_filled(egui::Rect::from_min_size(min, egui::vec2(c + 0.5, c + 0.5)), 0.0, Color32::BLACK);
    }
}
