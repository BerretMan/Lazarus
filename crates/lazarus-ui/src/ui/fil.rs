//! Fil d'une conversation et saisie.
use super::galerie::{But, Galerie};
use super::{couleur, emoji, icone, liste, theme, tronque};
use eframe::egui::{self, Key, Modifiers, RichText};
use lazarus_core::base::Contact;
use lazarus_core::modele::{Conversation, Etat, Genre, Media, Message, Notes, Reseau};
use std::collections::HashMap;

/// Secondes avant qu'un doigt posé ouvre le menu ; `app.rs` fixe la même durée pour qu'egui n'y voie plus un clic.
pub const APPUI_LONG: f64 = 0.5;

#[derive(Default)]
pub struct Actions {
    pub envoyer: bool,
    pub retirer: bool,
    pub renvoyer: Option<String>,
    /// Message et emoji ; emoji vide : retire ma réaction.
    pub reagir: Option<(String, String)>,
    pub modifier: Option<String>,
    pub supprimer: Option<String>,
    /// Abandonne la modification en cours.
    pub annuler: bool,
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
            tronque(ui.painter(), &c.titre, theme::bold(18.0), theme::TEXT(), ui.available_width()).afficher(ui, false);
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

pub struct Saisie<'a> {
    pub brouillon: &'a mut String,
    pub piece: Option<&'a Media>,
    /// La saisie contient le texte d'un message en cours de modification.
    pub modifie: bool,
    pub reseau: Reseau,
    pub mobile: bool,
}

/// Zone de saisie : Entrée envoie, Maj+Entrée passe à la ligne (sur téléphone, le bouton envoie).
pub fn saisie(ui: &mut egui::Ui, s: Saisie, a: &mut Actions, g: &mut Galerie) -> egui::Response {
    let Saisie { piece, modifie, reseau, mobile, .. } = s;
    // On ne change que le texte d'un message déjà parti.
    let images = reseau.envoie_images() && !modifie;
    if modifie {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Modifier le message").font(theme::bold(14.0)).color(theme::ACCENT()));
            a.annuler |= ui.button("Annuler").clicked();
        });
        ui.add_space(6.0);
    }
    let indice = match (modifie, piece) {
        (true, _) => "Nouveau texte".to_string(),
        (_, Some(_)) => "Ajouter une légende".to_string(),
        _ => format!("Message via {}", reseau.nom()),
    };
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
    let r = ui.horizontal(|ui| {
        // Place réservée d'abord, bouton posé ensuite : il s'aligne sur la saisie, dont la hauteur varie.
        let cote = if mobile { 44.0 } else { 40.0 };
        #[cfg(not(target_os = "android"))]
        let gauche = ui.cursor().left();
        if cfg!(not(target_os = "android")) && images {
            ui.add_space(cote + 4.0);
        }
        let l = (ui.available_width() - 104.0 - emoji::cote_bouton(mobile) - 8.0).max(80.0);
        let rep = egui::ScrollArea::vertical()
            .id_salt("saisie")
            .max_height(120.0)
            .show(ui, |ui| {
                emoji::champ(ui, s.brouillon, |e| {
                    let e = e.hint_text(indice).desired_rows(1).desired_width(l).margin(egui::vec2(10.0, 9.0));
                    if mobile { e } else { e.return_key(egui::KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter)) }
                })
            })
            .inner;
        #[cfg(not(target_os = "android"))]
        if images {
            let place = egui::Rect::from_center_size(egui::pos2(gauche + cote / 2.0, rep.rect.center().y), egui::Vec2::splat(cote));
            if joindre(ui, place) {
                g.choisir(ui.ctx(), But::Message);
            }
        }
        if !mobile && rep.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift) {
            a.envoyer = true;
        }
        emoji::bouton(ui, mobile);
        let b = egui::Button::new(RichText::new(if modifie { "Modifier" } else { "Envoyer" }).color(theme::ON_FILL()))
            .fill(theme::ACCENT())
            .min_size(egui::vec2(88.0, 40.0));
        a.envoyer |= ui.add_enabled(piece.is_some() || !s.brouillon.trim().is_empty(), b).clicked();
        rep
    });
    emoji::panneau(ui, s.brouillon, mobile);
    r.inner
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

/// Ce que toutes les bulles d'un fil ont en commun.
pub struct Vue<'a> {
    pub c: &'a Conversation,
    pub notes: &'a HashMap<String, Notes>,
    pub mobile: bool,
}

