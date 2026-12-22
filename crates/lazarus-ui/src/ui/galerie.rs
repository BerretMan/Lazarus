//! Images à l'écran : décodage en arrière-plan, textures bornées, animations, photos de profil, vue agrandie.
use super::{icone, motion, theme};
use crate::decodage::{self, Piece};
use eframe::egui::{self, Color32, Id, Rect, Sense, Stroke, TextureHandle, Vec2, pos2, vec2};
use lazarus_core::connecteur::Commande;
use lazarus_core::medias::Medias;
use lazarus_core::modele::{Conversation, Genre, IdConv, Media, Message, Reseau};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

/// Mémoire vidéo gardée pour les images hors de l'écran.
const RESERVE: usize = 160 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Taille {
    Avatar,
    Bulle,
    Grand,
}

impl Taille {
    fn cote(self) -> u32 {
        match self {
            Taille::Avatar => 160,
            Taille::Bulle => 1024,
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

/// Où va une pièce choisie par l'utilisateur.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum But {
    Message,
    Profil,
}

type Travail = Box<dyn FnOnce() + Send>;

pub struct Galerie {
    medias: Arc<Medias>,
    cache: HashMap<Cle, Entree>,
    file: mpsc::Sender<Travail>,
    tx: mpsc::Sender<Decodee>,
    rx: mpsc::Receiver<Decodee>,
    pieces_tx: mpsc::Sender<(But, Result<Piece, String>)>,
    pieces: mpsc::Receiver<(But, Result<Piece, String>)>,
    /// Ordres à transmettre aux connecteurs, relevés par l'appli à chaque image.
    pub ordres: Vec<(Reseau, Commande)>,
    demandes: HashSet<(IdConv, String)>,
    avatars: HashSet<IdConv>,
    echecs: HashSet<(IdConv, String)>,
    relies: HashSet<Reseau>,
    grand: Option<(String, Genre)>,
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
            grand: None,
            avis: None,
        }
    }

