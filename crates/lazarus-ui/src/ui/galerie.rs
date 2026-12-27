//! Images à l'écran : décodage en arrière-plan, textures bornées, animations, photos de profil, vue agrandie.
use super::vocal::{self, Vocaux, minutes};
use super::{icone, motion, theme};
use crate::decodage::{self, Piece};
use crate::lecteur::Lecteur;
use eframe::egui::{self, Color32, Id, Rect, Sense, Stroke, TextureHandle, Vec2, pos2, vec2};
use lazarus_core::base::Present;
use lazarus_core::connecteur::{Commande, EtatConnexion};
use lazarus_core::liens::{Apercu, Lien};
use lazarus_core::medias::Medias;
use lazarus_core::modele::{Conversation, Genre, IdConv, Media, Message, Reseau};
use lazarus_core::personnes::Personne;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

/// Mémoire vidéo gardée pour les images hors de l'écran.
const RESERVE: usize = 160 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Taille {
    Avatar,
    Bulle,
    /// Première image d'une vidéo, dans une bulle.
    Fixe,
    Grand,
}

impl Taille {
    fn de(g: Genre) -> Self {
        if g == Genre::Video { Taille::Fixe } else { Taille::Bulle }
    }

    fn cote(self) -> u32 {
        match self {
            Taille::Avatar => 160,
            Taille::Bulle | Taille::Fixe => 1024,
            Taille::Grand => 2560,
        }
    }
}

type Cle = (String, Taille);
/// Résultat d'un décodage : trames et durées, `None` si illisible.
type Decodee = (Cle, Option<Vec<(TextureHandle, f32)>>);

struct Prete {
    trames: Vec<(TextureHandle, f32)>,
    total: f32,
    octets: usize,
    vue: f64,
}

enum Entree {
    EnCours,
    Prete(Prete),
    Illisible,
}

/// Demande à transmettre au hub.
pub enum Ordre {
    Connecteur(Reseau, Commande),
    /// Aperçu du lien d'un message, ou la vidéo de cet aperçu.
    Lien {
        conv: IdConv,
        id: String,
        url: String,
        film: bool,
    },
}

/// Où va une pièce choisie par l'utilisateur.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum But {
    Message,
    Profil,
}

/// Nom → (adresse, photo) dans un groupe.
pub type Membres = HashMap<String, (String, Option<String>)>;

type Travail = Box<dyn FnOnce() + Send>;

pub struct Galerie {
    medias: Arc<Medias>,
    cache: HashMap<Cle, Entree>,
    file: mpsc::Sender<Travail>,
    tx: mpsc::Sender<Decodee>,
    rx: mpsc::Receiver<Decodee>,
    pieces_tx: mpsc::Sender<(But, Result<Piece, String>)>,
    pieces: mpsc::Receiver<(But, Result<Piece, String>)>,
    /// Relevés par l'appli à chaque image.
    pub ordres: Vec<Ordre>,
    demandes: HashSet<(IdConv, String)>,
    avatars: HashSet<IdConv>,
    echecs: HashSet<(IdConv, String)>,
    relies: HashSet<Reseau>,
    /// Pourquoi un réseau n'est pas relié ; absent : aucun compte.
    coupures: HashMap<Reseau, &'static str>,
    /// Vidéos demandées ; vrai : introuvable.
    films: HashMap<(IdConv, String), bool>,
    /// Vidéo à lire dès qu'elle est là : la dernière touchée.
    attendu: Option<(IdConv, String)>,
    /// Fichiers qui sont des vidéos, et non leur image fixe.
    sont_films: HashMap<String, bool>,
    apercus: HashSet<(IdConv, String, String)>,
    grand: Option<String>,
    lecteur: Option<Lecteur>,
    muet: bool,
    pub vocaux: Vocaux,
    pub avis: Option<String>,
}

impl Galerie {
    pub fn new(medias: Arc<Medias>) -> Self {
        let (tx, rx) = mpsc::channel();
        let (pieces_tx, pieces) = mpsc::channel();
        let (file, travaux) = mpsc::channel::<Travail>();
        // Deux fils suffisent : un gros GIF ne bloque pas les photos, et l'appli reste fluide.
        let travaux = Arc::new(Mutex::new(travaux));
        for _ in 0..2 {
            let t = travaux.clone();
            std::thread::spawn(move || {
                loop {
                    let Ok(f) = t.lock().unwrap_or_else(|e| e.into_inner()).recv() else { return };
                    // Une panique du décodeur sur un fichier piégé ne coûte que ce fichier.
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
                }
            });
        }
        Self {
            vocaux: Vocaux::new(medias.clone()),
            medias,
            cache: HashMap::new(),
            file,
            tx,
            rx,
            pieces_tx,
            pieces,
            ordres: vec![],
            demandes: HashSet::new(),
            avatars: HashSet::new(),
            echecs: HashSet::new(),
            relies: HashSet::new(),
            coupures: HashMap::new(),
            films: HashMap::new(),
            attendu: None,
            sont_films: HashMap::new(),
            apercus: HashSet::new(),
            grand: None,
            lecteur: None,
            muet: false,
            avis: None,
        }
    }

