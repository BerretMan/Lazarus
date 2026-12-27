//! SMS et RCS par Google Messages, comme sa version web : le téléphone reste le maître, tout passe par lui.
#[cfg(not(target_os = "android"))]
use crate::navigateur;
#[cfg(target_os = "android")]
use crate::navigateur_android as navigateur;
use crate::trousseau::Trousseau;
use gmessages_proto::{
    AccountPairingOptions, Alert, Attestation, CancelToken, Client, Config, Conversation as Fil, Error, Event, Folder, LogoutReason,
    Media as Piece, MediaAvailability, Message as Sms, OutgoingMessage, PairingError, ReactionOp, SendResult, Session as Cles, SimSelector,
    pair_with_google_account,
};
use lazarus_core::connecteur::{Commande, Emetteur, EtatConnexion, Evenement};
use lazarus_core::dossiers::ecrire_prive;
use lazarus_core::medias::{MAX, MAX_ENVOI};
use lazarus_core::modele::{Conversation, Etat, Genre, IdConv, Media, Message, Participant, Reseau, maintenant};
use lazarus_core::pilote::{Fin, Ordres, Session, echec};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

/// Devant l'identifiant d'une personne, pour le distinguer de celui d'une conversation.
const PERSONNE: &str = "personne:";
const MAX_FILS: usize = 100;
/// Conversations dont les messages sont demandés d'office : c'est le téléphone qui répond, une par une.
const FILS_CHARGES: usize = 25;
const MAX_HISTORIQUE: i64 = 40;
const TELECHARGEMENTS: usize = 3;
const DELAI: Duration = Duration::from_secs(60);
/// Plus vieux, un message rattrapé après une coupure ne mérite plus de notification.
const RECENT: i64 = 10 * 60_000;

/// `osid=1`, comme le site officiel : sans lui, Google ne pose pas `OSID` et Google Messages ignore qu'on est connecté.
/// La page d'arrivée n'est qu'un JSON de réglages : le vrai site ouvrirait une session concurrente.
const PAGE: &str = "https://accounts.google.com/ServiceLogin?osid=1&continue=https://messages.google.com/web/config";
/// `OSID` arrive en dernier.
const COOKIES: [&str; 6] = ["SID", "HSID", "SSID", "APISID", "SAPISID", "OSID"];
const HOTE: &str = "messages.google.com";
const SCRIPT: &str = include_str!("google/attestation.js");
const COOKIE_EN_PLUS: &str = "__Secure-1PSIDTS";

pub struct GoogleMessages {
    fichier: PathBuf,
    /// Cookies du compte Google : ils ouvrent bien plus que les SMS, donc jamais dans un fichier.
    cookies: Trousseau,
}

type Biscuits = BTreeMap<String, String>;

/// Seulement ce que demande Google Messages, une fois que tout y est.
fn choisir_cookies(l: Vec<(String, String)>) -> Option<Biscuits> {
    let c: Biscuits = l.into_iter().filter(|(n, _)| COOKIES.contains(&n.as_str()) || n == COOKIE_EN_PLUS).collect();
    COOKIES.iter().all(|n| c.contains_key(*n)).then_some(c)
}

/// Suit une liaison en restant à l'écoute de l'utilisateur. `None` : il renonce.
async fn suivre<T>(liaison: impl Future<Output = T>, annuler: &CancelToken, ordres: &mut Ordres, e: &Emetteur) -> Option<T> {
    tokio::pin!(liaison);
    loop {
        tokio::select! {
            r = &mut liaison => return Some(r),
            c = ordres.recv() => match c {
                None | Some(Commande::Deconnecter) => {
                    // Laisse le temps de prévenir le téléphone, qui sinon attendrait une réponse.
                    annuler.cancel();
                    let _ = tokio::time::timeout(Duration::from_secs(5), &mut liaison).await;
                    return None;
                }
                Some(Commande::Envoyer { conv, local, .. }) => echec(e, conv, local),
                Some(_) => {}
            }
        }
    }
}

/// Réponse de `SCRIPT` : la preuve, et le navigateur qui l'a produite, sous le nom duquel elle doit être envoyée.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Preuve {
    token: String,
    salt: String,
    error: String,
    user_agent: String,
    sec_ch_ua: String,
    sec_ch_ua_mobile: String,
    sec_ch_ua_platform: String,
}

impl Preuve {
    fn lire(v: &serde_json::Value) -> Result<Self, String> {
        let p: Self = v["botguard_token"].as_str().and_then(|t| serde_json::from_str(t).ok()).unwrap_or_default();
        if p.token.is_empty() || p.salt.is_empty() || p.user_agent.is_empty() { Err(p.error) } else { Ok(p) }
    }

    fn poser(self, c: &mut Config, o: &mut AccountPairingOptions) {
        o.attestation = Some(Attestation { snapshot: self.token, salt: self.salt });
        c.user_agent = self.user_agent;
        (c.sec_ch_ua, c.sec_ch_ua_mobile, c.sec_ch_ua_platform) = (self.sec_ch_ua, self.sec_ch_ua_mobile, self.sec_ch_ua_platform);
    }
}

fn arret<T>(raison: &str) -> Result<Result<T, Fin>, String> {
    Ok(Err(Fin::Arret { raison: raison.into(), efface: true }))
}

impl GoogleMessages {
    pub fn new(dossier: &Path, rt: &tokio::runtime::Handle) -> Self {
        Self { fichier: dossier.join("google-messages.json"), cookies: Trousseau::new("google-messages", dossier, rt) }
    }

    /// Le fichier, sans les cookies.
    fn ecrire(&self, s: &Cles) -> std::io::Result<()> {
        let mut s = s.clone();
        s.cookies.clear();
        ecrire_prive(&self.fichier, s.to_json().as_bytes())
    }

