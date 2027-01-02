use super::theme::regular;
use eframe::egui::{self, Color32};

/// Draws a QR code (black modules on a white background, with a white margin).
pub fn draw(ui: &mut egui::Ui, text: &str, size: f32) {
    use qrcode::{Color, EcLevel, QrCode};
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, egui::CornerRadius::same(4), Color32::WHITE);
    let Ok(code) = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L) else {
        p.text(rect.center(), egui::Align2::CENTER_CENTER, "QR code too large", regular(13.0), Color32::BLACK);
        return;
    };
    let (n, margin) = (code.width(), 3.0);
    // Side of a module in whole pixels: blurred, a dense code can no longer be scanned.
    let d = ui.ctx().pixels_per_point();
    let c = (size * d / (n as f32 + 2.0 * margin)).floor().max(1.0) / d;
    let margin = (size / c - n as f32) / 2.0;
    let coin = ((rect.min + egui::vec2(margin * c, margin * c)) * d).round() / d;
    for (i, _) in code.to_colors().iter().enumerate().filter(|(_, c)| **c == Color::Dark) {
        let min = coin + egui::vec2((i % n) as f32 * c, (i / n) as f32 * c);
        p.rect_filled(egui::Rect::from_min_size(min, egui::vec2(c, c)), 0.0, Color32::BLACK);
    }
}
