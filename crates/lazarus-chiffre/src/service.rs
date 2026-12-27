//! Connecteur « Lazarus » : relie le coffre, le relais et l'appli.
use crate::coffre::{Action, Coffre, Compte, Depot, Erreur, MAX_PHOTO, Quoi, Recu};
use crate::piece::{MORCEAU, Piece};
use crate::relais::{Panne, RELAIS_PUBLIC, Relais};
use futures_util::{SinkExt, StreamExt};
use lazarus_core::appel::{Nouvelle, Signal};
use lazarus_core::connecteur::{Commande, Emetteur, EtatConnexion, Evenement};
use lazarus_core::modele::{Etat, Media};
use lazarus_core::pilote::{Fin, Ordres, Session, demander, echec};
use lazarus_core::ticket::relais_valide;
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{Instant, sleep_until};

const DELAI_RESEAU: Duration = Duration::from_secs(10);
/// Relève de secours : espacée si la WebSocket veille, rapprochée sinon.
const VEILLE: Duration = Duration::from_secs(300);
const SANS_VEILLE: Duration = Duration::from_secs(30);
/// Téléchargements simultanés : chacun garde son fichier entier en mémoire.
const EN_MEME_TEMPS: usize = 3;

pub struct Lazarus {
    coffre: Mutex<Coffre>,
    /// Relais proposé à l'inscription ; `None` : le demander.
    relais: Option<String>,
}

impl Lazarus {
    /// `fichier` : la base de l'appli elle-même.
    pub fn new(fichier: &Path) -> rusqlite::Result<Self> {
        Self::avec_relais(fichier, relais_par_defaut())
    }

    /// Relais imposé, ou demandé si `None` : les essais ne touchent ainsi jamais le relais public.
    pub fn avec_relais(fichier: &Path, relais: Option<String>) -> rusqlite::Result<Self> {
        Ok(Self { coffre: Mutex::new(Coffre::ouvrir(fichier)?), relais })
    }

    /// Verrou toujours bref : jamais gardé pendant un appel réseau.
    fn c(&self) -> MutexGuard<'_, Coffre> {
        self.coffre.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Retient ma photo ; elle part à la prochaine occasion. Rien ici ne demande le réseau.
    fn ma_photo(&self, nom: Option<String>, e: &Emetteur) {
        let photo = match &nom {
            None => Ok(None),
            Some(n) => match e.medias().lire(n) {
                Ok(b) if (1..=MAX_PHOTO).contains(&b.len()) => Ok(Some((n.as_str(), crate::hex(&Sha256::digest(&b))))),
                _ => Err(Erreur::Refus("Photo illisible ou trop grosse.".into())),
            },
        };
        if let Err(x) = photo.and_then(|p| self.c().changer_photo(p.as_ref().map(|(n, v)| (*n, v.as_str())))) {
            e.emettre(Evenement::Avis(x.to_string()));
        }
    }
}

fn refuser_reaction(e: &Emetteur, conv: String, id: String, x: Erreur) {
    e.emettre(Evenement::Avis(x.to_string()));
    e.emettre(Evenement::Reaction { conv, id, auteur: String::new(), emoji: String::new() });
}

fn relais_par_defaut() -> Option<String> {
    choisir_relais([&std::env::var("LAZARUS_RELAIS").unwrap_or_default(), option_env!("LAZARUS_RELAIS").unwrap_or_default(), RELAIS_PUBLIC])
}

