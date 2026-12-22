pub mod comptes;
pub mod fil;
pub mod galerie;
pub mod icone;
pub mod liste;
pub mod motion;
pub mod qr;
pub mod theme;

use eframe::egui::{self, Color32};
use lazarus_core::modele::Reseau;

/// Teinte du texte d'un réseau : seul Lazarus a la sienne, les autres restent neutres, leur icône suffit.
pub fn couleur(r: Reseau) -> Color32 {
    if r.chiffre() { theme::SCEAU() } else { theme::MUTED() }
}

/// Texte sur une ligne, terminé par « … » s'il dépasse `large`.
pub fn tronque(p: &egui::Painter, t: &str, police: egui::FontId, c: Color32, large: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(t.to_owned(), police, c);
    job.wrap = egui::text::TextWrapping::truncate_at_width(large.max(0.0));
    p.layout_job(job)
}
