//! Cycle de vie commun : attente, connexion, reprise après coupure, déconnexion.
use crate::appel::Nouvelle;
use crate::connecteur::{Commande, Commandeur, Connecteur, Demande, Emetteur, EtatConnexion, Evenement};
use crate::modele::{Etat, Reseau};
use crate::supervision::{contenir, delai};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OwnedMutexGuard, mpsc};
use tokio::time::Instant;

pub type Ordres = OwnedMutexGuard<mpsc::UnboundedReceiver<Commande>>;

/// Fin voulue d'une session. Une coupure réseau est une `Err` : le pilote réessaie.
#[derive(Debug, PartialEq, Eq)]
pub enum Fin {
    /// Demandée par l'utilisateur : tout effacer.
    Deconnecte,
    /// Inutile de réessayer sans l'utilisateur ; `efface` si la session enregistrée ne vaut plus rien.
    Arret { raison: String, efface: bool },
}

pub trait Session: Send + Sync + 'static {
    /// Une session est enregistrée : se reconnecter au démarrage.
    fn enregistree(&self) -> bool;
    fn effacer(&self);
    /// Ordre reçu sans connexion. `None` : la session l'a retenu ou y a répondu. Rendu, il est refusé comme d'habitude.
    fn hors_ligne(&self, c: Commande, _: &Emetteur) -> Option<Commande> {
        Some(c)
    }
    fn vivre(self: Arc<Self>, ordres: Ordres, e: Emetteur) -> impl Future<Output = Result<Fin, String>> + Send;
}

pub struct Pilote {
    reseau: Reseau,
    tx: mpsc::UnboundedSender<Commande>,
}

impl Pilote {
    pub fn new<S: Session>(s: S, e: Emetteur, rt: &tokio::runtime::Handle) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let reseau = e.reseau;
        rt.spawn(piloter(Arc::new(s), Arc::new(Mutex::new(rx)), e));
        Self { reseau, tx }
    }
}

impl Connecteur for Pilote {
    fn reseau(&self) -> Reseau {
        self.reseau
    }

    fn commander(&self, c: Commande) {
        let _ = self.tx.send(c);
    }

    fn commandeur(&self) -> Option<Commandeur> {
        let tx = self.tx.clone();
        Some(Box::new(move |c| drop(tx.send(c))))
    }
}

pub fn echec(e: &Emetteur, conv: String, local: String) {
    e.emettre(Evenement::Accuse { conv, local, distant: None, etat: Etat::Echec });
}

pub enum Reponse {
    Texte(String),
    Navigateur,
}

/// Pose une question et attend la réponse. `None` : l'utilisateur renonce (ou l'appli se ferme).
pub async fn demander(ordres: &mut Ordres, e: &Emetteur, titre: &str, aide: &str, secret: bool) -> Option<String> {
    let d = Demande { titre: titre.into(), aide: aide.into(), secret, navigateur: false, souci: String::new() };
    loop {
        if let Reponse::Texte(t) = questionner(ordres, e, d.clone()).await? {
            return Some(t);
        }
    }
}

/// Comme `demander`, avec en plus le choix du navigateur si la question le propose.
pub async fn questionner(ordres: &mut Ordres, e: &Emetteur, d: Demande) -> Option<Reponse> {
    e.etat(EtatConnexion::Attend(d));
    loop {
        let r = match ordres.recv().await? {
            Commande::Repondre(r) => Reponse::Texte(r),
            Commande::ParNavigateur => Reponse::Navigateur,
            Commande::Deconnecter => return None,
            Commande::Envoyer { conv, local, .. } => {
                echec(e, conv, local);
                continue;
            }
            _ => continue,
        };
        e.etat(EtatConnexion::EnCours);
        return Some(r);
    }
}

