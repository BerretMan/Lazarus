//! Lecture d'une vidéo MP4 : images H.264 décodées à l'avance dans un fil, son AAC dans un autre, une seule horloge.
//! `Voix` lit de la même façon un message vocal, sans image.
use crate::decodage::{Piste, pixels};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use eframe::egui::{self, Color32, ColorImage, TextureHandle, Vec2, vec2};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

/// Images prêtes d'avance.
const AVANCE: usize = 5;
/// Une image plus en retard est sautée, mais jamais trop de suite : une machine lente montre au moins quelque chose.
const RETARD: f64 = 0.12;
const SAUTS: u32 = 6;
/// Son gardé en mémoire : dix minutes.
const MAX_SON: usize = 600;
/// Au-delà, l'image est réduite de moitié avant l'affichage.
const COTE: usize = 2000;

struct Horloge {
    base: f64,
    /// `None` : arrêtée.
    depuis: Option<Instant>,
}

impl Horloge {
    fn position(&self) -> f64 {
        self.base + self.depuis.map_or(0.0, |d| d.elapsed().as_secs_f64())
    }
}

#[derive(Default)]
struct Son {
    taux: f64,
    /// Une, ou deux entrelacées.
    voies: usize,
    suite: Vec<i16>,
}

impl Son {
    /// Gauche (0) ou droite (1), entre deux échantillons.
    fn lire(&self, n: usize, reste: f32, cote: usize) -> f32 {
        let k = cote.min(self.voies.max(1) - 1);
        match self.suite.get((n + 1) * self.voies + k) {
            Some(b) => (f32::from(self.suite[n * self.voies + k]) * (1.0 - reste) + f32::from(*b) * reste) / 32768.0,
            None => 0.0,
        }
    }
}

struct Partage {
    horloge: Mutex<Horloge>,
    /// Où reprendre, et numéro de cette demande.
    saut: Mutex<(u64, f64)>,
    arret: AtomicBool,
    muet: AtomicBool,
    sonore: AtomicBool,
    son: Mutex<Son>,
}

fn prendre<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Recu {
    /// Durée, en secondes, et quarts de tour.
    Pret(f64, u8),
    Image(u64, f64, ColorImage),
    Echec,
}

pub struct Lecteur {
    p: Arc<Partage>,
    rx: mpsc::Receiver<Recu>,
    suivante: Option<(f64, ColorImage)>,
    texture: Option<TextureHandle>,
    pub duree: f64,
    pub quarts: u8,
    pub echec: bool,
    /// Ce que veut l'utilisateur ; l'horloge, elle, attend aussi la première image.
    joue: bool,
    attend: bool,
    demande: u64,
    #[cfg(test)]
    vues: u32,
}

impl Drop for Lecteur {
    fn drop(&mut self) {
        self.p.arret.store(true, Relaxed);
    }
}

