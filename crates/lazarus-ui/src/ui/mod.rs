pub mod accounts;
pub mod call;
pub mod chat;
pub mod devices;
pub mod emoji;
pub mod extensions;
pub mod fonts;
pub mod gallery;
pub mod gifs;
pub mod icon;
pub mod list;
pub mod markdown;
pub mod motion;
pub mod pictograms;
pub mod profile;
pub mod qr;
pub mod settings;
pub mod theme;
mod tint;
pub mod voice_note;

use eframe::egui::{self, Color32};
use lazarus_core::model::Network;

/// Hue of a network's text: only Lazarus has its own, the others stay neutral, their icon is enough.
pub fn color_of(r: Network) -> Color32 {
    if r.encrypted() { theme::SEAL_COLOR() } else { theme::MUTED() }
}

/// Text on one line, emojis in colour, ending with “…” if it exceeds `wide`.
pub fn truncated(p: &egui::Painter, t: &str, font: egui::FontId, c: Color32, wide: f32) -> emoji::Text {
    emoji::text(p.ctx(), t, font, c, egui::text::TextWrapping::truncate_at_width(wide.max(0.0)))
}