    fn garder(&self, s: &Cles) {
        if !s.cookies.is_empty() {
            self.cookies.remplacer(serde_json::to_string(&s.cookies).unwrap_or_default());
        }
        if let Err(x) = self.ecrire(s) {
            log::error!("google messages : session : {x}");
        }
    }

    /// `Ok(None)` : la session enregistrée ne vaut plus rien.
    async fn relire(&self) -> Result<Option<Cles>, String> {
        let t = std::fs::read_to_string(&self.fichier).map_err(|x| x.to_string())?;
        let Some(mut s) = Cles::from_json(&t).ok().filter(Cles::is_complete) else { return Ok(None) };
        if s.is_google_account() {
            let c = self.cookies.lire().await.map_err(|x| {
                log::warn!("google messages : trousseau : {x}");
                "Le trousseau du système est verrouillé ou ne répond pas.".to_string()
            })?;
            let Some(c) = c.and_then(|c| serde_json::from_str(&c).ok()) else { return Ok(None) };
            s.cookies = c;
        }
        Ok(Some(s))
    }

    /// Par le compte Google ; par QR code s'il manque un navigateur ou un trousseau.
    #[cfg(not(target_os = "android"))]
    async fn relier(&self, ordres: &mut Ordres, e: &Emetteur) -> Result<Result<Cles, Fin>, String> {
        let Some(programme) = navigateur::trouver() else { return self.par_qr(ordres, e).await };
        if let Err(x) = self.cookies.lire().await {
            log::warn!("google messages : pas de trousseau, liaison par QR code : {x}");
            return self.par_qr(ordres, e).await;
        }
        self.par_compte(&programme, ordres, e).await
    }

    /// Sur le téléphone lui-même, pas de QR code : il ne peut pas scanner son propre écran.
    #[cfg(target_os = "android")]
    async fn relier(&self, ordres: &mut Ordres, e: &Emetteur) -> Result<Result<Cles, Fin>, String> {
        if let Err(x) = self.cookies.lire().await {
            log::warn!("google messages : {x}");
            return arret("Ce téléphone ne permet pas de garder la connexion en sécurité.");
        }
        let aide = "Connectez-vous avec le compte Google utilisé dans Google Messages sur ce téléphone.";
        let lire = |f: &navigateur::Fenetre| choisir_cookies(f.cookies(HOTE));
        let r = navigateur::attendre(PAGE, aide, ordres, e, lire).await;
        let r = self.inscrire(r, "Connecté. Encore quelques secondes : une vérification de Google.", ordres, e).await;
        lazarus_core::platform::garder_actif(None);
        r
    }

    #[cfg(not(target_os = "android"))]
    async fn par_compte(&self, programme: &Path, ordres: &mut Ordres, e: &Emetteur) -> Result<Result<Cles, Fin>, String> {
        let aide = "Connectez-vous dans la fenêtre qui vient de s'ouvrir, avec le compte Google utilisé dans Google Messages sur \
                    votre téléphone. Une page de texte technique s'affiche à la fin : c'est normal. Lazarus prendra la suite en une \
                    minute au plus, ou dès que vous fermez cette fenêtre.";
        let profil = self.fichier.with_file_name("google-navigateur");
        let lire = |f: &navigateur::Fenetre| choisir_cookies(f.cookies(&[".google.com", "messages.google.com"]).ok()?);
        let r = navigateur::attendre((programme, profil, PAGE), aide, ordres, e, lire).await;
        let suite = "Connecté. La fenêtre se rouvre quelques secondes pour une vérification de Google : laissez-la se fermer seule.";
        self.inscrire(r, suite, ordres, e).await
    }

    /// Une fois connecté au compte : la preuve demandée par Google, puis la confirmation sur le téléphone.
    async fn inscrire(
        &self,
        connexion: Result<Option<(Biscuits, navigateur::Fenetre)>, String>,
        suite: &str,
        ordres: &mut Ordres,
        e: &Emetteur,
    ) -> Result<Result<Cles, Fin>, String> {
        let (mut cookies, mut fenetre) = match connexion {
            Ok(Some(x)) => x,
            Ok(None) => return Ok(Err(Fin::Deconnecte)),
            Err(t) => return arret(&t),
        };
        e.etat(EtatConnexion::Ailleurs { aide: suite.into() });
        let annuler = CancelToken::new();
        let verif = suivre(fenetre.executer(PAGE, HOTE, SCRIPT), &annuler, ordres, e).await;
        fenetre.finir().await;
        let (mut reglages, mut options) = (config(), AccountPairingOptions::default());
        match verif {
            None => return Ok(Err(Fin::Deconnecte)),
            Some(Ok((v, l))) => {
                // Google les a peut-être renouvelés en rouvrant la page.
                cookies = choisir_cookies(l).unwrap_or(cookies);
                match Preuve::lire(&v) {
                    Ok(p) => p.poser(&mut reglages, &mut options),
                    Err(x) => log::warn!("google messages : vérification : {x}"),
                }
            }
            Some(Err(x)) => log::warn!("google messages : vérification : {x}"),
        }
        // Tous les comptes ne l'exigent pas : sans elle, on essaie quand même.
        let verifie = options.attestation.is_some();
        e.etat(EtatConnexion::Ailleurs {
            aide: if cfg!(target_os = "android") {
                "Google Messages va demander une confirmation."
            } else {
                "Déverrouillez votre téléphone : Google Messages va y demander une confirmation."
            }
            .into(),
        });
        let emoji = |p: &gmessages_proto::EmojiPrompt| {
            // Sur Android, garde la liaison vivante pendant le passage dans Google Messages, et l'emoji sous les yeux.
            lazarus_core::platform::garder_actif(Some(p.emoji));
            e.etat(EtatConnexion::Code {
                code: p.emoji.into(),
                aide: if cfg!(target_os = "android") {
                    "Ouvrez Google Messages ou sa notification, puis touchez ce même emoji. Une notification de Lazarus vous le rappelle."
                } else {
                    "Sur votre téléphone, ouvrez Google Messages ou sa notification, puis touchez ce même emoji."
                }
                .into(),
            })
        };
        let liaison = pair_with_google_account(reglages, cookies, options, &annuler, emoji);
        let Some(r) = suivre(liaison, &annuler, ordres, e).await else { return Ok(Err(Fin::Deconnecte)) };
        let s = match r {
            Ok(s) => s,
            Err(x) => {
                log::warn!("google messages : liaison : {x}");
                if !verifie && matches!(&x, Error::Pairing(PairingError::BadCookies(_))) {
                    return arret("Google demande une vérification qui n'a pas abouti dans la fenêtre. Recommencez, sans la fermer.");
                }
                return arret(&refus(&x));
            }
        };
        let garde = self.cookies.garder(serde_json::to_string(&s.cookies).map_err(|x| x.to_string())?).await;
        if garde.is_err() || self.ecrire(&s).is_err() {
            let _ = tokio::time::timeout(Duration::from_secs(10), gmessages_proto::unpair(config(), s)).await;
            return arret("La session n'a pas pu être enregistrée dans le trousseau du système. Déverrouillez-le et recommencez.");
        }
        Ok(Ok(s))
    }

