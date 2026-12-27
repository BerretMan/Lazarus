//! Enregistrement d'un message vocal. Rien ne touche le disque ni le réseau : l'appli reçoit le fichier une fois l'arrêt demandé.
use crate::moteur::{Propre, TAUX, TRAME};
use crate::son::{self, Fil, File, REPRISE, verrou};
use lazarus_vocal::Codeur;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Au-delà, l'enregistrement s'arrête seul et attend qu'on l'envoie.
const DUREE_MAX: u32 = 15 * 60_000;
/// Un point de la courbe tous les dixièmes de seconde.
const POINT: usize = 10;
/// Sans un seul son du micro après ce temps, il ne marche pas.
const MUET: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, PartialEq)]
pub enum Etape {
    /// Le système demande le droit d'utiliser le micro, ou l'ouvre.
    Attente,
    Enregistre,
    /// Fichier Ogg Opus et durée en millisecondes.
    Fini(Vec<u8>, u32),
    Echec(String),
}

struct Etat {
    etape: Etape,
    duree: u32,
    niveaux: Vec<f32>,
}

/// Un enregistrement en cours ; le lâcher l'abandonne.
pub struct Dictee {
    etat: Arc<Mutex<Etat>>,
    finir: Arc<AtomicBool>,
    _fil: Option<Fil>,
}

impl Dictee {
    /// `reveil` : appelé quand il y a du nouveau à montrer.
    pub fn commencer(reveil: impl Fn() + Send + 'static) -> Self {
        Self::avec(crate::micro_permis, son::micro, reveil)
    }

    fn avec<M: 'static>(
        permis: fn() -> bool,
        ouvrir: impl Fn(&File, &Arc<AtomicBool>) -> Option<M> + Send + 'static,
        reveil: impl Fn() + Send + 'static,
    ) -> Self {
        let etat = Arc::new(Mutex::new(Etat { etape: Etape::Attente, duree: 0, niveaux: vec![] }));
        let finir = Arc::new(AtomicBool::new(false));
        let (e, f) = (etat.clone(), finir.clone());
        let fil = son::fil("dictée", move |stop| {
            let r = if permis() { enregistrer(stop, &f, &e, ouvrir, &reveil) } else { Err("Le micro n'est pas autorisé.".into()) };
            verrou(&e).etape = match r {
                Ok((o, d)) => Etape::Fini(o, d),
                Err(t) => Etape::Echec(t),
            };
            reveil();
        });
        if fil.is_none() {
            verrou(&etat).etape = Etape::Echec("Enregistrement impossible.".into());
        }
        Self { etat, finir, _fil: fil }
    }

    /// Demande le fichier : `etape` devient `Fini` peu après.
    pub fn finir(&self) {
        self.finir.store(true, Relaxed);
    }

    pub fn etape(&self) -> Etape {
        verrou(&self.etat).etape.clone()
    }

    pub fn duree(&self) -> Duration {
        Duration::from_millis(verrou(&self.etat).duree.into())
    }

    /// Les `n` derniers niveaux, de 0 à 1.
    pub fn niveaux(&self, n: usize) -> Vec<f32> {
        let e = verrou(&self.etat);
        e.niveaux[e.niveaux.len().saturating_sub(n)..].to_vec()
    }
}