    /// À appeler une fois par image : reçoit les décodages finis et libère ce qui n'est plus vu.
    pub fn relever(&mut self, ctx: &egui::Context) {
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
    pub fn liaison(&mut self, r: Reseau, relie: bool) {
        if relie {
            self.relies.insert(r);
        } else {
            self.relies.remove(&r);
        }
        self.demandes.retain(|d| d.0.reseau != r);
        self.avatars.retain(|d| d.reseau != r);
        self.echecs.retain(|d| d.0.reseau != r);
    }

    pub fn echec(&mut self, conv: IdConv, id: String) {
        self.echecs.insert((conv, id));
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
                let anime = cle.1 != Taille::Avatar && !motion::reduced();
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
        let r = c.cle.reseau;
        if c.avatar.is_some() {
            // Si elle disparaît plus tard (changée ou retirée), on la redemandera une fois.
            self.avatars.remove(&c.cle);
        } else if self.relies.contains(&r) && self.avatars.insert(c.cle.clone()) {
            self.ordres.push((r, Commande::ChargerAvatar { conv: c.cle.id.clone() }));
        }
        let vue = c.avatar.as_deref().and_then(|a| self.trame(ui.ctx(), a, Taille::Avatar));
        let Some((id, t)) = vue else { return icone::dessiner(ui.painter(), centre, d, r) };
        // Recadrage centré : une photo n'est pas toujours carrée.
        let m = Vec2::splat(t.x.min(t.y) / 2.0) / t;
        egui::Image::new((id, t))
            .uv(Rect::from_min_max(pos2(0.5 - m.x, 0.5 - m.y), pos2(0.5 + m.x, 0.5 + m.y)))
            .corner_radius(d / 2.0)
            .paint_at(ui, Rect::from_center_size(centre, Vec2::splat(d)));
        let b = (d * 0.46).max(14.0);
        let p = centre + Vec2::splat(d / 2.0 - b * 0.36);
        ui.painter().circle_filled(p, b / 2.0 + 2.0, fond);
        icone::dessiner(ui.painter(), p, b, r);
    }

    /// Place d'un média dans une bulle large de `max` au plus.
    pub fn place(&self, k: &Media, max: f32) -> Vec2 {
        let max = vec2(max.min(340.0), 360.0);
        let connue = k.fichier.as_ref().and_then(|f| match self.cache.get(&(f.clone(), Taille::Bulle)) {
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
                if let Some((id, t)) = self.trame(ui.ctx(), f, Taille::Bulle) {
                    // Entière si ses proportions le permettent, sinon recadrée au centre.
                    let m = (r.size() / t).max_elem();
                    let uv = r.size() / (t * m) / 2.0;
                    egui::Image::new((id, t))
                        .uv(Rect::from_min_max(pos2(0.5 - uv.x, 0.5 - uv.y), pos2(0.5 + uv.x, 0.5 + uv.y)))
                        .corner_radius(10)
                        .paint_at(ui, r);
                    if k.genre == Genre::Video {
                        lecture(ui, r);
                    }
                    if clic {
                        self.grand = Some((f.clone(), k.genre));
                    }
                } else if self.illisible(f, Taille::Bulle) {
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
                    &format!("{} non téléchargée", if k.genre == Genre::Gif { "Animation" } else { k.genre.nom() }),
                    -10.0,
                    theme::MUTED(),
                );
                texte("Réessayer", 12.0, theme::ACCENT());
                if clic {
                    self.echecs.remove(&cle);
                    self.demandes.remove(&cle);
                }
            }
            None if !self.relies.contains(&m.conv.reseau) => texte(&format!("{} : hors ligne", k.genre.nom()), 0.0, theme::MUTED()),
            // Une vidéo peut peser lourd : elle attend un geste.
            None if k.genre == Genre::Video && !self.demandes.contains(&cle) && !clic => {
                texte("Vidéo", -10.0, theme::MUTED());
                texte("Télécharger", 12.0, theme::ACCENT());
            }
            None => {
                if self.demandes.insert(cle) {
                    self.ordres
                        .push((m.conv.reseau, Commande::ChargerMedia { conv: m.conv.id.clone(), id: m.id.clone(), media: k.clone() }));
                }
                egui::Spinner::new().color(theme::MUTED()).paint_at(ui, Rect::from_center_size(r.center(), Vec2::splat(22.0)));
            }
        }
        if rep.has_focus() {
            ui.painter().rect_stroke(r, 10.0, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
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

    pub fn agrandie(&self) -> bool {
        self.grand.is_some()
    }

    pub fn fermer(&mut self) {
        self.grand = None;
    }

    /// Vue agrandie par-dessus tout. Échap, « Fermer » ou un clic autour la quittent.
    pub fn agrandissement(&mut self, ctx: &egui::Context, mobile: bool) {
        let Some((f, genre)) = self.grand.clone() else { return };
        let ecran = ctx.content_rect();
        egui::Area::new(Id::new("agrandie")).order(egui::Order::Foreground).fixed_pos(ecran.min).show(ctx, |ui| {
            let (r, fond) = ui.allocate_exact_size(ecran.size(), Sense::click());
            ui.painter().rect_filled(ctx.viewport_rect(), 0.0, Color32::from_black_alpha(235));
            let h = if mobile { 44.0 } else { 32.0 };
            let cadre = Rect::from_min_max(r.min + vec2(12.0, h + 24.0), r.max - vec2(12.0, 16.0));
            let vue = self.trame(ctx, &f, Taille::Grand);
            let mut image = Rect::NOTHING;
            if let Some((id, t)) = vue {
                image = Rect::from_center_size(cadre.center(), t * (cadre.size() / t).min_elem().min(3.0));
                egui::Image::new((id, t)).paint_at(ui, image);
            } else {
                egui::Spinner::new().color(Color32::WHITE).paint_at(ui, Rect::from_center_size(cadre.center(), Vec2::splat(28.0)));
            }
            let barre = Rect::from_min_size(r.min + vec2(12.0, 12.0), vec2(r.width() - 24.0, h));
            let mut u = ui.new_child(egui::UiBuilder::new().max_rect(barre).layout(egui::Layout::right_to_left(egui::Align::Center)));
            let b = |t: &str| {
                egui::Button::new(egui::RichText::new(t).color(Color32::WHITE)).fill(Color32::from_gray(60)).min_size(vec2(0.0, h))
            };
            if u.add(b("Fermer")).clicked() {
                self.grand = None;
            }
            if cfg!(not(target_os = "android")) && u.add(b("Enregistrer")).clicked() {
                self.enregistrer(&f);
            }
            if genre == Genre::Video {
                // Instagram ne donne que l'image fixe.
                let film = self.medias.chemin(&f).is_some_and(|p| debut_mp4(&p));
                let t = if film {
                    "Première image. Enregistrez la vidéo pour la lire."
                } else {
                    "Aperçu. La vidéo se lit dans l'appli d'origine."
                };
                u.label(egui::RichText::new(t).color(Color32::WHITE));
            }
            if fond.clicked() && !fond.interact_pointer_pos().is_some_and(|p| image.contains(p)) {
                self.grand = None;
            }
        });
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
        self.preparer(ctx, but, || {
            let d = rfd::FileDialog::new().set_title("Choisir une image");
            d.add_filter("Images", &["jpg", "jpeg", "png", "webp", "gif"]).pick_file().map(|p| lire_fichier(&p))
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

fn debut_mp4(p: &std::path::Path) -> bool {
    let mut b = [0; 12];
    std::fs::File::open(p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b)).is_ok() && decodage::est_mp4(&b)
}

fn lire_fichier(p: &std::path::Path) -> Result<Vec<u8>, String> {
    let lisible = std::fs::metadata(p).map_err(|_| "Fichier illisible.".to_string())?;
    if !lisible.is_file() || lisible.len() > lazarus_core::medias::MAX as u64 {
        return Err("Fichier trop gros : 25 Mo au plus.".into());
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