impl Lecteur {
    pub fn ouvrir(chemin: std::path::PathBuf, muet: bool, ctx: &egui::Context) -> Self {
        let (tx, rx) = mpsc::sync_channel(AVANCE);
        let p = Arc::new(Partage {
            horloge: Mutex::new(Horloge { base: 0.0, depuis: None }),
            saut: Mutex::new((0, 0.0)),
            arret: AtomicBool::new(false),
            muet: AtomicBool::new(muet),
            sonore: AtomicBool::new(false),
            son: Mutex::default(),
        });
        let (q, ctx) = (p.clone(), ctx.clone());
        std::thread::spawn(move || {
            let dire = |r: Recu| {
                let _ = tx.send(r);
                ctx.request_repaint();
            };
            // Une panique d'un décodeur sur un fichier piégé ne coûte que cette vidéo.
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let o: Arc<[u8]> = std::fs::read(&chemin).ok()?.into();
                let piste = Piste::lire(&o).ok().filter(|p| !p.images.is_empty())?;
                dire(Recu::Pret(piste.duree, piste.quarts));
                let (o2, q2) = (o.clone(), q.clone());
                std::thread::spawn(move || {
                    if sonoriser(o2, &q2).is_none() {
                        log::info!("vidéo lue sans son");
                    }
                });
                decoder(&o, &piste, &q, &tx, &ctx)
            }));
            if !matches!(r, Ok(Some(()))) {
                dire(Recu::Echec);
            }
        });
        Self {
            p,
            rx,
            suivante: None,
            texture: None,
            duree: 0.0,
            quarts: 0,
            echec: false,
            joue: true,
            attend: true,
            demande: 0,
            #[cfg(test)]
            vues: 0,
        }
    }

    pub fn position(&self) -> f64 {
        prendre(&self.p.horloge).position().min(self.duree)
    }

    pub fn joue(&self) -> bool {
        self.joue
    }

    pub fn muet(&self) -> bool {
        self.p.muet.load(Relaxed)
    }

    pub fn couper(&self, muet: bool) {
        self.p.muet.store(muet, Relaxed);
    }

    /// La vidéo a une piste sonore que l'on sait jouer.
    pub fn sonore(&self) -> bool {
        self.p.sonore.load(Relaxed)
    }

    /// Lecture ou pause ; à la fin, repart du début.
    pub fn basculer(&mut self) {
        self.joue = !self.joue;
        if self.joue && self.duree > 0.0 && self.position() >= self.duree - 0.05 {
            return self.aller(0.0);
        }
        self.regler();
    }

    pub fn aller(&mut self, t: f64) {
        let t = t.clamp(0.0, (self.duree - 0.05).max(0.0));
        self.demande += 1;
        self.attend = true;
        self.suivante = None;
        *prendre(&self.p.horloge) = Horloge { base: t, depuis: None };
        *prendre(&self.p.saut) = (self.demande, t);
    }

    fn regler(&self) {
        let mut h = prendre(&self.p.horloge);
        h.base = h.position();
        h.depuis = (self.joue && !self.attend).then(Instant::now);
    }

    /// À appeler à chaque passe : l'image du moment, et sa taille avant rotation.
    pub fn image(&mut self, ctx: &egui::Context) -> Option<(egui::TextureId, Vec2)> {
        loop {
            if self.suivante.is_none() {
                match self.rx.try_recv() {
                    Ok(Recu::Pret(d, q)) => (self.duree, self.quarts) = (d, q),
                    Ok(Recu::Echec) => self.echec = true,
                    Ok(Recu::Image(n, t, i)) if n == self.demande => self.suivante = Some((t, i)),
                    // Décodée avant un saut.
                    Ok(Recu::Image(..)) => {}
                    Err(_) => break,
                }
                continue;
            }
            let ecart = self.suivante.as_ref().map_or(0.0, |s| s.0) - self.position();
            if !self.attend && ecart > 0.0 {
                if self.joue {
                    ctx.request_repaint_after(Duration::from_secs_f64(ecart.min(0.5)));
                }
                break;
            }
            if let Some((_, i)) = self.suivante.take() {
                #[cfg(test)]
                {
                    self.vues += 1;
                }
                match &mut self.texture {
                    Some(x) => x.set(i, egui::TextureOptions::LINEAR),
                    None => self.texture = Some(ctx.load_texture("film", i, egui::TextureOptions::LINEAR)),
                }
            }
            if std::mem::take(&mut self.attend) {
                self.regler();
            }
        }
        if self.joue && !self.attend {
            if self.duree > 0.0 && self.position() >= self.duree {
                self.joue = false;
                self.regler();
            }
            // La barre avance, et une image peut arriver.
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        self.texture.as_ref().map(|t| (t.id(), t.size_vec2()))
    }

    /// Taille affichée, rotation comprise.
    pub fn debout(&self, t: Vec2) -> Vec2 {
        if self.quarts % 2 == 1 { vec2(t.y, t.x) } else { t }
    }
}

/// Message vocal en cours de lecture. S'arrête quand on le lâche.
pub struct Voix {
    p: Arc<Partage>,
    /// Ce que dit le fil du son : `None`, pas encore prêt ; faux, rien à entendre.
    pret: Arc<Mutex<Option<bool>>>,
    duree: f64,
    joue: bool,
    attend: bool,
}

impl Drop for Voix {
    fn drop(&mut self) {
        self.p.arret.store(true, Relaxed);
    }
}

