//! Appels vocaux entre contacts Lazarus. `Telephone` tient l'état d'un appel ; il ne connaît ni la base ni l'interface :
//! l'appli lui donne ce qui arrive des contacts et exécute ce qu'il demande (`Sortie`). Il a son propre fil : une fenêtre
//! masquée, que le système ne fait plus tourner, ne l'empêche ni de sonner ni de se raccrocher.
//! `dictee` enregistre les messages vocaux, avec le même micro.
pub mod dictee;
mod ligne;
mod moteur;
mod son;
mod tampon;
mod voix;

use lazarus_core::appel::{self, Offre, SONNERIE, Signal};
use lazarus_core::modele::maintenant;
use ligne::{Fin, Nouvelle, Poste};
use son::{Echange, Fil, verrou};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// Écart d'horloge toléré entre deux appareils avant de croire qu'une offre est périmée (millisecondes).
const ECART: i64 = 30_000;
/// Sans voix depuis ce temps, la liaison est dite instable (millisecondes).
const INSTABLE: i64 = 2_000;

/// Déforme un son entier (48 kHz, une voie).
pub fn deformer(son: &mut [f32]) {
    let mut v = voix::Voix::default();
    son.chunks_mut(moteur::TRAME).for_each(|t| v.traiter(t));
}

static MICRO: OnceLock<Box<dyn Fn() -> bool + Send + Sync>> = OnceLock::new();

/// Android : demande le droit d'utiliser le micro et attend la réponse.
pub fn set_micro(f: impl Fn() -> bool + Send + Sync + 'static) {
    let _ = MICRO.set(Box::new(f));
}

fn micro_permis() -> bool {
    MICRO.get().is_none_or(|f| f())
}

/// Numéro d'appel ou secret : 128 bits.
fn hasard() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("générateur aléatoire du système");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Ce que les essais remplacent.
struct Outils {
    local: bool,
    micro: fn() -> bool,
    parler: Box<dyn Fn(Echange) -> Option<Fil> + Send + Sync>,
    sonner: fn(bool) -> Option<Fil>,
}

/// Changés pendant l'appel, lus par le fil du son.
#[derive(Default)]
struct Reglages {
    muet: AtomicBool,
    deformer: AtomicBool,
    sans_micro: AtomicBool,
    /// Date du dernier paquet reçu.
    entendu: AtomicI64,
}

