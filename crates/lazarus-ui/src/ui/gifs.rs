//! Bouton « GIF » de la saisie et sa grille. Le GIF choisi se joint au message : rien ne part sans « Envoyer ».
use super::{emoji, motion, theme};
use crate::clavier;
use crate::decodage::{self, Piece};
use eframe::egui::{
    self, Color32, Id, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2,
};
use lazarus_core::gifs::{self, Erreur, Gif, Klipy};
use std::collections::HashMap;
use std::sync::{Arc, mpsc};
use tokio::task::AbortHandle;

/// Réglage : clé KLIPY saisie par l'utilisateur.
pub const CLE: &str = "klipy";
/// Attente après la dernière frappe : une clé neuve n'a droit qu'à 100 demandes par heure.
const FRAPPE: f64 = 0.6;
const COTE: u32 = 200;
/// Vignettes gardées en mémoire vidéo au-delà de celles qu'on voit.
const VIGNETTES: usize = 36;

type Trames = Vec<(TextureHandle, f32)>;

struct Vignette {
    /// `None` : en route. Vide : illisible.
    trames: Option<Trames>,
    vue: f64,
}

enum Recu {
    Page(u64, Result<(Vec<Gif>, bool), Erreur>),
    Vignette(String, Trames),
    Choisi(u64, Result<Piece, String>),
}

#[derive(PartialEq)]
enum Etat {
    Repos,
    Cherche,
    Echec(String),
}

pub struct Gifs {
    rt: tokio::runtime::Handle,
    client: Option<Klipy>,
    ouvert: bool,
    /// Dernière passe affichée : si la conversation a été quittée entre-temps, on repart fermé.
    vu: u64,
    mobile: bool,
    bouton: Option<Rect>,
    viser: bool,
    cle: String,
    refusee: bool,
    texte: String,
    /// Recherche affichée ; `None` : aucune encore.
    cherche: Option<String>,
    frappe: f64,
    page: u32,
    suite: bool,
    liste: Vec<Gif>,
    etat: Etat,
    haut: bool,
    vignettes: HashMap<String, Vignette>,
    /// GIF choisi, en cours de téléchargement.
    choisi: Option<String>,
    /// Change à chaque recherche ou conversation : les réponses des précédentes sont ignorées.
    tour: u64,
    taches: Vec<AbortHandle>,
    places: Arc<tokio::sync::Semaphore>,
    tx: mpsc::Sender<Recu>,
    rx: mpsc::Receiver<Recu>,
    /// Clé acceptée, à enregistrer par l'appli.
    pub a_garder: Option<String>,
}

fn client(cle: &str) -> Option<Klipy> {
    #[cfg(debug_assertions)]
    if let Ok(site) = std::env::var("LAZARUS_KLIPY") {
        return Klipy::essai(cle, &site).ok();
    }
    Klipy::new(cle).ok()
}

impl Gifs {
    /// `cle` : celle que l'utilisateur a enregistrée ; elle passe avant celle du programme.
    pub fn new(rt: tokio::runtime::Handle, cle: Option<String>) -> Self {
        let (tx, rx) = mpsc::channel();
        let cle = cle.and_then(|c| gifs::nettoyer(&c)).or_else(gifs::cle_fournie);
        Self {
            rt,
            client: cle.and_then(|c| client(&c)),
            ouvert: false,
            vu: 0,
            mobile: false,
            bouton: None,
            viser: false,
            cle: String::new(),
            refusee: false,
            texte: String::new(),
            cherche: None,
            frappe: 0.0,
            page: 1,
            suite: false,
            liste: vec![],
            etat: Etat::Repos,
            haut: false,
            vignettes: HashMap::new(),
            choisi: None,
            tour: 0,
            taches: vec![],
            places: Arc::new(tokio::sync::Semaphore::new(6)),
            tx,
            rx,
            a_garder: None,
        }
    }

