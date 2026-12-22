//! Connecteur « Lazarus » : relie le coffre, le relais et l'appli.
use crate::coffre::{Coffre, Compte, Erreur, Recu};
use crate::relais::{Panne, Relais};
use crate::ticket::relais_valide;
use futures_util::{SinkExt, StreamExt};
use lazarus_core::connecteur::{Commande, Emetteur, EtatConnexion, Evenement};
use lazarus_core::modele::Etat;
use lazarus_core::pilote::{Fin, Ordres, Session, demander, echec};
use reqwest::StatusCode;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

const DELAI_RESEAU: Duration = Duration::from_secs(10);
/// Relève de secours : espacée si la WebSocket veille, rapprochée sinon.
const VEILLE: Duration = Duration::from_secs(300);
const SANS_VEILLE: Duration = Duration::from_secs(30);

pub struct Lazarus {
    coffre: Mutex<Coffre>,
}

impl Lazarus {
    /// `fichier` : la base de l'appli elle-même.
    pub fn new(fichier: &Path) -> rusqlite::Result<Self> {
        Ok(Self { coffre: Mutex::new(Coffre::ouvrir(fichier)?) })
    }

    /// Verrou toujours bref : jamais gardé pendant un appel réseau.
    fn c(&self) -> MutexGuard<'_, Coffre> {
        self.coffre.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn relais_par_defaut() -> Option<String> {
    let v = std::env::var("LAZARUS_RELAIS").ok().or(option_env!("LAZARUS_RELAIS").map(str::to_string))?;
    relais_valide(&v)
}

enum Stop {
    Panne(String),
    Fin(Fin),
}

impl From<Panne> for Stop {
    fn from(p: Panne) -> Self {
        match p {
            Panne::Passagere(t) => Self::Panne(t),
            Panne::Refus(StatusCode::UNAUTHORIZED) => Self::Fin(Fin::Arret {
                raison: "Le relais ne connaît plus ce compte. Déconnectez-le pour en créer un autre.".into(),
                efface: false,
            }),
            Panne::Refus(s) => Self::Panne(format!("Refus du relais ({}).", s.as_u16())),
        }
    }
}

impl From<Erreur> for Stop {
    fn from(e: Erreur) -> Self {
        Self::Panne(e.to_string())
    }
}

impl From<rusqlite::Error> for Stop {
    fn from(e: rusqlite::Error) -> Self {
        Self::Panne(format!("base locale : {e}"))
    }
}

impl Session for Lazarus {
    fn enregistree(&self) -> bool {
        self.c().compte().is_ok_and(|c| c.is_some())
    }

    fn effacer(&self) {
        if let Err(e) = self.c().effacer() {
            log::error!("effacement du compte Lazarus : {e}");
        }
    }

    async fn vivre(self: Arc<Self>, mut ordres: Ordres, e: Emetteur) -> Result<Fin, String> {
        let r = Vie { l: &self, r: Relais::new()?, e }.vivre(&mut ordres).await;
        match r {
            Ok(f) | Err(Stop::Fin(f)) => Ok(f),
            Err(Stop::Panne(t)) => Err(t),
        }
    }
}

struct Vie<'a> {
    l: &'a Lazarus,
    r: Relais,
    e: Emetteur,
}