fn enregistrer<M>(
    stop: &AtomicBool,
    finir: &AtomicBool,
    etat: &Mutex<Etat>,
    ouvrir: impl Fn(&File, &Arc<AtomicBool>) -> Option<M>,
    reveil: &impl Fn(),
) -> Result<(Vec<u8>, u32), String> {
    let muet = || "Le micro ne répond pas. Vérifiez qu'il est branché et autorisé.".to_string();
    let (file, perdu) = (File::default(), Arc::new(AtomicBool::new(false)));
    let (mut codeur, mut propre) = (Codeur::new()?, Propre::new());
    let mut flux = ouvrir(&file, &perdu);
    let mut essai = Instant::now();
    let debut = Instant::now();
    let (mut force, mut trames, mut entendu) = (0.0f32, 0, false);
    loop {
        if stop.load(Relaxed) {
            return Err(String::new());
        }
        // Lu avant de vider la file : ce qui a été dit avant l'arrêt en fait partie.
        let fin = finir.load(Relaxed);
        loop {
            let mut t = [0.0; TRAME];
            {
                let mut f = verrou(&file);
                if f.len() < TRAME {
                    break;
                }
                t.iter_mut().zip(f.drain(..TRAME)).for_each(|(a, b)| *a = b);
            }
            entendu = true;
            let net = propre.passer(&t);
            codeur.pousser(&net)?;
            force += net.iter().map(|x| x * x).sum::<f32>();
            trames += 1;
            if trames == POINT {
                let mut e = verrou(etat);
                e.etape = Etape::Enregistre;
                e.duree = codeur.millisecondes();
                e.niveaux.push(((force / (POINT * TRAME) as f32).sqrt() * 5.0).sqrt().min(1.0));
                (force, trames) = (0.0, 0);
                drop(e);
                reveil();
            }
        }
        if fin || codeur.millisecondes() >= DUREE_MAX {
            // Fermer le micro d'abord : son témoin s'éteint dès l'arrêt.
            drop(flux);
            let d = codeur.millisecondes();
            return if entendu { codeur.finir().map(|o| (o, d)) } else { Err(muet()) };
        }
        if !entendu && debut.elapsed() > MUET {
            return Err(muet());
        }
        // Un casque débranché : la suite s'enregistre avec le micro qui reste.
        if (perdu.load(Relaxed) || flux.is_none()) && essai.elapsed() > REPRISE {
            perdu.store(false, Relaxed);
            drop(flux);
            flux = ouvrir(&file, &perdu);
            essai = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

const _: () = assert!(TAUX == lazarus_vocal::TAUX);

#[cfg(test)]
mod tests {
    use super::*;

    fn attendre(d: &Dictee, f: impl Fn(&Etape) -> bool) -> Etape {
        let fin = Instant::now() + Duration::from_secs(10);
        loop {
            let e = d.etape();
            if f(&e) {
                return e;
            }
            assert!(Instant::now() < fin, "trop long");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Deux secondes de voix d'un coup, comme un micro que l'on viderait en retard.
    fn faux(file: &File, _: &Arc<AtomicBool>) -> Option<()> {
        verrou(file).extend((0..96_000).map(|i| (i as f32 * 200.0 * std::f32::consts::TAU / TAUX as f32).sin() * 0.2));
        Some(())
    }

    #[test]
    fn enregistre_puis_rend_le_fichier() {
        let d = Dictee::avec(|| true, faux, || {});
        attendre(&d, |e| *e == Etape::Enregistre);
        d.finir();
        let Etape::Fini(o, ms) = attendre(&d, |e| matches!(e, Etape::Fini(..))) else { unreachable!() };
        assert_eq!((ms, d.duree()), (2000, Duration::from_secs(2)));
        assert_eq!(lazarus_vocal::lire(&o).unwrap().millisecondes(), 2000);
        assert!(d.niveaux(5).len() == 5 && d.niveaux(5).iter().all(|n| *n > 0.2), "{:?}", d.niveaux(5));
    }

    #[test]
    fn refus_et_micro_absent() {
        let d = Dictee::avec(|| false, faux, || {});
        assert_eq!(attendre(&d, |e| *e != Etape::Attente), Etape::Echec("Le micro n'est pas autorisé.".into()));
        // Arrêt demandé alors que rien n'est jamais arrivé.
        let d = Dictee::avec(|| true, |_: &File, _: &Arc<AtomicBool>| None::<()>, || {});
        d.finir();
        assert!(matches!(attendre(&d, |e| *e != Etape::Attente), Etape::Echec(t) if t.contains("micro")));
    }
}