    /// À appeler une fois par image. Rend le GIF choisi, une fois téléchargé.
    pub fn relever(&mut self, ctx: &egui::Context) -> Option<Result<Piece, String>> {
        let t = ctx.input(|i| i.time);
        let mut piece = None;
        for r in self.rx.try_iter() {
            match r {
                Recu::Page(n, _) | Recu::Choisi(n, _) if n != self.tour => {}
                Recu::Page(_, Ok((l, suite))) => {
                    self.liste.extend(l);
                    (self.suite, self.etat, self.refusee) = (suite, Etat::Repos, false);
                    if !self.cle.is_empty() {
                        self.a_garder = Some(std::mem::take(&mut self.cle));
                    }
                }
                Recu::Page(_, Err(Erreur::Cle)) => {
                    (self.client, self.cherche, self.etat) = (None, None, Etat::Repos);
                    (self.refusee, self.viser) = (true, !self.mobile);
                }
                Recu::Page(_, Err(Erreur::Autre(e))) => self.etat = Etat::Echec(e),
                Recu::Vignette(u, trames) => {
                    if let Some(v) = self.vignettes.get_mut(&u) {
                        v.trames = Some(trames);
                    }
                }
                Recu::Choisi(_, r) => {
                    (self.choisi, self.ouvert) = (None, false);
                    piece = Some(r);
                }
            }
        }
        if self.vignettes.len() > VIGNETTES {
            self.vignettes.retain(|_, v| v.trames.is_none() || t - v.vue < 2.0);
        }
        piece
    }

    /// Une autre conversation s'ouvre : un GIF encore en route ne doit pas y atterrir.
    pub fn quitter(&mut self) {
        self.ouvert = false;
        if self.choisi.take().is_some() {
            self.tour += 1;
        }
    }

    /// Échap et Retour. Faux si la grille n'était pas ouverte.
    pub fn fermer(&mut self, ctx: &egui::Context) -> bool {
        let ouvert = self.ouvert;
        self.quitter();
        if ouvert && !self.mobile {
            emoji::viser(ctx);
        }
        ouvert
    }

    fn demander(&mut self, ctx: &egui::Context, page: u32) {
        let Some(k) = self.client.clone() else { return };
        if page == 1 {
            self.taches.drain(..).for_each(|t| t.abort());
            self.liste.clear();
            self.vignettes.clear();
            self.cherche = Some(self.texte.trim().to_string());
            (self.suite, self.haut, self.choisi) = (false, true, None);
            self.tour += 1;
        }
        (self.page, self.etat) = (page, Etat::Cherche);
        let (q, n, tx, ctx) = (self.cherche.clone().unwrap_or_default(), self.tour, self.tx.clone(), ctx.clone());
        let t = self.rt.spawn(async move {
            let _ = tx.send(Recu::Page(n, k.chercher(&q, page).await));
            ctx.request_repaint();
        });
        self.taches.push(t.abort_handle());
    }

    fn choisir(&mut self, ctx: &egui::Context, g: &Gif) {
        let Some(k) = self.client.clone() else { return };
        self.choisi = Some(g.url.clone());
        let (url, n, tx, ctx) = (g.url.clone(), self.tour, self.tx.clone(), ctx.clone());
        self.rt.spawn(async move {
            let r = match k.charger(&url, gifs::MAX_GIF).await {
                Ok(o) => {
                    let p = tokio::task::spawn_blocking(move || decodage::preparer(&o, None)).await;
                    p.unwrap_or_else(|_| Err("Ce GIF est illisible.".into()))
                }
                Err(Erreur::Autre(e)) => Err(e),
                Err(Erreur::Cle) => Err("Ce GIF n'est plus disponible.".into()),
            };
            let _ = tx.send(Recu::Choisi(n, r));
            ctx.request_repaint();
        });
    }

