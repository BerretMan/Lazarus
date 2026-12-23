//! Fil d'une conversation et saisie.
use super::{couleur, emoji, icone, liste, theme, tronque};
use eframe::egui::{self, Key, Modifiers, RichText};
use lazarus_core::base::Contact;
use lazarus_core::modele::{Conversation, Etat, Message};

#[derive(Default)]
pub struct Actions {
    pub envoyer: bool,
    pub renvoyer: Option<String>,
    pub retour: bool,
    pub details: bool,
    pub accepter: bool,
    pub bloquer: bool,
    pub verifie: Option<bool>,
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

pub fn entete(ui: &mut egui::Ui, c: &Conversation, contact: Option<&Contact>, fiche: bool, mobile: bool, a: &mut Actions) {
    ui.horizontal(|ui| {
        if mobile && retour(ui) {
            a.retour = true;
        }
        ui.vertical(|ui| {
            ui.spacing_mut().interact_size.y = 0.0;
            tronque(ui.painter(), &c.titre, theme::bold(18.0), theme::TEXT(), ui.available_width()).afficher(ui, false);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                icone::dessiner(ui.painter(), r.center(), 18.0, c.cle.reseau);
                let t = match (c.cle.reseau.chiffre(), contact.is_some_and(|k| k.verifie)) {
                    (true, true) => "Chiffré, contact vérifié",
                    (true, false) => "Chiffré de bout en bout",
                    _ => c.cle.reseau.nom(),
                };
                ui.label(RichText::new(t).font(theme::regular(13.0)).color(couleur(c.cle.reseau)));
            });
        });
        if c.cle.reseau.chiffre() {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                a.details |= ui.button(if fiche { "Fermer" } else { "Contact" }).on_hover_text("Numéro de sécurité et blocage").clicked();
            });
        }
    });
}

/// Remplace la saisie tant que l'inconnu n'est pas accepté.
pub fn demande(ui: &mut egui::Ui, nom: &str, a: &mut Actions) {
    theme::card(ui, egui::Margin::same(14), |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(format!("{nom} veut vous écrire")).font(theme::bold(16.0)));
        ui.label(RichText::new("Ce nom est choisi par la personne. Acceptez seulement si vous la connaissez.").color(theme::MUTED()));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            a.accepter |= theme::bouton(ui, "Accepter", theme::Role::Primary, theme::ACCENT(), false);
            a.bloquer |= theme::bouton(ui, "Bloquer", theme::Role::Destructive, theme::ACCENT(), false);
        });
    });
}

/// Page du contact : numéro de sécurité à comparer, et blocage.
pub fn fiche(ui: &mut egui::Ui, nom: &str, k: Option<&Contact>, bloquer: &mut bool, a: &mut Actions) {
    egui::ScrollArea::vertical().id_salt("fiche").auto_shrink([false, false]).show(ui, |ui| {
        ui.set_max_width(ui.available_width().min(560.0));
        ui.add_space(8.0);
        ui.label(RichText::new("Numéro de sécurité").font(theme::bold(17.0)));
        match k.filter(|k| !k.securite.is_empty()) {
            None => {
                ui.label(RichText::new("Il apparaîtra après le premier message échangé.").color(theme::MUTED()));
            }
            Some(k) => {
                ui.label(RichText::new(format!("Comparez ces chiffres avec ceux de {nom}, de vive voix ou côte à côte. S'ils sont identiques, personne ne s'est glissé entre vous.")).color(theme::MUTED()));
                ui.add_space(8.0);
                // Le sceau de la conversation : douze groupes de cinq chiffres, lisibles à voix haute.
                theme::card_ex(ui, theme::sceau_fond(), egui::Stroke::new(1.0, theme::SCEAU()), 14, egui::Margin::same(16), |ui| {
                    let groupes: Vec<&str> = (0..12).filter_map(|i| k.securite.get(i * 5..i * 5 + 5)).collect();
                    egui::Grid::new("securite").num_columns(4).spacing([18.0, 10.0]).show(ui, |ui| {
                        for ligne in groupes.chunks(4) {
                            ligne.iter().for_each(|g| {
                                ui.label(RichText::new(*g).font(theme::mono_bold(18.0)).color(theme::TEXT()));
                            });
                            ui.end_row();
                        }
                    });
                });
                ui.add_space(10.0);
                let mut v = k.verifie;
                if theme::reglage(ui, &mut v, "Contact vérifié", Some("À activer après avoir comparé les chiffres."), theme::ACCENT()) {
                    a.verifie = Some(v);
                }
            }
        }
        ui.add_space(20.0);
        if !*bloquer {
            *bloquer = theme::bouton(ui, "Bloquer ce contact…", theme::Role::Normal, theme::ACCENT(), false);
            return;
        }
        ui.label(format!("Bloquer {nom} et effacer cette conversation de cet appareil ? Ses messages ne vous parviendront plus."));
        ui.horizontal(|ui| {
            if theme::bouton(ui, "Annuler", theme::Role::Normal, theme::ACCENT(), false) {
                *bloquer = false;
            }
            a.bloquer |= theme::bouton(ui, "Bloquer", theme::Role::Destructive, theme::ACCENT(), false);
        });
    });
}

