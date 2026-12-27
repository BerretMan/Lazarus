//! Messages vocaux : la bulle que l'on écoute, et la barre d'enregistrement qui remplace la saisie.
use super::{motion, theme};
use crate::lecteur::Voix;
use eframe::egui::{self, Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2, WidgetInfo, WidgetType, pos2, vec2};
use lazarus_appel::dictee::{Dictee, Etape};
use lazarus_core::medias::Medias;
use std::collections::HashMap;
use std::sync::{Arc, mpsc};

pub const HAUT: f32 = 48.0;
const LARGE: f32 = 280.0;
/// Points gardés pour dessiner une courbe, quelle que soit sa largeur.
const POINTS: usize = 64;
/// Une barre et son espace.
const PAS: f32 = 5.0;
/// Durée au-delà de laquelle un son attend un geste avant d'être téléchargé.
pub const LONG: u32 = 5 * 60_000;

enum Courbe {
    EnCours,
    Prete { onde: Vec<f32>, duree: f64 },
    Illisible,
}

type Analyse = (String, Option<(Vec<f32>, f64)>);

pub struct Vocaux {
    medias: Arc<Medias>,
    courbes: HashMap<String, Courbe>,
    tx: mpsc::Sender<Analyse>,
    rx: mpsc::Receiver<Analyse>,
    /// Un seul à la fois.
    lecture: Option<(String, Voix)>,
    pub avis: Option<String>,
}

pub fn place(max: f32) -> Vec2 {
    vec2(max.min(LARGE), HAUT)
}