    /// À appeler une fois par image : reçoit les décodages finis et libère ce qui n'est plus vu.
    pub fn relever(&mut self, ctx: &egui::Context) {
        self.vocaux.relever(ctx);
        if let Some(t) = self.vocaux.avis.take() {
            self.avis = Some(t);
        }
        let t = ctx.input(|i| i.time);
        for (cle, r) in self.rx.try_iter() {
            let e = match r {
                Some(trames) => Entree::Prete(Prete {
                    total: trames.iter().map(|x| x.1).sum(),
                    octets: trames.iter().map(|x| x.0.byte_size()).sum(),
                    trames,
                    vue: t,
                }),
                None => Entree::Illisible,
            };
            self.cache.insert(cle, e);
        }
        let mut hors: Vec<_> = self
            .cache
            .iter()
            .filter_map(|(k, e)| match e {
                Entree::Prete(p) if t - p.vue > 1.0 => Some((p.vue, p.octets, k.clone())),
                _ => None,
            })
            .collect();
        let mut total: usize = hors.iter().map(|h| h.1).sum();
        if total > RESERVE {
            hors.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, o, k) in hors {
                if total <= RESERVE {
                    break;
                }
                total -= o;
                self.cache.remove(&k);
            }
        }
    }

    /// La connexion d'un réseau a changé : une fois revenue, on redemande ce qui manquait.
    pub fn liaison(&mut self, r: Reseau, etat: &EtatConnexion) {
        if matches!(etat, EtatConnexion::Connecte { .. }) {
            self.relies.insert(r);
        } else {
            self.relies.remove(&r);
        }
        self.coupures.insert(r, coupure(etat));
        self.demandes.retain(|d| d.0.reseau != r);
        self.avatars.retain(|d| d.reseau != r);
        self.echecs.retain(|d| d.0.reseau != r);
        self.films.retain(|d, _| d.0.reseau != r);
    }

    pub fn echec(&mut self, conv: IdConv, id: String) {
        let cle = (conv, id);
        match self.films.get_mut(&cle) {
            Some(rate) => {
                *rate = true;
                self.attendu.take_if(|a| *a == cle);
            }
            None => {
                self.echecs.insert(cle);
            }
        }
    }

    /// Pièce préparée ailleurs, à joindre au message.
    pub fn poser(&self, p: Result<Piece, String>) {
        let _ = self.pieces_tx.send((But::Message, p));
    }

    /// Une autre conversation est affichée : une vidéo qui finit d'arriver ne doit plus s'ouvrir seule.
    pub fn quitter(&mut self) {
        self.attendu = None;
        self.vocaux.taire();
    }

    fn est_film(&mut self, f: &str) -> bool {
        if let Some(x) = self.sont_films.get(f) {
            return *x;
        }
        let x = self.medias.chemin(f).is_some_and(|p| debut_mp4(&p));
        self.sont_films.insert(f.into(), x);
        x
    }

    fn montrer(&mut self, ctx: &egui::Context, f: &str) {
        self.lecteur = None;
        self.vocaux.taire();
        if self.est_film(f)
            && let Some(p) = self.medias.chemin(f)
        {
            self.lecteur = Some(Lecteur::ouvrir(p, self.muet, ctx));
        }
        self.grand = Some(f.into());
    }

    /// Triangle « lecture » sur l'image d'une vidéo. Un clic la télécharge si besoin (`demande`), puis la lit.
    fn film(&mut self, ui: &egui::Ui, r: Rect, clic: bool, cle: &(IdConv, String), film: Option<&str>, demande: impl FnOnce() -> Ordre) {
        if let Some(f) = film {
            lecture(ui, r);
            self.films.remove(cle);
            if self.attendu.take_if(|a| a == cle).is_some() || clic {
                self.montrer(ui.ctx(), f);
            }
            return;
        }
        match self.films.get(cle) {
            Some(false) => {
                ui.painter().circle_filled(r.center(), 24.0, Color32::from_black_alpha(150));
                egui::Spinner::new().color(Color32::WHITE).paint_at(ui, Rect::from_center_size(r.center(), Vec2::splat(24.0)));
                return;
            }
            Some(true) => {
                ui.painter().rect_filled(r, 10.0, Color32::from_black_alpha(150));
                for (t, dy) in [("Vidéo introuvable ou trop lourde", -10.0), ("Réessayer", 12.0)] {
                    ui.painter().text(r.center() + vec2(0.0, dy), egui::Align2::CENTER_CENTER, t, theme::regular(13.0), Color32::WHITE);
                }
            }
            None => lecture(ui, r),
        }
        if clic {
            self.films.insert(cle.clone(), false);
            self.attendu = Some(cle.clone());
            self.ordres.push(demande());
        }
    }

    fn charger(&mut self, ctx: &egui::Context, nom: &str, taille: Taille) -> Option<&mut Prete> {
        let cle = (nom.to_owned(), taille);
        if !self.cache.contains_key(&cle) {
            self.cache.insert(cle.clone(), Entree::EnCours);
            let (medias, tx, ctx, cle) = (self.medias.clone(), self.tx.clone(), ctx.clone(), cle.clone());
            let _ = self.file.send(Box::new(move || {
                // Annonce un échec même si le décodage panique.
                struct Fin(Option<Cle>, mpsc::Sender<Decodee>, egui::Context);
                impl Drop for Fin {
                    fn drop(&mut self) {
                        if let Some(c) = self.0.take() {
                            let _ = self.1.send((c, None));
                        }
                        self.2.request_repaint();
                    }
                }
                let mut fin = Fin(Some(cle.clone()), tx.clone(), ctx.clone());
                let anime = !matches!(cle.1, Taille::Avatar | Taille::Fixe) && !motion::reduced();
                let Ok(v) = medias.lire(&cle.0).map_err(|e| e.to_string()).and_then(|o| decodage::decoder(&o, cle.1.cote(), anime)) else {
                    return;
                };
                let trames = v.images.into_iter().enumerate().map(|(n, (i, d))| {
                    let c = egui::ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], &i);
                    (ctx.load_texture(format!("{}#{n}", cle.0), c, egui::TextureOptions::LINEAR), d)
                });
                let trames = trames.collect();
                fin.0 = None;
                let _ = tx.send((cle, Some(trames)));
            }));
        }
        match self.cache.get_mut(&cle) {
            Some(Entree::Prete(p)) => {
                p.vue = ctx.input(|i| i.time);
                Some(p)
            }
            _ => None,
        }
    }

    /// Image à montrer maintenant, et sa taille d'origine.
    fn trame(&mut self, ctx: &egui::Context, nom: &str, taille: Taille) -> Option<(egui::TextureId, Vec2)> {
        let t = ctx.input(|i| i.time);
        let p = self.charger(ctx, nom, taille)?;
        let mut reste = if p.trames.len() > 1 { (t % f64::from(p.total.max(0.01))) as f32 } else { 0.0 };
        let mut i = 0;
        while i + 1 < p.trames.len() && reste >= p.trames[i].1 {
            reste -= p.trames[i].1;
            i += 1;
        }
        let (x, d) = &p.trames[i];
        if p.trames.len() > 1 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f32((d - reste).max(0.005)));
        }
        Some((x.id(), x.size_vec2()))
    }

    fn illisible(&self, nom: &str, taille: Taille) -> bool {
        matches!(self.cache.get(&(nom.to_owned(), taille)), Some(Entree::Illisible))
    }

    /// Photo de profil, avec l'icône du réseau en médaillon. Sans photo : l'icône du réseau seule.
    pub fn avatar(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, c: &Conversation, fond: Color32) {
        self.visage(ui, centre, d, c, Some(fond));
    }

    /// Photo d'une personne regroupée : la première connue. Ses réseaux sont montrés à côté, d'où l'absence de médaillon.
    pub fn avatar_personne(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, p: &Personne, fond: Color32) {
        if let [c] = &p.comptes[..] {
            return self.avatar(ui, centre, d, c, fond);
        }
        p.comptes.iter().for_each(|c| self.demander_avatar(c));
        let c = p.comptes.iter().find(|c| c.avatar.is_some()).unwrap_or(&p.comptes[0]);
        self.visage(ui, centre, d, c, None);
    }

    fn demander_avatar(&mut self, c: &Conversation) {
        self.demander_photo(&c.cle, c.avatar.is_some());
    }

    /// `cle` : une conversation, ou une personne d'un groupe.
    fn demander_photo(&mut self, cle: &IdConv, connue: bool) {
        if connue {
            // Si elle disparaît plus tard (changée ou retirée), on la redemandera une fois.
            self.avatars.remove(cle);
        } else if self.relies.contains(&cle.reseau) && self.avatars.insert(cle.clone()) {
            self.ordres.push(Ordre::Connecteur(cle.reseau, Commande::ChargerAvatar { conv: cle.id.clone() }));
        }
    }

    /// `medaillon` : couleur du fond, si l'icône du réseau doit s'y détacher.
    fn visage(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, c: &Conversation, medaillon: Option<Color32>) {
        self.demander_avatar(c);
        let r = c.cle.reseau;
        if !self.photo(ui, centre, d, c.avatar.as_deref()) {
            return icone::dessiner(ui.painter(), centre, d, r);
        }
        let Some(fond) = medaillon else { return };
        let b = (d * 0.46).max(14.0);
        let p = centre + Vec2::splat(d / 2.0 - b * 0.36);
        ui.painter().circle_filled(p, b / 2.0 + 2.0, fond);
        icone::dessiner(ui.painter(), p, b, r);
    }

    /// Qui a écrit ce message : sa photo, ou ses initiales.
    pub fn auteur(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, c: &Conversation, m: &Message, membres: &Membres) {
        let photo = if !c.groupe {
            self.demander_avatar(c);
            c.avatar.as_deref()
        } else if let Some((adresse, photo)) = membres.get(&m.auteur) {
            self.demander_photo(&IdConv::new(c.cle.reseau, adresse.as_str()), photo.is_some());
            photo.as_deref()
        } else {
            None
        };
        if self.photo(ui, centre, d, photo) {
            return;
        }
        pastille(ui, centre, d, if c.groupe { &m.auteur } else { &c.titre });
    }

    /// Membre d'un groupe, dans sa fiche : sa photo, ou ses initiales.
    pub fn participant(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, r: Reseau, p: &Present, nom: &str) {
        self.demander_photo(&IdConv::new(r, p.qui.adresse.as_str()), p.photo.is_some());
        if !self.photo(ui, centre, d, p.photo.as_deref()) {
            pastille(ui, centre, d, nom);
        }
    }

    /// Faux : pas de photo, ou pas encore prête.
    fn photo(&mut self, ui: &egui::Ui, centre: egui::Pos2, d: f32, fichier: Option<&str>) -> bool {
        let vue = fichier.and_then(|a| self.trame(ui.ctx(), a, Taille::Avatar));
        let Some((id, t)) = vue else { return false };
        // Recadrage centré : une photo n'est pas toujours carrée.
        let m = Vec2::splat(t.x.min(t.y) / 2.0) / t;
        egui::Image::new((id, t))
            .uv(Rect::from_min_max(pos2(0.5 - m.x, 0.5 - m.y), pos2(0.5 + m.x, 0.5 + m.y)))
            .corner_radius(d / 2.0)
            .paint_at(ui, Rect::from_center_size(centre, Vec2::splat(d)));
        true
    }

    /// Place d'un média dans une bulle large de `max` au plus.
    pub fn place(&self, k: &Media, max: f32) -> Vec2 {
        if k.genre == Genre::Audio {
            return vocal::place(max);
        }
        let max = vec2(max.min(340.0), 360.0);
        let connue = k.fichier.as_ref().and_then(|f| match self.cache.get(&(f.clone(), Taille::de(k.genre))) {
            Some(Entree::Prete(p)) => p.trames.first().map(|t| t.0.size_vec2()),
            _ => None,
        });
        let t = match connue {
            Some(t) => t,
            None if k.largeur > 0 && k.hauteur > 0 => vec2(k.largeur as f32, k.hauteur as f32),
            None => vec2(240.0, 180.0),
        };
        // Une petite image grandit jusqu'à être confortable à toucher, une bande très fine reste visible.
        let t = t * (max / t).min_elem().min(2.0);
        vec2(t.x.max(120.0).min(max.x), t.y.max(60.0))
    }

    /// Dessine le média d'un message : image, animation, ou de quoi le télécharger.
    pub fn media(&mut self, ui: &mut egui::Ui, m: &Message, k: &Media, place: Vec2) {
        if k.genre == Genre::Audio && k.fichier.is_some() {
            return self.vocal(ui, k, place);
        }
        let (r, rep) = ui.allocate_exact_size(place, Sense::click());
        let mut nom = k.genre.nom().to_string();
        if !m.texte.is_empty() {
            nom = format!("{nom}, {}", m.texte);
        }
        rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &nom));
        if !ui.is_rect_visible(r) {
            return;
        }
        let clic = rep.clicked();
        let rep = rep.on_hover_cursor(egui::CursorIcon::PointingHand);
        let p = ui.painter();
        p.rect_filled(r, 10.0, theme::PANEL());
        let cle = (m.conv.clone(), m.id.clone());
        let texte = |t: &str, dy: f32, c: Color32| {
            p.text(r.center() + vec2(0.0, dy), egui::Align2::CENTER_CENTER, t, theme::regular(13.0), c);
        };
        match &k.fichier {
            Some(f) => {
                if let Some((id, t)) = self.trame(ui.ctx(), f, Taille::de(k.genre)) {
                    // Entière si ses proportions le permettent, sinon recadrée au centre.
                    let uv = r.size() / (t * (r.size() / t).max_elem()) / 2.0;
                    egui::Image::new((id, t))
                        .uv(Rect::from_min_max(pos2(0.5 - uv.x, 0.5 - uv.y), pos2(0.5 + uv.x, 0.5 + uv.y)))
                        .corner_radius(10)
                        .paint_at(ui, r);
                    if k.genre == Genre::Video {
                        let pret = self.est_film(f).then_some(f.as_str());
                        let ici = self.relies.contains(&m.conv.reseau);
                        if clic && !ici && pret.is_none() {
                            self.avis = Some(format!("{} : la vidéo se chargera une fois la connexion revenue.", m.conv.reseau.nom()));
                        }
                        self.film(ui, r, clic && (ici || pret.is_some()), &cle, pret, || {
                            Ordre::Connecteur(
                                m.conv.reseau,
                                Commande::ChargerFilm { conv: m.conv.id.clone(), id: m.id.clone(), media: k.clone() },
                            )
                        });
                    } else if clic {
                        self.montrer(ui.ctx(), f);
                    }
                } else if self.illisible(f, Taille::de(k.genre)) {
                    texte(&format!("{} illisible ici", k.genre.nom()), -10.0, theme::MUTED());
                    texte("Enregistrer", 12.0, theme::ACCENT());
                    if clic {
                        self.enregistrer(f);
                    }
                } else {
                    egui::Spinner::new().color(theme::MUTED()).paint_at(ui, Rect::from_center_size(r.center(), Vec2::splat(22.0)));
                }
            }
            None if self.echecs.contains(&cle) => {
                texte(
                    match k.genre {
                        Genre::Image => "Photo non téléchargée",
                        Genre::Gif => "Animation non téléchargée",
                        Genre::Video => "Vidéo non téléchargée",
                        Genre::Audio => "Message vocal non téléchargé",
                    },
                    -10.0,
                    theme::MUTED(),
                );
                texte("Réessayer", 12.0, theme::ACCENT());
                if clic {
                    self.echecs.remove(&cle);
                    self.demandes.remove(&cle);
                }
            }
            None if !self.relies.contains(&m.conv.reseau) => {
                texte(k.genre.nom(), -10.0, theme::MUTED());
                texte(self.coupures.get(&m.conv.reseau).copied().unwrap_or(A_RELIER), 12.0, theme::MUTED());
            }
            // Une vidéo peut peser lourd : elle attend un geste.
            None if k.genre == Genre::Video && !m.conv.reseau.image_fixe() && !self.demandes.contains(&cle) && !clic => {
                texte("Vidéo", -10.0, theme::MUTED());
                texte("Télécharger", 12.0, theme::ACCENT());
            }
            None if k.genre == Genre::Audio && k.largeur > vocal::LONG && !self.demandes.contains(&cle) && !clic => {
                texte(&format!("Son de {}", minutes(f64::from(k.largeur) / 1000.0)), -10.0, theme::MUTED());
                texte("Télécharger", 12.0, theme::ACCENT());
            }
            None => {
                if self.demandes.insert(cle.clone()) {
                    let c = Commande::ChargerMedia { conv: m.conv.id.clone(), id: m.id.clone(), media: k.clone() };
                    self.ordres.push(Ordre::Connecteur(m.conv.reseau, c));
                    if clic && k.genre == Genre::Video && !m.conv.reseau.image_fixe() {
                        self.attendu = Some(cle);
                    }
                }
                egui::Spinner::new().color(theme::MUTED()).paint_at(ui, Rect::from_center_size(r.center(), Vec2::splat(22.0)));
            }
        }
        if rep.has_focus() {
            ui.painter().rect_stroke(r, 10.0, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
        }
    }

    /// Message vocal à écouter : dans une bulle, ou avant de l'envoyer.
    pub fn vocal(&mut self, ui: &mut egui::Ui, k: &Media, place: Vec2) {
        let Some(f) = &k.fichier else { return };
        let file = |t| drop(self.file.send(t));
        if self.vocaux.bulle(ui, place, f, k.largeur, file) {
            self.enregistrer(f);
        }
    }

    /// Miniature de la pièce prête à partir.
    pub fn miniature(&mut self, ui: &mut egui::Ui, k: &Media) {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
        ui.painter().rect_filled(r, 8.0, theme::PANEL());
        if let Some((id, t)) = k.fichier.as_ref().and_then(|f| self.trame(ui.ctx(), f, Taille::Bulle)) {
            let m = Vec2::splat(t.x.min(t.y) / 2.0) / t;
            egui::Image::new((id, t))
                .uv(Rect::from_min_max(pos2(0.5 - m.x, 0.5 - m.y), pos2(0.5 + m.x, 0.5 + m.y)))
                .corner_radius(8)
                .paint_at(ui, r);
        }
    }

    /// Photo ronde simple (ma photo de profil).
    pub fn rond(&mut self, ui: &mut egui::Ui, nom: &str, d: f32) {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(d), Sense::hover());
        if let Some((id, t)) = self.trame(ui.ctx(), nom, Taille::Avatar) {
            egui::Image::new((id, t)).corner_radius(d / 2.0).paint_at(ui, r);
        }
    }

    pub fn agrandir(&mut self, fichier: String) {
        self.fermer();
        self.grand = Some(fichier);
    }

    pub fn agrandie(&self) -> bool {
        self.grand.is_some()
    }

    pub fn fermer(&mut self) {
        self.grand = None;
        self.lecteur = None;
    }

    /// Vue agrandie par-dessus tout. Échap, « Fermer » ou un clic autour la quittent.
    pub fn agrandissement(&mut self, ctx: &egui::Context, mobile: bool) {
        let Some(f) = self.grand.clone() else { return };
        let mut lecteur = self.lecteur.take();
        let mut fermer = false;
        let ecran = ctx.content_rect();
        egui::Area::new(Id::new("agrandie")).order(egui::Order::Foreground).fixed_pos(ecran.min).show(ctx, |ui| {
            let (r, fond) = ui.allocate_exact_size(ecran.size(), Sense::click());
            ui.painter().rect_filled(ctx.viewport_rect(), 0.0, Color32::from_black_alpha(235));
            let h = if mobile { 44.0 } else { 32.0 };
            let rangees = if r.width() < ETROIT { 2.0 } else { 1.0 };
            let bas = if lecteur.is_some() { h * rangees + 28.0 } else { 16.0 };
            let cadre = Rect::from_min_max(r.min + vec2(12.0, h + 24.0), r.max - vec2(12.0, bas));
            let echec = lecteur.as_ref().is_some_and(|l| l.echec);
            let quarts = lecteur.as_ref().map_or(0, |l| l.quarts);
            let vue = match &mut lecteur {
                Some(l) => l.image(ctx),
                None => self.trame(ctx, &f, Taille::Grand),
            };
            let mut image = Rect::NOTHING;
            if let Some((id, t)) = vue {
                let t = lecteur.as_ref().map_or(t, |l| l.debout(t));
                image = Rect::from_center_size(cadre.center(), t * (cadre.size() / t).min_elem().min(3.0));
                peindre(ui, id, image, quarts);
            } else if echec {
                ui.painter().text(
                    cadre.center(),
                    egui::Align2::CENTER_CENTER,
                    "Ce format de vidéo ne se lit pas ici.",
                    theme::regular(15.0),
                    Color32::WHITE,
                );
            } else {
                egui::Spinner::new().color(Color32::WHITE).paint_at(ui, Rect::from_center_size(cadre.center(), Vec2::splat(28.0)));
            }
            let barre = Rect::from_min_size(r.min + vec2(12.0, 12.0), vec2(r.width() - 24.0, h));
            let mut u = ui.new_child(egui::UiBuilder::new().max_rect(barre).layout(egui::Layout::right_to_left(egui::Align::Center)));
            if u.add(blanc("Fermer", h)).clicked() {
                fermer = true;
            }
            if cfg!(not(target_os = "android")) && u.add(blanc("Enregistrer", h)).clicked() {
                self.enregistrer(&f);
            }
            let dedans = fond.interact_pointer_pos().is_some_and(|p| image.contains(p));
            if let Some(l) = lecteur.as_mut().filter(|l| !l.echec) {
                let barre = Rect::from_min_max(pos2(r.min.x + 12.0, r.max.y - h * rangees - 14.0), r.max - vec2(12.0, 14.0));
                let libre = ui.memory(|m| m.focused().is_none());
                if (fond.clicked() && dedans) || (libre && ui.input(|i| i.key_pressed(egui::Key::Space))) {
                    l.basculer();
                }
                commandes(ui, barre, l, h, rangees > 1.0);
                self.muet = l.muet();
            }
            if fond.clicked() && !dedans {
                fermer = true;
            }
        });
        if fermer {
            self.fermer();
        } else {
            self.lecteur = lecteur;
        }
    }

    /// Carte d'un lien sous le texte d'un message : image, site, titre. `large` : largeur de la bulle.
    pub fn carte(&mut self, ui: &mut egui::Ui, m: &Message, l: &Lien, a: Option<&Apercu>, large: f32) {
        let cle = (m.conv.clone(), m.id.clone());
        let demande = (m.conv.clone(), m.id.clone(), l.url.clone());
        let ordre = |film| Ordre::Lien { conv: m.conv.clone(), id: m.id.clone(), url: l.url.clone(), film };
        let a = a.filter(|a| a.url == l.url);
        if a.is_none() && l.connu && ui.is_rect_visible(ui.max_rect().intersect(ui.clip_rect())) && self.apercus.insert(demande.clone()) {
            self.ordres.push(ordre(false));
        }
        ui.add_space(4.0);
        let mut ouvrir = false;
        if let Some((a, i)) = a.and_then(|a| Some((a, a.image.as_ref()?))) {
            let k =
                Media { genre: Genre::Image, largeur: a.largeur, hauteur: a.hauteur, reference: String::new(), fichier: Some(i.clone()) };
            let place = self.place(&k, large);
            let (r, rep) = ui.allocate_exact_size(vec2(large.min(340.0), place.y), Sense::click());
            let dire = if a.lisible { "Lire la vidéo" } else { "Ouvrir le lien" };
            rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{dire} : {}", a.titre)));
            if ui.is_rect_visible(r) {
                ui.painter().rect_filled(r, 10.0, theme::PANEL());
                if let Some((id, t)) = self.trame(ui.ctx(), i, Taille::Bulle) {
                    let uv = r.size() / (t * (r.size() / t).max_elem()) / 2.0;
                    egui::Image::new((id, t))
                        .uv(Rect::from_min_max(pos2(0.5 - uv.x, 0.5 - uv.y), pos2(0.5 + uv.x, 0.5 + uv.y)))
                        .corner_radius(10)
                        .paint_at(ui, r);
                }
                if a.lisible {
                    self.film(ui, r, rep.clicked(), &cle, a.film.as_deref(), || ordre(true));
                } else {
                    ouvrir |= rep.clicked();
                }
                if rep.has_focus() {
                    ui.painter().rect_stroke(r, 10.0, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
                }
            }
            rep.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        let ligne = |ui: &egui::Ui, t: &str, f: egui::FontId, c: Color32, lignes: usize| {
            let mut j = egui::text::LayoutJob::simple(t.into(), f, c, large);
            j.wrap.max_rows = lignes;
            ui.fonts_mut(|x| x.layout_job(j))
        };
        let (site, titre, description) =
            a.map_or((l.hote.as_str(), "", ""), |a| (a.site.as_str(), a.titre.as_str(), a.description.as_str()));
        let mut textes = vec![ligne(ui, site, theme::regular(12.0), theme::MUTED(), 1)];
        if !titre.is_empty() {
            textes.push(ligne(ui, titre, theme::bold(14.0), theme::TEXT(), 2));
        }
        if !description.is_empty() {
            textes.push(ligne(ui, description, theme::regular(13.0), theme::MUTED(), 2));
        }
        // Le vrai serveur, toujours : un site choisit lui-même son nom et son titre.
        let suite = if site.eq_ignore_ascii_case(&l.hote) { "Ouvrir".to_string() } else { format!("Ouvrir {}", l.hote) };
        textes.push(ligne(ui, &suite, theme::regular(13.0), theme::ACCENT(), 1));
        let haut = textes.iter().map(|t| t.size().y + 2.0).sum::<f32>();
        let (r, rep) = ui.allocate_exact_size(vec2(large, haut), Sense::click());
        rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, true, format!("{suite}, {titre}")));
        if rep.has_focus() {
            ui.painter().rect_stroke(r.expand(2.0), 6.0, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Outside);
        }
        let mut y = r.min.y;
        for t in textes {
            let dy = t.size().y + 2.0;
            ui.painter().galley(pos2(r.min.x, y), t, theme::TEXT());
            y += dy;
        }
        ouvrir |= rep.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(&l.url).clicked();
        if ouvrir {
            ui.ctx().open_url(egui::OpenUrl::new_tab(&l.url));
        }
        if a.is_none() && !l.connu && l.url.starts_with("https://") {
            // Aller voir révèle l'adresse IP à ce site : c'est à l'utilisateur d'en décider.
            if self.echecs.contains(&cle) {
                ui.label(egui::RichText::new("Pas d'aperçu.").font(theme::regular(12.0)).color(theme::MUTED()));
            } else if self.apercus.contains(&demande) {
                ui.spinner();
            } else if ui.link(egui::RichText::new("Afficher l'aperçu").font(theme::regular(13.0))).clicked() {
                self.apercus.insert(demande);
                self.ordres.push(ordre(false));
            }
        }
    }

    /// Copie dans Téléchargements, sans jamais remplacer un fichier.
    fn enregistrer(&mut self, nom: &str) {
        let r = (|| {
            let o = self.medias.lire(nom)?;
            let d = lazarus_core::platform::telechargements().ok_or_else(|| std::io::Error::other("dossier introuvable"))?;
            let t = chrono::Local::now().format("%Y-%m-%d_%H%M%S");
            for n in 0..100 {
                let suite = if n == 0 { String::new() } else { format!("-{n}") };
                let p = d.join(format!("Lazarus_{t}{suite}.{}", decodage::extension(&o)));
                match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                    Ok(mut f) => return std::io::Write::write_all(&mut f, &o).map(|()| p),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
            Err(std::io::Error::other("trop de fichiers du même nom"))
        })();
        self.avis = Some(match r {
            Ok(p) => format!("Enregistré : {}", p.display()),
            Err(e) => format!("Enregistrement impossible : {e}"),
        });
    }

    fn preparer(&self, ctx: &egui::Context, but: But, lire: impl FnOnce() -> Option<Result<Vec<u8>, String>> + Send + 'static) {
        let (tx, ctx) = (self.pieces_tx.clone(), ctx.clone());
        // Fil à part : le sélecteur de fichiers reste ouvert aussi longtemps que l'utilisateur le veut.
        std::thread::spawn(move || {
            let Some(o) = lire() else { return };
            let carre = (but == But::Profil).then_some(512);
            let _ = tx.send((but, o.and_then(|o| decodage::preparer(&o, carre))));
            ctx.request_repaint();
        });
    }

    pub fn deposer(&self, ctx: &egui::Context, but: But, p: PathBuf) {
        self.preparer(ctx, but, move || Some(lire_fichier(&p)));
    }

    #[cfg(not(target_os = "android"))]
    pub fn choisir(&self, ctx: &egui::Context, but: But) {
        self.preparer(ctx, but, move || {
            let d = rfd::FileDialog::new();
            let images = ["jpg", "jpeg", "png", "webp", "gif"];
            let d = match but {
                But::Message => {
                    d.set_title("Choisir une photo ou une vidéo").add_filter("Photos et vidéos", &[&images[..], &["mp4", "m4v"]].concat())
                }
                But::Profil => d.set_title("Choisir une image").add_filter("Images", &images),
            };
            d.pick_file().map(|p| lire_fichier(&p))
        });
    }

    #[cfg(target_os = "android")]
    pub fn choisir(&self, ctx: &egui::Context, but: But) {
        use crate::fichiers::Quoi;
        let quoi = if but == But::Message { Quoi::ImagesEtVideos } else { Quoi::Images };
        self.preparer(ctx, but, move || crate::fichiers::choisir(quoi).map(lire_copie));
    }

    /// Image envoyée par le clavier d'Android. Sans conversation ouverte (`garder` faux), elle est seulement effacée.
    pub fn recevoir(&self, ctx: &egui::Context, f: Result<PathBuf, String>, garder: bool) {
        self.preparer(ctx, But::Message, move || {
            let o = lire_copie(f);
            garder.then_some(o)
        });
    }

    /// Image du presse-papiers, s'il y en a une.
    #[cfg(not(target_os = "android"))]
    pub fn coller(&self, ctx: &egui::Context) {
        self.preparer(ctx, But::Message, || {
            let i = arboard::Clipboard::new().and_then(|mut c| c.get_image()).ok()?;
            let i = image::RgbaImage::from_raw(i.width as u32, i.height as u32, i.bytes.into_owned())?;
            let mut o = std::io::Cursor::new(vec![]);
            Some(i.write_to(&mut o, image::ImageFormat::Png).map(|()| o.into_inner()).map_err(|e| e.to_string()))
        });
    }

    pub fn pieces(&self) -> Vec<(But, Result<Piece, String>)> {
        self.pieces.try_iter().collect()
    }
}