async fn piloter<S: Session>(s: Arc<S>, rx: Arc<Mutex<mpsc::UnboundedReceiver<Commande>>>, e: Emetteur) {
    let mut actif = s.enregistree();
    let mut essais = 0;
    // Échéance du prochain essai ; `None` = tout de suite.
    let mut attente: Option<Instant> = None;
    loop {
        if !actif || attente.is_some() {
            let mut r = rx.lock().await;
            let fin = attente;
            let c = tokio::select! {
                c = r.recv() => match c { Some(c) => c, None => return },
                _ = tokio::time::sleep_until(fin.unwrap_or_else(Instant::now)), if fin.is_some() => { attente = None; continue }
            };
            let Some(c) = s.hors_ligne(c, &e) else { continue };
            match c {
                Commande::Connecter => (actif, attente) = (true, None),
                Commande::Envoyer { conv, local, .. } => echec(&e, conv, local),
                Commande::Deconnecter => {
                    s.effacer();
                    e.etat(EtatConnexion::Absent);
                    (actif, attente) = (false, None);
                }
                Commande::ChargerMedia { conv, id, .. } | Commande::ChargerFilm { conv, id, .. } => {
                    e.emettre(Evenement::MediaEchec { conv, id })
                }
                Commande::Reagir { conv, id, .. } => {
                    e.emettre(Evenement::Reaction { conv, id, auteur: String::new(), emoji: String::new() });
                    e.emettre(Evenement::Avis("Hors ligne. Réessayez une fois la connexion revenue.".into()));
                }
                Commande::Signaler { signal, .. } if signal.offre.is_some() => {
                    e.emettre(Evenement::Appel(Nouvelle::NonParti { id: signal.id }));
                    e.emettre(Evenement::Avis("Hors ligne. Réessayez une fois la connexion revenue.".into()));
                }
                // Un clic sans effet et sans explication serait pire qu'un refus.
                Commande::AjouterContact(..)
                | Commande::AccepterContact { .. }
                | Commande::BloquerContact { .. }
                | Commande::Supprimer { .. }
                | Commande::Modifier { .. } => {
                    e.emettre(Evenement::Avis("Hors ligne. Réessayez une fois la connexion revenue.".into()));
                }
                _ => {}
            }
            continue;
        }
        e.etat(EtatConnexion::EnCours);
        let debut = Instant::now();
        let ordres = rx.clone().lock_owned().await;
        let fin = contenir(s.clone().vivre(ordres, e.clone())).await;
        match fin {
            Ok(Fin::Deconnecte) => {
                s.effacer();
                e.etat(EtatConnexion::Absent);
                actif = false;
            }
            Ok(Fin::Arret { raison, efface }) => {
                if efface {
                    s.effacer();
                }
                e.etat(EtatConnexion::Erreur(raison));
                actif = false;
            }
            Err(t) => {
                log::warn!("{} : {t}", e.reseau.cle());
                if debut.elapsed() > Duration::from_secs(60) {
                    essais = 0;
                }
                attente = Some(Instant::now() + delai(essais));
                essais += 1;
                e.etat(EtatConnexion::HorsLigne(t));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc as std_mpsc;

    /// 1er essai : panique ; 2e : coupure ; ensuite : demande un code, puis obéit.
    struct Faux {
        essais: AtomicU32,
        effaces: AtomicU32,
    }

    impl Session for Arc<Faux> {
        fn enregistree(&self) -> bool {
            false
        }
        fn effacer(&self) {
            self.effaces.fetch_add(1, Ordering::SeqCst);
        }
        fn hors_ligne(&self, c: Commande, e: &Emetteur) -> Option<Commande> {
            let Commande::MaPhoto(_) = c else { return Some(c) };
            e.emettre(Evenement::Rafraichir);
            None
        }
        async fn vivre(self: Arc<Self>, mut ordres: Ordres, e: Emetteur) -> Result<Fin, String> {
            match self.essais.fetch_add(1, Ordering::SeqCst) {
                0 => panic!("exprès"),
                1 => return Err("coupure".into()),
                _ => {}
            }
            let Some(r) = demander(&mut ordres, &e, "Code", "", false).await else { return Ok(Fin::Deconnecte) };
            e.etat(EtatConnexion::Connecte { compte: r });
            while let Some(c) = ordres.recv().await {
                if c == Commande::Deconnecter {
                    break;
                }
            }
            Ok(Fin::Deconnecte)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn panique_coupure_saisie_deconnexion() {
        let (tx, rx) = std_mpsc::channel();
        let f = Arc::new(Faux { essais: 0.into(), effaces: 0.into() });
        let p = Pilote::new(f.clone(), Emetteur::new(Reseau::Telegram, tx, Arc::new(|| {})), &tokio::runtime::Handle::current());
        let etats = async |n: usize| {
            let mut l = vec![];
            while l.len() < n {
                tokio::time::sleep(Duration::from_millis(50)).await;
                l.extend(rx.try_iter().map(|(_, e)| e));
            }
            l
        };
        // Hors connexion, un envoi échoue tout de suite au lieu de se perdre.
        p.commander(Commande::Envoyer { conv: "a".into(), texte: "t".into(), local: "l".into(), media: None });
        assert!(matches!(&etats(1).await[0], Evenement::Accuse { etat: Etat::Echec, .. }));
        // La session peut retenir un ordre ; les autres sont refusés comme avant.
        p.commander(Commande::MaPhoto(None));
        assert_eq!(etats(1).await[0], Evenement::Rafraichir);
        p.commander(Commande::Supprimer { conv: "a".into(), id: "1".into() });
        assert!(matches!(&etats(1).await[0], Evenement::Avis(_)));
        p.commander(Commande::Connecter);
        let l = etats(6).await;
        assert_eq!(l.iter().filter(|e| matches!(e, Evenement::Etat(EtatConnexion::HorsLigne(_)))).count(), 2);
        assert!(matches!(l.last(), Some(Evenement::Etat(EtatConnexion::Attend(_)))));
        p.commander(Commande::Repondre("123".into()));
        assert_eq!(etats(2).await[1], Evenement::Etat(EtatConnexion::Connecte { compte: "123".into() }));
        p.commander(Commande::Deconnecter);
        assert_eq!(etats(1).await[0], Evenement::Etat(EtatConnexion::Absent));
        assert_eq!(f.effaces.load(Ordering::SeqCst), 1);
    }
}