/// Le premier renseigné décide. S'il est invalide on demandera l'adresse, plutôt que d'en prendre une autre en silence.
fn choisir_relais(l: [&str; 3]) -> Option<String> {
    relais_valide(l.into_iter().find(|v| !v.trim().is_empty())?)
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

    /// Chiffrer ne demande pas le réseau une fois la session établie : le geste attend dans la file.
    fn hors_ligne(&self, c: Commande, e: &Emetteur) -> Option<Commande> {
        let (conv, message, action) = match &c {
            Commande::MaPhoto(nom) => {
                self.ma_photo(nom.clone(), e);
                return None;
            }
            // Rien à demander au relais : la réponse à une invitation peut arriver par l'autre réseau avant lui.
            // La personne n'a pas à être prévenue : elle a déjà mon ticket.
            Commande::AjouterContact(t, Some(origine)) if self.enregistree() => {
                let r = self.c().ajouter(t);
                e.emettre(match r {
                    Ok((conv, _)) => Evenement::Relie { conv, origine: origine.clone() },
                    Err(x) => Evenement::Avis(x.to_string()),
                });
                return None;
            }
            // La fin d'un appel attend dans la file ; une offre, non : elle n'aurait plus de sens plus tard.
            Commande::Signaler { conv, signal } if signal.offre.is_none() => {
                if let Err(x) = self.c().chiffrer(conv, Quoi::Appel(signal), None, None) {
                    log::info!("fin d'appel non envoyée : {x}");
                }
                return None;
            }
            Commande::Reagir { conv, id, emoji } => (conv, id, Action::Reagir(emoji)),
            Commande::Supprimer { conv, id } => (conv, id, Action::Supprimer),
            Commande::Modifier { conv, id, texte } => (conv, id, Action::Modifier(texte)),
            _ => return Some(c),
        };
        let r = self.c().chiffrer(conv, Quoi::Geste { message, action }, None, None);
        match r {
            // Il faudrait demander des clés au relais : même réponse que pour les autres réseaux.
            Err(Erreur::SansSession) => return Some(c),
            Err(x) if matches!(action, Action::Reagir(_)) => refuser_reaction(e, conv.clone(), message.clone(), x),
            Err(x) => e.emettre(Evenement::Avis(x.to_string())),
            Ok(_) if matches!(action, Action::Reagir(_)) => {}
            Ok(_) => e.emettre(Evenement::Avis("Hors ligne. Ce sera fait au retour de la connexion.".into())),
        }
        None
    }

    async fn vivre(self: Arc<Self>, mut ordres: Ordres, e: Emetteur) -> Result<Fin, String> {
        let vie = Vie { l: self, r: Relais::new()?, e, morts: Arc::default(), places: Arc::new(Semaphore::new(EN_MEME_TEMPS)) };
        let r = vie.vivre(&mut ordres).await;
        match r {
            Ok(f) | Err(Stop::Fin(f)) => Ok(f),
            Err(Stop::Panne(t)) => Err(t),
        }
    }
}

#[derive(Clone)]
struct Vie {
    l: Arc<Lazarus>,
    r: Relais,
    e: Emetteur,
    /// Relais d'autres personnes, injoignables : laissés de côté jusqu'à la prochaine relève de secours.
    morts: Arc<Mutex<HashSet<String>>>,
    places: Arc<Semaphore>,
}

/// L'événement est émis par la boucle, une fois la place libérée : sinon une nouvelle demande, faite aussitôt après
/// un échec, passerait pour un doublon et resterait sans réponse.
type Fini = Result<Option<Evenement>, Stop>;

/// Transferts de fichiers, à côté de la boucle principale : un gros envoi ne retarde pas les messages.
/// Tous s'arrêtent avec la session ; ceux qui comptent reprennent depuis la base.
#[derive(Default)]
struct Travaux {
    taches: JoinSet<(String, Fini)>,
    /// Ce qui est en cours ou à ne pas retenter tout de suite, et la réponse à donner si la session s'arrête avant la fin.
    cours: HashMap<String, Option<Evenement>>,
}

const DEPOT: &str = "depot";

impl Travaux {
    /// Sans effet si le même travail est déjà en cours.
    fn lancer(&mut self, cle: String, si_coupe: Option<Evenement>, f: impl Future<Output = Fini> + Send + 'static) {
        if let Entry::Vacant(place) = self.cours.entry(cle.clone()) {
            place.insert(si_coupe);
            self.taches.spawn(async move { (cle, f.await) });
        }
    }
}

impl Vie {
    /// Les relais des autres peuvent tomber sans me couper du mien.
    fn panne(&self, a: &str, moi: &Compte, t: String) -> Result<(), Stop> {
        if a == moi.relais {
            return Err(Stop::Panne(t));
        }
        self.morts().insert(a.to_string());
        Ok(())
    }