const A_RELIER: &str = "Compte à relier";

/// Ce qui empêche un téléchargement : « hors ligne » se répare seul, un compte à relier demande un geste.
fn coupure(e: &EtatConnexion) -> &'static str {
    match e {
        EtatConnexion::HorsLigne(_) => "Hors ligne",
        EtatConnexion::EnCours | EtatConnexion::Ailleurs { .. } | EtatConnexion::Connecte { .. } => "Connexion…",
        _ => A_RELIER,
    }
}

fn debut_mp4(p: &std::path::Path) -> bool {
    let mut b = [0; 12];
    std::fs::File::open(p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)).is_ok() && decodage::est_mp4(&b)
}

fn lire_copie(p: Result<PathBuf, String>) -> Result<Vec<u8>, String> {
    let p = p?;
    let o = lire_fichier(&p);
    let _ = std::fs::remove_file(p);
    o
}

fn lire_fichier(p: &std::path::Path) -> Result<Vec<u8>, String> {
    let lisible = std::fs::metadata(p).map_err(|_| "Fichier illisible.".to_string())?;
    if !lisible.is_file() || lisible.len() > lazarus_core::medias::MAX_ENVOI as u64 {
        return Err("Fichier trop gros : 100 Mo au plus.".into());
    }
    std::fs::read(p).map_err(|_| "Fichier illisible.".into())
}