impl Reglages {
    fn entendu(&self) {
        self.entendu.store(maintenant(), Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Etape {
    /// J'appelle : la liaison s'ouvre, ou ça sonne chez l'autre.
    Appelle,
    /// On m'appelle.
    Sonne,
    /// J'ai répondu, la liaison s'établit.
    Relie,
    Parle {
        /// Rien reçu depuis un moment.
        instable: bool,
        sans_micro: bool,
    },
}

pub struct Vue {
    /// Contact Lazarus.
    pub conv: String,
    pub etape: Etape,
    pub muet: bool,
    pub duree: Duration,
}

/// Ce que l'appli doit faire.
#[derive(Debug, PartialEq, Eq)]
pub enum Sortie {
    /// À envoyer au contact.
    Signal {
        conv: String,
        signal: Signal,
    },
    /// Ligne à garder dans la conversation. `manque` : compte parmi les non-lus.
    Trace {
        conv: String,
        id: String,
        moi: bool,
        texte: String,
        date: i64,
        manque: bool,
    },
    Avis(&'static str),
    /// À notifier.
    Sonne {
        conv: String,
    },
    Manque {
        conv: String,
    },
    /// Le micro va servir, ou ne sert plus.
    Micro(bool),
}

struct Appel {
    id: String,
    conv: String,
    entrant: bool,
    etape: Pas,
    /// L'autre a reçu mon offre, ou me l'a envoyée : il faut lui dire que c'est fini.
    prevenir: bool,
    offre: Option<Offre>,
    reglages: Arc<Reglages>,
    /// Lâché : la liaison se ferme.
    arret: Option<oneshot::Sender<()>>,
    depuis: Option<Instant>,
    date: i64,
    _sonnerie: Option<Fil>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pas {
    Appelle,
    Sonne,
    Relie,
    Parle,
}

enum Entree {
    Contact(appel::Nouvelle),
    /// De la liaison de l'appel portant ce numéro.
    Ligne(String, Nouvelle),
}

/// Exécute une `Sortie`, depuis n'importe quel fil. Ne doit pas rappeler le `Telephone`.
type Faire = Box<dyn Fn(Sortie) + Send + Sync>;

#[derive(Clone)]
pub struct Telephone(Arc<Partage>);

struct Partage {
    etat: Mutex<Central>,
    tx: mpsc::Sender<Entree>,
    faire: Faire,
}

struct Central {
    rt: tokio::runtime::Handle,
    outils: Arc<Outils>,
    tx: mpsc::Sender<Entree>,
    appel: Option<Appel>,
    sorties: Vec<Sortie>,
    deformer: bool,
    micro: bool,
}

impl Telephone {
    /// `reveil` : appelé d'un autre fil quand la `vue` a changé.
    pub fn new(
        rt: tokio::runtime::Handle,
        reveil: Arc<dyn Fn() + Send + Sync>,
        deformer: bool,
        faire: impl Fn(Sortie) + Send + Sync + 'static,
    ) -> Self {
        Self::avec(
            rt,
            reveil,
            deformer,
            Outils { local: false, micro: micro_permis, parler: Box::new(son::parler), sonner: son::sonner },
            Box::new(faire),
        )
    }

    fn avec(rt: tokio::runtime::Handle, reveil: Arc<dyn Fn() + Send + Sync>, deformer: bool, outils: Outils, faire: Faire) -> Self {
        let (tx, rx) = mpsc::channel();
        let c = Central { rt, outils: Arc::new(outils), tx: tx.clone(), appel: None, sorties: vec![], deformer, micro: false };
        let t = Self(Arc::new(Partage { etat: Mutex::new(c), tx, faire }));
        let moi = t.clone();
        let fil = std::thread::Builder::new().name("telephone".into()).spawn(move || {
            for e in rx {
                moi.sur(|c| match e {
                    Entree::Contact(n) => c.recevoir(n),
                    Entree::Ligne(id, n) => c.ligne(id, n),
                });
                reveil();
            }
        });
        if let Err(e) = fil {
            log::error!("appels : {e}");
        }
        t
    }

    /// Change l'état et exécute ce qui en découle. Sous le même verrou : une fin d'appel ne double jamais son offre.
    fn sur(&self, f: impl FnOnce(&mut Central)) {
        let mut c = verrou(&self.0.etat);
        f(&mut c);
        let micro = c.appel.as_ref().is_some_and(|a| a.etape != Pas::Sonne);
        if micro != std::mem::replace(&mut c.micro, micro) {
            c.sorties.push(Sortie::Micro(micro));
        }
        for s in std::mem::take(&mut c.sorties) {
            (self.0.faire)(s);
        }
    }

    pub fn vue(&self) -> Option<Vue> {
        verrou(&self.0.etat).vue()
    }

    pub fn deformee(&self) -> bool {
        verrou(&self.0.etat).deformer
    }

    /// Vaut pour cet appel et les suivants.
    pub fn deformer(&self, oui: bool) {
        self.sur(|c| c.deformer(oui));
    }

    pub fn couper_micro(&self, oui: bool) {
        self.sur(|c| c.couper_micro(oui));
    }

    pub fn appeler(&self, conv: &str) {
        self.sur(|c| c.appeler(conv));
    }

    pub fn repondre(&self) {
        self.sur(Central::repondre);
    }

    /// Raccroche, refuse ou renonce, selon l'étape.
    pub fn raccrocher(&self) {
        self.sur(Central::raccrocher);
    }

    /// Ce contact n'existe plus pour moi.
    pub fn oublier(&self, conv: &str) {
        self.sur(|c| c.oublier(conv));
    }

    /// Nouvelle d'un contact, ou de mon propre envoi. Rend la main aussitôt.
    pub fn recevoir(&self, n: appel::Nouvelle) {
        let _ = self.0.tx.send(Entree::Contact(n));
    }
}

impl Central {
    fn vue(&self) -> Option<Vue> {
        let a = self.appel.as_ref()?;
        let etape = match a.etape {
            Pas::Appelle => Etape::Appelle,
            Pas::Sonne => Etape::Sonne,
            Pas::Relie => Etape::Relie,
            Pas::Parle => Etape::Parle {
                instable: maintenant() - a.reglages.entendu.load(Relaxed) > INSTABLE,
                sans_micro: a.reglages.sans_micro.load(Relaxed),
            },
        };
        Some(Vue {
            conv: a.conv.clone(),
            etape,
            muet: a.reglages.muet.load(Relaxed),
            duree: a.depuis.map(|d| d.elapsed()).unwrap_or_default(),
        })
    }

    fn deformer(&mut self, oui: bool) {
        self.deformer = oui;
        if let Some(a) = &self.appel {
            a.reglages.deformer.store(oui, Relaxed);
        }
    }

    fn couper_micro(&mut self, oui: bool) {
        if let Some(a) = &self.appel {
            a.reglages.muet.store(oui, Relaxed);
        }
    }

    fn appeler(&mut self, conv: &str) {
        if self.appel.is_none() {
            self.ouvrir(conv, hasard(), None, Pas::Appelle, maintenant());
            self.relier();
        }
    }

    fn repondre(&mut self) {
        if let Some(a) = self.appel.as_mut().filter(|a| a.etape == Pas::Sonne) {
            a.etape = Pas::Relie;
            a._sonnerie = None;
            self.relier();
        }
    }

    fn raccrocher(&mut self) {
        let t = match self.appel.as_ref().map(|a| (a.etape, a.entrant)) {
            Some((Pas::Sonne, _)) => "Appel refusé",
            _ => "Appel annulé",
        };
        self.finir(t, false);
    }

    fn oublier(&mut self, conv: &str) {
        if self.appel.as_ref().is_some_and(|a| a.conv == conv) {
            self.raccrocher();
        }
    }

    fn recevoir(&mut self, n: appel::Nouvelle) {
        match n {
            appel::Nouvelle::NonParti { id } => {
                if let Some(a) = self.appel.as_mut().filter(|a| a.id == id) {
                    a.prevenir = false;
                    self.finir("Appel non abouti", false);
                }
            }
            appel::Nouvelle::Recu { conv, signal, age } => match signal.offre {
                Some(o) => self.sonner(conv, signal.id, o, age),
                None => {
                    let Some(a) = self.appel.as_mut().filter(|a| a.id == signal.id && a.conv == conv) else { return };
                    a.prevenir = false;
                    match (a.entrant, a.etape) {
                        // La liaison dit elle-même quand elle se ferme ; ceci la double si elle est coupée.
                        (_, Pas::Parle) => self.finir("", false),
                        (true, Pas::Sonne) => self.finir("Appel manqué", true),
                        (true, _) => self.finir("Appel non abouti", false),
                        (false, _) if signal.occupe => {
                            self.sorties.push(Sortie::Avis("Cette personne est déjà en ligne."));
                            self.finir("Appel sans réponse", false);
                        }
                        (false, _) => self.finir("Appel refusé", false),
                    }
                }
            },
        }
    }

    fn sonner(&mut self, conv: String, id: String, o: Offre, age: i64) {
        let manque = |s: &mut Self| {
            let date = maintenant() - age.max(0);
            s.sorties.push(Sortie::Trace {
                conv: conv.clone(),
                id: id.clone(),
                moi: false,
                texte: "Appel manqué".into(),
                date,
                manque: true,
            });
            s.sorties.push(Sortie::Manque { conv: conv.clone() });
        };
        if age > SONNERIE + ECART {
            return manque(self);
        }
        let mut repondre = false;
        match &self.appel {
            Some(a) if a.id == id => return,
            Some(a) if a.conv != conv => {
                self.sorties.push(Sortie::Signal { conv: conv.clone(), signal: Signal { occupe: true, ..Signal::fin(&id) } });
                return manque(self);
            }
            // Nous nous appelons l'un l'autre : le plus petit numéro l'emporte des deux côtés.
            Some(a) if !a.entrant && a.etape == Pas::Appelle => {
                if a.id < id {
                    return;
                }
                repondre = true;
                self.appel = None;
            }
            // Il rappelle : notre appel précédent n'existe plus de son côté.
            Some(_) => self.finir("Appel non abouti", false),
            None => {}
        }
        let date = maintenant();
        self.ouvrir(&conv, id.clone(), Some(o), Pas::Sonne, date);
        if repondre {
            return self.repondre();
        }
        self.sorties.push(Sortie::Sonne { conv });
        // L'appelant prévient quand il renonce. S'il n'a pas pu, ça s'arrête quand même.
        let tx = self.tx.clone();
        let reste = Duration::from_millis((SONNERIE + 5_000 - age.max(0)).max(1_000) as u64);
        self.rt.spawn(async move {
            tokio::time::sleep(reste).await;
            let _ = tx.send(Entree::Ligne(id, Nouvelle::Finie(Fin::SansReponse)));
        });
    }

    fn ouvrir(&mut self, conv: &str, id: String, offre: Option<Offre>, etape: Pas, date: i64) {
        let entrant = offre.is_some();
        let reglages = Arc::new(Reglages::default());
        reglages.deformer.store(self.deformer, Relaxed);
        self.appel = Some(Appel {
            id,
            conv: conv.into(),
            entrant,
            etape,
            prevenir: entrant,
            offre,
            reglages,
            arret: None,
            depuis: None,
            date,
            _sonnerie: if entrant { (self.outils.sonner)(true) } else { None },
        });
    }

    /// Lance la liaison de l'appel en cours.
    fn relier(&mut self) {
        let Some(a) = &mut self.appel else { return };
        let (arret, rx) = oneshot::channel();
        a.arret = Some(arret);
        let (id, tx) = (a.id.clone(), self.tx.clone());
        let dire = Box::new(move |n| drop(tx.send(Entree::Ligne(id.clone(), n))));
        let p = Poste { outils: self.outils.clone(), reglages: a.reglages.clone(), dire };
        self.rt.spawn(p.vivre(a.offre.take(), rx));
    }

    /// `texte` : ce que la conversation en garde si personne n'a parlé.
    fn finir(&mut self, texte: &str, manque: bool) {
        let Some(a) = self.appel.take() else { return };
        // Pendant l'appel, la liaison porte l'adieu ; ce message le double au cas où elle serait coupée.
        if a.prevenir {
            self.sorties.push(Sortie::Signal { conv: a.conv.clone(), signal: Signal::fin(&a.id) });
        }
        if manque {
            self.sorties.push(Sortie::Manque { conv: a.conv.clone() });
        }
        let texte = a.depuis.map_or_else(|| texte.into(), |d| format!("Appel vocal, {}", duree(d.elapsed())));
        self.sorties.push(Sortie::Trace { conv: a.conv, id: a.id, moi: !a.entrant, texte, date: a.date, manque });
    }

    fn ligne(&mut self, id: String, n: Nouvelle) {
        // Nouvelles d'un appel déjà fini.
        let Some(a) = self.appel.as_mut().filter(|a| a.id == id) else { return };
        match n {
            Nouvelle::Prete(o) => {
                a.prevenir = true;
                a._sonnerie = (self.outils.sonner)(false);
                let signal = Signal { id, offre: Some(o), occupe: false };
                self.sorties.push(Sortie::Signal { conv: a.conv.clone(), signal });
            }
            Nouvelle::Etablie => {
                a.etape = Pas::Parle;
                a._sonnerie = None;
                a.depuis = Some(Instant::now());
            }
            Nouvelle::Finie(f) => {
                let (entrant, sonne) = (a.entrant, a.etape == Pas::Sonne);
                let avis = match f {
                    Fin::Raccroche => {
                        a.prevenir = false;
                        None
                    }
                    // Le délai de la sonnerie, alors que j'ai répondu entre-temps.
                    Fin::SansReponse if entrant && !sonne => return,
                    Fin::SansReponse if entrant => None,
                    Fin::SansReponse => Some("Pas de réponse."),
                    Fin::Injoignable => Some("La liaison n'a pas pu s'établir. Réessayez."),
                    Fin::Perdue => Some("Appel interrompu : la liaison est perdue."),
                    Fin::SansMicro => Some("Lazarus n'a pas accès au micro. Autorisez-le dans les réglages du téléphone."),
                };
                self.sorties.extend(avis.map(Sortie::Avis));
                let texte = match f {
                    Fin::SansReponse if entrant => "Appel manqué",
                    Fin::SansReponse => "Appel sans réponse",
                    _ => "Appel non abouti",
                };
                self.finir(texte, f == Fin::SansReponse && entrant);
            }
        }
    }
}

pub fn duree(d: Duration) -> String {
    let s = d.as_secs();
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, s) => format!("{m} min {s:02} s"),
        (h, m, _) => format!("{h} h {m:02} min"),
    }
}

#[cfg(test)]
mod tests;