    #[cfg(not(target_os = "android"))]
    /// Montre des codes QR jusqu'à ce que le téléphone en scanne un.
    async fn par_qr(&self, ordres: &mut Ordres, e: &Emetteur) -> Result<Result<Cles, Fin>, String> {
        let annuler = CancelToken::new();
        let qr = |url: &str| {
            e.etat(EtatConnexion::Qr {
                contenu: url.into(),
                aide: "Sur votre téléphone : Google Messages, votre photo en haut à droite, Association d'appareils, \
                       Scanner le code QR."
                    .into(),
            })
        };
        let Some(r) = suivre(gmessages_proto::pair_with_qr(config(), &annuler, qr), &annuler, ordres, e).await else {
            return Ok(Err(Fin::Deconnecte));
        };
        match r {
            Ok(s) => {
                self.garder(&s);
                Ok(Ok(s))
            }
            Err(x) => {
                log::warn!("google messages : liaison : {x}");
                arret(&refus(&x))
            }
        }
    }
}

fn refus(x: &Error) -> String {
    let Error::Pairing(p) = x else { return "Google Messages est injoignable. Vérifiez la connexion et recommencez.".into() };
    match p {
        PairingError::QrExpired => "Le code a expiré. Recommencez quand le téléphone est prêt.",
        PairingError::WrongEmoji => "Ce n'était pas le bon emoji. Recommencez.",
        PairingError::CancelledOnPhone => "La liaison a été refusée sur le téléphone.",
        PairingError::TimedOut => "Le téléphone n'a pas répondu à temps. Déverrouillez-le, ouvrez Google Messages et recommencez.",
        PairingError::NoPhone => {
            "Aucun téléphone trouvé sur ce compte. Dans Google Messages, votre photo, Association d'appareils : \
             connectez-vous avec ce même compte, puis recommencez."
        }
        // Le détail (cookie manquant, code du serveur) ne contient rien de secret.
        PairingError::BadCookies(d) => return format!("Google n'a pas accepté cette connexion. Recommencez. Détail : {d}"),
        PairingError::Phone(c) => return format!("Le téléphone a refusé la liaison (code {}).", c.0),
        _ => "Le téléphone a refusé la liaison. Recommencez.",
    }
    .into()
}

fn config() -> Config {
    Config::with_device_name("Lazarus")
}

impl Session for GoogleMessages {
    fn enregistree(&self) -> bool {
        self.fichier.exists()
    }

    fn effacer(&self) {
        let _ = std::fs::remove_file(&self.fichier);
        self.cookies.oublier();
    }

    async fn vivre(self: Arc<Self>, mut ordres: Ordres, e: Emetteur) -> Result<Fin, String> {
        let perdue = || Fin::Arret { raison: "Le téléphone a rompu la liaison. Reliez-le à nouveau.".into(), efface: true };
        let session = if self.enregistree() {
            match self.relire().await? {
                Some(s) => s,
                None => return Ok(perdue()),
            }
        } else {
            match self.relier(&mut ordres, &e).await? {
                Ok(s) => s,
                Err(fin) => return Ok(fin),
            }
        };
        e.etat(EtatConnexion::EnCours);
        let (client, evts) = match Client::connect(config(), session).await {
            Ok(x) => x,
            Err(x) if x.is_session_gone() => return Ok(perdue()),
            Err(x) => return Err(lisible(&x)),
        };
        let (envois, a_envoyer) = mpsc::unbounded_channel();
        let mut taches = JoinSet::new(); // arrêtées avec la session
        let partis = Partis::default();
        taches.spawn(expedier(client.clone(), e.clone(), partis.clone(), a_envoyer));
        let (pages, a_lire) = mpsc::unbounded_channel();
        let mut v = Vie {
            client,
            e,
            source: self.clone(),
            fils: HashMap::new(),
            reactions: HashMap::new(),
            partis,
            envois,
            pages,
            places: Arc::new(Semaphore::new(TELECHARGEMENTS)),
            taches,
            vu: false,
            ailleurs: false,
        };
        let r = v.boucle(evts, a_lire, &mut ordres).await;
        v.taches.shutdown().await;
        v.client.disconnect();
        r
    }
}