/// Triangle « lecture » sur une vignette de vidéo.
fn lecture(ui: &egui::Ui, r: Rect) {
    let c = r.center();
    ui.painter().circle_filled(c, 24.0, Color32::from_black_alpha(150));
    let t = vec![c + vec2(-7.0, -11.0), c + vec2(12.0, 0.0), c + vec2(-7.0, 11.0)];
    ui.painter().add(egui::Shape::convex_polygon(t, Color32::WHITE, Stroke::NONE));
}

/// Deux lettres au plus ; pour un numéro, ses deux derniers chiffres.
fn pastille(ui: &egui::Ui, centre: egui::Pos2, d: f32, nom: &str) {
    let t = initiales(nom);
    super::polices::voir(&t);
    ui.painter().circle_filled(centre, d / 2.0, teinte(nom));
    ui.painter().text(centre, egui::Align2::CENTER_CENTER, t, theme::bold(d * 0.4), Color32::WHITE);
}

fn initiales(nom: &str) -> String {
    let mut l = nom.split_whitespace().filter_map(|m| m.chars().find(|c| c.is_alphabetic()));
    if let Some(a) = l.next() {
        return [Some(a), l.next_back()].into_iter().flatten().flat_map(char::to_uppercase).collect();
    }
    let n: Vec<char> = nom.chars().filter(char::is_ascii_digit).collect();
    if n.is_empty() { "?".into() } else { n[n.len().saturating_sub(2)..].iter().collect() }
}