impl Voix {
    /// Commence à `t` secondes ; `duree` : celle du son entier.
    pub fn ouvrir(chemin: std::path::PathBuf, t: f64, duree: f64, ctx: &egui::Context) -> Self {
        let p = Arc::new(Partage {
            horloge: Mutex::new(Horloge { base: t, depuis: None }),
            saut: Mutex::default(),
            arret: AtomicBool::new(false),
            muet: AtomicBool::new(false),
            sonore: AtomicBool::new(true),
            son: Mutex::default(),
        });
        let pret = Arc::new(Mutex::new(None));
        let (q, dire, ctx) = (p.clone(), pret.clone(), ctx.clone());
        std::thread::spawn(move || {
            let sortie = (|| {
                let s = lazarus_vocal::lire(&std::fs::read(chemin).ok()?).ok()?;
                *prendre(&q.son) = Son { taux: f64::from(s.taux), voies: 1, suite: s.suite };
                haut_parleur(&q)
            })();
            *prendre(&dire) = Some(sortie.is_some());
            ctx.request_repaint();
            while sortie.is_some() && !q.arret.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(30));
            }
        });
        Self { p, pret, duree, joue: true, attend: true }
    }

    pub fn joue(&self) -> bool {
        self.joue
    }

    pub fn attend(&self) -> bool {
        self.attend
    }

    pub fn position(&self) -> f64 {
        prendre(&self.p.horloge).position().min(self.duree)
    }

    pub fn basculer(&mut self) {
        self.joue = !self.joue;
        self.aller(self.position());
    }

    pub fn aller(&mut self, t: f64) {
        let depuis = (self.joue && !self.attend).then(Instant::now);
        *prendre(&self.p.horloge) = Horloge { base: t.clamp(0.0, self.duree), depuis };
    }

    /// À appeler à chaque passe. `Some` : fini ; faux si rien n'a pu être joué.
    pub fn suivre(&mut self, ctx: &egui::Context) -> Option<bool> {
        if self.attend {
            match *prendre(&self.pret) {
                None => return None,
                Some(false) => return Some(false),
                Some(true) => self.attend = false,
            }
            self.aller(self.position());
        }
        if self.joue {
            if self.position() >= self.duree {
                return Some(true);
            }
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        None
    }
}

enum Suite {
    Continuer,
    /// L'utilisateur est allé ailleurs dans la vidéo.
    Sauter,
    Arreter,
}

