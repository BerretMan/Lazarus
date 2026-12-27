//! Fiche ouverte depuis l'en-tête : qui est cette personne et sur quels réseaux elle est, ou qui est dans ce groupe.
use super::fil::Actions;
use super::galerie::Galerie;
use super::{icone, theme, tronque};
use crate::clavier;
use eframe::egui::{self, RichText, Sense, Vec2, pos2, vec2};
use lazarus_core::base::{Contact, Present};
use lazarus_core::modele::{Conversation, IdConv};
use lazarus_core::personnes::{Personne, ressemblance, simple};
use std::collections::HashMap;

const PHOTO: f32 = 104.0;
/// Hauteur d'une ligne : confortable au doigt comme à la souris.
const HAUTEUR: f32 = 56.0;
/// Comptes proposés d'un coup : au-delà, chercher va plus vite que parcourir.
const MAX_PROPOSES: usize = 8;

/// Participants connus de chaque conversation affichée par la fiche.
pub type Presents = HashMap<IdConv, Vec<Present>>;

pub struct Fiche<'a> {
    pub c: &'a Conversation,
    pub contact: Option<&'a Contact>,
    pub qui: &'a Personne,
    pub presents: &'a Presents,
    pub tous: &'a [Personne],
    pub recherche: &'a mut String,
    pub bloquer: &'a mut bool,
}

pub fn afficher(ui: &mut egui::Ui, f: Fiche, a: &mut Actions, g: &mut Galerie) {
    egui::ScrollArea::vertical().id_salt("fiche").auto_shrink([false, false]).show(ui, |ui| {
        // Une colonne lisible, au milieu d'une grande fenêtre.
        let large = ui.available_width().min(560.0);
        let marge = ((ui.available_width() - large) / 2.0).floor();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(marge);
            ui.allocate_ui_with_layout(vec2(large, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.set_width(large);
                ui.add_space(12.0);
                if f.c.groupe {
                    groupe(ui, &f, a, g)
                } else {
                    personne(ui, f, a, g)
                }
                ui.add_space(20.0);
            });
        });
    });
}

/// Grande photo, nom et une ligne de détail, centrés. Toucher la photo l'agrandit.
fn portrait(ui: &mut egui::Ui, qui: &Personne, detail: &str, g: &mut Galerie) {
    let photo = qui.comptes.iter().find_map(|c| c.avatar.clone());
    ui.vertical_centered(|ui| {
        let (r, rep) = ui.allocate_exact_size(Vec2::splat(PHOTO), if photo.is_some() { Sense::click() } else { Sense::hover() });
        g.avatar_personne(ui, r.center(), PHOTO, qui, theme::CARBON());
        if let Some(f) = photo {
            rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Agrandir la photo"));
            if rep.has_focus() {
                ui.painter().circle_stroke(r.center(), PHOTO / 2.0 + 2.0, egui::Stroke::new(2.0, theme::ACCENT()));
            }
            if rep.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                g.agrandir(f);
            }
        }
        ui.add_space(4.0);
        let large = ui.available_width();
        tronque(ui.painter(), qui.nom(), theme::bold(24.0), theme::TEXT(), large).afficher(ui, false);
        ui.label(RichText::new(detail).color(theme::MUTED()));
    });
    ui.add_space(16.0);
}

/// `suite` : la toucher mène à une conversation. `marge` : place gardée à droite pour un bouton.
struct Ligne<'a> {
    nom: &'a str,
    detail: &'a str,
    suite: bool,
    marge: f32,
}

