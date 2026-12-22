//! Fil d'une conversation et saisie.
use super::galerie::{But, Galerie};
use super::{couleur, icone, liste, theme};
use eframe::egui::{self, Key, Modifiers, RichText};
use lazarus_core::base::Contact;
use lazarus_core::modele::{Conversation, Etat, Genre, Media, Message, Reseau};

#[derive(Default)]
pub struct Actions {
    pub envoyer: bool,
    pub retirer: bool,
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

pub fn entete(ui: &mut egui::Ui, c: &Conversation, contact: Option<&Contact>, fiche: bool, mobile: bool, a: &mut Actions, g: &mut Galerie) {
    ui.horizontal(|ui| {
        if mobile && retour(ui) {
            a.retour = true;
        }
        if c.avatar.is_some() {
            let (r, _) = ui.allocate_exact_size(egui::Vec2::splat(40.0), egui::Sense::hover());
            g.avatar(ui, r.center(), 40.0, c, theme::CARBON());
        }
        ui.vertical(|ui| {
            ui.spacing_mut().interact_size.y = 0.0;
            ui.add(egui::Label::new(RichText::new(&c.titre).font(theme::bold(18.0))).truncate());
            ui.horizontal(|ui| {
                // Le médaillon de la photo donne déjà le réseau.
                if c.avatar.is_none() {
                    let (r, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                    icone::dessiner(ui.painter(), r.center(), 18.0, c.cle.reseau);
                }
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
pub fn saisie(
    ui: &mut egui::Ui,
    brouillon: &mut String,
    piece: Option<&Media>,
    reseau: Reseau,
    mobile: bool,
    a: &mut Actions,
    g: &mut Galerie,
) -> egui::Response {
    if let Some(k) = piece {
        ui.horizontal(|ui| {
            g.miniature(ui, k);
            ui.label(
                RichText::new(format!("{} prête à partir", if k.genre == Genre::Gif { "Animation" } else { "Photo" }))
                    .color(theme::MUTED()),
            );
            a.retirer |= ui.button("Retirer").clicked();
        });
        ui.add_space(6.0);
    }
    ui.horizontal(|ui| {
        // Place réservée d'abord, bouton posé ensuite : il s'aligne sur la saisie, dont la hauteur varie.
        let cote = if mobile { 44.0 } else { 40.0 };
        #[cfg(not(target_os = "android"))]
        let gauche = ui.cursor().left();
        if cfg!(not(target_os = "android")) && reseau.envoie_images() {
            ui.add_space(cote + 4.0);
        }
        let l = (ui.available_width() - 104.0).max(80.0);
        let rep = egui::ScrollArea::vertical()
            .id_salt("saisie")
            .max_height(120.0)
            .show(ui, |ui| {
                let mut e = egui::TextEdit::multiline(brouillon)
                    .hint_text(if piece.is_some() { "Ajouter une légende".to_string() } else { format!("Message via {}", reseau.nom()) })
                    .desired_rows(1)
                    .desired_width(l)
                    .margin(egui::vec2(10.0, 9.0));
                if !mobile {
                    e = e.return_key(egui::KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter));
                }
                ui.add(e)
            })
            .inner;
        #[cfg(not(target_os = "android"))]
        if reseau.envoie_images() {
            let place = egui::Rect::from_center_size(egui::pos2(gauche + cote / 2.0, rep.rect.center().y), egui::Vec2::splat(cote));
            if joindre(ui, place) {
                g.choisir(ui.ctx(), But::Message);
            }
        }
        if !mobile && rep.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift) {
            a.envoyer = true;
        }
        let b = egui::Button::new(RichText::new("Envoyer").color(theme::ON_FILL())).fill(theme::ACCENT()).min_size(egui::vec2(88.0, 40.0));
        a.envoyer |= ui.add_enabled(piece.is_some() || !brouillon.trim().is_empty(), b).clicked();
        rep
    })
    .inner
}

/// Bouton « Joindre une image » : un cadre avec sa montagne et son soleil.
#[cfg(not(target_os = "android"))]
fn joindre(ui: &mut egui::Ui, r: egui::Rect) -> bool {
    let rep = ui.interact(r, egui::Id::new("joindre"), egui::Sense::click());
    rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Joindre une image"));
    let (p, c) = (ui.painter(), r.center());
    if rep.hovered() || rep.has_focus() {
        p.rect_filled(r, theme::RADIUS, theme::CARD_HOVER());
    }
    let s = egui::Stroke::new(if rep.has_focus() { 2.5 } else { 1.7 }, theme::ACCENT());
    p.rect_stroke(egui::Rect::from_center_size(c, egui::vec2(21.0, 17.0)), 3.5, s, egui::StrokeKind::Middle);
    p.circle_filled(c + egui::vec2(-4.5, -3.0), 1.9, theme::ACCENT());
    let v = |x: f32, y: f32| c + egui::vec2(x, y);
    p.add(egui::Shape::line(vec![v(-9.5, 6.0), v(-3.5, 1.0), v(-0.5, 3.5), v(4.5, -2.0), v(9.5, 3.5)], s));
    rep.on_hover_text("Joindre une image").clicked()
}

pub fn messages(ui: &mut egui::Ui, c: &Conversation, l: &[Message], a: &mut Actions, g: &mut Galerie) {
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
                bulle(ui, c, m, large, !meme && c.groupe && !m.moi, a, g);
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

fn bulle(ui: &mut egui::Ui, c: &Conversation, m: &Message, large: f32, auteur: bool, a: &mut Actions, g: &mut Galerie) {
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
    let place = m.media.as_ref().map(|k| g.place(k, max));
    let l = place
        .map_or(0.0, |p| p.x)
        .max(mesure(&m.texte, corps))
        .max(mesure(&pied, theme::regular(12.0)))
        .max(mesure(nom, theme::bold(13.0)))
        .ceil()
        + 1.0;
    let cadre = egui::Frame::new().fill(fond).stroke(egui::Stroke::new(1.0, bord)).corner_radius(14);
    cadre.inner_margin(egui::Margin::symmetric(13, 8)).show(ui, |ui| {
        ui.allocate_ui_with_layout(egui::vec2(l, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_width(l);
            ui.spacing_mut().item_spacing.y = 3.0;
            if !nom.is_empty() {
                ui.label(RichText::new(nom).font(theme::bold(13.0)).color(theme::ACCENT()));
            }
            if let (Some(k), Some(p)) = (&m.media, place) {
                g.media(ui, m, k, p);
            }
            // Texte brut : rien de ce qui vient du réseau n'est interprété.
            if !m.texte.is_empty() || m.media.is_none() {
                ui.add(egui::Label::new(&m.texte).wrap().selectable(true));
            }
            ui.label(RichText::new(pied).font(theme::regular(12.0)).color(if m.moi { etat(m.etat).1 } else { theme::MUTED() }));
        });
    });
    if m.etat == Etat::Echec && ui.button("Renvoyer").clicked() {
        a.renvoyer = Some(m.id.clone());
    }
}