/// Zone de saisie : Entrée envoie, Maj+Entrée passe à la ligne (sur téléphone, le bouton envoie).
pub fn saisie(ui: &mut egui::Ui, brouillon: &mut String, reseau: &str, mobile: bool, a: &mut Actions) -> egui::Response {
    let r = ui.horizontal(|ui| {
        let l = (ui.available_width() - 104.0 - emoji::cote_bouton(mobile) - 8.0).max(80.0);
        let rep = egui::ScrollArea::vertical()
            .id_salt("saisie")
            .max_height(120.0)
            .show(ui, |ui| {
                emoji::champ(ui, brouillon, |e| {
                    let e = e.hint_text(format!("Message via {reseau}")).desired_rows(1).desired_width(l).margin(egui::vec2(10.0, 9.0));
                    if mobile { e } else { e.return_key(egui::KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter)) }
                })
            })
            .inner;
        if !mobile && rep.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift) {
            a.envoyer = true;
        }
        emoji::bouton(ui, mobile);
        let b = egui::Button::new(RichText::new("Envoyer").color(theme::ON_FILL())).fill(theme::ACCENT()).min_size(egui::vec2(88.0, 40.0));
        a.envoyer |= ui.add_enabled(!brouillon.trim().is_empty(), b).clicked();
        rep
    });
    emoji::panneau(ui, brouillon, mobile);
    r.inner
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
    let mesure = |t: &str, f: egui::FontId, c| emoji::texte(ui.ctx(), t, f, c, egui::text::TextWrapping::wrap_at_width(max));
    let corps = mesure(&m.texte, emoji::corps(&m.texte, egui::TextStyle::Body.resolve(ui.style())), theme::TEXT());
    let nom = if auteur { m.auteur.as_str() } else { "" };
    let nom = mesure(nom, theme::bold(13.0), theme::ACCENT());
    let pied = mesure(&pied, theme::regular(12.0), if m.moi { etat(m.etat).1 } else { theme::MUTED() });
    let l = [&corps, &nom, &pied].map(|t| t.galley.size().x).into_iter().fold(0.0, f32::max).ceil() + 1.0;
    let cadre = egui::Frame::new().fill(fond).stroke(egui::Stroke::new(1.0, bord)).corner_radius(14);
    cadre.inner_margin(egui::Margin::symmetric(13, 8)).show(ui, |ui| {
        ui.allocate_ui_with_layout(egui::vec2(l, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_width(l);
            ui.spacing_mut().item_spacing.y = 3.0;
            if auteur {
                nom.afficher(ui, false);
            }
            // Texte brut : rien de ce qui vient du réseau n'est interprété.
            corps.afficher(ui, true);
            pied.afficher(ui, false);
        });
    });
    if m.etat == Etat::Echec && ui.button("Renvoyer").clicked() {
        a.renvoyer = Some(m.id.clone());
    }
}