    fn charger(&mut self, ctx: &egui::Context, url: &str) {
        let Some(k) = self.client.clone() else { return };
        let t = ctx.input(|i| i.time);
        self.vignettes.insert(url.into(), Vignette { trames: None, vue: t });
        let (url, places, tx, ctx) = (url.to_string(), self.places.clone(), self.tx.clone(), ctx.clone());
        let tache = self.rt.spawn(async move {
            let _place = places.acquire_owned().await;
            let mut trames = vec![];
            if let Ok(o) = k.charger(&url, gifs::MAX_VIGNETTE).await {
                let c = ctx.clone();
                let r = tokio::task::spawn_blocking(move || {
                    let v = decodage::decoder(&o, COTE, !motion::reduced()).ok()?;
                    let trames = v.images.into_iter().map(|(i, d)| {
                        let p = egui::ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], &i);
                        (c.load_texture("gif", p, egui::TextureOptions::LINEAR), d)
                    });
                    Some(trames.collect::<Trames>())
                });
                trames = r.await.ok().flatten().unwrap_or_default();
            }
            let _ = tx.send(Recu::Vignette(url, trames));
            ctx.request_repaint();
        });
        self.taches.push(tache.abort_handle());
    }

    /// Bouton « GIF », dans la ligne de saisie.
    pub fn bouton(&mut self, ui: &mut Ui, taille: Vec2, mobile: bool) {
        let (r, rep) = ui.allocate_exact_size(taille, Sense::click());
        self.ouvert &= self.vu + 2 >= ui.ctx().cumulative_pass_nr();
        let nom = if self.ouvert { "Fermer les GIF" } else { "Envoyer un GIF" };
        rep.widget_info(|| WidgetInfo::selected(WidgetType::Button, ui.is_enabled(), self.ouvert, nom));
        let p = ui.painter();
        if rep.hovered() || self.ouvert {
            p.rect_filled(r, theme::RADIUS, if self.ouvert { theme::accent_wash() } else { theme::CARD_HOVER() });
        }
        if rep.has_focus() {
            p.rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), StrokeKind::Inside);
        }
        let c = if self.ouvert || rep.hovered() { theme::ACCENT() } else { theme::MUTED() };
        p.rect_stroke(Rect::from_center_size(r.center(), vec2(30.0, 21.0)), 5.0, Stroke::new(1.8, c), StrokeKind::Middle);
        p.text(r.center(), egui::Align2::CENTER_CENTER, "GIF", theme::bold(12.0), c);
        self.bouton = Some(r);
        if rep.clicked() {
            if self.ouvert {
                self.fermer(ui.ctx());
            } else {
                emoji::fermer(ui.ctx());
                (self.ouvert, self.mobile, self.viser) = (true, mobile, !mobile);
                self.vu = ui.ctx().cumulative_pass_nr();
                if mobile {
                    emoji::quitter_champ(ui.ctx());
                }
            }
        }
        rep.on_hover_text(nom);
    }

    /// À appeler sous la ligne de saisie : bulle au-dessus du bouton, ou panneau à la place du clavier sur téléphone.
    pub fn panneau(&mut self, ui: &mut Ui, mobile: bool) {
        if !self.ouvert {
            return;
        }
        self.vu = ui.ctx().cumulative_pass_nr();
        let ecran = ui.ctx().content_rect();
        if mobile {
            if emoji::occupe(ui.ctx()) {
                self.quitter();
                return;
            }
            ui.add_space(6.0);
            self.contenu(ui, (ecran.height() * 0.5 - 110.0).clamp(96.0, 380.0));
        } else if let Some(b) = self.bouton {
            let h = (b.top() - ecran.top() - 110.0).clamp(80.0, 360.0);
            let aire = egui::Area::new(Id::new("gifs"))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::RIGHT_BOTTOM)
                .fixed_pos(pos2((b.center().x + 60.0).min(ecran.right() - 8.0), b.top() - 8.0))
                .show(ui.ctx(), |ui| {
                    theme::card_ex(ui, theme::WINDOW(), Stroke::new(1.0, theme::LINE()), 12, egui::Margin::same(10), |ui| {
                        ui.set_width(372.0);
                        self.contenu(ui, h);
                    });
                });
            let dehors = |p: egui::Pos2| !aire.response.rect.contains(p) && !b.contains(p);
            if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(dehors)) {
                self.quitter();
            }
        }
    }

    fn contenu(&mut self, ui: &mut Ui, haut: f32) {
        if self.client.is_none() {
            return self.demander_cle(ui);
        }
        let t = ui.input(|i| i.time);
        let h = if self.mobile { 44.0 } else { 36.0 };
        let marge = vec2(10.0, if self.mobile { 12.0 } else { 9.0 });
        // Texte imposé tel quel par KLIPY à qui utilise son service.
        let champ = egui::TextEdit::singleline(&mut self.texte).id(Id::new("recherche-gif")).hint_text("Search KLIPY").margin(marge);
        let rep = ui.add_sized([ui.available_width(), h], champ);
        clavier::suivre(&rep, &self.texte, clavier::Genre::Ligne);
        rep.widget_info(|| WidgetInfo::labeled(WidgetType::TextEdit, true, "Rechercher un GIF"));
        if self.viser && !ui.is_sizing_pass() {
            rep.request_focus();
            self.viser = false;
        }
        if rep.changed() {
            self.frappe = t;
        }
        if self.cherche.as_deref() != Some(self.texte.trim()) {
            let valide = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let reste = self.frappe + FRAPPE - t;
            if self.cherche.is_none() || valide || reste <= 0.0 {
                self.demander(ui.ctx(), 1);
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(reste));
            }
        }
        ui.add_space(4.0);
        let mut aire =
            egui::ScrollArea::vertical().id_salt("grille-gif").max_height(haut).min_scrolled_height(haut).auto_shrink([false, false]);
        if std::mem::take(&mut self.haut) {
            aire = aire.vertical_scroll_offset(0.0);
        }
        aire.show(ui, |ui| {
            self.grille(ui);
            let dit = |ui: &mut Ui, t: &str| ui.vertical_centered(|ui| ui.label(RichText::new(t).color(theme::MUTED())));
            match &self.etat {
                Etat::Cherche => {
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| ui.add(egui::Spinner::new().color(theme::MUTED())));
                }
                Etat::Echec(e) => {
                    ui.add_space(12.0);
                    dit(ui, e);
                    if ui.vertical_centered(|ui| ui.button("Réessayer").clicked()).inner {
                        self.demander(ui.ctx(), self.page);
                    }
                }
                Etat::Repos if self.liste.is_empty() => {
                    ui.add_space(12.0);
                    dit(ui, "Aucun GIF trouvé. Essayez un autre mot.");
                }
                Etat::Repos if self.suite => {
                    ui.add_space(6.0);
                    if ui.vertical_centered(|ui| ui.button("Afficher plus de GIF").clicked()).inner {
                        self.demander(ui.ctx(), self.page + 1);
                    }
                }
                Etat::Repos => {}
            }
        });
    }

    /// Colonnes de même largeur ; chaque GIF va sous la plus courte et garde ses proportions.
    fn grille(&mut self, ui: &mut Ui) {
        const ECART: f32 = 6.0;
        let large = ui.available_width() - 10.0;
        let n = if large > 520.0 { 3 } else { 2 };
        let l = (large - ECART * (n - 1) as f32) / n as f32;
        let mut bas = vec![0.0f32; n];
        let places: Vec<Rect> = self
            .liste
            .iter()
            .map(|g| {
                let c = (0..n).fold(0, |a, b| if bas[b] < bas[a] { b } else { a });
                let h = l * (g.hauteur as f32 / g.largeur as f32).clamp(0.4, 1.8);
                let r = Rect::from_min_size(pos2(c as f32 * (l + ECART), bas[c]), vec2(l, h));
                bas[c] += h + ECART;
                r
            })
            .collect();
        let (zone, _) = ui.allocate_exact_size(vec2(large, bas.iter().copied().fold(0.0, f32::max)), Sense::hover());
        let (vue, t) = (ui.clip_rect(), ui.input(|i| i.time));
        let mut choix = None;
        for (i, r) in places.into_iter().enumerate() {
            let r = r.translate(zone.min.to_vec2());
            let rep = ui.interact(r, Id::new(("gif", self.tour, i)), Sense::click());
            if rep.gained_focus() {
                rep.scroll_to_me(None);
            }
            if !vue.intersects(r) {
                continue;
            }
            let g = self.liste[i].clone();
            let nom = if g.titre.is_empty() { "GIF" } else { &g.titre };
            rep.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, nom));
            ui.painter().rect_filled(r, theme::RADIUS, theme::PRESS());
            if !self.vignettes.contains_key(&g.vignette) {
                self.charger(ui.ctx(), &g.vignette);
            }
            if let Some(v) = self.vignettes.get_mut(&g.vignette) {
                v.vue = t;
                match &v.trames {
                    Some(l) if l.is_empty() => {
                        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "Illisible", theme::regular(12.0), theme::MUTED());
                    }
                    Some(l) => image(ui, l, r, t),
                    None => {}
                }
            }
            if self.choisi.as_ref() == Some(&g.url) {
                ui.painter().rect_filled(r, theme::RADIUS, Color32::from_black_alpha(150));
                egui::Spinner::new().color(Color32::WHITE).paint_at(ui, Rect::from_center_size(r.center(), Vec2::splat(26.0)));
            } else if rep.has_focus() || rep.hovered() {
                ui.painter().rect_stroke(r, theme::RADIUS, Stroke::new(3.0, theme::ACCENT()), StrokeKind::Inside);
            }
            if rep.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && self.choisi.is_none() {
                choix = Some(g);
            }
        }
        if let Some(g) = choix {
            self.choisir(ui.ctx(), &g);
        }
    }

    fn demander_cle(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Activer les GIF").font(theme::bold(16.0)));
        let gris = |ui: &mut Ui, t: &str| ui.add(egui::Label::new(RichText::new(t).color(theme::MUTED())).wrap());
        gris(
            ui,
            "Les GIF viennent de KLIPY, qui demande une clé gratuite. Créez-la sur son site, dans «\u{a0}API Keys\u{a0}», puis collez-la ici.",
        );
        ui.hyperlink_to("Créer une clé sur partner.klipy.com", gifs::PARTENAIRE);
        ui.add_space(4.0);
        let champ = egui::TextEdit::singleline(&mut self.cle).id(Id::new("cle-klipy")).hint_text("Clé KLIPY").password(true);
        let rep = ui.add(champ.desired_width(f32::INFINITY).margin(vec2(10.0, if self.mobile { 12.0 } else { 9.0 })));
        clavier::suivre(&rep, &self.cle, clavier::Genre::Secret);
        if self.viser && !ui.is_sizing_pass() {
            rep.request_focus();
            self.viser = false;
        }
        if rep.changed() {
            self.refusee = false;
        }
        if self.refusee {
            ui.colored_label(theme::NOW(), "KLIPY ne reconnaît pas cette clé. Vérifiez qu'elle est copiée en entier.");
        }
        let entree = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let bonne = gifs::nettoyer(&self.cle);
        if (theme::bouton_ex(ui, "Activer", theme::Role::Primary, theme::ACCENT(), false, bonne.is_some()) || entree)
            && let Some(c) = bonne
        {
            self.client = client(&c);
            (self.cle, self.cherche, self.viser) = (c, None, !self.mobile);
        }
        gris(ui, "KLIPY reçoit les mots que vous cherchez et votre adresse IP, jamais vos messages.");
    }
}

fn image(ui: &Ui, l: &[(TextureHandle, f32)], r: Rect, t: f64) {
    let total: f32 = l.iter().map(|x| x.1).sum();
    let mut reste = if l.len() > 1 { (t % f64::from(total.max(0.01))) as f32 } else { 0.0 };
    let mut i = 0;
    while i + 1 < l.len() && reste >= l[i].1 {
        reste -= l[i].1;
        i += 1;
    }
    if l.len() > 1 {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f32((l[i].1 - reste).max(0.005)));
    }
    // Remplit la case sans déformer : ce qui dépasse est rogné.
    let (s, v) = (l[i].0.size_vec2(), r.size());
    let k = (v.x / s.x).max(v.y / s.y);
    let uv = Rect::from_center_size(pos2(0.5, 0.5), vec2(v.x / (s.x * k), v.y / (s.y * k)));
    egui::Image::new(&l[i].0).uv(uv).corner_radius(theme::RADIUS).paint_at(ui, r);
}
