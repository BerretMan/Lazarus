pub mod appareils;
pub mod appel;
pub mod comptes;
pub mod emoji;
pub mod extensions;
pub mod fiche;
pub mod fil;
pub mod galerie;
pub mod gifs;
pub mod icone;
pub mod liste;
pub mod motion;
pub mod parametres;
pub mod polices;
pub mod qr;
pub mod theme;
pub mod vocal;

use eframe::egui::{self, Color32};
use lazarus_core::modele::Reseau;

/// Teinte du texte d'un réseau : seul Lazarus a la sienne, les autres restent neutres, leur icône suffit.
pub fn couleur(r: Reseau) -> Color32 {
    if r.chiffre() { theme::SCEAU() } else { theme::MUTED() }
}

/// Texte sur une ligne, emojis en couleur, terminé par « … » s'il dépasse `large`.
pub fn tronque(p: &egui::Painter, t: &str, police: egui::FontId, c: Color32, large: f32) -> emoji::Texte {
    emoji::texte(p.ctx(), t, police, c, egui::text::TextWrapping::truncate_at_width(large.max(0.0)))
}