fn lisible(x: &Error) -> String {
    match x {
        Error::Timeout => "Le téléphone ne répond pas. Vérifiez qu'il est allumé et connecté.".into(),
        Error::PhoneRefused(_) => "Le téléphone a refusé.".into(),
        Error::Network(_) | Error::Server { .. } | Error::Closed => "Google Messages est injoignable.".into(),
        _ => "Réponse inattendue de Google Messages.".into(),
    }
}

/// Ce qu'il faut pour écrire dans une conversation et nommer ses membres.
#[derive(Clone, Default)]
struct Suivi {
    moi: String,
    sim: Option<SimSelector>,
    noms: HashMap<String, String>,
    presents: Vec<Participant>,
    /// Personne dont montrer la photo ; aucune pour un groupe.
    autre: Option<String>,
    groupe: Option<String>,
    dernier: String,
    lecture_seule: bool,
}

fn participant(p: &gmessages_proto::Participant) -> Participant {
    let numero = if p.formatted_number.is_empty() { &p.number } else { &p.formatted_number };
    // Sans fiche dans le répertoire, le nom est le numéro : ne pas l'écrire deux fois.
    let nom = p.display_name();
    let nom = if nom == numero || nom == p.number { "" } else { nom };
    Participant { adresse: format!("{PERSONNE}{}", p.id), nom: nom.into(), pseudo: numero.clone() }
}

impl Suivi {
    fn new(c: &Fil) -> Self {
        Self {
            moi: c.our_participant_id.clone(),
            sim: c.sim_selector(),
            noms: c.participants.iter().filter(|p| !p.is_me).map(|p| (p.id.clone(), p.display_name().to_string())).collect(),
            presents: c.participants.iter().filter(|p| !p.is_me && p.visible).map(participant).collect(),
            autre: c.other_participant().filter(|_| !c.is_group).map(|p| p.id.clone()),
            groupe: c.group_avatar_url.clone(),
            dernier: c.latest_message_id.clone(),
            lecture_seule: c.read_only,
        }
    }
}

/// Envois en cours : identifiant provisoire donné au téléphone → identifiant local.
type Partis = Arc<Mutex<HashMap<String, String>>>;

fn verrou<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Envoi {
    e: Emetteur,
    conv: String,
    local: String,
    suivi: Suivi,
    texte: String,
    media: Option<Media>,
    fini: bool,
}

impl Drop for Envoi {
    fn drop(&mut self) {
        if !self.fini {
            echec(&self.e, self.conv.clone(), self.local.clone());
        }
    }
}

struct Vie {
    client: Client,
    e: Emetteur,
    source: Arc<GoogleMessages>,
    fils: HashMap<String, Suivi>,
    /// Ma réaction sur un message : pour la retirer, il faut dire laquelle.
    reactions: HashMap<String, String>,
    partis: Partis,
    envois: mpsc::UnboundedSender<Envoi>,
    pages: mpsc::UnboundedSender<Page>,
    places: Arc<Semaphore>,
    taches: JoinSet<()>,
    /// Les conversations ont été demandées.
    vu: bool,
    /// Une autre page Google Messages a pris la main.
    ailleurs: bool,
}

enum Page {
    Fils(Vec<Fil>),
    Messages(Vec<Sms>),
}

/// De quoi retélécharger une pièce jointe.
#[derive(Serialize, Deserialize)]
struct Reference {
    id: String,
    cle: Vec<u8>,
}

fn genre(m: &Piece) -> Option<Genre> {
    match m.mime_type() {
        "image/gif" => Some(Genre::Gif),
        t if t.starts_with("image/") => Some(Genre::Image),
        t if t.starts_with("video/") => Some(Genre::Video),
        t if t.starts_with("audio/") => Some(Genre::Audio),
        _ => None,
    }
}

fn media(m: &Piece) -> Option<Media> {
    let genre = genre(m)?;
    let (id, cle) = match m.availability() {
        MediaAvailability::Full => (&m.media_id, &m.key),
        MediaAvailability::PreviewOnly if !matches!(genre, Genre::Video | Genre::Audio) => (&m.preview_id, &m.preview_key),
        _ => return None,
    };
    let reference = serde_json::to_string(&Reference { id: id.clone(), cle: cle.clone() }).ok()?;
    let cote = |n: i64| u32::try_from(n).unwrap_or(0);
    let (largeur, hauteur) = m.dimensions.map_or((0, 0), |d| (cote(d.width), cote(d.height)));
    Some(Media { genre, largeur, hauteur, reference, fichier: None })
}

fn etiquette(m: &Piece) -> &'static str {
    match m.mime_type() {
        t if t.starts_with("image/") => "[photo]",
        t if t.starts_with("video/") => "[vidéo]",
        t if t.starts_with("audio/") => "[message vocal]",
        "text/vcard" => "[contact]",
        _ => "[fichier]",
    }
}

fn etat(m: &Sms) -> Etat {
    match m.status {
        s if s.is_not_sent() => Etat::Echec,
        s if s.is_read() => Etat::Lu,
        s if s.is_pending() => Etat::EnCours,
        _ => Etat::Envoye,
    }
}