pub fn minutes(s: f64) -> String {
    let s = s.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Barres verticales centrées ; `lue` : part déjà écoutée, de 0 à 1.
fn barres(ui: &egui::Ui, r: Rect, onde: &[f32], lue: f32) {
    let n = (r.width() / PAS) as usize;
    for i in 0..n {
        let v = onde.get(i * onde.len() / n.max(1)).copied().unwrap_or(0.0);
        let x = r.min.x + (i as f32 + 0.5) * PAS;
        let h = (v * r.height()).max(3.0) / 2.0;
        let c = if (i as f32 + 0.5) / n as f32 <= lue { theme::ACCENT() } else { theme::DIM() };
        ui.painter().rect_filled(Rect::from_min_max(pos2(x - 1.5, r.center().y - h), pos2(x + 1.5, r.center().y + h)), 1.5, c);
    }
}

impl Vocaux {
    pub fn new(medias: Arc<Medias>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self { medias, courbes: HashMap::new(), tx, rx, lecture: None, avis: None }
    }

    /// Coupe ce qui se joue.
    pub fn taire(&mut self) {
        self.lecture = None;
    }

    /// À appeler une fois par passe, même quand la bulle n'est plus à l'écran.
    pub fn relever(&mut self, ctx: &egui::Context) {
        for (f, r) in self.rx.try_iter() {
            self.courbes.insert(f, r.map_or(Courbe::Illisible, |(onde, duree)| Courbe::Prete { onde, duree }));
        }
        if let Some(entendu) = self.lecture.as_mut().and_then(|l| l.1.suivre(ctx)) {
            self.lecture = None;
            if !entendu {
                self.avis = Some("Aucune sortie son disponible.".into());
            }
        }
    }

    /// `annonce` : durée en millisecondes donnée par le réseau, en attendant la vraie. Vrai : l'enregistrer sur le disque.
    /// `file` : où faire un travail long.
    pub fn bulle(&mut self, ui: &mut egui::Ui, taille: Vec2, f: &str, annonce: u32, file: impl FnOnce(Box<dyn FnOnce() + Send>)) -> bool {
        let (r, _) = ui.allocate_exact_size(taille, Sense::hover());
        if !ui.is_rect_visible(r) {
            return false;
        }
        if !self.courbes.contains_key(f) {
            self.courbes.insert(f.into(), Courbe::EnCours);
            let (medias, tx, ctx, f) = (self.medias.clone(), self.tx.clone(), ui.ctx().clone(), f.to_string());
            file(Box::new(move || {
                let s = medias.lire(&f).ok().and_then(|o| lazarus_vocal::lire(&o).ok());
                let _ = tx.send((f, s.map(|s| (s.onde(POINTS), f64::from(s.millisecondes()) / 1000.0))));
                ctx.request_repaint();
            }));
        }
        let vide = vec![];
        let (onde, duree) = match &self.courbes[f] {
            Courbe::Prete { onde, duree } => (onde, *duree),
            Courbe::EnCours => (&vide, f64::from(annonce) / 1000.0),
            Courbe::Illisible => {
                let c = r.left_center();
                ui.painter().text(c, egui::Align2::LEFT_CENTER, "Son illisible ici", theme::regular(13.0), theme::MUTED());
                let mut u = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::right_to_left(egui::Align::Center)));
                return u.button("Enregistrer").clicked();
            }
        };
        let pret = !onde.is_empty();
        let ici = self.lecture.as_ref().filter(|l| l.0 == f).map(|l| &l.1);
        let (joue, attend, position) = ici.map_or((false, false, 0.0), |v| (v.joue(), v.attend(), v.position()));

        let id = ui.id().with(("vocal", f, r.min.y as i32));
        let rond = Rect::from_min_size(r.min + vec2(0.0, 2.0), Vec2::splat(44.0));
        let b = ui.interact(rond, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let nom = if joue { "Mettre en pause" } else { "Écouter le message vocal" };
        b.widget_info(|| WidgetInfo::labeled(WidgetType::Button, pret, format!("{nom}, {}", minutes(duree))));
        let c = rond.center();
        let fond = if b.hovered() { theme::ACCENT().gamma_multiply(0.85) } else { theme::ACCENT() };
        ui.painter().circle_filled(c, 19.0, if pret { fond } else { theme::DIM() });
        if b.has_focus() {
            ui.painter().circle_stroke(c, 21.0, Stroke::new(2.0, theme::ACCENT()));
        }
        if attend || !pret {
            egui::Spinner::new().color(theme::ON_FILL()).paint_at(ui, Rect::from_center_size(c, Vec2::splat(18.0)));
        } else if joue {
            for x in [-3.5, 3.5] {
                ui.painter().rect_filled(Rect::from_center_size(c + vec2(x, 0.0), vec2(4.0, 14.0)), 1.0, theme::ON_FILL());
            }
        } else {
            triangle(ui, c, theme::ON_FILL());
        }

        let droite = 40.0;
        let onde_r = Rect::from_min_max(pos2(rond.max.x + 8.0, r.min.y + 10.0), pos2(r.max.x - droite, r.max.y - 10.0));
        let w =
            ui.interact(onde_r.expand2(vec2(2.0, 10.0)), id.with("onde"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        w.widget_info(|| WidgetInfo::slider(pret, position, "Position dans le message vocal"));
        let lue = if duree > 0.0 { (position / duree) as f32 } else { 0.0 };
        barres(ui, onde_r, onde, if ici.is_some() { lue } else { 0.0 });
        if w.has_focus() {
            ui.painter().rect_stroke(w.rect, 6.0, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
        }
        let t = minutes(if ici.is_some() { position } else { duree.ceil() });
        ui.painter().text(r.right_center(), egui::Align2::RIGHT_CENTER, t, theme::regular(12.0), theme::MUTED());

        if !pret {
            return false;
        }
        // Au clavier, cinq secondes par appui.
        let mut vers = w.interact_pointer_pos().filter(|_| w.clicked()).map(|p| f64::from((p.x - onde_r.min.x) / onde_r.width()) * duree);
        if w.has_focus() {
            let fleches = egui::EventFilter { horizontal_arrows: true, ..Default::default() };
            ui.memory_mut(|m| m.set_focus_lock_filter(w.id, fleches));
            for (k, d) in [(egui::Key::ArrowLeft, -5.0), (egui::Key::ArrowRight, 5.0)] {
                if ui.input(|i| i.key_pressed(k)) {
                    vers = Some(position + d);
                }
            }
        }
        let vers = vers.map(|t| t.clamp(0.0, (duree - 0.05).max(0.0)));
        if vers.is_some() || b.clicked() {
            match &mut self.lecture {
                Some((g, v)) if g == f => match vers {
                    Some(t) => v.aller(t),
                    None => v.basculer(),
                },
                l => {
                    *l = self.medias.chemin(f).map(|p| (f.into(), Voix::ouvrir(p, vers.unwrap_or(0.0), duree, ui.ctx())));
                }
            }
            ui.ctx().request_repaint();
        }
        false
    }
}

fn triangle(ui: &egui::Ui, c: Pos2, k: Color32) {
    let t = vec![c + vec2(-5.0, -8.0), c + vec2(9.0, 0.0), c + vec2(-5.0, 8.0)];
    ui.painter().add(egui::Shape::convex_polygon(t, k, Stroke::NONE));
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Geste {
    Commencer,
    Annuler,
    /// Garder l'enregistrement pour le réécouter avant de l'envoyer.
    Arreter,
    Envoyer,
}

/// Bouton micro, à côté de la saisie.
pub fn bouton(ui: &mut egui::Ui, cote: f32) -> bool {
    let (r, rep) = ui.allocate_exact_size(Vec2::splat(cote), Sense::click());
    let nom = "Enregistrer un message vocal";
    rep.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), nom));
    let p = ui.painter();
    if rep.hovered() {
        p.rect_filled(r, theme::RADIUS, theme::CARD_HOVER());
    }
    if rep.has_focus() {
        p.rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    let k = if !ui.is_enabled() {
        theme::DIM()
    } else if rep.hovered() {
        theme::ACCENT()
    } else {
        theme::MUTED()
    };
    let (c, s) = (r.center(), Stroke::new(1.8, k));
    p.rect_filled(Rect::from_center_size(c + vec2(0.0, -4.0), vec2(8.0, 14.0)), 4.0, k);
    let arc = (0..=12).map(|i| {
        let t = std::f32::consts::PI * i as f32 / 12.0;
        c + vec2(7.5 * t.cos(), -2.0 + 7.5 * t.sin())
    });
    p.add(egui::Shape::line(arc.collect(), s));
    p.line_segment([c + vec2(0.0, 5.5), c + vec2(0.0, 10.0)], s);
    p.line_segment([c + vec2(-4.0, 10.0), c + vec2(4.0, 10.0)], s);
    rep.on_hover_text(nom).on_disabled_hover_text("Pas pendant un appel").clicked()
}

/// Remplace la saisie pendant l'enregistrement.
pub fn enregistrement(ui: &mut egui::Ui, d: &Dictee, geste: &mut Option<Geste>) -> egui::Response {
    let etape = d.etape();
    let en_cours = etape == Etape::Enregistre;
    ui.horizontal(|ui| {
        ui.set_min_height(44.0);
        if ui.add(egui::Button::new("Annuler").min_size(vec2(0.0, 40.0))).clicked() {
            *geste = Some(Geste::Annuler);
        }
        let (r, _) = ui.allocate_exact_size(vec2(12.0, 40.0), Sense::hover());
        // Le point rouge bat une fois par seconde ; fixe si le système demande moins d'animations.
        let fort = !en_cours || motion::reduced() || d.duree().as_millis() % 1000 < 600;
        ui.painter().circle_filled(r.center(), 5.0, if fort { theme::NOW() } else { theme::NOW().gamma_multiply(0.35) });
        let t = if etape == Etape::Attente { "Micro…".to_string() } else { minutes(d.duree().as_secs_f64()) };
        ui.label(RichText::new(t).font(theme::bold(14.0)).color(theme::TEXT()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let b = egui::Button::new(RichText::new("Envoyer").color(theme::ON_FILL())).fill(theme::ACCENT()).min_size(vec2(88.0, 40.0));
            let entree = ui.memory(|m| m.focused().is_none()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.add_enabled(en_cours, b).clicked() || (entree && en_cours) {
                *geste = Some(Geste::Envoyer);
            }
            if arreter(ui, en_cours) {
                *geste = Some(Geste::Arreter);
            }
            let r = ui.available_rect_before_wrap();
            let r = Rect::from_center_size(r.center(), vec2((r.width() - 8.0).max(0.0), 30.0));
            let n = (r.width() / PAS) as usize;
            // La courbe entre par la droite.
            let l = d.niveaux(n);
            let mut onde = vec![0.0; n.saturating_sub(l.len())];
            onde.extend(l);
            barres(ui, r, &onde, 1.0);
        });
    })
    .response
}

fn arreter(ui: &mut egui::Ui, actif: bool) -> bool {
    let (r, rep) = ui.allocate_exact_size(Vec2::splat(40.0), if actif { Sense::click() } else { Sense::hover() });
    let nom = "Arrêter pour réécouter";
    rep.widget_info(|| WidgetInfo::labeled(WidgetType::Button, actif, nom));
    if rep.hovered() && actif {
        ui.painter().rect_filled(r, theme::RADIUS, theme::CARD_HOVER());
    }
    if rep.has_focus() {
        ui.painter().rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    ui.painter().rect_filled(Rect::from_center_size(r.center(), Vec2::splat(14.0)), 2.0, if actif { theme::TEXT() } else { theme::DIM() });
    rep.on_hover_text(nom).clicked()
}