pub fn messages(ui: &mut egui::Ui, v: &Vue, l: &[Message], a: &mut Actions, g: &mut Galerie) {
    let c = v.c;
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
                bulle(ui, v, m, large, !meme && c.groupe && !m.moi, a, g);
            });
            if let Some(n) = v.notes.get(&m.id).filter(|n| !n.reactions.is_empty()) {
                ui.with_layout(sens, |ui| reactions(ui, v, m, &n.reactions, a));
                ui.add_space(3.0);
            }
            avant = Some(m);
        }
        ui.add_space(8.0);
    });
    menu(ui.ctx(), v, l, a);
}

fn etat(e: Etat) -> (&'static str, egui::Color32) {
    match e {
        Etat::Echec => ("Non envoyé", theme::NOW()),
        Etat::EnCours => ("Envoi…", theme::MUTED()),
        Etat::Envoye => ("Envoyé", theme::MUTED()),
        Etat::Lu => ("Lu", theme::MUTED()),
    }
}

fn bulle(ui: &mut egui::Ui, v: &Vue, m: &Message, large: f32, auteur: bool, a: &mut Actions, g: &mut Galerie) {
    let fond = match (m.moi, v.c.cle.reseau.chiffre()) {
        (true, true) => theme::sceau_fond(),
        (true, false) => theme::accent_wash(),
        _ => theme::CARD(),
    };
    let bord = if m.etat == Etat::Echec { theme::NOW() } else { egui::Color32::TRANSPARENT };
    let mut pied = liste::heure(m.date);
    if v.notes.get(&m.id).is_some_and(|n| n.modifie) {
        pied.push_str("  modifié");
    }
    if m.moi {
        pied = format!("{pied}  {}", etat(m.etat).0);
    }
    // La bulle épouse son contenu : on mesure d'abord, sinon un placement à droite l'étirerait.
    let max = (large * 0.78).clamp(120.0, 560.0);
    let mesure = |t: &str, f: egui::FontId, c| emoji::texte(ui.ctx(), t, f, c, egui::text::TextWrapping::wrap_at_width(max));
    let corps = mesure(&m.texte, emoji::corps(&m.texte, egui::TextStyle::Body.resolve(ui.style())), theme::TEXT());
    let nom = if auteur { m.auteur.as_str() } else { "" };
    let place = m.media.as_ref().map(|k| g.place(k, max));
    let nom = mesure(nom, theme::bold(13.0), theme::ACCENT());
    let pied = mesure(&pied, theme::regular(12.0), if m.moi { etat(m.etat).1 } else { theme::MUTED() });
    let l = [&corps, &nom, &pied].map(|t| t.galley.size().x).into_iter().fold(place.map_or(0.0, |p| p.x), f32::max).ceil() + 1.0;
    let cadre = egui::Frame::new().fill(fond).stroke(egui::Stroke::new(1.0, bord)).corner_radius(14);
    let rep = cadre.inner_margin(egui::Margin::symmetric(13, 8)).show(ui, |ui| {
        ui.allocate_ui_with_layout(egui::vec2(l, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_width(l);
            ui.spacing_mut().item_spacing.y = 3.0;
            if auteur {
                nom.afficher(ui, false);
            }
            if let (Some(k), Some(p)) = (&m.media, place) {
                g.media(ui, m, k, p);
            }
            // Texte brut : rien de ce qui vient du réseau n'est interprété.
            if !m.texte.is_empty() || m.media.is_none() {
                corps.afficher(ui, true);
            }
            pied.afficher(ui, false);
        });
    });
    ouvrir_menu(ui, m, rep.response.rect, v.mobile);
    if m.etat == Etat::Echec && ui.button("Renvoyer").clicked() {
        a.renvoyer = Some(m.id.clone());
    }
}

// ---- Menu d'un message et réactions ----------------------------------------------------------------------------

const RAPIDES: [&str; 6] = ["👍", "❤️", "😂", "😮", "😢", "🙏"];
/// Au-delà, les réactions déborderaient d'un téléphone.
const MAX_PASTILLES: usize = 5;

#[derive(Clone)]
struct Menu {
    id: String,
    pos: egui::Pos2,
    /// Tous les emojis au lieu des six premiers.
    tous: bool,
    /// « Supprimer » a été choisi : reste à confirmer.
    sur: bool,
    /// Donner le focus à la première commande (ouverture au clavier).
    viser: bool,
    /// Passe d'ouverture : le clic qui ouvre le menu ne doit pas aussi le fermer.
    ne: u64,
}

fn id_menu() -> egui::Id {
    egui::Id::new("menu-message")
}

/// Échap et Retour. Faux s'il n'y avait pas de menu ouvert.
pub fn fermer_menu(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| {
        let ouvert = d.get_temp::<Menu>(id_menu()).is_some();
        d.remove::<Menu>(id_menu());
        ouvert
    })
}

