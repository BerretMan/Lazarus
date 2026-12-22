//! Fil d'une conversation et saisie.
use super::{couleur, liste, theme};
use eframe::egui::{self, Key, Modifiers, RichText};
use lazarus_core::modele::{Conversation, Etat, Message};

#[derive(Default)]
pub struct Actions {
    pub envoyer: bool,
    pub renvoyer: Option<String>,
    pub retour: bool,
    pub details: bool,
}

/// Bouton retour 44 x 44, chevron dessiné.
pub fn retour(ui: &mut egui::Ui) -> bool {
    let (r, rep) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::click());
    rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Retour"));
    if rep.hovered() || rep.is_pointer_button_down_on() {
        ui.painter().circle_filled(r.center(), 22.0, theme::PRESS());
    }
    let (c, s) = (r.center(), egui::Stroke::new(2.4, theme::ACCENT()));
    ui.painter().line_segment([c + egui::vec2(4.0, -9.0), c + egui::vec2(-5.0, 0.0)], s);
    ui.painter().line_segment([c + egui::vec2(-5.0, 0.0), c + egui::vec2(4.0, 9.0)], s);
    rep.clicked()
}

pub fn entete(ui: &mut egui::Ui, c: &Conversation, mobile: bool, a: &mut Actions) {
    ui.horizontal(|ui| {
        if mobile && retour(ui) {
            a.retour = true;
        }
        ui.vertical(|ui| {
            ui.spacing_mut().interact_size.y = 0.0;
            ui.add(egui::Label::new(RichText::new(&c.titre).font(theme::bold(18.0))).truncate());
            ui.horizontal(|ui| {
                if c.cle.reseau.chiffre() {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(12.0, 14.0), egui::Sense::hover());
                    liste::cadenas(ui.painter(), r.center(), couleur(c.cle.reseau));
                }
                let t = if c.cle.reseau.chiffre() { "Chiffré de bout en bout" } else { c.cle.reseau.nom() };
                ui.label(RichText::new(t).font(theme::regular(13.0)).color(couleur(c.cle.reseau)));
            });
        });
        if c.cle.reseau.chiffre() {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                a.details |= ui.button("Vérifier").on_hover_text("Numéro de sécurité").clicked();
            });
        }
    });
}

/// Zone de saisie : Entrée envoie, Maj+Entrée passe à la ligne (sur téléphone, le bouton envoie).
pub fn saisie(ui: &mut egui::Ui, brouillon: &mut String, reseau: &str, mobile: bool, a: &mut Actions) -> egui::Response {
    ui.horizontal(|ui| {
        let l = (ui.available_width() - 104.0).max(80.0);
        let rep = egui::ScrollArea::vertical()
            .id_salt("saisie")
            .max_height(120.0)
            .show(ui, |ui| {
                let mut e = egui::TextEdit::multiline(brouillon)
                    .hint_text(format!("Message via {reseau}"))
                    .desired_rows(1)
                    .desired_width(l)
                    .margin(egui::vec2(10.0, 9.0));
                if !mobile {
                    e = e.return_key(egui::KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter));
                }
                ui.add(e)
            })
            .inner;
        if !mobile && rep.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift) {
            a.envoyer = true;
        }
        let b = egui::Button::new(RichText::new("Envoyer").color(theme::ON_FILL())).fill(theme::ACCENT()).min_size(egui::vec2(88.0, 40.0));
        a.envoyer |= ui.add_enabled(!brouillon.trim().is_empty(), b).clicked();
        rep
    })
    .inner
}

pub fn messages(ui: &mut egui::Ui, c: &Conversation, l: &[Message], a: &mut Actions) {
    egui::ScrollArea::vertical().id_salt(("fil", &c.cle)).auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
        ui.add_space(8.0);
        if l.is_empty() {
            ui.vertical_centered(|ui| ui.label(RichText::new("Écrivez le premier message.").color(theme::MUTED())));
        }
        let large = ui.available_width();
        ui.spacing_mut().item_spacing.y = 3.0;
        let mut avant: Option<&Message> = None;
        for m in l {
            let meme = avant.is_some_and(|p| p.moi == m.moi && p.auteur == m.auteur);
            if avant.is_none_or(|p| liste::jour(p.date) != liste::jour(m.date)) {
                ui.add_space(8.0);
                ui.vertical_centered(|ui| ui.label(RichText::new(liste::jour(m.date)).font(theme::bold(12.0)).color(theme::MUTED())));
            }
            ui.add_space(if meme { 0.0 } else { 8.0 });
            let sens = if m.moi { egui::Layout::right_to_left(egui::Align::Min) } else { egui::Layout::left_to_right(egui::Align::Min) };
            ui.with_layout(sens, |ui| {
                ui.set_max_width(large);
                bulle(ui, c, m, large, !meme && c.groupe && !m.moi, a);
            });
            avant = Some(m);
        }
        ui.add_space(8.0);
    });
}

fn etat(e: Etat) -> (&'static str, egui::Color32) {
    match e {
        Etat::Echec => ("Non envoyé", theme::NOW()),
        Etat::EnCours => ("Envoi…", theme::MUTED()),
        Etat::Envoye => ("Envoyé", theme::MUTED()),
        Etat::Lu => ("Lu", theme::MUTED()),
    }
}

fn bulle(ui: &mut egui::Ui, c: &Conversation, m: &Message, large: f32, auteur: bool, a: &mut Actions) {
    let fond = match (m.moi, c.cle.reseau.chiffre()) {
        (true, true) => theme::sceau_fond(),
        (true, false) => theme::accent_wash(),
        _ => theme::CARD(),
    };
    let bord = if m.etat == Etat::Echec { theme::NOW() } else { egui::Color32::TRANSPARENT };
    let mut pied = liste::heure(m.date);
    if m.moi {
        pied = format!("{pied}  {}", etat(m.etat).0);
    }
    // La bulle épouse son contenu : on mesure d'abord, sinon un placement à droite l'étirerait.
    let max = (large * 0.78).clamp(120.0, 560.0);
    let corps = egui::TextStyle::Body.resolve(ui.style());
    let mesure = |t: &str, f: egui::FontId| ui.painter().layout(t.to_owned(), f, theme::TEXT(), max).size().x;
    let nom = if auteur { m.auteur.as_str() } else { "" };
    let l = mesure(&m.texte, corps).max(mesure(&pied, theme::regular(12.0))).max(mesure(nom, theme::bold(13.0))).ceil() + 1.0;
    let cadre = egui::Frame::new().fill(fond).stroke(egui::Stroke::new(1.0, bord)).corner_radius(14);
    cadre.inner_margin(egui::Margin::symmetric(13, 8)).show(ui, |ui| {
        ui.allocate_ui_with_layout(egui::vec2(l, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_width(l);
            ui.spacing_mut().item_spacing.y = 3.0;
            if !nom.is_empty() {
                ui.label(RichText::new(nom).font(theme::bold(13.0)).color(theme::ACCENT()));
            }
            // Texte brut : rien de ce qui vient du réseau n'est interprété.
            ui.add(egui::Label::new(&m.texte).wrap().selectable(true));
            ui.label(RichText::new(pied).font(theme::regular(12.0)).color(if m.moi { etat(m.etat).1 } else { theme::MUTED() }));
        });
    });
    if m.etat == Etat::Echec && ui.button("Renvoyer").clicked() {
        a.renvoyer = Some(m.id.clone());
    }
}