    fn morts(&self) -> MutexGuard<'_, HashSet<String>> {
        self.morts.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn inscrire(&self, o: &mut Ordres) -> Result<Option<Compte>, Stop> {
        let relais = match self.l.relais.clone() {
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
        let Some(nom) = demander(o, &self.e, "Votre nom", "Seuls vos contacts le verront.", false).await else {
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
        self.vider(&compte).await?;
        self.e.etat(EtatConnexion::Connecte { compte: compte.nom.clone() });
        self.reprendre(&compte).await?;

        let mut travaux = Travaux::default();
        let fin = self.boucle(o, &compte, &mut travaux).await;
        // Sans quoi l'interface attendrait pour toujours un téléchargement interrompu.
        travaux.cours.into_values().flatten().for_each(|e| self.e.emettre(e));
        fin
    }

    async fn boucle(&self, o: &mut Ordres, compte: &Compte, travaux: &mut Travaux) -> Result<Fin, Stop> {
        let mut ws = None;
        let mut prochaine = Instant::now();
        let mut entretien = Instant::now() + Duration::from_secs(3600);
        loop {
            self.lancer(compte, travaux)?;
            if ws.is_none() && prochaine <= Instant::now() {
                ws = self.r.ecouter(compte).await.ok();
                // Un message a pu arriver entre la dernière relève et l'ouverture de l'écoute.
                self.relever(compte).await?;
                self.vider(compte).await?;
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
                        self.relever(compte).await?;
                    } else {
                        ws = None;
                        prochaine = Instant::now() + Duration::from_secs(2);
                    }
                }
                Some(fini) = travaux.taches.join_next() => {
                    let (cle, r) = fini.map_err(|_| Stop::Panne("Transfert de fichier interrompu.".into()))?;
                    // Une photo de profil qui échoue garde sa place : elle attend la prochaine relève de secours.
                    if r.is_ok() || !cle.starts_with("photo:") {
                        let e = r?;
                        travaux.cours.remove(&cle);
                        if let Some(e) = e {
                            self.e.emettre(e);
                        }
                    }
                    if cle == DEPOT {
                        self.vider(compte).await?;
                    }
                    self.nettoyer(compte).await?;
                }
                _ = sleep_until(prochaine) => {
                    self.morts().clear();
                    if travaux.taches.is_empty() {
                        travaux.cours.clear();
                    }
                    self.relever(compte).await?;
                    self.vider(compte).await?;
                    self.nettoyer(compte).await?;
                    if let Some(w) = &mut ws {
                        // Entretient la connexion, et révèle si elle est morte sans prévenir.
                        if w.send(tokio_websockets::Message::text("ping")).await.is_err() {
                            ws = None;
                        }
                        prochaine = Instant::now() + VEILLE;
                    }
                    if entretien <= Instant::now() {
                        self.entretenir(compte).await?;
                        entretien = Instant::now() + Duration::from_secs(3600);
                    }
                }
                c = o.recv() => match c {
                    None => return Err(Stop::Panne("appli fermée".into())),
                    Some(Commande::Deconnecter) => {
                        let _ = tokio::time::timeout(DELAI_RESEAU, self.r.desinscrire(compte)).await;
                        return Ok(Fin::Deconnecte);
                    }
                    Some(c) => self.ordre(compte, travaux, c).await?,
                }
            }
        }
    }

