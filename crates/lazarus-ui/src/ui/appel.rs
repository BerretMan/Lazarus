//! Barre d'appel, en haut de la fenêtre : la conversation reste utilisable dessous.
use super::theme::{self, Role};
use super::{icone, tronque};
use eframe::egui::{self, RichText, vec2};
use lazarus_appel::{Etape, Vue};

/// Réglage : « oui » si ma voix est déformée dans les appels.
pub const DEFORMER: &str = "voix_deformee";

pub enum Action {
    Repondre,
    /// Ou refuser, ou renoncer.
    Raccrocher,
    Muet(bool),
    Deformer(bool),
    /// Ouvrir la conversation de ce contact.
    Montrer(String),
}

fn etat(v: &Vue) -> (String, egui::Color32) {
    let calme = theme::MUTED();
    match v.etape {
        Etape::Appelle => ("Appel…".into(), calme),
        Etape::Sonne => ("Vous appelle, chiffré de bout en bout".into(), calme),
        Etape::Relie => ("Connexion…".into(), calme),
        Etape::Parle { instable: true, .. } => ("Liaison instable…".into(), theme::WARN()),
        Etape::Parle { sans_micro: true, .. } => ("Aucun micro : on ne vous entend pas".into(), theme::WARN()),
        Etape::Parle { .. } => {
            let s = v.duree.as_secs();
            let t = if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) };
            (format!("{t}, chiffré de bout en bout"), theme::SCEAU())
        }
    }
}

/// Interrupteur et son nom, sur une ligne : les deux se cliquent.
fn option(ui: &mut egui::Ui, mut oui: bool, nom: &str) -> Option<bool> {
    let avant = oui;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        theme::interrupteur(ui, &mut oui, theme::ACCENT());
        let t = egui::Label::new(RichText::new(nom).font(theme::bold(13.0))).selectable(false).sense(egui::Sense::click());
        if ui.add(t).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            oui = !oui;
        }
    });
    (oui != avant).then_some(oui)
}

pub fn barre(ui: &mut egui::Ui, v: &Vue, nom: &str, deformer: bool, mobile: bool) -> Option<Action> {
    let mut a = None;
    let sonne = v.etape == Etape::Sonne;
    let options = |ui: &mut egui::Ui, a: &mut Option<Action>| {
        if let Some(x) = option(ui, deformer, "Déformer ma voix") {
            *a = Some(Action::Deformer(x));
        }
        // Pas encore pendant la connexion : l'interrupteur serait sous le doigt qui vient de répondre.
        if !matches!(v.etape, Etape::Sonne | Etape::Relie) {
            ui.add_space(12.0);
            if let Some(x) = option(ui, v.muet, "Micro coupé") {
                *a = Some(Action::Muet(x));
            }
        }
    };
    ui.horizontal(|ui| {
        ui.set_min_height(icone::BOUTON);
        let (t, couleur) = etat(v);
        // Réservé aux boutons de droite, et aux interrupteurs s'ils tiennent sur la même ligne.
        let droite = if sonne { 220.0 } else { 60.0 } + if mobile { 0.0 } else { 340.0 };
        let large = (ui.available_width() - droite).max(80.0);
        let r = ui
            .allocate_ui_with_layout(vec2(large, icone::BOUTON), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(large);
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.spacing_mut().interact_size.y = 0.0;
                ui.add_space(3.0);
                tronque(ui.painter(), nom, theme::bold(16.0), theme::TEXT(), large).afficher(ui, false);
                tronque(ui.painter(), &t, theme::regular(13.0), couleur, large).afficher(ui, false);
            })
            .response;
        let r = r.interact(egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{nom}, {t}. Ouvrir la conversation")));
        if r.clicked() {
            a = Some(Action::Montrer(v.conv.clone()));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if sonne {
                // À la place de « Raccrocher » : un double-clic sur « Répondre » ne coupe pas l'appel.
                if theme::bouton(ui, "Refuser", Role::Destructive, theme::NOW(), true) {
                    a = Some(Action::Raccrocher);
                }
                if theme::bouton(ui, "Répondre", Role::Primary, theme::OK(), true) {
                    a = Some(Action::Repondre);
                }
            } else if icone::combine(ui, "Raccrocher", true, true).clicked() {
                a = Some(Action::Raccrocher);
            }
            if !mobile {
                ui.add_space(14.0);
                ui.allocate_ui_with_layout(vec2(320.0, icone::BOUTON), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    options(ui, &mut a);
                });
            }
        });
    });
    if mobile {
        ui.add_space(6.0);
        ui.horizontal(|ui| options(ui, &mut a));
    }
    a
}