impl Vie<'_> {
    async fn inscrire(&self, o: &mut Ordres) -> Result<Option<Compte>, Stop> {
        let relais = match relais_par_defaut() {
            Some(r) => r,
            None => {
                let mut aide = "Celle du serveur qui transporte les messages, par exemple https://relais.example.";
                loop {
                    let Some(r) = demander(o, &self.e, "Adresse du relais", aide, false).await else { return Ok(None) };
                    match relais_valide(&r) {
                        Some(r) => break r,
                        None => aide = "Adresse refusée : elle doit commencer par https:// et ne contenir que le nom du serveur.",
                    }
                }
            }
        };
        let Some(nom) = demander(o, &self.e, "Votre nom", "Seuls vos contacts le verront. Ni numéro ni e-mail.", false).await else {
            return Ok(None);
        };
        let corps = self.l.c().creer(&nom, &relais)?;
        let boite = self.r.inscrire(&relais, &corps).await?;
        let mut c = self.l.c();
        c.inscrit(&boite)?;
        c.renouvele()?;
        Ok(c.compte()?)
    }

    async fn vivre(&self, o: &mut Ordres) -> Result<Fin, Stop> {
        let existant = self.l.c().compte()?;
        let compte = match existant {
            Some(c) => c,
            None => match self.inscrire(o).await? {
                Some(c) => c,
                None => return Ok(Fin::Deconnecte),
            },
        };
        let ticket = self.l.c().ticket()?;
        self.e.emettre(Evenement::Ticket(ticket.ecrire()));
        self.relever(&compte).await?;
        self.entretenir(&compte).await?;
        self.vider().await?;
        self.e.etat(EtatConnexion::Connecte { compte: compte.nom.clone() });

        let mut ws = None;
        let mut prochaine = Instant::now();
        let mut entretien = Instant::now() + Duration::from_secs(3600);
        loop {
            if ws.is_none() && prochaine <= Instant::now() {
                ws = self.r.ecouter(&compte).await.ok();
                // Un message a pu arriver entre la dernière relève et l'ouverture de l'écoute.
                self.relever(&compte).await?;
                self.vider().await?;
                prochaine = Instant::now() + if ws.is_some() { VEILLE } else { SANS_VEILLE };
            }
            let sonnerie = async {
                match &mut ws {
                    Some(w) => w.next().await.is_some_and(|r| r.is_ok()),
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                vivante = sonnerie => {
                    if vivante {
                        self.relever(&compte).await?;
                    } else {
                        ws = None;
                        prochaine = Instant::now() + Duration::from_secs(2);
                    }
                }
                _ = sleep_until(prochaine) => {
                    self.relever(&compte).await?;
                    self.vider().await?;
                    if let Some(w) = &mut ws {
                        // Entretient la connexion, et révèle si elle est morte sans prévenir.
                        if w.send(tokio_websockets::Message::text("ping")).await.is_err() {
                            ws = None;
                        }
                        prochaine = Instant::now() + VEILLE;
                    }
                    if entretien <= Instant::now() {
                        self.entretenir(&compte).await?;
                        entretien = Instant::now() + Duration::from_secs(3600);
                    }
                }
                c = o.recv() => match c {
                    None => return Err(Stop::Panne("appli fermée".into())),
                    Some(Commande::Deconnecter) => {
                        let _ = tokio::time::timeout(DELAI_RESEAU, self.r.desinscrire(&compte)).await;
                        return Ok(Fin::Deconnecte);
                    }
                    Some(c) => self.ordre(c).await?,
                }
            }
        }
    }

    async fn ordre(&self, c: Commande) -> Result<(), Stop> {
        match c {
            Commande::Envoyer { conv, texte, local, .. } => match self.chiffrer(&conv, Some(&texte), Some(&local)).await {
                Ok(()) => self.vider().await?,
                Err(t) => {
                    echec(&self.e, conv, local);
                    self.e.emettre(Evenement::Avis(t));
                }
            },
            Commande::AjouterContact(t) => {
                let r = self.l.c().ajouter(&t);
                match r {
                    Ok((id, prevenir)) => {
                        self.e.emettre(Evenement::Ouvrir { conv: id.clone() });
                        if prevenir {
                            self.saluer(&id).await?;
                        }
                    }
                    Err(x) => self.e.emettre(Evenement::Avis(x.to_string())),
                }
            }
            Commande::AccepterContact { conv } => {
                let r = self.l.c().accepter(&conv);
                self.e.emettre(Evenement::Rafraichir);
                match r {
                    Ok(()) => self.saluer(&conv).await?,
                    Err(x) => self.e.emettre(Evenement::Avis(x.to_string())),
                }
            }
            Commande::BloquerContact { conv } => {
                self.l.c().bloquer(&conv)?;
                self.e.emettre(Evenement::Rafraichir);
            }
            _ => {}
        }
        Ok(())
    }

    async fn saluer(&self, id: &str) -> Result<(), Stop> {
        if let Err(t) = self.chiffrer(id, None, None).await {
            // Pas grave : le premier message portera aussi mon ticket.
            self.e.emettre(Evenement::Avis(t));
        }
        self.vider().await
    }

    async fn chiffrer(&self, conv: &str, texte: Option<&str>, local: Option<&str>) -> Result<(), String> {
        let r = self.l.c().chiffrer(conv, texte, local, None);
        match r {
            Err(Erreur::SansSession) => {}
            r => return r.map_err(|e| e.to_string()),
        }
        let a = self.l.c().adresse(conv).map_err(|e| e.to_string())?;
        let p = self.r.cles(&a).await.map_err(|p| match p {
            Panne::Passagere(t) => t,
            Panne::Refus(_) => "Ce contact n'a plus de compte sur son relais.".into(),
        })?;
        self.l.c().chiffrer(conv, texte, local, Some(&p)).map_err(|e| e.to_string())
    }

    /// Dépose la file, dans l'ordre. Une enveloppe déjà déposée porte le même identifiant : pas de doublon.
    async fn vider(&self) -> Result<(), Stop> {
        loop {
            let l = self.l.c().envois()?;
            if l.is_empty() {
                return Ok(());
            }
            for x in l {
                let etat = match self.r.deposer(&x.adresse, &x.enveloppe, &x.corps).await {
                    Ok(()) => Etat::Envoye,
                    Err(Panne::Refus(s)) => {
                        self.e.emettre(Evenement::Avis(match s {
                            StatusCode::INSUFFICIENT_STORAGE => "La boîte de ce contact est pleine.".into(),
                            _ => "Le relais du contact a refusé le message.".into(),
                        }));
                        Etat::Echec
                    }
                    Err(Panne::Passagere(t)) => return Err(Stop::Panne(t)),
                };
                self.l.c().retirer(x.n)?;
                if let Some(local) = x.local {
                    self.e.emettre(Evenement::Accuse { conv: x.contact, local, distant: None, etat });
                }
            }
        }
    }

    async fn relever(&self, c: &Compte) -> Result<(), Stop> {
        // Borné : un relais défaillant qui resservirait toujours la même enveloppe ne nous fait pas tourner sans fin.
        for _ in 0..100 {
            let l = self.r.relever(c).await?;
            if l.is_empty() {
                return Ok(());
            }
            for x in l {
                let r = self.l.c().recevoir(&x.corps);
                match r {
                    Ok(Recu::Message(m)) => self.e.emettre(Evenement::DejaEnregistre(m)),
                    Ok(Recu::Demande(nom)) => {
                        self.e.emettre(Evenement::Rafraichir);
                        self.e.emettre(Evenement::Avis(format!("{nom} veut vous écrire.")));
                    }
                    Ok(Recu::Rien) => self.e.emettre(Evenement::Rafraichir),
                    // Rien n'a été enregistré : garder l'enveloppe sur le relais.
                    Err(Erreur::Base(b)) => return Err(Stop::Panne(format!("base locale : {b}"))),
                    Err(b) => {
                        log::warn!("enveloppe refusée : {b}");
                        self.e.emettre(Evenement::Avis("Un message reçu n'a pas pu être déchiffré. Il a été écarté.".into()));
                    }
                }
                self.r.accuser(c, &x.id).await?;
            }
        }
        Err(Stop::Panne("Le relais renvoie toujours les mêmes messages.".into()))
    }

    async fn entretenir(&self, c: &Compte) -> Result<(), Stop> {
        let (ec, kyber) = self.r.reserve(c).await?;
        let cles = self.l.c().renouveler(ec, kyber)?;
        if let Some(v) = cles {
            self.r.publier(c, &v).await?;
            self.l.c().renouvele()?;
        }
        Ok(())
    }
}