/// Image ronde, nom, détail, et un chevron si la ligne mène quelque part.
fn ligne(ui: &mut egui::Ui, l: Ligne, image: impl FnOnce(&mut egui::Ui, egui::Pos2)) -> egui::Response {
    let (r, rep) = ui.allocate_exact_size(vec2(ui.available_width(), HAUTEUR), if l.suite { Sense::click() } else { Sense::hover() });
    let genre = if l.suite { egui::WidgetType::Button } else { egui::WidgetType::Label };
    rep.widget_info(|| egui::WidgetInfo::labeled(genre, true, format!("{} {}", l.nom, l.detail)));
    // Un groupe peut avoir mille membres : seuls ceux que l'on voit demandent leur photo.
    if !ui.is_rect_visible(r) {
        return rep;
    }
    if l.suite && (rep.hovered() || rep.is_pointer_button_down_on()) {
        ui.painter().rect_filled(r, theme::RADIUS, theme::PRESS());
    }
    if rep.has_focus() {
        ui.painter().rect_stroke(r, theme::RADIUS, egui::Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    image(ui, pos2(r.left() + 30.0, r.center().y));
    let x = r.left() + 62.0;
    let place = r.right() - 12.0 - l.marge - if l.suite { 20.0 } else { 0.0 } - x;
    let nom = tronque(ui.painter(), l.nom, theme::bold(15.0), theme::TEXT(), place);
    let detail = (!l.detail.is_empty()).then(|| tronque(ui.painter(), l.detail, theme::regular(13.0), theme::MUTED(), place));
    let h = nom.galley.size().y;
    let haut = r.center().y - (h + detail.as_ref().map_or(0.0, |d| d.galley.size().y)) / 2.0;
    nom.peindre(ui.painter(), pos2(x, haut));
    if let Some(d) = detail {
        d.peindre(ui.painter(), pos2(x, haut + h));
    }
    if !l.suite {
        return rep;
    }
    let c = pos2(r.right() - 16.0 - l.marge, r.center().y);
    ui.painter().line(vec![c + vec2(-3.0, -5.0), c + vec2(2.0, 0.0), c + vec2(-3.0, 5.0)], egui::Stroke::new(2.0, theme::MUTED()));
    rep.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn titre(ui: &mut egui::Ui, t: &str) {
    ui.label(RichText::new(t).font(theme::bold(17.0)));
    ui.add_space(4.0);
}

fn liste(ui: &mut egui::Ui, contenu: impl FnOnce(&mut egui::Ui)) {
    theme::card(ui, egui::Margin::same(4), |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        contenu(ui);
    });
}

fn groupe(ui: &mut egui::Ui, f: &Fiche, a: &mut Actions, g: &mut Galerie) {
    let l = f.presents.get(&f.c.cle).map_or(&[][..], |l| l);
    let r = f.c.cle.reseau;
    let detail = match l.len() {
        0 => format!("Groupe {}", r.nom()),
        n => format!("Groupe {}, {} personnes avec vous", r.nom(), n + 1),
    };
    portrait(ui, f.qui, &detail, g);
    titre(ui, "Membres");
    if l.is_empty() {
        let t = "La liste n'est pas encore arrivée. Vérifiez que ce réseau est connecté.";
        ui.label(RichText::new(t).color(theme::MUTED()));
        return;
    }
    liste(ui, |ui| {
        for p in l {
            // Sans nom, le pseudo ou le numéro en tient lieu.
            let (nom, detail) = match (p.qui.nom.as_str(), p.qui.pseudo.as_str()) {
                ("", "") => ("Membre sans nom", ""),
                ("", x) => (x, ""),
                x => x,
            };
            let x = Ligne { nom, detail, suite: p.conv.is_some(), marge: 0.0 };
            if ligne(ui, x, |ui, c| g.participant(ui, c, 40.0, r, p, nom)).clicked() {
                a.aller = p.conv.as_ref().map(|c| IdConv::new(r, c.as_str()));
            }
        }
    });
}

/// Ce que ce réseau montre de la personne : son pseudo ou son numéro, et le nom qu'elle y porte.
fn identite(c: &Conversation, presents: &Presents) -> String {
    let pseudo = presents.get(&c.cle).and_then(|l| l.first()).map_or("", |p| p.qui.pseudo.as_str());
    if pseudo.is_empty() || pseudo.trim_start_matches('@') == c.titre { c.titre.clone() } else { format!("{pseudo}, {}", c.titre) }
}

fn personne(ui: &mut egui::Ui, f: Fiche, a: &mut Actions, g: &mut Galerie) {
    let Fiche { c, contact: k, qui, presents, tous, recherche, bloquer } = f;
    let nom = &c.titre;
    let mut noms: Vec<_> = qui.comptes.iter().map(|x| x.cle.reseau.nom()).collect();
    noms.dedup();
    portrait(ui, qui, &format!("Sur {}", noms.join(", ")), g);
    titre(ui, "Réseaux");
    let separable = qui.comptes.len() > 1;
    liste(ui, |ui| {
        for x in &qui.comptes {
            let l =
                Ligne { nom: x.cle.reseau.nom(), detail: &identite(x, presents), suite: true, marge: if separable { 100.0 } else { 0.0 } };
            let rep = ligne(ui, l, |ui, p| icone::dessiner(ui.painter(), p, 36.0, x.cle.reseau));
            let (z, clic) = (rep.rect, rep.on_hover_text("Ouvrir cette conversation").clicked());
            let mut separe = false;
            if separable {
                let r = egui::Rect::from_min_max(pos2(z.right() - 88.0, z.top()), z.max - vec2(8.0, 0.0));
                let droite = egui::Layout::right_to_left(egui::Align::Center);
                let mut u = ui.new_child(egui::UiBuilder::new().id_salt(&x.cle).max_rect(r).layout(droite));
                separe = u.button("Séparer").on_hover_text("Ce compte n'est pas le sien").clicked();
            }
            if separe {
                a.separer = Some(x.cle.clone());
            } else if clic {
                a.aller = Some(x.cle.clone());
            }
        }
    });
    ui.add_space(10.0);
    // Fermé d'abord : on vient surtout voir la personne.
    let t = RichText::new("Ajouter un autre de ses comptes").font(theme::regular(14.5));
    egui::CollapsingHeader::new(t).id_salt("regrouper").show(ui, |ui| regrouper(ui, qui, tous, recherche, a));
    ui.add_space(20.0);
    if !c.cle.reseau.chiffre() {
        return;
    }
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
}

/// Autres conversations à deux, les noms proches d'abord.
fn regrouper(ui: &mut egui::Ui, p: &Personne, tous: &[Personne], recherche: &mut String, a: &mut Actions) {
    ui.label(
        RichText::new("Vérifiez que c'est bien la même personne : chacun choisit son nom. Rien n'est envoyé, et vous pourrez séparer.")
            .color(theme::MUTED()),
    );
    ui.add_space(4.0);
    let champ = egui::TextEdit::singleline(recherche).id(egui::Id::new("recherche-compte")).hint_text("Chercher un nom");
    let rep = ui.add(champ.desired_width(f32::INFINITY).margin(egui::vec2(10.0, 8.0)));
    clavier::suivre(&rep, recherche, clavier::Genre::Ligne);
    ui.add_space(6.0);
    let t = simple(recherche.trim());
    let garde = |x: &&Personne| {
        !x.comptes[0].groupe && !x.a(&p.comptes[0].cle) && (t.is_empty() || x.comptes.iter().any(|c| simple(&c.titre).contains(&t)))
    };
    let mut l: Vec<(usize, &Personne)> = tous.iter().filter(garde).map(|x| (ressemblance(p, x), x)).collect();
    // Tri stable : à ressemblance égale, les plus récents restent devant.
    l.sort_by_key(|x| std::cmp::Reverse(x.0));
    if l.is_empty() {
        ui.label(RichText::new("Aucune autre conversation à regrouper.").color(theme::MUTED()));
    }
    for (proche, x) in l.iter().take(MAX_PROPOSES) {
        let mut noms: Vec<_> = x.comptes.iter().map(|c| c.cle.reseau.nom()).collect();
        noms.dedup();
        let detail = format!("{}{}", noms.join(", "), if *proche > 0 { ", nom proche" } else { "" });
        if proposition(ui, x, &detail) {
            a.joindre = Some(x.comptes[0].cle.clone());
        }
        ui.add_space(4.0);
    }
    if l.len() > MAX_PROPOSES {
        ui.label(RichText::new(format!("Et {} autres : cherchez un nom.", l.len() - MAX_PROPOSES)).color(theme::MUTED()));
    }
}

fn proposition(ui: &mut egui::Ui, x: &Personne, detail: &str) -> bool {
    ui.horizontal(|ui| {
        let mut reseaux: Vec<_> = x.comptes.iter().map(|c| c.cle.reseau).collect();
        reseaux.dedup();
        for r in reseaux {
            let (z, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
            icone::dessiner(ui.painter(), z.center(), 22.0, r);
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.spacing_mut().interact_size.y = 0.0;
            let large = ui.available_width() - 110.0;
            tronque(ui.painter(), x.nom(), theme::bold(15.0), theme::TEXT(), large).afficher(ui, false);
            tronque(ui.painter(), detail, theme::regular(13.0), theme::MUTED(), large).afficher(ui, false);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.button("Regrouper").clicked()).inner
    })
    .inner
}