/// Clic droit ou appui long sur la bulle ; sur PC, aussi un bouton « … » visible au survol et au clavier.
fn ouvrir_menu(ui: &mut egui::Ui, m: &Message, r: egui::Rect, mobile: bool) {
    if m.etat == Etat::EnCours {
        return;
    }
    let mut ou = None;
    let mut viser = false;
    if ui.rect_contains_pointer(r) {
        ui.input(|i| {
            let p = &i.pointer;
            let long = p.press_start_time().is_some_and(|t| i.time - t >= APPUI_LONG) && !p.is_decidedly_dragging();
            if p.secondary_clicked() || (i.any_touches() && p.primary_down() && long && p.press_origin().is_some_and(|o| r.contains(o))) {
                ou = p.interact_pos();
            }
        });
        if ui.input(|i| i.any_touches() && i.pointer.primary_pressed()) {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(APPUI_LONG + 0.02));
        }
    }
    if !mobile {
        let (b, rep) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
        rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Actions du message"));
        if ui.rect_contains_pointer(r.union(b)) || rep.has_focus() {
            if rep.hovered() || rep.has_focus() {
                ui.painter().rect_filled(b, theme::RADIUS, theme::CARD_HOVER());
            }
            for x in [-6.0, 0.0, 6.0] {
                ui.painter().circle_filled(
                    b.center() + egui::vec2(x, 0.0),
                    1.8,
                    if rep.has_focus() { theme::ACCENT() } else { theme::MUTED() },
                );
            }
        }
        if rep.clicked() {
            ou = Some(b.left_bottom());
            viser = !ui.input(|i| i.pointer.any_released());
        }
        rep.on_hover_text("Réagir, copier…");
    }
    if let Some(pos) = ou.filter(|_| ui.ctx().data(|d| d.get_temp::<Menu>(id_menu())).is_none_or(|x| x.id != m.id)) {
        emoji::fermer(ui.ctx());
        let k = Menu { id: m.id.clone(), pos, tous: false, sur: false, viser, ne: ui.ctx().cumulative_pass_nr() };
        ui.ctx().data_mut(|d| d.insert_temp(id_menu(), k));
        ui.ctx().request_repaint();
    }
}

fn menu(ctx: &egui::Context, v: &Vue, l: &[Message], a: &mut Actions) {
    let Some(mut k) = ctx.data(|d| d.get_temp::<Menu>(id_menu())) else { return };
    let Some(m) = l.iter().find(|m| m.id == k.id) else {
        fermer_menu(ctx); // retiré entre-temps, ou autre conversation
        return;
    };
    let (reseau, parti) = (v.c.cle.reseau, m.etat != Etat::Echec);
    let age = lazarus_core::modele::maintenant() - m.date;
    let mienne = v.notes.get(&m.id).and_then(|n| n.reactions.iter().find(|r| r.2)).map(|r| r.0.as_str());
    let haut = if v.mobile { 44.0 } else { 32.0 };
    let mut fini = false;
    let aire = egui::Area::new(id_menu())
        .order(egui::Order::Foreground)
        .fixed_pos(k.pos)
        .constrain_to(ctx.content_rect().shrink(8.0))
        .show(ctx, |ui| {
            theme::card_ex(ui, theme::WINDOW(), egui::Stroke::new(1.0, theme::LINE()), 12, egui::Margin::same(8), |ui| {
                if k.tous {
                    ui.set_width(if v.mobile { 316.0 } else { 372.0 });
                    if let Some(e) = emoji::choisir(ui, v.mobile) {
                        a.reagir = Some((m.id.clone(), e));
                        fini = true;
                    }
                    return;
                }
                ui.set_width(7.0 * 44.0);
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 2.0);
                if parti && reseau.reagit_et_modifie() && !k.sur {
                    ui.horizontal(|ui| {
                        for e in RAPIDES {
                            let choisie = mienne == Some(e);
                            let nom = if choisie { format!("Retirer {e}") } else { format!("Réagir avec {e}") };
                            let rep = pastille(ui, e, egui::vec2(44.0, 44.0), 26.0, choisie, true, &nom);
                            if std::mem::take(&mut k.viser) {
                                rep.request_focus();
                            }
                            if rep.clicked() {
                                a.reagir = Some((m.id.clone(), if choisie { String::new() } else { e.into() }));
                                fini = true;
                            }
                        }
                        let rep = pastille(ui, "+", egui::vec2(44.0, 44.0), 24.0, false, true, "Autres emojis");
                        k.tous = rep.clicked();
                    });
                    ui.add_space(4.0);
                }
                let mut ligne = |ui: &mut egui::Ui, t: &str, c: egui::Color32| {
                    let b = egui::Button::new(RichText::new(t).color(c))
                        .frame_when_inactive(false)
                        .min_size(egui::vec2(ui.available_width(), haut));
                    let rep = ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| ui.add(b)).inner;
                    if std::mem::take(&mut k.viser) {
                        rep.request_focus();
                    }
                    rep.clicked()
                };
                if k.sur {
                    ui.label(
                        RichText::new(if parti {
                            "Supprimer ce message pour tout le monde ?"
                        } else {
                            "Supprimer ce message non envoyé ?"
                        })
                        .font(theme::bold(14.0)),
                    );
                    if ligne(ui, "Supprimer", theme::NOW()) {
                        a.supprimer = Some(m.id.clone());
                        fini = true;
                    }
                    fini |= ligne(ui, "Annuler", theme::TEXT());
                    return;
                }
                if !m.texte.is_empty() && ligne(ui, "Copier le texte", theme::TEXT()) {
                    ui.ctx().copy_text(m.texte.clone());
                    fini = true;
                }
                if m.moi
                    && parti
                    && reseau.reagit_et_modifie()
                    && !m.texte.is_empty()
                    && reseau.delai_modifier().is_none_or(|d| age < d)
                    && ligne(ui, "Modifier", theme::TEXT())
                {
                    a.modifier = Some(m.id.clone());
                    fini = true;
                }
                if m.moi && (reseau.supprime() || !parti) && reseau.delai_supprimer().is_none_or(|d| age < d || !parti) {
                    k.sur = ligne(ui, if parti { "Supprimer pour tous" } else { "Supprimer" }, theme::NOW());
                }
            });
        });
    let dehors = |p: egui::Pos2| !aire.response.rect.contains(p);
    fini |= ctx.cumulative_pass_nr() > k.ne + 1 && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(dehors));
    if fini {
        fermer_menu(ctx);
    } else {
        ctx.data_mut(|d| d.insert_temp(id_menu(), k));
    }
}