/// Un message par pièce jointe ; le texte accompagne la première.
fn convertir(m: &Sms, auteur: &str) -> Vec<Message> {
    let mut texte = [m.subject.clone().unwrap_or_default(), m.text()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
    let mut l = vec![];
    let mut pousser = |texte: String, media: Option<Media>| {
        let id = if l.is_empty() { m.id.clone() } else { format!("{}#{}", m.id, l.len()) };
        l.push(Message {
            conv: IdConv::new(Reseau::GoogleMessages, m.conversation_id.clone()),
            id,
            auteur: auteur.into(),
            moi: m.is_ours(),
            texte,
            date: m.timestamp.as_millis(),
            etat: etat(m),
            media,
        });
    };
    for (_, p) in m.media() {
        let t = std::mem::take(&mut texte);
        match media(p) {
            Some(x) => pousser(t, Some(x)),
            None => pousser(format!("{} {t}", etiquette(p)).trim_end().into(), None),
        }
    }
    if !texte.is_empty() {
        pousser(texte, None);
    } else if l.is_empty() && m.status.is_awaiting_download() {
        l.push(Message {
            conv: IdConv::new(Reseau::GoogleMessages, m.conversation_id.clone()),
            id: m.id.clone(),
            auteur: auteur.into(),
            moi: false,
            texte: "[photo] à télécharger sur le téléphone".into(),
            date: m.timestamp.as_millis(),
            etat: Etat::Envoye,
            media: None,
        });
    }
    l
}

/// Totaux par emoji, et la mienne.
fn reactions(m: &Sms, moi: &str) -> (Vec<(String, u32, bool)>, Option<String>) {
    let l: Vec<_> = m
        .reactions
        .iter()
        .filter(|g| !g.emoji.is_empty() && !g.participant_ids.is_empty())
        .map(|g| (g.emoji.clone(), g.participant_ids.len() as u32, !moi.is_empty() && g.participant_ids.iter().any(|p| p == moi)))
        .collect();
    let mienne = l.iter().find(|x| x.2).map(|x| x.0.clone());
    (l, mienne)
}

/// Nom et type d'un fichier à envoyer, d'après son contenu.
fn format(o: &[u8]) -> Option<(&'static str, &'static str)> {
    Some(match o {
        [0xff, 0xd8, 0xff, ..] => ("photo.jpg", "image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => ("photo.png", "image/png"),
        [b'G', b'I', b'F', b'8', ..] => ("animation.gif", "image/gif"),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => ("video.mp4", "video/mp4"),
        [b'O', b'g', b'g', b'S', ..] => ("vocal.ogg", "audio/ogg"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => ("photo.webp", "image/webp"),
        _ => return None,
    })
}

/// Un envoi à la fois, dans l'ordre de la saisie.
async fn expedier(client: Client, e: Emetteur, partis: Partis, mut file: mpsc::UnboundedReceiver<Envoi>) {
    while let Some(mut x) = file.recv().await {
        if let Err(t) = envoyer(&client, &partis, &x).await {
            e.emettre(Evenement::Avis(t));
        } else {
            // La suite (parti, distribué, lu, échec) arrive avec le message lui-même.
            x.fini = true;
        }
    }
}

async fn envoyer(client: &Client, partis: &Partis, x: &Envoi) -> Result<(), String> {
    let mut m = OutgoingMessage {
        conversation_id: x.conv.clone(),
        sender_id: x.suivi.moi.clone(),
        sim: x.suivi.sim,
        text: x.texte.clone(),
        ..Default::default()
    };
    if let Some(k) = &x.media {
        let perdue = "Fichier introuvable, message non envoyé.";
        let octets = x.e.medias().lire(k.fichier.as_deref().ok_or(perdue)?).map_err(|_| perdue)?;
        if octets.len() > MAX_ENVOI {
            return Err("Fichier trop gros.".into());
        }
        let (nom, mime) = format(&octets).ok_or("Ce format de fichier ne passe pas par SMS.")?;
        // Laisse sa chance à une connexion lente (32 Kio/s).
        let delai = DELAI + Duration::from_secs(octets.len() as u64 / (32 * 1024));
        let r = tokio::time::timeout(delai, client.upload_media(&octets, nom, mime)).await;
        m.media.push(r.map_err(|_| "L'envoi du fichier a échoué.")?.map_err(|x| lisible(&x))?);
    }
    let provisoire = uuid();
    m.tmp_id = Some(provisoire.clone());
    // Avant l'envoi : le téléphone peut annoncer le message avant d'avoir répondu.
    verrou(partis).insert(provisoire.clone(), x.local.clone());
    let r = client.send_message(m).await;
    match r {
        Ok(o) if matches!(o.result, SendResult::Accepted) => Ok(()),
        // Il est déjà annoncé : il est parti, quoi que dise la réponse.
        _ if !verrou(partis).contains_key(&provisoire) => Ok(()),
        Ok(_) => {
            verrou(partis).remove(&provisoire);
            Err("Le téléphone n'a pas pu envoyer le message.".into())
        }
        // Peut encore partir plus tard : l'annonce du téléphone corrigera l'échec affiché.
        Err(x) => Err(lisible(&x)),
    }
}

/// Identifiant au format attendu par le téléphone (UUID version 4).
fn uuid() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("générateur aléatoire du système");
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h: String = b.iter().map(|o| format!("{o:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

impl Vie {
    async fn boucle(
        &mut self,
        mut evts: mpsc::UnboundedReceiver<Event>,
        mut pages: mpsc::UnboundedReceiver<Page>,
        ordres: &mut Ordres,
    ) -> Result<Fin, String> {
        loop {
            tokio::select! {
                x = evts.recv() => match x {
                    None => return Err("Google Messages est injoignable.".into()),
                    Some(x) => if let Some(fin) = self.evenement(x) {
                        return Ok(fin);
                    },
                },
                Some(p) = pages.recv() => match p {
                    Page::Fils(l) => self.inventaire(l),
                    Page::Messages(l) => l.iter().for_each(|m| self.message(m, false)),
                },
                c = ordres.recv() => match c {
                    None => return Err("appli fermée".into()),
                    Some(Commande::Deconnecter) => {
                        // Retire Lazarus des appareils associés ; sans réseau, l'effacement local suffit.
                        let _ = tokio::time::timeout(Duration::from_secs(10), self.client.unpair()).await;
                        return Ok(Fin::Deconnecte);
                    }
                    Some(c) => self.commande(c),
                },
                Some(_) = self.taches.join_next(), if self.taches.len() > 1 => {}
            }
        }
    }

    fn connecte(&self) {
        self.e.etat(EtatConnexion::Connecte { compte: "SMS et RCS du téléphone".into() });
    }

    fn evenement(&mut self, x: Event) -> Option<Fin> {
        match x {
            Event::Connected | Event::PhoneResponding => self.connecte(),
            Event::Active => {
                self.ailleurs = false;
                self.connecte();
                if !std::mem::replace(&mut self.vu, true) {
                    self.demander_fils();
                }
            }
            Event::ConversationUpdated(c) if c.is_deleted() => {}
            Event::ConversationUpdated(c) => self.fil(&c, false),
            Event::MessageUpserted { message, old } => {
                self.message(&message, !old && maintenant() - message.timestamp.as_millis() < RECENT)
            }
            Event::Alert(a) if a.is_browser_inactive() => {
                if a == Alert::BrowserInactive {
                    self.ailleurs = true;
                    self.e.etat(EtatConnexion::HorsLigne("Google Messages est ouvert dans un autre navigateur.".into()));
                } else {
                    self.reprendre();
                }
            }
            Event::PhoneNotResponding => {
                self.e.etat(EtatConnexion::HorsLigne("Le téléphone ne répond pas. Vérifiez qu'il est allumé et connecté.".into()));
            }
            Event::DefaultSmsApp(false) => {
                self.e
                    .emettre(Evenement::Avis("Google Messages n'est pas l'appli de SMS par défaut du téléphone : rien n'arrivera.".into()));
            }
            Event::SessionChanged(s) => self.source.garder(&s),
            Event::Disconnected { .. } => self.e.etat(EtatConnexion::HorsLigne(String::new())),
            Event::LoggedOut(r) => {
                let raison = match r {
                    LogoutReason::Unpaired => "Le téléphone a rompu la liaison. Reliez-le à nouveau.",
                    _ => "Google a fermé cette liaison. Reliez le téléphone à nouveau.",
                };
                return Some(Fin::Arret { raison: raison.into(), efface: true });
            }
            _ => {}
        }
        None
    }

    /// Reprend la main sur une autre page Google Messages.
    fn reprendre(&mut self) {
        let c = self.client.clone();
        self.taches.spawn(async move {
            let _ = tokio::time::timeout(DELAI, c.activate()).await;
        });
    }

    fn demander_fils(&mut self) {
        let (c, tx) = (self.client.clone(), self.pages.clone());
        self.taches.spawn(async move {
            // Le téléphone peut dormir : sa première réponse tarde parfois.
            for _ in 0..3 {
                match c.list_all_conversations(Folder::Inbox, 25, MAX_FILS).await {
                    Ok(l) => {
                        let ids: Vec<_> = l.iter().take(FILS_CHARGES).map(|f| f.id.clone()).collect();
                        let _ = tx.send(Page::Fils(l));
                        for id in ids {
                            if let Ok(p) = c.list_messages(&id, MAX_HISTORIQUE, None).await {
                                let _ = tx.send(Page::Messages(p.messages));
                            }
                        }
                        return;
                    }
                    Err(x) => log::warn!("google messages : liste des conversations : {x}"),
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
    }

    fn inventaire(&mut self, l: Vec<Fil>) {
        for c in &l {
            self.fil(c, true);
        }
    }

    fn fil(&mut self, c: &Fil, inventaire: bool) {
        if c.id.is_empty() {
            return;
        }
        let suivi = Suivi::new(c);
        let avant = self.fils.insert(c.id.clone(), suivi.clone());
        // Archives, indésirables et corbeille : seulement si la conversation est déjà là.
        if c.folder() != Some(Folder::Inbox) {
            return;
        }
        let conv = Conversation {
            cle: IdConv::new(Reseau::GoogleMessages, c.id.clone()),
            titre: if c.name.is_empty() {
                c.other_participant().map(|p| p.display_name().to_string()).unwrap_or_default()
            } else {
                c.name.clone()
            },
            groupe: c.is_group,
            non_lus: 0,
            dernier: c.last_activity.as_millis(),
            apercu: c.preview.as_ref().map(|p| p.text.clone()).unwrap_or_default(),
            avatar: None,
        };
        // Le téléphone dit seulement s'il y a du non-lu. En direct, Lazarus compte lui-même.
        let non_lus = match (c.unread, inventaire) {
            (false, _) => Some(0),
            (true, true) => Some(1),
            (true, false) => None,
        };
        self.e.emettre(Evenement::Conversation { conv, non_lus });
        if !suivi.presents.is_empty() && avant.is_none_or(|a| a.presents != suivi.presents) {
            self.e.emettre(Evenement::Participants { conv: c.id.clone(), liste: suivi.presents });
        }
    }

    fn message(&mut self, m: &Sms, nouveau: bool) {
        if m.id.is_empty() || m.conversation_id.is_empty() || m.is_system_notice() {
            return;
        }
        let conv = m.conversation_id.clone();
        if m.is_deleted() {
            self.e.emettre(Evenement::Supprime { conv: Some(conv), id: m.id.clone() });
            return;
        }
        let f = self.fils.entry(conv.clone()).or_default();
        if !m.is_ours() {
            f.dernier = m.id.clone();
        }
        let (liste, mienne) = reactions(m, &f.moi);
        match mienne {
            Some(x) => self.reactions.insert(m.id.clone(), x),
            None => self.reactions.remove(&m.id),
        };
        let local = m.tmp_id.as_ref().and_then(|t| verrou(&self.partis).remove(t));
        if let Some(local) = local {
            self.e.emettre(Evenement::Accuse { conv, local, distant: Some(m.id.clone()), etat: etat(m) });
            return;
        }
        let auteur = m.sender.as_ref().map(|p| p.display_name().to_string()).filter(|n| !n.is_empty());
        let auteur = auteur.or_else(|| f.noms.get(&m.sender_id).cloned()).unwrap_or_default();
        let auteur = if m.is_ours() { String::new() } else { auteur };
        if f.autre.is_none() && !m.is_ours() {
            let adresse = format!("{PERSONNE}{}", m.sender_id);
            self.e.emettre(Evenement::Membre { conv: conv.clone(), nom: auteur.clone(), adresse });
        }
        for msg in convertir(m, &auteur) {
            self.e.emettre(Evenement::Message { msg, nouveau: nouveau && !m.is_ours() });
        }
        if m.is_ours() {
            self.e.emettre(Evenement::Accuse { conv: conv.clone(), local: m.id.clone(), distant: None, etat: etat(m) });
        }
        self.e.emettre(Evenement::Reactions { conv, id: m.id.clone(), liste });
    }

    fn commande(&mut self, c: Commande) {
        let (client, e) = (self.client.clone(), self.e.clone());
        if self.ailleurs && matches!(c, Commande::Connecter | Commande::Envoyer { .. } | Commande::ChargerHistorique { .. }) {
            self.reprendre();
        }
        match c {
            Commande::Envoyer { conv, texte, local, media } => {
                let suivi = self.fils.get(&conv).cloned().unwrap_or_default();
                let muet = suivi.lecture_seule || suivi.moi.is_empty();
                let x = Envoi { e, conv, local, suivi, texte, media, fini: false };
                if muet {
                    let t = if x.suivi.lecture_seule {
                        "Cette conversation n'accepte pas de réponse."
                    } else {
                        "Le téléphone n'a pas encore donné cette conversation. Réessayez dans un instant."
                    };
                    self.e.emettre(Evenement::Avis(t.into()));
                    return;
                }
                let _ = self.envois.send(x);
            }
            Commande::ChargerHistorique { conv } => {
                let tx = self.pages.clone();
                self.taches.spawn(async move {
                    if let Ok(p) = client.list_messages(&conv, MAX_HISTORIQUE, None).await {
                        let _ = tx.send(Page::Messages(p.messages));
                    }
                });
            }
            Commande::MarquerLu { conv } => {
                let Some(id) = self.fils.get(&conv).map(|f| f.dernier.clone()).filter(|d| !d.is_empty()) else { return };
                self.taches.spawn(async move {
                    let _ = client.mark_read(&conv, &id).await;
                });
            }
            Commande::ChargerMedia { conv, id, media } => {
                let places = self.places.clone();
                self.taches.spawn(async move {
                    let _p = places.acquire_owned().await;
                    let r = async {
                        let k: Reference = serde_json::from_str(&media.reference).ok()?;
                        let mut d = client.download_media_stream(&k.id, &k.cle).await.ok()?;
                        let mut o = vec![];
                        while let Some(b) = d.next_chunk().await.ok()? {
                            o.extend(b);
                            if o.len() > MAX {
                                return None;
                            }
                        }
                        Some(o)
                    };
                    match tokio::time::timeout(DELAI * 3, r).await {
                        Ok(Some(o)) => e.media_pret(conv, id, &o),
                        _ => e.emettre(Evenement::MediaEchec { conv, id }),
                    }
                });
            }
            Commande::ChargerFilm { conv, id, .. } => e.emettre(Evenement::MediaEchec { conv, id }),
            Commande::ChargerAvatar { conv } => {
                let (autre, groupe) = match (conv.strip_prefix(PERSONNE), self.fils.get(&conv)) {
                    (Some(p), _) => (Some(p.to_string()), None),
                    (None, Some(f)) => (f.autre.clone(), f.groupe.clone()),
                    (None, None) => return,
                };
                let places = self.places.clone();
                self.taches.spawn(async move {
                    let _p = places.acquire_owned().await;
                    let image = match (autre, groupe) {
                        (Some(p), _) => client.participant_thumbnails(&[p]).await.ok().map(|l| l.into_iter().next().map(|t| t.image)),
                        (None, Some(u)) => client.fetch_group_avatar(&u).await.ok().map(Some),
                        _ => Some(None),
                    };
                    match image {
                        Some(Some(o)) if !o.is_empty() => e.avatar(conv, &o),
                        Some(_) => e.emettre(Evenement::Avatar { conv, fichier: None }),
                        None => {}
                    }
                });
            }
            Commande::Reagir { conv, id, emoji } => {
                let ancienne = self.reactions.get(&id).cloned();
                let sim = self.fils.get(&conv).and_then(|f| f.sim);
                let (op, x) = match (&ancienne, emoji.is_empty()) {
                    (None, true) => return,
                    (Some(a), true) => (ReactionOp::Remove, a.clone()),
                    (Some(_), false) => (ReactionOp::Replace, emoji),
                    (None, false) => (ReactionOp::Add, emoji),
                };
                self.taches.spawn(async move {
                    if let Err(r) = client.react(&id, &x, op, sim).await {
                        e.emettre(Evenement::Avis(format!("Réaction non envoyée. {}", lisible(&r))));
                        e.emettre(Evenement::Reaction { conv, id, auteur: String::new(), emoji: ancienne.unwrap_or_default() });
                    }
                });
            }
            Commande::Supprimer { .. } => {
                e.emettre(Evenement::Avis("Un SMS parti ne peut plus être retiré chez l'autre personne.".into()));
            }
            Commande::Modifier { .. } => e.emettre(Evenement::Avis("Un SMS parti ne peut plus être modifié.".into())),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gmessages_proto::{MediaFormat, MessagePart, MessageStatus, PartContent, ReactionGroup, Timestamp};

    fn sms(id: &str, statut: MessageStatus, parts: Vec<PartContent>) -> Sms {
        Sms {
            id: id.into(),
            conversation_id: "7".into(),
            sender_id: "p1".into(),
            timestamp: Timestamp::now(),
            status: statut,
            parts: parts.into_iter().map(|content| MessagePart { part_id: None, content }).collect(),
            ..Default::default()
        }
    }

    fn piece(mime: &str, id: &str) -> PartContent {
        PartContent::Media(Piece { format: MediaFormat::from_mime(mime), media_id: id.into(), key: vec![9; 32], ..Default::default() })
    }

    #[test]
    fn texte_et_pieces() {
        let l = convertir(&sms("m", MessageStatus::RECEIVED, vec![PartContent::Text("Salut".into())]), "Noor");
        assert_eq!((l.len(), l[0].texte.as_str(), l[0].auteur.as_str(), l[0].moi), (1, "Salut", "Noor", false));

        let parts = vec![piece("image/jpeg", "a"), piece("image/gif", "b"), PartContent::Text("vacances".into())];
        let l = convertir(&sms("m", MessageStatus::SENT, parts), "");
        let ids: Vec<_> = l.iter().map(|m| (m.id.as_str(), m.texte.as_str(), m.media.as_ref().unwrap().genre)).collect();
        assert_eq!(ids, [("m", "vacances", Genre::Image), ("m#1", "", Genre::Gif)]);
        let k: Reference = serde_json::from_str(&l[1].media.as_ref().unwrap().reference).unwrap();
        assert_eq!((k.id.as_str(), k.cle.len()), ("b", 32));

        let l = convertir(&sms("m", MessageStatus::RECEIVED, vec![piece("audio/amr", "x")]), "Noor");
        assert_eq!((l[0].texte.as_str(), l[0].media.as_ref().unwrap().genre), ("", Genre::Audio));
        assert_eq!(format(b"OggS\0"), Some(("vocal.ogg", "audio/ogg")));

        // Rien à télécharger, ou un genre que l'appli n'affiche pas : une étiquette, jamais un message vide.
        let l = convertir(&sms("m", MessageStatus::RECEIVED, vec![piece("image/png", ""), piece("audio/ogg", "")]), "Noor");
        assert_eq!(l.iter().map(|m| m.texte.as_str()).collect::<Vec<_>>(), ["[photo]", "[message vocal]"]);
        assert_eq!(convertir(&sms("m", MessageStatus::WAITING_MANUAL_DOWNLOAD, vec![]), "Noor").len(), 1);
    }

    #[test]
    fn cookies_du_compte() {
        let l = |noms: &[&str]| noms.iter().map(|n| (n.to_string(), "v".to_string())).collect::<Vec<_>>();
        let entre = ["SID", "HSID", "SSID", "APISID", "SAPISID", "NID"];
        assert_eq!(choisir_cookies(l(&entre)), None, "sans OSID, Google Messages ne connaît pas ce compte");
        let c = choisir_cookies(l(&[&entre[..], &["OSID"]].concat())).unwrap();
        assert!(c.len() == 6 && !c.contains_key("NID"), "rien de superflu");
    }

    #[test]
    fn preuve() {
        let v = |t: &str| serde_json::json!({ "botguard_token": t });
        let p = Preuve::lire(&v(r#"{"token":"t","salt":"s","user_agent":"Chrome"}"#)).unwrap();
        let (mut c, mut o) = (config(), AccountPairingOptions::default());
        p.poser(&mut c, &mut o);
        assert_eq!((c.user_agent.as_str(), o.attestation.unwrap().snapshot.as_str()), ("Chrome", "t"));
        assert_eq!(Preuve::lire(&v(r#"{"error":"timed out"}"#)).err().as_deref(), Some("timed out"));
        assert!(Preuve::lire(&serde_json::Value::Null).is_err());
    }

    #[test]
    fn etats() {
        for (s, attendu) in [
            (MessageStatus::SENDING, Etat::EnCours),
            (MessageStatus::SENT, Etat::Envoye),
            (MessageStatus::DELIVERED, Etat::Envoye),
            (MessageStatus::READ, Etat::Lu),
            (MessageStatus::FAILED, Etat::Echec),
        ] {
            assert_eq!(etat(&sms("m", s, vec![])), attendu, "{s:?}");
        }
    }

    #[test]
    fn totaux_des_reactions() {
        let mut m = sms("m", MessageStatus::RECEIVED, vec![]);
        let groupe = |e: &str, p: &[&str]| ReactionGroup {
            emoji: e.into(),
            participant_ids: p.iter().map(|x| x.to_string()).collect(),
            ..Default::default()
        };
        m.reactions = vec![groupe("👍", &["p1", "moi"]), groupe("😂", &["p1"]), groupe("😮", &[])];
        let (l, mienne) = reactions(&m, "moi");
        assert_eq!(l, [("👍".to_string(), 2, true), ("😂".to_string(), 1, false)]);
        assert_eq!(mienne.as_deref(), Some("👍"));
        assert_eq!(reactions(&m, "").1, None);
    }

    #[test]
    fn identifiant_provisoire() {
        let u = uuid();
        assert_eq!((u.len(), &u[14..15], u.matches('-').count()), (36, "4", 4));
        assert_ne!(u, uuid());
    }
}