/// Toujours la même pour un nom. Assez sombre pour des lettres blanches, et jamais la teinte du sceau.
fn teinte(nom: &str) -> Color32 {
    const T: [(u8, u8, u8); 6] =
        [(0x1F, 0x5F, 0x8B), (0x2E, 0x6B, 0x4F), (0x7A, 0x4E, 0x1D), (0x8A, 0x3B, 0x2E), (0x3F, 0x55, 0x63), (0x1D, 0x6B, 0x70)];
    let n = nom.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
    let (r, v, b) = T[n as usize % T.len()];
    Color32::from_rgb(r, v, b)
}

#[cfg(test)]
#[test]
fn initiales_d_un_nom() {
    for (nom, attendu) in
        [("Camille", "C"), ("noé de la Tour", "NT"), ("🔥 élise 🔥", "É"), ("+33 6 12 34 56 78", "78"), ("7", "7"), ("🔥", "?"), ("", "?")]
    {
        assert_eq!(initiales(nom), attendu, "{nom}");
    }
}

fn blanc(t: &str, h: f32) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(t).color(Color32::WHITE)).fill(Color32::from_gray(60)).min_size(vec2(0.0, h))
}

/// Peint une image tournée de `quarts` quarts de tour à droite.
fn peindre(ui: &egui::Ui, id: egui::TextureId, r: Rect, quarts: u8) {
    let coins = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()];
    let uv = [pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0)];
    let mut m = egui::Mesh::with_texture(id);
    for (n, p) in coins.into_iter().enumerate() {
        m.vertices.push(egui::epaint::Vertex { pos: p, uv: uv[(n + 4 - usize::from(quarts % 4)) % 4], color: Color32::WHITE });
    }
    m.indices = vec![0, 1, 2, 0, 2, 3];
    ui.painter().add(egui::Shape::mesh(m));
}