    async fn ordre(&self, moi: &Compte, travaux: &mut Travaux, c: Commande) -> Result<(), Stop> {
        match c {
            Commande::Envoyer { conv, texte, local, media } => self.envoyer(moi, conv, texte, local, media).await?,
            Commande::ChargerMedia { conv, id, .. } => {
                let (piece, present) = {
                    let c = self.l.c();
                    (c.media_a_charger(&conv, &id)?, c.media_present(&conv, &id)?)
                };
                match (piece, present) {
                    (Some(p), _) => {
                        let (v, moi) = (self.clone(), moi.clone());
                        let echec = Evenement::MediaEchec { conv: conv.clone(), id: id.clone() };
                        travaux.lancer(format!("media:{conv}:{id}"), Some(echec), async move { v.charger_media(&moi, conv, id, p).await });
                    }
                    (_, Some(fichier)) => self.e.emettre(Evenement::MediaPret { conv, id, fichier }),
                    _ => self.e.emettre(Evenement::MediaEchec { conv, id }),
                }
            }
            // Une photo reçue est téléchargée d'office : il n'y a rien à demander à personne.
            Commande::ChargerAvatar { .. } => {}
            Commande::MaPhoto(nom) => {
                self.l.ma_photo(nom, &self.e);
                self.envoyer_photos(moi).await?;
            }
            Commande::Reagir { conv, id, emoji } => {
                if let Err(x) = self.chiffrer(&conv, Quoi::Geste { message: &id, action: Action::Reagir(&emoji) }, None).await {
                    refuser_reaction(&self.e, conv, id, x);
                }
                self.vider(moi).await?;
            }
            Commande::Supprimer { conv, id } => self.changer(moi, &conv, &id, Action::Supprimer).await?,
            Commande::Modifier { conv, id, texte } => self.changer(moi, &conv, &id, Action::Modifier(&texte)).await?,
            Commande::Signaler { conv, signal } => self.signaler(moi, &conv, &signal).await?,
            Commande::MarquerLu { conv } => {
                self.accuser(&conv).await?;
                self.vider(moi).await?;
            }
            Commande::AjouterContact(t, origine) => {
                let r = self.l.c().ajouter(&t);
                match r {
                    Ok((id, prevenir)) => {
                        self.e.emettre(match origine {
                            Some(origine) => Evenement::Relie { conv: id.clone(), origine },
                            None => Evenement::Ouvrir { conv: id.clone() },
                        });
                        if prevenir {
                            self.saluer(moi, &id).await?;
                        }
                    }
                    Err(x) => self.e.emettre(Evenement::Avis(x.to_string())),
                }
            }
            Commande::AccepterContact { conv } => {
                let r = self.l.c().accepter(&conv);
                self.e.emettre(Evenement::Rafraichir);
                match r {
                    Ok(()) => self.saluer(moi, &conv).await?,
                    Err(x) => self.e.emettre(Evenement::Avis(x.to_string())),
                }
            }
            Commande::BloquerContact { conv } => {
                let fichiers = self.l.c().bloquer(&conv)?;
                fichiers.iter().for_each(|f| self.e.medias().supprimer(f));
                self.e.emettre(Evenement::Rafraichir);
                self.nettoyer(moi).await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn signaler(&self, moi: &Compte, conv: &str, s: &Signal) -> Result<(), Stop> {
        if let Err(x) = self.chiffrer(conv, Quoi::Appel(s), None).await {
            if s.offre.is_some() {
                self.e.emettre(Evenement::Appel(Nouvelle::NonParti { id: s.id.clone() }));
                self.e.emettre(Evenement::Avis(x.to_string()));
            }
            return Ok(());
        }
        self.vider(moi).await
    }

    async fn saluer(&self, moi: &Compte, id: &str) -> Result<(), Stop> {
        if let Err(x) = self.chiffrer(id, Quoi::Bonjour, None).await {
            // Pas grave : le premier message portera aussi mon ticket.
            self.e.emettre(Evenement::Avis(x.to_string()));
        }
        self.vider(moi).await?;
        self.envoyer_photos(moi).await
    }

    async fn envoyer(&self, moi: &Compte, conv: String, texte: String, local: String, media: Option<Media>) -> Result<(), Stop> {
        let r = match &media {
            None => self.chiffrer(&conv, Quoi::Texte(&texte), Some(&local)).await,
            Some(m) => match self.preparer(m.fichier.clone().unwrap_or_default(), None).await {
                Ok((_, piece)) => self.chiffrer(&conv, Quoi::Fichier { legende: &texte, media: m, piece: &piece }, Some(&local)).await,
                Err(x) => Err(x),
            },
        };
        match r {
            Ok(_) => self.vider(moi).await,
            Err(x) => {
                echec(&self.e, conv, local);
                self.e.emettre(Evenement::Avis(x.to_string()));
                Ok(())
            }
        }
    }

    /// Empreinte et pièce d'un fichier local. Hors de la boucle : chiffrer 25 Mio prend un moment.
    async fn preparer(&self, fichier: String, max: Option<usize>) -> Result<(String, Piece), Erreur> {
        let medias = self.e.medias().clone();
        let lu = spawn_blocking(move || {
            let b = medias.lire(&fichier).ok()?;
            let piece = Piece::preparer(&b).filter(|_| max.is_none_or(|m| b.len() <= m))?;
            Some((crate::hex(&Sha256::digest(&b)), piece))
        });
        lu.await.ok().flatten().ok_or_else(|| Erreur::Refus("Fichier illisible ou trop gros.".into()))
    }

    /// Le résultat n'est affiché qu'une fois le relais prévenu (`Coffre::retirer`).
    async fn changer(&self, moi: &Compte, conv: &str, id: &str, action: Action<'_>) -> Result<(), Stop> {
        if let Err(x) = self.chiffrer(conv, Quoi::Geste { message: id, action }, None).await {
            self.e.emettre(Evenement::Avis(x.to_string()));
        }
        self.vider(moi).await
    }

    /// Envoie ma photo, ou son retrait, aux contacts acceptés qui ne l'ont pas. Une clé neuve pour chacun.
    async fn envoyer_photos(&self, moi: &Compte) -> Result<(), Stop> {
        let (contacts, photo) = {
            let c = self.l.c();
            (c.contacts_sans_ma_photo()?, c.ma_photo()?)
        };
        for contact in contacts {
            let r = match &photo {
                None => self.chiffrer(&contact, Quoi::Photo { version: "", photo: None }, None).await,
                Some((f, version)) => match self.preparer(f.clone(), Some(MAX_PHOTO)).await {
                    Ok((v, piece)) if v == *version => {
                        self.chiffrer(&contact, Quoi::Photo { version, photo: Some((f, &piece)) }, None).await
                    }
                    // Fichier disparu : rien à envoyer à personne.
                    _ => break,
                },
            };
            match r {
                Err(Erreur::Base(t)) => return Err(Stop::Panne(format!("base locale : {t}"))),
                // Nouvel essai à la prochaine connexion.
                Err(x) => log::info!("photo de profil non envoyée : {x}"),
                Ok(_) => {}
            }
        }
        self.vider(moi).await
    }

    /// Dit à l'autre ce que j'ai lu. Refusé par le coffre pour un inconnu : il n'en saura rien.
    async fn accuser(&self, conv: &str) -> Result<(), Stop> {
        loop {
            match self.chiffrer(conv, Quoi::Lus, None).await {
                Ok(true) => {}
                Err(Erreur::Base(t)) => return Err(Stop::Panne(format!("base locale : {t}"))),
                _ => return Ok(()),
            }
        }
    }

    /// Ce qu'un arrêt ou une coupure a laissé en plan.
    async fn reprendre(&self, moi: &Compte) -> Result<(), Stop> {
        let (orphelins, lus) = {
            let c = self.l.c();
            (c.orphelins()?, c.lus_a_accuser()?)
        };
        for o in orphelins {
            self.envoyer(moi, o.contact, o.texte, o.local, o.media).await?;
        }
        for conv in lus {
            self.accuser(&conv).await?;
        }
        self.envoyer_photos(moi).await?;
        self.nettoyer(moi).await
    }

    async fn chiffrer(&self, conv: &str, quoi: Quoi<'_>, local: Option<&str>) -> Result<bool, Erreur> {
        let r = self.l.c().chiffrer(conv, quoi, local, None);
        match r {
            Err(Erreur::SansSession) => {}
            r => return r,
        }
        let a = self.l.c().adresse(conv)?;
        let p = self.r.cles(&a).await.map_err(|p| match p {
            Panne::Passagere(t) => Erreur::Refus(t),
            Panne::Refus(_) => Erreur::Refus("Ce contact n'a plus de compte sur son relais.".into()),
        })?;
        self.l.c().chiffrer(conv, quoi, local, Some(&p))
    }

    /// Dépose la file, dans l'ordre. Une enveloppe déjà déposée porte le même identifiant : pas de doublon.
    async fn vider(&self, moi: &Compte) -> Result<(), Stop> {
        loop {
            let mut l = self.l.c().envois()?;
            l.retain(|x| !self.morts().contains(&x.adresse.relais));
            if l.is_empty() {
                return Ok(());
            }
            for x in l {
                if self.morts().contains(&x.adresse.relais) {
                    continue;
                }
                let etat = match self.r.deposer(&x.adresse, &x.enveloppe, &x.corps).await {
                    Ok(()) => Etat::Envoye,
                    Err(Panne::Refus(s)) => {
                        if x.geste {
                            self.e.emettre(Evenement::Avis("Le relais du contact a refusé ce changement.".into()));
                        } else if x.appel {
                            self.e.emettre(Evenement::Avis("Le relais du contact a refusé l'appel.".into()));
                        } else if !x.discret {
                            self.avis_refus(s);
                        }
                        Etat::Echec
                    }
                    Err(Panne::Passagere(t)) => {
                        self.panne(&x.adresse.relais, moi, t)?;
                        continue;
                    }
                };
                self.finir(x.n, x.contact, x.local, etat)?;
                if x.geste {
                    self.e.emettre(Evenement::Rafraichir);
                    // Supprimer un message peut libérer son fichier.
                    self.nettoyer(moi).await?;
                }
            }
        }
    }

    fn avis_refus(&self, s: StatusCode) {
        self.e.emettre(Evenement::Avis(match s {
            StatusCode::INSUFFICIENT_STORAGE => "La boîte de ce contact est pleine.".into(),
            _ => "Le relais du contact a refusé le message.".into(),
        }));
    }

    fn finir(&self, n: i64, conv: String, local: Option<String>, etat: Etat) -> Result<(), Stop> {
        self.l.c().retirer(n, etat)?;
        if let Some(local) = local {
            self.e.emettre(Evenement::Accuse { conv, local, distant: None, etat });
        }
        Ok(())
    }

    /// Démarre les transferts en attente : un seul envoi à la fois, et les photos de profil annoncées.
    fn lancer(&self, moi: &Compte, travaux: &mut Travaux) -> Result<(), Stop> {
        let (depot, photos) = {
            let (c, morts) = (self.l.c(), self.morts());
            (c.prochain_depot(&morts)?, c.photos_a_charger()?)
        };
        if let Some(d) = depot {
            let (v, moi) = (self.clone(), moi.clone());
            travaux.lancer(DEPOT.into(), None, async move { v.deposer(&moi, d).await.map(|()| None) });
        }
        for (contact, p) in photos {
            let (v, moi) = (self.clone(), moi.clone());
            travaux.lancer(format!("photo:{contact}:{}", p.id), None, async move { v.charger_photo(&moi, contact, p).await });
        }
        Ok(())
    }

    /// Dépose un fichier, en reprenant au premier morceau manquant.
    async fn deposer(&self, moi: &Compte, d: Depot) -> Result<(), Stop> {
        let (medias, fichier, piece) = (self.e.medias().clone(), d.fichier.clone(), d.piece.clone());
        let chiffre = spawn_blocking(move || piece.chiffrer(&medias.lire(&fichier).ok()?)).await.ok().flatten();
        let Some(chiffre) = chiffre else {
            // Le fichier local a disparu ou changé.
            return self.finir(d.n, d.contact, d.local, Etat::Echec);
        };
        for (i, m) in chiffre.chunks(MORCEAU).enumerate().skip(d.faits) {
            match self.r.deposer_morceau(&d.adresse, &d.piece.id, i, m).await {
                Ok(()) => {}
                Err(Panne::Passagere(t)) => return self.panne(&d.adresse.relais, moi, t),
                Err(Panne::Refus(s)) => {
                    if d.local.is_some() {
                        self.avis_refus(s);
                    }
                    return self.finir(d.n, d.contact, d.local, Etat::Echec);
                }
            }
            if !self.l.c().morceau_depose(d.n, i + 1)? {
                // Abandonné pendant le dépôt de ce morceau : l'effacement a pu passer avant lui.
                self.l.c().prevoir_retrait(&d.contact, &d.piece.id)?;
                return Ok(());
            }
        }
        Ok(self.l.c().fichier_depose(d.n)?)
    }

    /// `Ok(None)` : fichier absent, ou qui n'est pas celui annoncé.
    async fn telecharger(&self, moi: &Compte, p: &Piece) -> Result<Option<Vec<u8>>, Panne> {
        let _place = self.places.acquire().await;
        let mut b = vec![];
        for (i, n) in p.morceaux().enumerate() {
            match self.r.morceau(moi, &p.id, i).await {
                Ok(m) if m.len() == n => b.extend(m),
                Ok(_) | Err(Panne::Refus(_)) => return Ok(None),
                Err(x) => return Err(x),
            }
        }
        let p = p.clone();
        Ok(spawn_blocking(move || p.ouvrir(b)).await.ok().flatten())
    }

    async fn charger_media(&self, moi: &Compte, conv: String, id: String, p: Piece) -> Fini {
        let b = self.telecharger(moi, &p).await.ok().flatten();
        let Some(fichier) = b.and_then(|b| self.e.medias().ranger(self.e.reseau, &b).ok()) else {
            return Ok(Some(Evenement::MediaEchec { conv, id }));
        };
        // En base d'abord : le relais n'efface sa copie qu'ensuite.
        let garde = self.l.c().media_charge(&conv, &id, &p, &fichier);
        if !matches!(garde, Ok(true)) {
            // Contact bloqué pendant le téléchargement, ou base en panne.
            self.e.medias().supprimer(&fichier);
            garde?;
            return Ok(None);
        }
        Ok(Some(Evenement::MediaPret { conv, id, fichier }))
    }

    async fn charger_photo(&self, moi: &Compte, contact: String, p: Piece) -> Fini {
        let b = self.telecharger(moi, &p).await?;
        let fichier = match b {
            Some(b) => {
                Some(self.e.medias().ranger(self.e.reseau, &b).map_err(|_| Stop::Panne("Écriture impossible sur le disque.".into()))?)
            }
            None => None,
        };
        let inutile = self.l.c().photo_chargee(&contact, &p, fichier.as_deref())?;
        inutile.iter().for_each(|f| self.e.medias().supprimer(f));
        Ok(Some(Evenement::Rafraichir))
    }

    /// Efface des relais les fichiers reçus, refusés ou supprimés. Sans urgence : ils y expirent de toute façon.
    async fn nettoyer(&self, moi: &Compte) -> Result<(), Stop> {
        let l = self.l.c().effacements()?;
        for id in l {
            match self.r.effacer_fichier(moi, &id).await {
                Err(Panne::Passagere(_)) => return Ok(()),
                _ => self.l.c().efface(&id)?,
            }
        }
        let l = self.l.c().retraits()?;
        for (contact, id, a) in l {
            if self.morts().contains(&a.relais) {
                continue;
            }
            match self.r.reprendre_fichier(&a, &id).await {
                Err(Panne::Passagere(_)) => return Ok(()),
                _ => self.l.c().retrait_fait(&contact, &id)?,
            }
        }
        Ok(())
    }

    async fn relever(&self, c: &Compte) -> Result<(), Stop> {
        // Borné : un relais défaillant qui resservirait toujours la même enveloppe ne nous fait pas tourner sans fin.
        for i in 0..100 {
            let l = self.r.relever(c).await?;
            if l.is_empty() {
                // Un message supprimé libère son fichier.
                return if i > 0 { self.nettoyer(c).await } else { Ok(()) };
            }
            for x in l {
                let r = self.l.c().recevoir(&x.corps);
                match r {
                    Ok(Recu::Message(m)) => self.e.emettre(Evenement::DejaEnregistre(m)),
                    Ok(Recu::Demande(nom)) => {
                        self.e.emettre(Evenement::Rafraichir);
                        self.e.emettre(Evenement::Avis(format!("{nom} veut vous écrire.")));
                    }
                    Ok(Recu::SansPhoto(ancienne)) => {
                        ancienne.iter().for_each(|f| self.e.medias().supprimer(f));
                        self.e.emettre(Evenement::Rafraichir);
                    }
                    Ok(Recu::Appel(conv, signal, age)) => {
                        self.e.emettre(Evenement::Appel(Nouvelle::Recu { conv, signal, age }));
                        self.e.emettre(Evenement::Rafraichir);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordre_des_relais() {
        let (a, b, c) = ("https://a.example", "https://b.example", "https://c.example");
        assert_eq!(choisir_relais([a, b, c]).as_deref(), Some(a));
        assert_eq!(choisir_relais(["", b, c]).as_deref(), Some(b));
        assert_eq!(choisir_relais(["", " ", c]).as_deref(), Some(c));
        assert_eq!(choisir_relais(["", "", ""]), None);
        assert_eq!(choisir_relais(["http://a.example", b, c]), None, "jamais un autre relais en silence");
        assert!(RELAIS_PUBLIC.is_empty() || relais_valide(RELAIS_PUBLIC).is_some());
    }
}