/// Décode depuis le dernier point de reprise, encore et encore, jusqu'à la fermeture. `None` : rien de lisible.
fn decoder(o: &[u8], piste: &Piste, p: &Partage, tx: &mpsc::SyncSender<Recu>, ctx: &egui::Context) -> Option<()> {
    let mut montrees = 0u64;
    loop {
        let (demande, cible) = *prendre(&p.saut);
        let etat = || match () {
            () if p.arret.load(Relaxed) => Suite::Arreter,
            () if prendre(&p.saut).0 != demande => Suite::Sauter,
            () => Suite::Continuer,
        };
        // Dernière image complète avant la cible.
        let depart = piste.images.iter().rposition(|i| i.complete && i.instant <= cible).unwrap_or(0);
        let ordre = piste.ordre(depart);
        let (mut rendue, mut sautees) = (0, 0);
        let mut montrer = |y: &openh264::decoder::DecodedYUV<'_>| -> Suite {
            let (t, duree) = ordre.get(rendue).copied().unwrap_or((piste.duree, 0.0));
            rendue += 1;
            if t + duree <= cible && rendue < ordre.len() {
                return etat();
            }
            let en_retard = {
                let h = prendre(&p.horloge);
                h.depuis.is_some() && h.position() - t > RETARD
            };
            if en_retard && sautees < SAUTS && rendue < ordre.len() {
                sautees += 1;
                return etat();
            }
            sautees = 0;
            let Some((l, h, b)) = pixels(y) else { return etat() };
            let mut image = Recu::Image(demande, t, couleurs(l, h, &b));
            montrees += 1;
            loop {
                match etat() {
                    Suite::Continuer => {}
                    s => return s,
                }
                match tx.try_send(image) {
                    Ok(()) => {
                        ctx.request_repaint();
                        return Suite::Continuer;
                    }
                    Err(mpsc::TrySendError::Full(i)) => image = i,
                    Err(mpsc::TrySendError::Disconnected(_)) => return Suite::Arreter,
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        };
        let mut d = Piste::decodeur().ok()?;
        let mut suite = Suite::Continuer;
        for n in depart..piste.images.len() {
            suite = match piste.paquet(o, n).map(|b| d.decode(&b)) {
                Some(Ok(Some(y))) => montrer(&y),
                Some(_) => etat(),
                None => break,
            };
            if !matches!(suite, Suite::Continuer) {
                break;
            }
        }
        if matches!(suite, Suite::Continuer)
            && let Ok(reste) = d.flush_remaining()
        {
            for y in &reste {
                suite = montrer(y);
                if !matches!(suite, Suite::Continuer) {
                    break;
                }
            }
        }
        if montrees == 0 && matches!(suite, Suite::Continuer) {
            return None;
        }
        // Fin de la vidéo : attendre un retour en arrière ou la fermeture.
        while let Suite::Continuer = suite {
            std::thread::sleep(Duration::from_millis(30));
            suite = etat();
        }
        if let Suite::Arreter = suite {
            return Some(());
        }
    }
}

fn couleurs(l: usize, h: usize, b: &[u8]) -> ColorImage {
    let pas = if l.max(h) > COTE { 2 } else { 1 };
    let taille = [l / pas, h / pas];
    if pas == 1 {
        return ColorImage::from_rgba_premultiplied(taille, b);
    }
    let mut px = Vec::with_capacity(taille[0] * taille[1]);
    for y in 0..taille[1] {
        for x in 0..taille[0] {
            let i = (y * pas * l + x * pas) * 4;
            px.push(Color32::from_rgb(b[i], b[i + 1], b[i + 2]));
        }
    }
    ColorImage::new(taille, px)
}

/// Décode tout le son à l'avance, ce qui rend pause et sauts immédiats. `None` : pas de son, ou illisible.
fn sonoriser(o: Arc<[u8]>, p: &Arc<Partage>) -> Option<()> {
    use symphonia::core::{audio::SampleBuffer, codecs, formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint};
    let flux = MediaSourceStream::new(Box::new(std::io::Cursor::new(o)), Default::default());
    let lu = symphonia::default::get_probe().format(
        Hint::new().with_extension("mp4"),
        flux,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    );
    let mut f = lu.ok()?.format;
    // Le lecteur MP4 donne aussi la piste vidéo, sans la reconnaître.
    let piste = f.tracks().iter().find(|t| t.codec_params.codec == codecs::CODEC_TYPE_AAC)?;
    let id = piste.id;
    let mut d = symphonia::default::get_codecs().make(&piste.codec_params, &codecs::DecoderOptions::default()).ok()?;
    let mut sortie = None;
    while let Ok(paquet) = f.next_packet() {
        if p.arret.load(Relaxed) {
            return Some(());
        }
        if paquet.track_id() != id {
            continue;
        }
        let Ok(a) = d.decode(&paquet) else { continue };
        let (forme, n) = (*a.spec(), a.capacity() as u64);
        let voies = forme.channels.count();
        let mut b = SampleBuffer::<i16>::new(n, forme);
        b.copy_interleaved_ref(a);
        let mut s = prendre(&p.son);
        (s.taux, s.voies) = (f64::from(forme.rate), 2);
        s.suite.extend(b.samples().chunks_exact(voies.max(1)).flat_map(|v| [v[0], v[usize::from(voies > 1)]]));
        let plein = s.suite.len() > 2 * MAX_SON * forme.rate as usize;
        drop(s);
        if sortie.is_none() {
            sortie = Some(haut_parleur(p)?);
            p.sonore.store(true, Relaxed);
        }
        if plein {
            break;
        }
    }
    let _sortie = sortie?;
    while !p.arret.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
    Some(())
}

fn haut_parleur(p: &Arc<Partage>) -> Option<cpal::Stream> {
    let a = cpal::default_host().default_output_device()?;
    let c = a.default_output_config().ok()?;
    let f = c.sample_format();
    let c: cpal::StreamConfig = c.into();
    match f {
        cpal::SampleFormat::F32 => jouer::<f32>(&a, c, p.clone()),
        cpal::SampleFormat::I16 => jouer::<i16>(&a, c, p.clone()),
        cpal::SampleFormat::I32 => jouer::<i32>(&a, c, p.clone()),
        cpal::SampleFormat::U8 => jouer::<u8>(&a, c, p.clone()),
        _ => None,
    }
}

fn jouer<T: cpal::SizedSample + cpal::FromSample<f32>>(a: &cpal::Device, c: cpal::StreamConfig, p: Arc<Partage>) -> Option<cpal::Stream> {
    let (voies, taux) = (usize::from(c.channels).max(1), f64::from(c.sample_rate));
    let mut curseur = 0.0;
    let rendre = move |sortie: &mut [T], i: &cpal::OutputCallbackInfo| {
        let t = i.timestamp();
        let latence = t.playback.duration_since(t.callback).as_secs_f64().min(0.5);
        remplir(
            &p,
            &mut curseur,
            latence,
            taux,
            sortie.chunks_mut(voies).map(|v| {
                move |g: f32, d: f32| {
                    let seule = v.len() == 1;
                    for (n, x) in v.iter_mut().enumerate() {
                        *x = T::from_sample(match n {
                            0 if seule => (g + d) / 2.0,
                            0 => g,
                            1 => d,
                            _ => 0.0,
                        });
                    }
                }
            }),
        );
    };
    let s = a.build_output_stream(c, rendre, |e| log::warn!("son : {e}"), None).ok()?;
    s.play().ok()?;
    Some(s)
}

/// Remplit la sortie avec le son de l'instant que donne l'horloge ; `curseur` avance seul tant qu'il en reste proche.
fn remplir<F: FnMut(f32, f32)>(p: &Partage, curseur: &mut f64, latence: f64, taux: f64, sortie: impl Iterator<Item = F>) {
    // Jamais d'attente dans le fil du son : un verrou pris vaut un court silence.
    let instant = p.horloge.try_lock().ok().filter(|h| h.depuis.is_some()).map(|h| h.position() + latence);
    let son = p.son.try_lock().ok();
    let (Some(t), Some(son)) = (instant, son.filter(|s| s.taux > 0.0)) else {
        sortie.for_each(|mut f| f(0.0, 0.0));
        return;
    };
    let voulu = t * son.taux;
    if (*curseur - voulu).abs() > 0.08 * son.taux {
        *curseur = voulu;
    }
    let muet = p.muet.load(Relaxed);
    for mut f in sortie {
        let (n, r) = (*curseur as usize, curseur.fract() as f32);
        let v = |k: usize| if muet { 0.0 } else { son.lire(n, r, k) };
        f(v(0), v(1));
        *curseur += son.taux / taux;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILM: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../lazarus-core/demo/film.mp4");

    fn attendre(l: &mut Lecteur, ctx: &egui::Context, f: impl Fn(&Lecteur) -> bool) {
        let fin = Instant::now() + Duration::from_secs(20);
        while !f(l) {
            assert!(Instant::now() < fin, "trop long, position {}", l.position());
            l.image(ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn lecture_pause_et_sauts() {
        let ctx = egui::Context::default();
        let mut l = Lecteur::ouvrir(FILM.into(), true, &ctx);
        attendre(&mut l, &ctx, |l| l.texture.is_some());
        assert!((l.duree - 6.0).abs() < 0.1, "{}", l.duree);
        assert_eq!(l.image(&ctx).unwrap().1, vec2(360.0, 640.0));
        attendre(&mut l, &ctx, |l| l.position() > 0.3);
        l.basculer();
        let t = l.position();
        std::thread::sleep(Duration::from_millis(60));
        assert!(!l.joue() && l.position() == t);
        // En pause, un saut montre l'image demandée sans relancer la lecture.
        l.aller(4.5);
        attendre(&mut l, &ctx, |l| !l.attend);
        assert!(!l.joue() && (l.position() - 4.5).abs() < 0.001);
        l.basculer();
        l.aller(5.8);
        attendre(&mut l, &ctx, |l| !l.joue());
        assert!((l.position() - l.duree).abs() < 0.1);
        l.basculer();
        attendre(&mut l, &ctx, |l| l.joue() && !l.attend && l.position() < 1.0);
    }

    /// `LAZARUS_FILM=/chemin.mp4 cargo test … vrai_film -- --ignored --nocapture` : muet, sur la vraie sortie son.
    #[test]
    #[ignore = "demande un fichier"]
    fn vrai_film() {
        let ctx = egui::Context::default();
        let mut l = Lecteur::ouvrir(std::env::var("LAZARUS_FILM").unwrap().into(), true, &ctx);
        let fin = Instant::now() + Duration::from_secs(8);
        while Instant::now() < fin {
            l.image(&ctx);
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("{:.2} s sur {:.2}, {} images, son {}", l.position(), l.duree, l.vues, l.sonore());
        assert!(!l.echec && l.vues > 0);
    }

    /// Le décodeur reprend à une image complète, mais ne rend que ce qui suit la cible, dans l'ordre.
    #[test]
    fn instants_des_images() {
        let o = std::fs::read(FILM).unwrap();
        let piste = Piste::lire(&o).unwrap();
        assert!(piste.images.iter().filter(|i| i.complete).count() > 1, "le film doit avoir plusieurs points de reprise");
        for cible in [0.0, 1.0, 3.21] {
            let p = Partage {
                horloge: Mutex::new(Horloge { base: cible, depuis: None }),
                saut: Mutex::new((0, cible)),
                arret: AtomicBool::new(false),
                muet: AtomicBool::new(true),
                sonore: AtomicBool::new(false),
                son: Mutex::default(),
            };
            let (tx, rx) = mpsc::sync_channel(AVANCE);
            let mut vus = vec![];
            std::thread::scope(|s| {
                let ctx = egui::Context::default();
                let (o, piste, q) = (&o, &piste, &p);
                s.spawn(move || decoder(o, piste, q, &tx, &ctx));
                while let Ok(Recu::Image(_, t, _)) = rx.recv_timeout(Duration::from_secs(3)) {
                    vus.push(t);
                    if t > 5.95 {
                        break;
                    }
                }
                p.arret.store(true, Relaxed);
            });
            assert!((vus[0] - cible).abs() < 0.04, "{cible} : {}", vus[0]);
            assert!(vus.windows(2).all(|w| (w[1] - w[0] - 1.0 / 30.0).abs() < 0.002));
            assert!((vus.len() as f64 - (6.0 - cible) * 30.0).abs() < 2.0, "{} images", vus.len());
        }
    }

    #[test]
    fn son_a_l_heure() {
        let p = Partage {
            horloge: Mutex::new(Horloge { base: 1.0, depuis: None }),
            saut: Mutex::new((0, 0.0)),
            arret: AtomicBool::new(false),
            muet: AtomicBool::new(false),
            sonore: AtomicBool::new(false),
            // Chaque échantillon vaut son rang : on lit l'instant joué.
            son: Mutex::new(Son { taux: 1000.0, voies: 2, suite: (0..3000).flat_map(|n| [n, n]).collect() }),
        };
        let mut c = 0.0;
        let mut tirer = |p: &Partage, n: usize| {
            let mut v = vec![0.0f32; n];
            remplir(p, &mut c, 0.0, 2000.0, v.iter_mut().map(|x| move |g: f32, _: f32| *x = g * 32768.0));
            v
        };
        assert!(tirer(&p, 10).iter().all(|x| *x == 0.0), "en pause : silence");
        prendre(&p.horloge).depuis = Some(Instant::now());
        let v = tirer(&p, 40);
        assert!((v[0] - 1000.0).abs() < 60.0 && (v[39] - v[0] - 19.5).abs() < 0.1, "{v:?}");
        // La suite s'enchaîne sans trou.
        assert!((tirer(&p, 1)[0] - v[39] - 0.5).abs() < 0.1);
        p.muet.store(true, Relaxed);
        assert_eq!(tirer(&p, 1), [0.0]);
        prendre(&p.horloge).base = 10.0;
        assert_eq!(tirer(&p, 5), [0.0; 5], "après la fin du son");
    }
}