/// En dessous, la barre de position a sa propre ligne.
const ETROIT: f32 = 520.0;

/// Lecture, position et son.
fn commandes(ui: &mut egui::Ui, r: Rect, l: &mut Lecteur, h: f32, etroit: bool) {
    let mut u = ui.new_child(egui::UiBuilder::new().max_rect(r));
    let son = l.sonore();
    let ligne = vec2(r.width(), h);
    let gauche = egui::Layout::left_to_right(egui::Align::Center);
    if etroit {
        u.spacing_mut().item_spacing.y = 0.0;
        u.allocate_ui_with_layout(ligne, gauche, |u| position(u, l, r.width()));
        u.allocate_ui_with_layout(ligne, gauche, |u| {
            lire(u, l, h);
            temps(u, l);
            u.with_layout(egui::Layout::right_to_left(egui::Align::Center), |u| couper(u, l, h, son));
        });
    } else {
        u.allocate_ui_with_layout(ligne, gauche, |u| {
            lire(u, l, h);
            let large = u.available_width() - if son { 215.0 } else { 100.0 };
            position(u, l, large);
            temps(u, l);
            couper(u, l, h, son);
        });
    }
}

fn lire(u: &mut egui::Ui, l: &mut Lecteur, h: f32) {
    if u.add(blanc(if l.joue() { "Pause" } else { "Lire" }, h).min_size(vec2(64.0, h))).clicked() {
        l.basculer();
    }
}

fn position(u: &mut egui::Ui, l: &mut Lecteur, large: f32) {
    let mut t = l.position();
    u.spacing_mut().slider_width = large.max(60.0);
    u.visuals_mut().widgets.inactive.bg_fill = Color32::from_gray(90);
    let rep = u.add(egui::Slider::new(&mut t, 0.0..=l.duree.max(0.1)).show_value(false).trailing_fill(true));
    rep.widget_info(|| egui::WidgetInfo::slider(true, l.position(), "Position dans la vidéo"));
    if rep.changed() {
        l.aller(t);
    }
}

fn temps(u: &mut egui::Ui, l: &Lecteur) {
    let t = format!("{} / {}", minutes(l.position()), minutes(l.duree));
    u.label(egui::RichText::new(t).font(theme::regular(13.0)).color(Color32::WHITE));
}

fn couper(u: &mut egui::Ui, l: &Lecteur, h: f32, son: bool) {
    if son && u.add(blanc(if l.muet() { "Remettre le son" } else { "Couper le son" }, h)).clicked() {
        l.couper(!l.muet());
    }
}