/// Bouton portant un emoji, avec un cadre s'il est choisi.
fn pastille(ui: &mut egui::Ui, t: &str, cote: egui::Vec2, corps: f32, choisie: bool, active: bool, nom: &str) -> egui::Response {
    let (r, rep) = ui.allocate_exact_size(cote, if active { egui::Sense::click() } else { egui::Sense::hover() });
    rep.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, active, choisie, nom));
    let p = ui.painter();
    if choisie || (active && rep.hovered()) {
        p.rect_filled(r, 12.0, if choisie { theme::accent_wash() } else { theme::PRESS() });
    }
    if choisie || rep.has_focus() {
        p.rect_stroke(r, 12.0, egui::Stroke::new(if rep.has_focus() { 2.0 } else { 1.0 }, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    let t = emoji::texte(ui.ctx(), t, theme::regular(corps), theme::TEXT(), egui::text::TextWrapping::no_max_width());
    t.peindre(p, r.center() - t.galley.size() / 2.0);
    rep
}

/// Réactions sous la bulle ; toucher la mienne la retire, toucher une autre l'ajoute.
fn reactions(ui: &mut egui::Ui, v: &Vue, m: &Message, l: &[(String, u32, bool)], a: &mut Actions) {
    ui.spacing_mut().item_spacing.x = 4.0;
    let active = v.c.cle.reseau.reagit_et_modifie();
    let h = if v.mobile { 32.0 } else { 26.0 };
    let vues = l.iter().take(MAX_PASTILLES);
    // Placées de droite à gauche sous mes messages : on inverse pour garder les plus nombreuses à gauche.
    let vues: Vec<_> = if m.moi { vues.rev().collect() } else { vues.collect() };
    for (e, n, moi) in vues {
        let t = if *n > 1 { format!("{e} {n}") } else { e.clone() };
        let nom = format!("{e}, {n}{}", if *moi { ", dont vous" } else { "" });
        let rep =
            pastille(ui, &t, egui::vec2(if *n > 1 { 30.0 + 9.0 * n.to_string().len() as f32 } else { 34.0 }, h), 14.0, *moi, active, &nom);
        if rep.clicked() {
            a.reagir = Some((m.id.clone(), if *moi { String::new() } else { e.clone() }));
        }
    }
    if l.len() > MAX_PASTILLES {
        ui.label(RichText::new(format!("+{}", l.len() - MAX_PASTILLES)).font(theme::regular(12.0)).color(theme::MUTED()));
    }
}
