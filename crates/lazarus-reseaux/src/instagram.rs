//! Messages privés Instagram par l'interface du site web, avec le cookie de session du navigateur.
//! Interface non documentée : elle peut changer sans prévenir, et le compte peut être suspendu.
//! D'où un rythme lent, aucune relance insistante, et l'arrêt complet à la moindre demande de vérification.
mod acces;
mod contenu;
mod graphql;
pub(crate) mod medias;

#[cfg(not(target_os = "android"))]
use crate::navigateur;
use crate::web::{self, NAVIGATEUR, Toile};
use acces::Acces;
use contenu::{Film, contenu, reactions};
use graphql::{Jetons, Operation};
use lazarus_core::connecteur::{Commande, Demande, Emetteur, EtatConnexion, Evenement};
use lazarus_core::dossiers::ecrire_prive;
use lazarus_core::modele::{Conversation, Etat, Genre, IdConv, Media, Message, Participant, Reseau};
use lazarus_core::pilote::{Fin, Ordres, Reponse, Session, echec, questionner};
use medias::{Rate, Telechargeur, identifiant};
use reqwest::{Url, header, redirect};
use serde_json::Value;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::web::INSTAGRAM as SITE;
/// Où le site dépose les images à envoyer.
const DEPOT: &str = "https://rupload.instagram.com";
/// Identifiant public de l'application web, le même pour tous.
const APP: &str = "936619743392459";
const MAX_REPONSE: usize = 8 * 1024 * 1024;
/// Une conversation relue sert à toutes ses images expirées pendant ce temps.
const FRAICHEUR: Duration = Duration::from_secs(600);
/// Pages relues au plus pour retrouver une image ancienne.
const MAX_PAGES: u8 = 3;
/// Relèves ratées de suite avant de se dire hors ligne.
const MAX_RATEES: u8 = 3;
/// Codes par lesquels le site refuse ses propres jetons, à reprendre dans une page fraîche.
const JETONS_PERIMES: [i64; 3] = [1357004, 1357005, 1357032];

pub struct Instagram {
    fichier: PathBuf,
    site: String,
    /// Intervalle moyen entre deux relèves.
    rythme: Duration,
    /// Adresses de médias acceptées.
    permis: fn(&Url) -> bool,
}

/// Session enregistrée par un autre appareil : de la forme attendue ?
pub fn session_lisible(s: &str) -> bool {
    Acces::relire(s.as_bytes()).is_some()
}

impl Instagram {
    pub fn new(dossier: &Path) -> Self {
        Self { fichier: dossier.join("instagram.json"), site: SITE.into(), rythme: Duration::from_secs(45), permis: medias::permis }
    }

    /// Quelle photo de profil est rangée pour chaque conversation : de quoi remarquer qu'elle a changé.
    fn photos(&self) -> PathBuf {
        self.fichier.with_file_name("instagram-photos.json")
    }
}

fn hasard<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    let _ = getrandom::fill(&mut b);
    b
}

fn uuid() -> String {
    let h: String = hasard::<16>().iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-4{}-a{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..])
}

/// Numéro d'un envoi, comme le site : l'heure, puis 22 bits au hasard.
fn contexte() -> String {
    let heure = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    ((heure << 22 | u64::from_ne_bytes(hasard()) & 0x3f_ffff) & (u64::MAX >> 1)).to_string()
}

fn compte(cookie: &str) -> String {
    let n: String = cookie.chars().take_while(char::is_ascii_digit).collect();
    if cookie[n.len()..].starts_with(['%', ':']) { n } else { String::new() }
}

#[derive(Debug, PartialEq)]
enum Panne {
    Passagere(String),
    /// Rien n'a été fait : la même demande passera avec des jetons neufs.
    Jetons,
    /// Continuer aggraverait la situation : seul l'utilisateur peut débloquer.
    Arret {
        raison: String,
        efface: bool,
    },
}

const REFUS_JETONS: &str = "Instagram refuse les jetons de son propre site.";

impl From<Panne> for Result<Fin, String> {
    fn from(p: Panne) -> Self {
        match p {
            Panne::Passagere(t) => Err(t),
            Panne::Jetons => Err(REFUS_JETONS.into()),
            Panne::Arret { raison, efface } => Ok(Fin::Arret { raison, efface }),
        }
    }
}

/// `lieu` : où mène la redirection, s'il y en a une.
fn juger(status: u16, lieu: &str, corps: &[u8]) -> Result<Value, Panne> {
    // Préfixe que le site met devant certaines réponses, contre leur vol par une autre page.
    let v: Option<Value> = serde_json::from_slice(corps.strip_prefix(b"for (;;);").unwrap_or(corps)).ok();
    let champ = |k: &str| v.as_ref().map(|v| texte(&v[k])).unwrap_or_default();
    let erreurs: Vec<&Value> = v.iter().flat_map(|v| v["errors"].as_array().into_iter().flatten()).collect();
    let mut motif = format!("{} {} {lieu}", champ("message"), champ("error_type"));
    erreurs.iter().for_each(|e| motif.extend([" ", &texte(&e["message"])]));
    let codes: Vec<i64> = erreurs.iter().map(|e| texte(&e["code"])).chain([champ("error")]).filter_map(|c| c.parse().ok()).collect();
    let vrai = |k: &str| v.as_ref().is_some_and(|v| v[k] == true);
    if motif.contains("challenge") || motif.contains("checkpoint") || motif.contains("consent_required") {
        let raison = "Instagram demande une vérification. Faites-la sur instagram.com, puis reliez le compte.".into();
        return Err(Panne::Arret { raison, efface: false });
    }
    // 368 et 1390008 : « temporairement bloqué ».
    if motif.contains("feedback_required") || vrai("spam") || codes.iter().any(|c| [368, 1390008].contains(c)) {
        let raison = "Instagram a limité ce compte. Attendez quelques jours avant de le relier.".into();
        return Err(Panne::Arret { raison, efface: false });
    }
    // Toute autre redirection mène à la page de connexion.
    if motif.contains("login_required")
        || vrai("require_login")
        || codes.contains(&1357001)
        || (300..400).contains(&status)
        || status == 401
    {
        let raison = "Instagram a fermé cette session. Reliez le compte avec un nouveau cookie.".into();
        return Err(Panne::Arret { raison, efface: true });
    }
    if codes.iter().any(|c| JETONS_PERIMES.contains(c)) {
        return Err(Panne::Jetons);
    }
    match (status, v) {
        (429, _) => Err(Panne::Passagere("Instagram demande de ralentir.".into())),
        _ if codes.contains(&1675004) => Err(Panne::Passagere("Instagram demande de ralentir.".into())),
        (200, Some(v)) => Ok(v),
        (200, _) => Err(Panne::Passagere(INATTENDU.into())),
        (404, _) => Err(Panne::Passagere("Instagram a refusé la demande (404) : son site a changé, Lazarus doit être mis à jour.".into())),
        (400..=499, _) => Err(Panne::Passagere(format!("Instagram a refusé la demande ({status})."))),
        _ => Err(Panne::Passagere(format!("Instagram a répondu par une erreur ({status})."))),
    }
}

const INATTENDU: &str = "Réponse d'Instagram inattendue : son site a peut-être changé.";

/// Instagram donne le même champ tantôt en nombre, tantôt en texte.
fn texte(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn chiffres(s: &str) -> bool {
    !s.is_empty() && s.len() < 64 && s.bytes().all(|b| b.is_ascii_digit())
}

fn micros(i: &Value) -> i64 {
    texte(&i["timestamp"]).parse().unwrap_or(0)
}

/// Dates en microsecondes.
fn date(v: &Value) -> i64 {
    texte(v).parse::<i64>().unwrap_or(0) / 1000
}

struct Api {
    http: reqwest::Client,
    site: String,
    acces: Acces,
    jetons: Jetons,
    /// Identifiant de cet « onglet », tiré au hasard comme le fait le site.
    appareil: String,
}

impl Api {
    /// Ouvre la session comme le ferait un navigateur, et rend la boîte de réception.
    async fn ouvrir(site: &str, acces: &Acces) -> Result<(Self, Value), Panne> {
        let http = lazarus_core::net::client_builder()
            .user_agent(&acces.agent)
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| Panne::Passagere(e.to_string()))?;
        let jetons = Self::page(&http, site, acces).await?;
        let appareil = uuid();
        let mut api = Self { http, site: site.into(), acces: acces.clone(), jetons, appareil };
        let b = api.boite().await?;
        Ok((api, b))
    }

    /// Page de la messagerie : elle porte les jetons que toute requête doit présenter. L'ouvrir ne marque rien comme lu.
    async fn page(http: &reqwest::Client, site: &str, acces: &Acces) -> Result<Jetons, Panne> {
        let r = http
            .get(format!("{site}/direct/inbox/"))
            .header(header::COOKIE, Self::cookies(acces)?)
            .header(header::ACCEPT, "text/html,application/xhtml+xml")
            .header("sec-fetch-dest", "document")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-site", "none");
        let (status, lieu, b) = Self::lire(r).await?;
        if status != 200 {
            return juger(status, &lieu, &b).and(Err(Panne::Passagere(INATTENDU.into())));
        }
        Jetons::lire(&String::from_utf8_lossy(&b)).ok_or_else(|| Panne::Passagere(INATTENDU.into()))
    }

    fn cookies(acces: &Acces) -> Result<header::HeaderValue, Panne> {
        let mut c = header::HeaderValue::from_str(&acces.entete()).map_err(|_| Panne::Passagere("Cookie invalide.".into()))?;
        c.set_sensitive(true);
        Ok(c)
    }

    /// Code, adresse de redirection et corps.
    async fn lire(r: reqwest::RequestBuilder) -> Result<(u16, String, Vec<u8>), Panne> {
        // Sans l'erreur d'origine : elle contient l'adresse.
        let coupe = |_: reqwest::Error| Panne::Passagere("Instagram injoignable.".into());
        let mut r = r.send().await.map_err(coupe)?;
        let lieu = r.headers().get(header::LOCATION).and_then(|l| l.to_str().ok()).unwrap_or_default().to_string();
        let mut b = vec![];
        while let Some(c) = r.chunk().await.map_err(coupe)? {
            if b.len() + c.len() > MAX_REPONSE {
                return Err(Panne::Passagere("Réponse d'Instagram trop grosse.".into()));
            }
            b.extend_from_slice(&c);
        }
        Ok((r.status().as_u16(), lieu, b))
    }

    /// Rend le champ attendu de la réponse. Des jetons périmés sont renouvelés une fois.
    /// Une seule requête refusée ne prouve pas que la session est fermée : la page de la messagerie tranche,
    /// sans quoi le cookie serait effacé à tort et le compte à relier.
    async fn appel(&mut self, o: &Operation, variables: &Value) -> Result<Value, Panne> {
        let mut r = self.essai(o, variables).await;
        if r == Err(Panne::Jetons) {
            self.jetons = Self::page(&self.http, &self.site, &self.acces).await?;
            r = self.essai(o, variables).await;
        }
        self.confirmer(o.nom, r).await
    }

    async fn confirmer<T>(&mut self, quoi: &str, r: Result<T, Panne>) -> Result<T, Panne> {
        match r {
            Err(Panne::Arret { raison, efface: true }) => match Self::page(&self.http, &self.site, &self.acces).await {
                Ok(j) if !j.nom.is_empty() => {
                    log::warn!("instagram : {quoi} refusée, session toujours ouverte");
                    self.jetons = j;
                    Err(Panne::Passagere("Instagram a refusé une demande, sans fermer la session.".into()))
                }
                Err(Panne::Passagere(t)) if t != INATTENDU => Err(Panne::Passagere(t)),
                Err(p @ Panne::Arret { .. }) => Err(p),
                _ => Err(Panne::Arret { raison, efface: true }),
            },
            r => r,
        }
    }

    /// Dépose une image ou une vidéo, comme le site avant de l'envoyer, et rend son numéro. Personne ne la voit encore.
    /// `onde` : courbe d'un message vocal, telle que le site l'attend.
    async fn deposer(&mut self, octets: Vec<u8>, genre: Genre, onde: &str) -> Result<String, Panne> {
        let mut r = self.depot(&octets, genre, onde).await;
        if r == Err(Panne::Jetons) {
            self.jetons = Self::page(&self.http, &self.site, &self.acces).await?;
            r = self.depot(&octets, genre, onde).await;
        }
        self.confirmer("dépôt de fichier", r).await
    }

    async fn depot(&self, octets: &[u8], genre: Genre, onde: &str) -> Result<String, Panne> {
        let (ou, nom, mime) = match genre {
            Genre::Audio => ("messenger_audio", "audio.wav", "audio/wav"),
            Genre::Video => ("messenger_video", "video.mp4", "video/mp4"),
            Genre::Gif => ("messenger_gif", "image.gif", "image/gif"),
            _ if octets.starts_with(b"\x89PNG") => ("messenger_image", "image.png", "image/png"),
            _ => ("messenger_image", "image.jpg", "image/jpeg"),
        };
        let hote = if self.site == SITE { DEPOT } else { &self.site };
        let mut u = Url::parse(&format!("{hote}/{ou}/{}", uuid())).map_err(|_| Panne::Passagere(INATTENDU.into()))?;
        u.query_pairs_mut().extend_pairs(self.jetons.base());
        let (sorte, valeur) = match genre {
            Genre::Audio => ("audio_type", "fb_voice_message"),
            Genre::Video => ("video_type", "FILE_ATTACHMENT"),
            _ => ("image_type", "FILE_ATTACHMENT"),
        };
        let mut r = self
            .http
            .post(u)
            .timeout(Duration::from_secs(if matches!(genre, Genre::Video | Genre::Audio) { 900 } else { 120 }))
            .header(header::COOKIE, Self::cookies(&self.acces)?)
            .header(header::ORIGIN, SITE)
            .header(header::REFERER, format!("{SITE}/"))
            .header("x-entity-name", nom)
            .header("x-entity-type", mime)
            .header("x-entity-length", octets.len())
            .header("offset", "0")
            .header("ig-u-ds-user-id", self.acces.compte())
            .header(sorte, valeur)
            .header("sec-fetch-dest", "empty")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-site", "same-site")
            .body(octets.to_vec());
        if !onde.is_empty() {
            r = r.header("waveform_data", onde);
        }
        let (status, lieu, b) = Self::lire(r).await?;
        let v = juger(status, &lieu, &b)?;
        let id = [&v["media_id_str"], &v["media_id"]].map(texte).into_iter().find(|i| chiffres(i));
        id.ok_or_else(|| Panne::Passagere(INATTENDU.into()))
    }

    async fn essai(&self, o: &Operation, variables: &Value) -> Result<Value, Panne> {
        let r = self
            .http
            .post(format!("{}/api/graphql", self.site))
            .header(header::COOKIE, Self::cookies(&self.acces)?)
            .header(header::ORIGIN, SITE)
            .header(header::REFERER, format!("{SITE}/direct/inbox/"))
            .header("x-ig-app-id", APP)
            .header("x-csrftoken", self.acces.jeton())
            .header("x-fb-lsd", self.jetons.lsd())
            .header("x-fb-friendly-name", o.nom)
            .header("sec-fetch-dest", "empty")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-site", "same-origin")
            .form(&self.jetons.forme(o, variables));
        let (status, lieu, b) = Self::lire(r).await?;
        let mut v = juger(status, &lieu, &b)?;
        match v["data"][o.champ].take() {
            Value::Null => {
                log::warn!("instagram : {} sans réponse", o.nom);
                Err(Panne::Passagere(INATTENDU.into()))
            }
            x => Ok(x),
        }
    }

    /// Adresse de la vidéo d'une publication, avec les droits du compte.
    async fn publication(&mut self, code: &str) -> Result<Option<String>, Panne> {
        let v = self.appel(&graphql::PUBLICATION, &graphql::publication(code)).await?;
        let m = &v["items"][0];
        let l = m["carousel_media"].as_array().into_iter().flatten();
        Ok([m].into_iter().chain(l).find_map(|m| web::video(&m["video_versions"])))
    }

    async fn boite(&mut self) -> Result<Value, Panne> {
        let v = graphql::boite(&self.appareil);
        Ok(graphql::lire_boite(&self.appel(&graphql::BOITE, &v).await?))
    }

    /// Une page de conversation, sans la marquer comme lue ; `curseur` vide : la plus récente.
    async fn fil(&mut self, conv: &str, curseur: &str) -> Result<Value, Panne> {
        let v = if curseur.is_empty() {
            self.appel(&graphql::FIL, &graphql::fil(conv)).await?
        } else {
            self.appel(&graphql::SUITE, &graphql::suite(conv, curseur)).await?
        };
        Ok(graphql::lire_fil(&v["as_ig_direct_thread"]))
    }
}

const COLLER: &str = "Autre moyen, dans un navigateur connecté à instagram.com : touche F12, onglet Application ou Stockage, \
                      Cookies, puis copiez la valeur de « sessionid ». Elle donne accès au compte : ne la donnez à personne.";

impl Instagram {
    /// Première connexion : recommence tant qu'Instagram refuse, en disant pourquoi.
    async fn entrer(&self, ordres: &mut Ordres, e: &Emetteur) -> Result<Result<(Api, Value), Fin>, String> {
        let mut souci = String::new();
        loop {
            #[cfg(not(target_os = "android"))]
            let programme = navigateur::trouver();
            #[cfg(target_os = "android")]
            let programme: Option<PathBuf> = None;
            let d = Demande {
                titre: "Connexion à Instagram".into(),
                aide: COLLER.into(),
                secret: true,
                navigateur: programme.is_some(),
                souci,
            };
            let acces = match (questionner(ordres, e, d).await, programme) {
                (None, _) => return Ok(Err(Fin::Deconnecte)),
                (Some(Reponse::Texte(t)), _) => {
                    Acces::lire(&t).ok_or("Ce n'est pas un cookie « sessionid ». Il commence par des chiffres, suivis de %3A.".to_string())
                }
                #[cfg(not(target_os = "android"))]
                (Some(Reponse::Navigateur), Some(p)) => match self.par_navigateur(&p, ordres, e).await {
                    Ok(None) => return Ok(Err(Fin::Deconnecte)),
                    Ok(Some(a)) => Ok(a),
                    Err(t) => Err(t),
                },
                (Some(Reponse::Navigateur), _) => Err("Aucun navigateur compatible n'est installé.".into()),
            };
            souci = match acces {
                Err(t) => t,
                Ok(a) => match Api::ouvrir(&self.site, &a).await {
                    Ok(x) => return Ok(Ok(x)),
                    Err(Panne::Arret { raison, efface: false }) => return Ok(Err(Fin::Arret { raison, efface: false })),
                    Err(Panne::Arret { .. }) => "Instagram ne reconnaît pas cette session : cookie incomplet, expiré ou déjà fermé.".into(),
                    Err(Panne::Passagere(t)) => format!("La connexion a échoué. {t}"),
                    Err(Panne::Jetons) => format!("La connexion a échoué. {REFUS_JETONS}"),
                },
            };
        }
    }

    /// `None` : l'utilisateur renonce.
    #[cfg(not(target_os = "android"))]
    async fn par_navigateur(&self, programme: &Path, ordres: &mut Ordres, e: &Emetteur) -> Result<Option<Acces>, String> {
        const SITES: [&str; 3] = ["instagram.com", ".instagram.com", "www.instagram.com"];
        let page = "https://www.instagram.com/accounts/login/";
        let aide = "Connectez-vous dans la fenêtre qui vient de s'ouvrir, sur le site d'Instagram. Lazarus prendra la suite \
                    en une minute au plus. Pour aller plus vite, fermez cette fenêtre une fois connecté.";
        let profil = self.fichier.with_file_name("instagram-navigateur");
        navigateur::se_connecter((programme, profil, page), aide, ordres, e, |f| Acces::new(f.cookies(&SITES).ok()?, f.agent())).await
    }
}

impl Session for Instagram {
    fn enregistree(&self) -> bool {
        self.fichier.exists()
    }

    fn effacer(&self) {
        // Pas de déconnexion côté Instagram : elle fermerait aussi la session du navigateur, qui partage ce cookie.
        let _ = std::fs::remove_file(&self.fichier);
        let _ = std::fs::remove_file(self.photos());
    }

    async fn vivre(self: Arc<Self>, mut ordres: Ordres, e: Emetteur) -> Result<Fin, String> {
        let connu = std::fs::read(&self.fichier).ok().and_then(|b| Acces::relire(&b));
        let (api, boite) = match connu {
            Some(a) => match Api::ouvrir(&self.site, &a).await {
                Ok(x) => x,
                Err(p) => return p.into(),
            },
            None => match self.entrer(&mut ordres, &e).await? {
                Ok(x) => x,
                Err(fin) => return Ok(fin),
            },
        };
        let b = serde_json::to_vec(&api.acces).map_err(|x| x.to_string())?;
        ecrire_prive(&self.fichier, &b).map_err(|x| x.to_string())?;
        let mut v = Vie::new(api, e, self.rythme, Telechargeur::new(self.permis)?, Toile::new(&self.site)?, self.photos());
        v.appliquer(&boite, true);
        let nom = v.api.jetons.nom.clone();
        v.e.etat(EtatConnexion::Connecte { compte: if nom.is_empty() { "Instagram".into() } else { nom } });
        let fin = v.boucle(&mut ordres).await;
        // Sans réponse, l'interface attendrait ces images pour toujours. Les tâches s'arrêtent avec `v`.
        for (conv, id) in v.en_cours.drain() {
            v.e.emettre(Evenement::MediaEchec { conv, id });
        }
        fin
    }
}

/// À qui revient un téléchargement terminé.
/// Le site envoie du WAV, avec dix points par seconde pour dessiner la courbe.
fn vocal(o: &[u8]) -> Option<(Vec<u8>, String)> {
    const POINTS: usize = 10;
    // Au-delà, les en-têtes de la requête seraient trop longs : la courbe est alors plus grossière.
    const MAX_POINTS: usize = 600;
    let s = lazarus_vocal::lire(o).ok()?;
    let secondes = s.millisecondes() as f64 / 1000.0;
    let n = ((secondes * POINTS as f64) as usize).clamp(1, MAX_POINTS);
    let l: Vec<f64> = s.onde(n).into_iter().map(|x| (f64::from(x) * 100.0).round() / 100.0).collect();
    let taux = (n as f64 / secondes.max(0.1)).round().max(1.0);
    Some((s.wav(), serde_json::json!({"amplitudes": l, "sampling_freq": taux as u32}).to_string()))
}

enum Pour {
    /// `film` : la vidéo, et non l'image.
    Message {
        conv: String,
        id: String,
        reference: String,
        relu: bool,
        film: bool,
    },
    Avatar {
        conv: String,
        image: String,
    },
}

/// Message vu pendant cette session, tel qu'Instagram le montrait la dernière fois.
struct Connu {
    /// En microsecondes, comme Instagram.
    quand: i64,
    texte: String,
    /// `None` : vu seulement dans la boîte de réception, qui ne les donne pas.
    reactions: Option<Vec<(String, u32, bool)>>,
    modifs: u64,
}

/// Adresses neuves d'une conversation relue.
struct Relue {
    quand: Instant,
    adresses: HashMap<String, String>,
    /// Curseur de la page suivante, vide pour la première ; `None` : il n'y en a plus.
    suite: Option<String>,
    pages: u8,
}

struct Vie {
    api: Api,
    e: Emetteur,
    rythme: Duration,
    vus: HashSet<String>,
    /// Conversations non lues d'après Instagram.
    non_lus: HashSet<String>,
    /// Dernier message reçu de chaque conversation, pour l'accusé de lecture.
    derniers: HashMap<String, String>,
    /// Envois partis sans que la réponse donne leur identifiant : contexte → identifiant local.
    partis: HashMap<String, String>,
    tel: Telechargeur,
    toile: Toile,
    taches: JoinSet<(Pour, Result<Vec<u8>, Rate>)>,
    /// Peu de téléchargements à la fois ; les photos de profil passent une par une.
    places: Arc<Semaphore>,
    place_avatar: Arc<Semaphore>,
    /// Images de messages demandées et pas encore rendues.
    en_cours: HashSet<(String, String)>,
    relues: HashMap<String, Relue>,
    /// Photo de profil actuelle d'après Instagram ; `None` : il n'y en a pas.
    photos: HashMap<String, Option<String>>,
    /// Image rangée pour chaque conversation, gardée d'une session à l'autre.
    rangees: HashMap<String, String>,
    fichier_rangees: PathBuf,
    /// Dernière image essayée : un échec n'est pas retenté à chaque relève.
    essayees: HashMap<String, String>,
    /// Photos demandées avant que la conversation soit connue.
    voulues: HashSet<String>,
    /// Conversation → message → dernier état vu : seuls les changements sont annoncés.
    connus: HashMap<String, HashMap<String, Connu>>,
    /// Messages retirés : une réponse en retard ne doit pas les faire revenir.
    retires: HashSet<String>,
    /// Doutes déjà levés, pour ne pas relire la conversation sans fin.
    verifies: HashSet<String>,
    /// Conversations dont la boîte de réception ne dit pas tout (image, réaction, message absent ou modifié) : à relire.
    /// Vrai : ce qu'on y trouvera date d'avant la connexion.
    douteuses: HashMap<String, bool>,
    /// Relectures ratées de chaque conversation : au bout de quelques-unes, on n'insiste plus.
    ratees: HashMap<String, u8>,
    /// Participants déjà annoncés, par conversation.
    presents: HashMap<String, Vec<Participant>>,
    /// Combien de photos et de vidéos suivent la première, par message.
    pieces: HashMap<String, usize>,
    /// Second identifiant des conversations, que demande l'accusé de lecture.
    igids: HashMap<String, String>,
    /// Date du plus récent message à la connexion : rien d'antérieur n'est une nouveauté.
    depart: i64,
}

impl Vie {
    fn new(api: Api, e: Emetteur, rythme: Duration, tel: Telechargeur, toile: Toile, fichier_rangees: PathBuf) -> Self {
        let rangees = std::fs::read(&fichier_rangees).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self {
            api,
            e,
            rythme,
            vus: HashSet::new(),
            non_lus: HashSet::new(),
            derniers: HashMap::new(),
            partis: HashMap::new(),
            tel,
            toile,
            taches: JoinSet::new(),
            places: Arc::new(Semaphore::new(3)),
            place_avatar: Arc::new(Semaphore::new(1)),
            en_cours: HashSet::new(),
            relues: HashMap::new(),
            photos: HashMap::new(),
            rangees,
            fichier_rangees,
            essayees: HashMap::new(),
            voulues: HashSet::new(),
            connus: HashMap::new(),
            retires: HashSet::new(),
            verifies: HashSet::new(),
            douteuses: HashMap::new(),
            ratees: HashMap::new(),
            presents: HashMap::new(),
            pieces: HashMap::new(),
            igids: HashMap::new(),
            depart: 0,
        }
    }

    /// ± 30 %, pour ne pas relever tous les comptes au même instant.
    fn prochaine(&self) -> Instant {
        Instant::now() + self.rythme.mul_f32(0.7 + f32::from(hasard::<1>()[0]) / 425.0)
    }

    async fn boucle(&mut self, ordres: &mut Ordres) -> Result<Fin, String> {
        let mut prochaine = self.prochaine();
        let mut relecture = Instant::now();
        let mut ratees = 0;
        loop {
            let r = tokio::select! {
                // Une conversation à la fois, sans rafale : 5 s en temps normal.
                _ = tokio::time::sleep_until(relecture), if !self.douteuses.is_empty() => {
                    let r = self.verifier().await;
                    relecture = Instant::now() + if r.is_ok() { self.rythme / 9 } else { self.rythme };
                    r
                }
                _ = tokio::time::sleep_until(prochaine) => {
                    prochaine = self.prochaine();
                    match self.api.boite().await {
                        Ok(b) => { ratees = 0; self.appliquer(&b, false); Ok(()) }
                        Err(Panne::Passagere(t)) => {
                            ratees += 1;
                            if ratees >= MAX_RATEES {
                                return Err(t);
                            }
                            Err(Panne::Passagere(t))
                        }
                        Err(p) => Err(p),
                    }
                }
                Some(t) = self.taches.join_next(), if !self.taches.is_empty() => match t {
                    Ok((pour, res)) => self.telecharge(pour, res).await,
                    Err(_) => Ok(()),
                },
                c = ordres.recv() => match c {
                    None => return Err("appli fermée".into()),
                    Some(Commande::Deconnecter) => return Ok(Fin::Deconnecte),
                    Some(Commande::Envoyer { conv, local, media: Some(m), .. }) => self.envoyer_image(conv, local, m).await,
                    Some(Commande::Envoyer { conv, texte, local, media: None }) => self.envoyer(conv, texte, local).await,
                    Some(Commande::ChargerMedia { conv, id, media }) => {
                        if self.en_cours.insert((conv.clone(), id.clone())) {
                            // Un vocal n'a pas d'image fixe : c'est lui que l'on veut.
                            let film = media.genre == Genre::Audio;
                            self.telecharger(Pour::Message { conv, id, reference: media.reference.clone(), relu: false, film }, media.reference);
                        }
                        Ok(())
                    }
                    Some(Commande::ChargerFilm { conv, id, media }) => {
                        if self.en_cours.insert((conv.clone(), id.clone())) {
                            self.telecharger(Pour::Message { conv, id, reference: media.reference.clone(), relu: false, film: true }, media.reference);
                        }
                        Ok(())
                    }
                    Some(Commande::ChargerAvatar { conv }) => { self.charger_avatar(conv); Ok(()) }
                    Some(Commande::MarquerLu { conv }) => self.marquer_lu(&conv).await,
                    Some(Commande::ChargerHistorique { conv }) if chiffres(&conv) => {
                        self.lire_fil(&conv, true).await
                    }
                    Some(Commande::Supprimer { .. }) => {
                        // Le site ne charge cette requête qu'au moment de s'en servir : son numéro n'est pas connu.
                        self.e.emettre(Evenement::Avis("Lazarus ne sait plus supprimer un message sur Instagram. Rien n'a changé.".into()));
                        Ok(())
                    }
                    Some(Commande::Reagir { conv, id, emoji }) => self.reagir(conv, id, emoji).await,
                    Some(Commande::Modifier { .. }) => {
                        self.e.emettre(Evenement::Avis("Lazarus ne sait pas encore modifier un message Instagram. Rien n'a changé.".into()));
                        Ok(())
                    }
                    Some(_) => Ok(()),
                }
            };
            match r {
                Ok(()) => {}
                // Une demande ratée ne coupe pas la session : seules des relèves ratées de suite disent qu'on est hors ligne.
                Err(Panne::Passagere(t)) => log::warn!("instagram : {t}"),
                Err(p) => return p.into(),
            }
        }
    }

    async fn lire_fil(&mut self, conv: &str, histoire: bool) -> Result<(), Panne> {
        self.douteuses.remove(conv);
        let f = self.api.fil(conv, "").await?;
        self.fil(&f, &texte(&f["viewer_id"]), histoire, true);
        Ok(())
    }

    /// Relit une conversation dont la boîte de réception ne dit pas tout.
    async fn verifier(&mut self) -> Result<(), Panne> {
        let Some((conv, histoire)) = self.douteuses.iter().next().map(|(c, h)| (c.clone(), *h)) else { return Ok(()) };
        let r = self.lire_fil(&conv, histoire).await;
        if r.is_ok() {
            self.ratees.remove(&conv);
        } else {
            let n = self.ratees.entry(conv.clone()).or_default();
            *n += 1;
            if *n < MAX_RATEES {
                self.douteuses.insert(conv, histoire);
            }
        }
        r
    }

    fn retirer(&mut self, conv: &str, id: String) {
        if let Some(l) = self.connus.get_mut(conv) {
            l.remove(&id);
        }
        self.retires.insert(id.clone());
        for n in 1..=self.pieces.remove(&id).unwrap_or(0) {
            self.e.emettre(Evenement::Supprime { conv: Some(conv.into()), id: contenu::id_piece(&id, n) });
        }
        self.e.emettre(Evenement::Supprime { conv: Some(conv.into()), id });
    }

    /// L'interface a déjà affiché la réaction : en cas d'échec, on remet ce qu'Instagram montre.
    async fn reagir(&mut self, conv: String, mut id: String, emoji: String) -> Result<(), Panne> {
        // Instagram ne connaît que le message entier : la réaction va sur sa première image.
        let entier = contenu::id_message(&id).to_string();
        if entier != id {
            let pose = |id: String, emoji: String| Evenement::Reaction { conv: conv.clone(), id, auteur: String::new(), emoji };
            self.e.emettre(pose(id, String::new()));
            self.e.emettre(pose(entier.clone(), emoji.clone()));
            id = entier;
        }
        let connues = self.connus.get(&conv).and_then(|l| l.get(&id)).and_then(|c| c.reactions.clone());
        let mienne = connues.iter().flatten().find(|r| r.2).map(|r| r.0.clone());
        let r = if !chiffres(&conv) || id.starts_with("local:") {
            Err(Panne::Passagere("Ce message n'a pas encore d'identifiant chez Instagram.".into()))
        } else if emoji.is_empty() {
            // Retirer demande de nommer l'emoji posé.
            match &mienne {
                Some(m) => self.api.appel(&graphql::REACTION, &graphql::reaction(&conv, &id, m, true)).await,
                None => Err(Panne::Passagere("Rouvrez la conversation, puis réessayez.".into())),
            }
        } else {
            self.api.appel(&graphql::REACTION, &graphql::reaction(&conv, &id, &emoji, false)).await
        };
        let r = match r {
            Ok(v) if v["success"] == true => Ok(()),
            Ok(_) => Err(Panne::Passagere("Instagram l'a refusée.".into())),
            Err(p) => Err(p),
        };
        let Err(p) = r else {
            // Une personne n'a qu'une réaction par message : la nouvelle remplace la mienne.
            if let Some(l) = self.connus.get_mut(&conv).and_then(|l| l.get_mut(&id)).and_then(|c| c.reactions.as_mut()) {
                if let Some(x) = l.iter_mut().find(|x| x.2) {
                    (x.1, x.2) = (x.1.saturating_sub(1), false);
                }
                l.retain(|x| x.1 > 0);
                match l.iter_mut().find(|x| x.0 == emoji) {
                    _ if emoji.is_empty() => {}
                    Some(x) => (x.1, x.2) = (x.1 + 1, true),
                    None => l.push((emoji, 1, true)),
                }
            }
            return Ok(());
        };
        if let Panne::Passagere(t) = &p {
            self.e.emettre(Evenement::Avis(format!("Réaction non envoyée. {t}")));
        }
        self.e.emettre(Evenement::Reaction { conv: conv.clone(), id: id.clone(), auteur: String::new(), emoji: String::new() });
        if let Some(liste) = connues {
            self.e.emettre(Evenement::Reactions { conv, id, liste });
        }
        Err(p)
    }

    /// Réactions et modifications : n'annonce que ce qui a changé depuis la dernière fois.
    /// La boîte de réception ne les donne pas : elle ne peut que faire remarquer un texte différent.
    fn suivre(&mut self, conv: &str, id: String, i: &Value, moi: &str, histoire: bool, page: bool) {
        let Some((texte_recu, _)) = contenu(i) else { return };
        let modifs = texte(&i["edit_count"]).parse().unwrap_or(0);
        let connu = self.connus.entry(conv.into()).or_default().entry(id.clone());
        if !page {
            match connu {
                Entry::Vacant(v) => drop(v.insert(Connu { quand: micros(i), texte: texte_recu, reactions: None, modifs })),
                Entry::Occupied(o) if o.get().texte != texte_recu && self.verifies.insert(format!("{id} {texte_recu}")) => {
                    self.douteuses.entry(conv.into()).or_insert(histoire);
                }
                Entry::Occupied(_) => {}
            }
            return;
        }
        let neuf = Connu { quand: micros(i), texte: texte_recu.clone(), reactions: Some(reactions(i, moi)), modifs };
        let (avant, deja) = match connu {
            Entry::Occupied(mut o) => (Some(o.insert(neuf)), o.into_mut()),
            Entry::Vacant(v) => (None, v.insert(neuf)),
        };
        // Première fois dans cette session : la base a pu garder un état ancien, même s'il n'y a plus de réaction.
        if avant.as_ref().is_none_or(|a| a.reactions != deja.reactions) {
            let liste = deja.reactions.clone().unwrap_or_default();
            self.e.emettre(Evenement::Reactions { conv: conv.into(), id: id.clone(), liste });
        }
        if modifs > avant.map_or(0, |a| a.modifs) && i["item_type"] == "text" {
            self.e.emettre(Evenement::Modifie { conv: conv.into(), id, texte: texte_recu });
        }
    }

    /// Un message connu qui manque *entre* deux messages présents a été retiré. Au bord d'une page, on ne peut rien dire.
    /// `page` : conversation relue pour de bon. La boîte de réception, elle, ne fait naître qu'un doute.
    fn absences(&mut self, conv: &str, items: &[&Value], page: bool) {
        let dates: Vec<i64> = items.iter().map(|i| micros(i)).collect();
        let presents: HashSet<String> = items.iter().map(|i| texte(&i["item_id"])).collect();
        let (Some(&recent), Some(&ancien)) = (dates.first(), dates.last()) else { return };
        // Page en désordre ou incomplète : aucune conclusion.
        if ancien <= 0 || presents.contains("") || !dates.is_sorted_by(|a, b| a >= b) {
            return;
        }
        let manque = |(id, c): (&String, &Connu)| (ancien < c.quand && c.quand < recent && !presents.contains(id)).then(|| id.clone());
        let absents: Vec<String> = self.connus.get(conv).into_iter().flatten().filter_map(manque).collect();
        for id in absents {
            if page {
                self.retirer(conv, id);
            // Marque à part : une image a déjà été vérifiée une fois, à son arrivée.
            } else if self.verifies.insert(format!("{id} absent")) {
                self.douteuses.entry(conv.into()).or_insert(false);
            }
        }
    }

    /// `reference` : adresse d'une image, ou référence d'un média.
    fn telecharger(&mut self, pour: Pour, reference: String) {
        let (film, toile) = (matches!(pour, Pour::Message { film: true, .. }), self.toile.clone());
        let (tel, avatar) = (self.tel.clone(), matches!(pour, Pour::Avatar { .. }));
        let places = if avatar { self.place_avatar.clone() } else { self.places.clone() };
        self.taches.spawn(async move {
            let _place = places.acquire_owned().await;
            let res = match contenu::film(&reference).filter(|_| film) {
                None if !film => tel.lire(contenu::fixe(&reference)).await,
                Some(Film::Adresse(a)) => tel.film(&a).await,
                // Sans le compte d'abord : la page d'une publication publique suffit.
                Some(Film::Publication(c)) => match toile.publication(&c).await {
                    Some(a) => tel.film(&a).await,
                    None => Err(Rate::Expiree),
                },
                // Message enregistré avant que Lazarus sache lire les vidéos : le relire dira où elle est.
                None => Err(Rate::Expiree),
            };
            if avatar {
                // Place gardée un instant : une longue liste ne part pas en rafale.
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            (pour, res)
        });
    }

    async fn telecharge(&mut self, pour: Pour, res: Result<Vec<u8>, Rate>) -> Result<(), Panne> {
        match (pour, res) {
            (Pour::Message { conv, id, .. }, Ok(b)) => {
                self.en_cours.remove(&(conv.clone(), id.clone()));
                self.e.media_pret(conv, id, &b);
            }
            (Pour::Message { conv, id, reference, relu: false, film }, Err(Rate::Expiree)) => match self.relire(&conv, &id).await {
                // Publication privée : seule la session y a accès.
                Ok(Some(n))
                    if film
                        && n == reference
                        && let Some(Film::Publication(c)) = contenu::film(&n) =>
                {
                    match self.api.publication(&c).await {
                        Ok(Some(a)) => {
                            let n = format!("{}\n{a}", contenu::fixe(&n));
                            self.telecharger(Pour::Message { conv, id, reference: n.clone(), relu: true, film }, n);
                        }
                        r => {
                            self.media_echec(conv, id);
                            r?;
                        }
                    }
                }
                Ok(Some(n)) if n != reference => {
                    // Par sa page publique d'abord, là encore.
                    let relu = !matches!(contenu::film(&n), Some(Film::Publication(_)) if film);
                    self.telecharger(Pour::Message { conv, id, reference: n.clone(), relu, film }, n);
                }
                r => {
                    self.media_echec(conv, id);
                    r?;
                }
            },
            (Pour::Message { conv, id, .. }, Err(_)) => self.media_echec(conv, id),
            (Pour::Avatar { conv, image }, Ok(b)) => {
                self.e.avatar(conv.clone(), &b);
                self.rangees.insert(conv, image);
                self.garder_rangees();
            }
            // Un échec n'efface pas une photo déjà rangée.
            (Pour::Avatar { conv, .. }, Err(_)) if self.rangees.contains_key(&conv) => {}
            (Pour::Avatar { conv, .. }, Err(_)) => self.e.emettre(Evenement::Avatar { conv, fichier: None }),
        }
        Ok(())
    }

    fn media_echec(&mut self, conv: String, id: String) {
        self.en_cours.remove(&(conv.clone(), id.clone()));
        self.e.emettre(Evenement::MediaEchec { conv, id });
    }

    /// Adresse neuve d'une image, en relisant la conversation page par page, sans la marquer comme lue.
    async fn relire(&mut self, conv: &str, id: &str) -> Result<Option<String>, Panne> {
        if !chiffres(conv) {
            return Ok(None);
        }
        if self.relues.get(conv).is_none_or(|r| r.quand.elapsed() > FRAICHEUR) {
            let neuve = Relue { quand: Instant::now(), adresses: HashMap::new(), suite: Some(String::new()), pages: 0 };
            self.relues.insert(conv.into(), neuve);
        }
        let Some(r) = self.relues.get_mut(conv) else { return Ok(None) };
        loop {
            if let Some(a) = r.adresses.get(id) {
                return Ok(Some(a.clone()));
            }
            let Some(c) = r.suite.take().filter(|_| r.pages < MAX_PAGES) else { return Ok(None) };
            let f = match self.api.fil(conv, &c).await {
                Ok(f) => f,
                Err(p) => {
                    // Page à reprendre au prochain essai.
                    r.suite = Some(c);
                    return Err(p);
                }
            };
            for i in f["items"].as_array().into_iter().flatten() {
                if let Some((_, Some(m))) = contenu(i) {
                    r.adresses.insert(texte(&i["item_id"]), m.reference);
                }
                for (n, (_, m)) in contenu::suite(i).into_iter().enumerate() {
                    if let Some(m) = m {
                        r.adresses.insert(contenu::id_piece(&texte(&i["item_id"]), n + 1), m.reference);
                    }
                }
            }
            r.suite = Some(texte(&f["oldest_cursor"])).filter(|c| f["has_older"] == true && !c.is_empty() && c.len() < 500);
            r.pages += 1;
        }
    }

    fn charger_avatar(&mut self, conv: String) {
        match self.photos.get(&conv).cloned() {
            None => drop(self.voulues.insert(conv)),
            Some(None) => {
                if self.rangees.remove(&conv).is_some() {
                    self.garder_rangees();
                }
                self.e.emettre(Evenement::Avatar { conv, fichier: None });
            }
            Some(Some(adresse)) => {
                let image = identifiant(&adresse).unwrap_or_default();
                self.essayees.insert(conv.clone(), image.clone());
                self.telecharger(Pour::Avatar { conv, image }, adresse);
            }
        }
    }

    /// Photo de profil vue dans le fil : ne la télécharge que si on l'attend, ou si l'image rangée a changé.
    fn voir_photo(&mut self, conv: &str, adresse: Option<String>) {
        // Champ absent, et non photo retirée : ne rien effacer.
        if adresse.as_deref() == Some("") && self.rangees.contains_key(conv) {
            return;
        }
        let image = adresse.as_deref().and_then(identifiant);
        let rangee = self.rangees.get(conv);
        let change = rangee.is_some() && rangee != image.as_ref() && (image.is_none() || self.essayees.get(conv) != image.as_ref());
        self.photos.insert(conv.into(), adresse.filter(|_| image.is_some()));
        if self.voulues.remove(conv) || change {
            self.charger_avatar(conv.into());
        }
    }

    fn garder_rangees(&self) {
        let r = serde_json::to_vec(&self.rangees).map_err(std::io::Error::other).and_then(|b| ecrire_prive(&self.fichier_rangees, &b));
        if let Err(e) = r {
            log::warn!("instagram : photos de profil : {e}");
        }
    }

    /// Le site dépose d'abord l'image, puis l'envoie par son numéro. Il n'y a pas de légende : `Hub` l'envoie à part.
    async fn envoyer_image(&mut self, conv: String, local: String, m: Media) -> Result<(), Panne> {
        let mut octets = m.fichier.as_deref().and_then(|f| self.e.medias().lire(f).ok());
        let mut onde = String::new();
        if m.genre == Genre::Audio {
            let o = octets.take().unwrap_or_default();
            if let Some((o, c)) = tokio::task::spawn_blocking(move || vocal(&o)).await.ok().flatten() {
                (octets, onde) = (Some(o), c);
            }
        }
        // Une animation WebP passerait pour une vidéo.
        let convient = |o: &Vec<u8>| match m.genre {
            Genre::Gif => o.starts_with(b"GIF8"),
            Genre::Video => o.get(4..8) == Some(b"ftyp"),
            _ => true,
        };
        let Some(octets) = octets.filter(convient) else {
            echec(&self.e, conv, local);
            self.e.emettre(Evenement::Avis(
                "Fichier non envoyé : Instagram n'accepte que les photos, les vidéos MP4, les vrais GIF et les messages vocaux.".into(),
            ));
            return Ok(());
        };
        if !chiffres(&conv) {
            echec(&self.e, conv, local);
            return Ok(());
        }
        let contexte = contexte();
        let r = match self.api.deposer(octets, m.genre, &onde).await {
            Ok(fichier) => self.api.appel(&graphql::IMAGE, &graphql::envoi_image(&conv, &fichier, &contexte)).await,
            Err(p) => Err(p),
        };
        self.conclure(conv, local, contexte, r)
    }

    async fn envoyer(&mut self, conv: String, t: String, local: String) -> Result<(), Panne> {
        if !chiffres(&conv) {
            echec(&self.e, conv, local);
            return Ok(());
        }
        let contexte = contexte();
        let r = self.api.appel(&graphql::ENVOI, &graphql::envoi(&conv, &t, &contexte)).await;
        self.conclure(conv, local, contexte, r)
    }

    /// Annonce le sort d'un envoi.
    fn conclure(&mut self, conv: String, local: String, contexte: String, r: Result<Value, Panne>) -> Result<(), Panne> {
        match r {
            Ok(v) => {
                let id = texte(&v["message_id"]);
                let distant = (!id.is_empty()).then_some(id);
                match &distant {
                    Some(id) => drop(self.vus.insert(id.clone())),
                    None => drop(self.partis.insert(contexte, local.clone())),
                }
                self.e.emettre(Evenement::Accuse { conv, local, distant, etat: Etat::Envoye });
                Ok(())
            }
            Err(p) => {
                echec(&self.e, conv, local);
                if let Panne::Passagere(t) = &p {
                    self.e.emettre(Evenement::Avis(format!("Message non envoyé. {t}")));
                }
                Err(p)
            }
        }
    }

    async fn marquer_lu(&mut self, conv: &str) -> Result<(), Panne> {
        let (Some(id), Some(igid)) = (self.derniers.get(conv), self.igids.get(conv)) else { return Ok(()) };
        if !self.non_lus.remove(conv) {
            return Ok(()); // déjà lu : pas d'appel inutile
        }
        match self.api.appel(&graphql::LU, &graphql::lu(igid, id)).await {
            Err(Panne::Passagere(_)) => Ok(()), // un accusé perdu ne vaut pas une coupure
            r => r.map(drop),
        }
    }

    fn appliquer(&mut self, v: &Value, debut: bool) {
        let fils = v["inbox"]["threads"].as_array().into_iter().flatten();
        if debut {
            self.depart = fils.clone().flat_map(|f| f["items"].as_array().into_iter().flatten()).map(micros).max().unwrap_or(0);
        }
        for f in fils {
            self.fil(f, &texte(&f["viewer_id"]), debut, false);
        }
    }

    /// `histoire` : messages déjà anciens, sans notification. `page` : la conversation elle-même, et non la boîte de réception.
    fn fil(&mut self, f: &Value, moi: &str, histoire: bool, page: bool) {
        let conv = texte(&f["thread_id"]);
        if !chiffres(&conv) {
            return;
        }
        let moi = if moi.is_empty() { self.api.acces.compte().to_string() } else { moi.to_string() };
        let gens: HashMap<String, String> = f["users"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|u| (texte(&u["pk"]), Some(texte(&u["full_name"])).filter(|n| !n.is_empty()).unwrap_or(texte(&u["username"]))))
            .collect();
        if chiffres(&texte(&f["igid"])) {
            self.igids.insert(conv.clone(), texte(&f["igid"]));
        }
        let groupe = f["is_group"] == true;
        let titre = match gens.values().next() {
            Some(n) if !groupe => n.clone(),
            _ => texte(&f["thread_title"]),
        };
        let non_lu = texte(&f["read_state"]).parse::<i64>().unwrap_or(0) > 0;
        let etait = if non_lu { !self.non_lus.insert(conv.clone()) } else { self.non_lus.remove(&conv) };
        let c = Conversation {
            cle: IdConv::new(Reseau::Instagram, &*conv),
            titre,
            groupe,
            non_lus: 0,
            dernier: 0,
            apercu: String::new(),
            avatar: None,
        };
        // Instagram dit « non lu » sans nombre : 1 à la connexion, puis Lazarus compte lui-même.
        let compteur = (histoire && !etait).then_some(u32::from(non_lu));
        self.e.emettre(Evenement::Conversation { conv: c, non_lus: compteur });
        if !histoire && etait && !non_lu {
            self.e.emettre(Evenement::LuAilleurs { conv: conv.clone() });
        }

        let personne = |u: &Value| {
            let (pk, pseudo) = (texte(&u["pk"]), texte(&u["username"]));
            Participant {
                adresse: format!("u/{pk}"),
                nom: gens.get(&pk).cloned().unwrap_or_default(),
                pseudo: if pseudo.is_empty() { pseudo } else { format!("@{pseudo}") },
            }
        };
        let liste: Vec<Participant> = f["users"].as_array().into_iter().flatten().map(personne).collect();
        if !liste.is_empty() && self.presents.get(&conv) != Some(&liste) {
            self.presents.insert(conv.clone(), liste.clone());
            self.e.emettre(Evenement::Participants { conv: conv.clone(), liste });
        }

        // Un groupe a parfois une image ; à deux, c'est la photo de l'autre.
        let photo = match &f["users"][0] {
            _ if groupe => contenu::image(&f["thread_image"], Genre::Image).map(|m| m.reference),
            u if u["has_anonymous_profile_picture"] == true => None,
            u => Some(texte(&u["profile_pic_url"])),
        };
        self.voir_photo(&conv, photo);
        for u in f["users"].as_array().into_iter().flatten().filter(|_| groupe) {
            let (pk, adresse) = (texte(&u["pk"]), format!("u/{}", texte(&u["pk"])));
            let Some(nom) = gens.get(&pk).cloned() else { continue };
            self.e.emettre(Evenement::Membre { conv: conv.clone(), nom, adresse: adresse.clone() });
            self.voir_photo(&adresse, (u["has_anonymous_profile_picture"] != true).then(|| texte(&u["profile_pic_url"])));
        }

        // Reçus du plus récent au plus ancien.
        let items: Vec<&Value> = f["items"].as_array().into_iter().flatten().collect();
        if let Some(i) = items.iter().find(|i| texte(&i["user_id"]) != moi) {
            self.derniers.insert(conv.clone(), texte(&i["item_id"]));
        }
        self.absences(&conv, &items, page);
        for i in items.iter().rev() {
            let id = texte(&i["item_id"]);
            let auteur = texte(&i["user_id"]);
            let de_moi = auteur == moi;
            // La boîte de réception ne donne que les textes, sans le contexte qui fait reconnaître mes propres envois.
            let incomplet = !page && (i["item_type"] != "text" || de_moi && !self.partis.is_empty());
            if incomplet && !self.vus.contains(&id) {
                if self.verifies.insert(id) {
                    self.douteuses.entry(conv.clone()).or_insert(histoire);
                }
                continue;
            }
            if id.is_empty() || self.retires.contains(&id) || !self.vus.insert(id.clone()) {
                continue;
            }
            let Some((t, media)) = contenu(i) else { continue };
            if let Some(local) = self.partis.remove(&texte(&i["client_context"])).filter(|_| de_moi) {
                self.e.emettre(Evenement::Accuse { conv: conv.clone(), local, distant: Some(id), etat: Etat::Envoye });
                continue;
            }
            let msg = Message {
                conv: IdConv::new(Reseau::Instagram, &*conv),
                id,
                auteur: if de_moi { String::new() } else { gens.get(&auteur).cloned().unwrap_or_default() },
                moi: de_moi,
                texte: t,
                date: date(&i["timestamp"]),
                etat: Etat::Envoye,
                media,
            };
            let suite = contenu::suite(i);
            if !suite.is_empty() {
                self.pieces.insert(msg.id.clone(), suite.len());
            }
            let suite: Vec<Message> = suite
                .into_iter()
                .enumerate()
                .map(|(n, (texte, media))| Message { id: contenu::id_piece(&msg.id, n + 1), texte, media, ..msg.clone() })
                .collect();
            self.e.emettre(Evenement::Message { msg, nouveau: !histoire && !de_moi && micros(i) > self.depart });
            // Un seul message reçu : une seule notification.
            for msg in suite {
                self.e.emettre(Evenement::Message { msg, nouveau: false });
            }
        }
        // Après les messages : une réaction ne s'attache qu'à un message déjà enregistré.
        for i in items.iter().filter(|i| page || i["item_type"] == "text") {
            let id = texte(&i["item_id"]);
            if !id.is_empty() && !self.retires.contains(&id) {
                self.suivre(&conv, id, i, &moi, histoire, page);
            }
        }
        // Lu par l'autre, à deux seulement.
        if let (false, Some(autre)) = (groupe, gens.keys().next()) {
            let vu = date(&f["last_seen_at"][autre]["timestamp"]);
            for i in items.iter().filter(|i| texte(&i["user_id"]) == moi && date(&i["timestamp"]) <= vu) {
                let id = texte(&i["item_id"]);
                let pieces = self.pieces.get(&id).copied().unwrap_or(0);
                for local in (1..=pieces).map(|n| contenu::id_piece(&id, n)).chain([id.clone()]) {
                    self.e.emettre(Evenement::Accuse { conv: conv.clone(), local, distant: None, etat: Etat::Lu });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lazarus_core::base::Base;
    use lazarus_core::hub::{Hub, Releve};
    use lazarus_core::pilote::Pilote;
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const COOKIE: &str = "1000%3AAbCdEfGhIjKlMn%3A12%3AAYxyz";

    #[test]
    fn reponses_jugees() {
        let arret = |s, lieu: &str, v: Value| match juger(s, lieu, v.to_string().as_bytes()) {
            Err(Panne::Arret { efface, .. }) => Some(efface),
            _ => None,
        };
        assert_eq!(arret(400, "", json!({"message": "challenge_required"})), Some(false));
        assert_eq!(arret(400, "", json!({"message": "checkpoint_required", "status": "fail"})), Some(false));
        assert_eq!(arret(302, "https://www.instagram.com/challenge/?next=/direct/", json!(null)), Some(false));
        assert_eq!(arret(400, "", json!({"message": "feedback_required", "spam": true})), Some(false));
        assert_eq!(arret(200, "", json!({"errors": [{"message": "x", "code": 368}]})), Some(false));
        assert_eq!(arret(403, "", json!({"message": "login_required"})), Some(true));
        assert_eq!(arret(302, "https://www.instagram.com/accounts/login/", json!(null)), Some(true));
        assert_eq!(arret(200, "", json!({"error": 1357001})), Some(true));
        assert_eq!(juger(200, "", br#"for (;;);{"error":1357004}"#), Err(Panne::Jetons));
        assert!(matches!(juger(429, "", b""), Err(Panne::Passagere(_))));
        assert!(matches!(juger(200, "", b"<html>"), Err(Panne::Passagere(_))));
        assert!(juger(200, "", br#"{"data":{}}"#).is_ok());
    }

    /// État du faux site, que le test fait évoluer.
    #[derive(Default)]
    struct Site {
        groupe: bool,
        items: Vec<Value>,
        bloque: bool,
        /// Requêtes que le site renvoie vers la page de connexion, et requêtes sans réponse utile.
        renvoyees: Vec<&'static str>,
        vides: Vec<&'static str>,
        /// La page de la messagerie renvoie elle aussi à la connexion.
        fermee: bool,
        /// Nom du fichier de la photo de profil ; vide : la personne n'en a pas.
        photo: String,
        /// Images servies ; toute autre adresse a « expiré ».
        images: Vec<String>,
        /// La boîte de réception oublie ce message, que la conversation montre toujours.
        cache: String,
        /// Jetons de la page en cours ; les précédents sont refusés.
        jeton: u32,
        /// Adresse demandée, ou nom de la requête et ses variables.
        vues: Vec<String>,
    }

    /// Faux site : une conversation. Les images sont servies par le même serveur, sous `/img/`.
    async fn site(etat: Arc<Mutex<Site>>) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let ici = url.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let (mut b, mut t) = (vec![], [0u8; 4096]);
                let req = loop {
                    let n = s.read(&mut t).await.unwrap();
                    b.extend_from_slice(&t[..n]);
                    let r = String::from_utf8_lossy(&b).to_string();
                    let Some((tete, corps)) = r.split_once("\r\n\r\n") else { continue };
                    let long = tete.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(|n| n.parse().unwrap()));
                    if n == 0 || corps.len() >= long.unwrap_or(0) {
                        break r;
                    }
                };
                let (code, v) = {
                    let mut e = etat.lock().unwrap();
                    let adresse = req.split(' ').nth(1).unwrap().to_string();
                    if adresse.starts_with("/reel/") || adresse.starts_with("/film/") {
                        assert!(!req.to_lowercase().contains("cookie") && !req.contains(COOKIE), "{req}");
                        e.vues.push(adresse.clone());
                        match adresse.as_str() {
                            "/reel/PUBLIC01/" => {
                                let v = json!([{"url": format!("{ici}/film/public")}]);
                                (200, format!(r#"<html>{{"code":"PUBLIC01","video_versions":{v}}}"#))
                            }
                            "/film/perdu" | "/reel/PRIVE001/" => (403, String::new()),
                            _ => (200, format!("\0\0\0\u{18}ftyp {adresse}")),
                        }
                    } else if let Some(nom) = adresse.strip_prefix("/img/") {
                        let bas = req.to_lowercase();
                        assert!(
                            !bas.contains("cookie") && !bas.contains("sessionid") && !bas.contains("x-ig-") && !req.contains(COOKIE),
                            "{req}"
                        );
                        e.vues.push(adresse.clone());
                        if e.images.iter().any(|i| i == nom) { (200, format!("GIF89a {nom}")) } else { (403, String::new()) }
                    } else {
                        assert!(
                            req.contains(&format!("ds_user_id=1000; sessionid={COOKIE}\r\n")) && req.contains("cookie: csrftoken="),
                            "{req}"
                        );
                        repondre(&mut e, &ici, &adresse, &req)
                    }
                };
                let _ = s
                    .write_all(format!("HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{v}", v.len()).as_bytes())
                    .await;
            }
        });
        url
    }

    /// Le vrai site, vu le 23 décembre 2026 : l'ancienne adresse répond 404, la page donne les jetons, le reste est en GraphQL.
    fn repondre(e: &mut Site, ici: &str, adresse: &str, req: &str) -> (u16, String) {
        if e.bloque {
            return (400, json!({"message": "challenge_required", "status": "fail"}).to_string());
        }
        if adresse == "/direct/inbox/" {
            e.vues.push(adresse.into());
            if e.fermee {
                return (401, String::new());
            }
            e.jeton += 1;
            let j = e.jeton;
            let page = format!(
                r#"<html>["DTSGInitialData",[],{{"token":"jeton{j}"}},258],["LSD",[],{{"token":"lsd"}},323],["PolarisViewer",[],{{"data":{{"username":"moi"}}}}]"#
            );
            return (200, page);
        }
        if let Some((ou, suite)) = adresse[1..].split_once('/').filter(|x| x.0.starts_with("messenger_")) {
            let bas = req.to_lowercase();
            let (type_mime, genre, fin) = match ou {
                "messenger_video" => ("x-entity-type: video/mp4", "video_type: file_attachment", "ftypisom"),
                "messenger_audio" => {
                    assert!(
                        bas.contains(r#"waveform_data: {"amplitudes":[0."#)
                            && bas.contains(r#"],"sampling_freq":10}"#)
                            && bas.contains("wavefmt ")
                    );
                    ("x-entity-type: audio/wav", "audio_type: fb_voice_message", "")
                }
                _ => ("x-entity-type: image/", "image_type: file_attachment", "GIF89a"),
            };
            for h in ["offset: 0", "x-entity-length: ", type_mime, "ig-u-ds-user-id: 1000", genre] {
                assert!(bas.contains(h), "{h}");
            }
            assert!(suite.contains("fb_dtsg=jeton") && suite.find('?') == Some(36) && req.ends_with(fin));
            e.vues.push(ou.into());
            if e.renvoyees.contains(&"dépôt") {
                return (412, json!({"debug_info": {"type": "AuthorizationFailedError"}}).to_string());
            }
            return (200, r#"{"media_id":17900000000000001}"#.into());
        }
        if adresse != "/api/graphql" {
            return (404, "<html>Page Not Found".into());
        }
        let corps = req.split_once("\r\n\r\n").unwrap().1;
        // Même encodage que la partie « requête » d'une adresse.
        let forme: HashMap<String, String> = Url::parse(&format!("http://x/?{corps}")).unwrap().query_pairs().into_owned().collect();
        let v: Value = serde_json::from_str(&forme["variables"]).unwrap();
        let nom = forme["fb_api_req_friendly_name"].as_str();
        e.vues.push(format!("{nom} {v}"));
        if forme["fb_dtsg"] != format!("jeton{}", e.jeton) {
            return (200, r#"for (;;);{"error":1357004,"errorSummary":"x"}"#.into());
        }
        if e.renvoyees.contains(&nom) {
            return (401, String::new());
        }
        if e.vides.contains(&nom) {
            return (200, r#"{"data":{}}"#.into());
        }
        let page = |l: Vec<Value>, suite: bool| {
            json!({"edges": l.into_iter().map(|n| json!({"node": n})).collect::<Vec<_>>(),
            "page_info": {"has_next_page": suite, "end_cursor": "c1"}})
        };
        let fil = |l: Vec<Value>| {
            json!({"id": "77", "thread_fbid": "77", "thread_id": "3402", "thread_title": "noor", "is_group": e.groupe, "viewer_id": "1000",
                "viewer": {"id": "1000", "interop_messaging_user_fbid": "91"},
                "users": [{"id": "2000", "interop_messaging_user_fbid": "92", "username": "noor", "full_name": "Noor",
                    "profile_pic_url": if e.photo.is_empty() { String::new() } else { format!("{ici}/img/{}?signature={}", e.photo, e.vues.len()) }}],
                "slide_read_receipts": [{"participant_fbid": "91", "watermark_timestamp_ms": "0"}, {"participant_fbid": "92", "watermark_timestamp_ms": "3000"}],
                "slide_messages": page(l, true)})
        };
        let (champ, x) = match nom {
            "PolarisDirectInboxQuery" => {
                // La boîte de réception tait le contenu des images, les réactions et les modifications.
                let l = e.items.iter().filter(|i| i["id"] != e.cache.as_str()).cloned().map(|mut i| {
                    i.as_object_mut()
                        .unwrap()
                        .retain(|k, _| !["reactions", "slide_edit_history", "offline_threading_id"].contains(&k.as_str()));
                    if i["content_type"] != "TEXT" {
                        i["content"] = Value::Null;
                    }
                    i
                });
                let l = json!({"edges": [{"node": {"as_ig_direct_thread": fil(l.collect())}}]});
                ("get_slide_mailbox_for_iris_subscription", json!({"threads_by_folder": l}))
            }
            "IGDThreadDetailQuery" if v["thread_fbid"] == "77" => {
                ("get_slide_thread_nullable", json!({"as_ig_direct_thread": fil(e.items.clone())}))
            }
            // La page suivante ne contient que l'image ancienne.
            "IGDMessageListOffMsysQuery" if v["id"] == "77" && v["after"] == "c1" => {
                let l = page(vec![photo("0", 500, &format!("{ici}/img/ancienne"))], false);
                ("fetch__SlideThread", json!({"as_ig_direct_thread": {"id": "77", "slide_messages": l}}))
            }
            "PolarisPostRootQuery" => {
                assert_eq!(v["shortcode"], "PRIVE001");
                let v = json!([{"url": format!("{ici}/film/prive")}]);
                ("xdt_api__v1__media__shortcode__web_info", json!({"items": [{"video_versions": v}]}))
            }
            "IGDirectTextSendMutation" => {
                assert_eq!(v["ig_thread_igid"], "77");
                let t = v["text"]["sensitive_string_value"].as_str().unwrap();
                let id = if t == "salut & à toi" { "3" } else { "10" };
                e.items.insert(0, dit(id, "91", id.parse::<i64>().unwrap() * 1000, t));
                ("xig_direct_text_send_with_slide_messaging_response", json!({"message_id": id}))
            }
            "IGDirectMediaSendMutation" => {
                assert_eq!((&v["attachment_fbid"], &v["thread_id"]), (&json!("17900000000000001"), &json!("77")));
                let mut i = photo("9", 9000, &format!("{ici}/img/envoyee"));
                i["sender_fbid"] = json!("91");
                e.items.insert(0, i);
                ("xig_direct_media_send_with_slide_messaging_response", json!({"message_id": "9", "timestamp_ms": "9000"}))
            }
            "IGDirectReactionSendMutation" => {
                let r = &v["input"];
                let i = e.items.iter_mut().find(|i| i["id"] == r["message_id"]).unwrap();
                let mut l = i["reactions"].as_array().cloned().unwrap_or_default();
                l.retain(|x| x["sender_fbid"] != "91");
                if r["reaction_status"] == "created" {
                    l.push(json!({"sender_fbid": "91", "reaction": r["emoji"]}));
                }
                i["reactions"] = json!(l);
                ("xig_direct_reaction_send_with_slide_messaging_response", json!({"success": true}))
            }
            "useIGDMarkThreadAsReadMutation" => {
                assert_eq!((&v["data"]["message_id"], &v["metadata"]["ig_thread_igid"]), (&json!("2"), &json!("3402")));
                ("xig_direct_item_seen_mutation_with_slide_messaging_response", json!({"watermark_timestamp_ms": "0"}))
            }
            _ => panic!("requête inconnue : {nom} {v}"),
        };
        (200, json!({"data": {champ: x}}).to_string())
    }

    /// `qui` : 91, c'est moi ; 92, l'autre.
    fn dit(id: &str, qui: &str, t: i64, x: &str) -> Value {
        json!({"id": id, "sender_fbid": qui, "timestamp_ms": t.to_string(), "content_type": "TEXT", "text_body": x,
            "content": {"__typename": "SlideMessageText", "text_body": x}})
    }

    fn recu(id: &str, t: i64, x: &str) -> Value {
        dit(id, "92", t, x)
    }

    fn photo(id: &str, t: i64, adresse: &str) -> Value {
        json!({"id": id, "sender_fbid": "92", "timestamp_ms": t.to_string(), "content_type": "IMAGES", "text_body": "",
            "content": {"__typename": "SlideMessageImageContent", "attachments": [
                {"attachment_cdn_url": adresse, "preview_width": 640, "preview_height": 480}]}})
    }

    /// Faux site qui répond toujours la même chose, et compte ses visites.
    async fn mur(code: u16, corps: &'static str) -> (String, Arc<Mutex<u32>>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (url, n) = (format!("http://{}", l.local_addr().unwrap()), Arc::new(Mutex::new(0)));
        let vus = n.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                *vus.lock().unwrap() += 1;
                let _ = s.read(&mut [0; 4096]).await;
                let r = format!("HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{corps}", corps.len());
                let _ = s.write_all(r.as_bytes()).await;
            }
        });
        (url, n)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn jetons_et_refus_expliques() {
        let a = Acces::lire(COOKIE).unwrap();
        let etat = Arc::new(Mutex::new(Site { items: vec![recu("1", 1000, "a")], ..Default::default() }));
        let (mut api, b) = Api::ouvrir(&site(etat.clone()).await, &a).await.ok().unwrap();
        assert_eq!((texte(&b["inbox"]["threads"][0]["thread_id"]), api.jetons.nom.as_str()), ("77".into(), "moi"));
        // Jetons périmés en cours de session : une page fraîche, puis la même demande aboutit.
        etat.lock().unwrap().jeton += 1;
        assert!(api.boite().await.is_ok());
        let vues = |n: &str| etat.lock().unwrap().vues.iter().filter(|v| v.starts_with(n)).count();
        assert_eq!((vues("/direct/inbox/"), vues("PolarisDirectInboxQuery")), (2, 3));

        let echec = async |site: &str| Api::ouvrir(site, &a).await.err().unwrap();
        let (absent, _) = mur(404, "<html>").await;
        assert!(matches!(echec(&absent).await, Panne::Passagere(t) if t.contains("404")));
        assert!(matches!(echec(&mur(302, "").await.0).await, Panne::Arret { efface: true, .. }));
        // Vérification demandée : aucune autre requête ne suit.
        let (garde, visites) = mur(400, r#"{"message":"challenge_required"}"#).await;
        assert!(matches!(echec(&garde).await, Panne::Arret { efface: false, .. }));
        assert_eq!(*visites.lock().unwrap(), 1);

        // Un cookie refusé ramène à la question, avec la raison.
        let d = std::env::temp_dir().join(format!("lazarus-ig-{:x}", u64::from_ne_bytes(hasard())));
        let ig = Instagram { fichier: d.join("instagram.json"), site: absent, rythme: Duration::from_secs(9), permis: |_| false };
        let mut hub = Hub::new(Base::memoire().unwrap(), Arc::new(|| {})).unwrap();
        hub.ajouter(Box::new(Pilote::new(ig, hub.emetteur(Reseau::Instagram), &tokio::runtime::Handle::current())));
        hub.commander(Reseau::Instagram, Commande::Connecter);
        let demande = |h: &Hub, t: &str| matches!(h.etat(Reseau::Instagram), EtatConnexion::Attend(d) if d.souci.contains(t));
        attendre(&mut hub, "question", |h, _| demande(h, "")).await;
        hub.commander(Reseau::Instagram, Commande::Repondre("bonjour".into()));
        attendre(&mut hub, "pas un cookie", |h, _| demande(h, "%3A")).await;
        hub.commander(Reseau::Instagram, Commande::Repondre(COOKIE.into()));
        attendre(&mut hub, "refus", |h, _| demande(h, "La connexion a échoué. Instagram a refusé la demande (404)")).await;
        assert!(!d.exists());
    }

    /// Relie un compte au faux site et attend la connexion.
    async fn relier(url: &str) -> (Hub, PathBuf) {
        let d = std::env::temp_dir().join(format!("lazarus-ig-{:x}", u64::from_ne_bytes(hasard())));
        std::fs::create_dir_all(&d).unwrap();
        let permis = |u: &Url| u.host_str() == Some("127.0.0.1");
        let ig = Instagram { fichier: d.join("instagram.json"), site: url.into(), rythme: Duration::from_millis(150), permis };
        let mut hub = Hub::new(Base::memoire().unwrap(), Arc::new(|| {})).unwrap();
        hub.ajouter(Box::new(Pilote::new(ig, hub.emetteur(Reseau::Instagram), &tokio::runtime::Handle::current())));
        hub.commander(Reseau::Instagram, Commande::Connecter);
        attendre(&mut hub, "question", |h, _| matches!(h.etat(Reseau::Instagram), EtatConnexion::Attend(d) if d.secret)).await;
        hub.commander(Reseau::Instagram, Commande::Repondre(COOKIE.into()));
        let relie = EtatConnexion::Connecte { compte: "moi".into() };
        attendre(&mut hub, "connexion", |h, r| h.etat(Reseau::Instagram) == relie && r.nouveaux.is_empty()).await;
        (hub, d)
    }

    async fn attendre(hub: &mut Hub, quoi: &str, f: impl Fn(&Hub, &Releve) -> bool) {
        let mut tout = Releve::default();
        for _ in 0..300 {
            let r = hub.relever();
            tout.nouveaux.extend(r.nouveaux);
            tout.avis.extend(r.avis);
            tout.medias_echec.extend(r.medias_echec);
            if f(hub, &tout) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("trop long : {quoi} ({:?})", hub.etat(Reseau::Instagram));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn parcours_complet() {
        let etat = Arc::new(Mutex::new(Site { items: vec![recu("1", 1000, "coucou")], ..Default::default() }));
        let (mut hub, d) = relier(&site(etat.clone()).await).await;
        let c = IdConv::new(Reseau::Instagram, "77");
        let l = hub.conversations().unwrap();
        assert_eq!((l[0].titre.as_str(), l[0].non_lus, l[0].apercu.as_str()), ("Noor", 1, "coucou"));

        etat.lock().unwrap().items.insert(0, recu("2", 2000, "tu es là ?"));
        attendre(&mut hub, "message en direct", |_, r| r.nouveaux.len() == 1 && r.nouveaux[0].texte == "tu es là ?").await;
        hub.commander(Reseau::Instagram, Commande::MarquerLu { conv: "77".into() });
        hub.envoyer(&c, "salut & à toi").unwrap();
        attendre(&mut hub, "lu", |h, _| h.base().messages(&c, 9).unwrap().iter().any(|m| m.moi && m.etat == Etat::Lu)).await;
        tokio::time::sleep(Duration::from_millis(400)).await; // plusieurs relèves : aucun doublon
        hub.relever();
        assert_eq!(hub.base().messages(&c, 9).unwrap().len(), 3);

        etat.lock().unwrap().bloque = true;
        attendre(&mut hub, "arrêt", |h, _| matches!(h.etat(Reseau::Instagram), EtatConnexion::Erreur(t) if t.contains("vérification")))
            .await;
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn images_recues_et_envoyees() {
        let etat = Arc::new(Mutex::new(Site { images: ["neuve", "ancienne"].map(String::from).into(), ..Default::default() }));
        let url = site(etat.clone()).await;
        etat.lock().unwrap().items = vec![photo("2", 2000, &format!("{url}/img/neuve")), photo("1", 1000, &format!("{url}/img/perdue"))];
        let (mut hub, d) = relier(&url).await;
        let c = IdConv::new(Reseau::Instagram, "77");
        attendre(&mut hub, "contenu des images", |h, _| h.conversations().unwrap()[0].apercu == "Photo").await;
        let media = |h: &Hub, id: &str| h.base().message(&c, id).unwrap().unwrap().media.unwrap();
        let charger = |h: &Hub, id: &str, adresse: &str| {
            let media = Media { reference: format!("{url}/img/{adresse}"), ..media(h, "2") };
            h.commander(Reseau::Instagram, Commande::ChargerMedia { conv: "77".into(), id: id.into(), media });
        };
        let contenu = |h: &Hub, f: &str| String::from_utf8(h.medias().lire(f).unwrap()).unwrap();

        // Adresse gardée trop longtemps : la conversation est relue, puis l'image arrive.
        charger(&hub, "2", "expiree");
        attendre(&mut hub, "image", |h, _| media(h, "2").fichier.is_some()).await;
        assert_eq!(contenu(&hub, &media(&hub, "2").fichier.unwrap()), "GIF89a neuve");
        // Image d'une page plus ancienne : inconnue de la base ici, seul le téléchargement compte.
        charger(&hub, "0", "expiree");
        let vue = |n: &str| etat.lock().unwrap().vues.iter().filter(|v| v.contains(n)).count();
        attendre(&mut hub, "image ancienne", |_, _| vue("/img/ancienne") == 1).await;
        // Adresse neuve identique : aucun acharnement.
        charger(&hub, "1", "perdue");
        attendre(&mut hub, "échec", |_, r| r.medias_echec == [(c.clone(), "1".to_string())]).await;
        // Une lecture à la connexion, une pour les trois images.
        assert_eq!((vue("/img/perdue"), vue("IGDThreadDetailQuery"), vue("IGDMessageListOffMsysQuery")), (1, 2, 1));

        // Dépôt refusé : rien n'est envoyé, on peut renvoyer.
        let piece = |h: &Hub, o: &[u8]| {
            let fichier = Some(h.medias().ranger(Reseau::Instagram, o).unwrap());
            Some(Media { genre: Genre::Gif, largeur: 1, hauteur: 1, reference: String::new(), fichier })
        };
        etat.lock().unwrap().renvoyees = vec!["dépôt"];
        hub.envoyer_media(&c, "", piece(&hub, b"GIF89a")).unwrap();
        let miens = |h: &Hub| h.base().messages(&c, 20).unwrap().into_iter().filter(|m| m.moi).collect::<Vec<_>>();
        attendre(&mut hub, "échec du dépôt", |h, r| r.avis.len() == 1 && miens(h)[0].etat == Etat::Echec).await;
        assert_eq!((vue("messenger_gif"), vue("Mutation")), (1, 0));
        etat.lock().unwrap().renvoyees.clear();
        let id = miens(&hub)[0].id.clone();
        hub.renvoyer(&c, &id).unwrap();
        attendre(&mut hub, "image envoyée", |h, _| miens(h).iter().any(|m| m.id == "9" && m.etat == Etat::Envoye)).await;
        // Une animation WebP est refusée ici même ; le texte joint à une image part à part.
        hub.envoyer_media(&c, "regarde", piece(&hub, b"RIFF0000WEBP")).unwrap();
        attendre(&mut hub, "texte à part", |h, _| miens(h).iter().any(|m| m.id == "10" && m.texte == "regarde" && m.media.is_none())).await;
        tokio::time::sleep(Duration::from_millis(500)).await; // plusieurs relèves : aucun doublon
        hub.relever();
        assert_eq!((miens(&hub).len(), vue("messenger_"), vue("Mutation")), (3, 2, 2));
        // Une vidéo passe par un autre dépôt, puis s'envoie comme une image.
        let film = Media { genre: Genre::Video, ..piece(&hub, b"\0\0\0\x08ftypisom").unwrap() };
        hub.envoyer_media(&c, "", Some(film)).unwrap();
        attendre(&mut hub, "vidéo déposée", |_, _| vue("messenger_video") == 1 && vue("Mutation") == 3).await;
        // Un message vocal part en WAV, avec sa courbe.
        let vocal = lazarus_vocal::coder(&[0.0; 9_600]).unwrap();
        let fichier = hub.medias().ranger(Reseau::Instagram, &vocal).unwrap();
        hub.envoyer_media(&c, "", Some(Media::vocal(fichier, 200))).unwrap();
        attendre(&mut hub, "vocal déposé", |_, _| vue("messenger_audio") == 1 && vue("Mutation") == 4).await;
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Plusieurs photos et vidéos dans un même message : toutes se voient, mais Instagram n'y voit qu'un message.
    #[tokio::test(flavor = "multi_thread")]
    async fn plusieurs_medias_dans_un_message() {
        let etat = Arc::new(Mutex::new(Site { images: ["un", "trois"].map(String::from).into(), ..Default::default() }));
        let url = site(etat.clone()).await;
        let piece = |genre: &str, x: &str| {
            json!({"__typename": genre, "preview_cdn_url": format!("{url}/img/{x}"),
            "attachment_cdn_url": format!("{url}/img/{x}"), "preview_width": 640, "preview_height": 480})
        };
        let mut lot = photo("4", 4000, "");
        lot["content"] = json!({"__typename": "SlideMessageMultiMediaContent", "ordered_photo_video_attachments":
            [piece("XFBSlideAttachment", "un"), piece("XFBSlideVideoAttachment", "deux"), piece("XFBSlideAttachment", "trois")]});
        etat.lock().unwrap().items = vec![recu("5", 5000, "voilà"), lot, recu("3", 3000, "attends")];
        let (mut hub, d) = relier(&url).await;
        let c = IdConv::new(Reseau::Instagram, "77");
        let ids = |h: &Hub| h.base().messages(&c, 9).unwrap().into_iter().map(|m| m.id).collect::<Vec<_>>();
        attendre(&mut hub, "lot", |h, _| ids(h) == ["3", "4", "4#01", "4#02", "5"]).await;
        let media = |h: &Hub, id: &str| h.base().message(&c, id).unwrap().unwrap().media.unwrap();
        assert_eq!(["4", "4#01", "4#02"].map(|i| media(&hub, i).genre), [Genre::Image, Genre::Video, Genre::Image]);
        assert!(hub.base().message(&c, "4").unwrap().unwrap().texte.is_empty());

        // Adresse expirée : la bonne pièce est retrouvée.
        let vieux = Media { reference: format!("{url}/img/expiree"), ..media(&hub, "4#02") };
        hub.commander(Reseau::Instagram, Commande::ChargerMedia { conv: "77".into(), id: "4#02".into(), media: vieux });
        attendre(&mut hub, "troisième image", |h, _| media(h, "4#02").fichier.is_some()).await;
        assert_eq!(hub.medias().lire(&media(&hub, "4#02").fichier.unwrap()).unwrap(), b"GIF89a trois");

        // Une réaction sur une pièce va au message entier.
        hub.reagir(&c, "4#02", "😂").unwrap();
        let notes = |h: &Hub, id: &str| h.base().notes(&c).unwrap().remove(id).unwrap_or_default().reactions.len();
        attendre(&mut hub, "réaction", |h, _| (notes(h, "4"), notes(h, "4#02")) == (1, 0)).await;
        let chez_eux = || etat.lock().unwrap().items[1]["reactions"].to_string().contains("😂");
        attendre(&mut hub, "réaction envoyée", |_, _| chez_eux()).await;

        // Retiré par l'autre : tout part.
        etat.lock().unwrap().items.remove(1);
        attendre(&mut hub, "retrait", |h, _| ids(h) == ["3", "5"]).await;
        std::fs::remove_dir_all(d).unwrap();
    }

    /// L'image fixe d'abord, la vidéo à la demande ; un reel par sa page publique, et avec le compte seulement s'il le faut.
    #[tokio::test(flavor = "multi_thread")]
    async fn videos_et_reels() {
        let etat = Arc::new(Mutex::new(Site { images: vec!["fixe".into()], ..Default::default() }));
        let url = site(etat.clone()).await;
        let video = |id: &str, film: &str| {
            json!({"id": id, "sender_fbid": "92", "timestamp_ms": "1000", "content_type": "VIDEOS", "text_body": "",
                "content": {"__typename": "SlideMessageVideosContent", "videos": [{"attachment_cdn_url": format!("{url}/film/{film}"),
                    "preview_cdn_url": format!("{url}/img/fixe"), "preview_width": 360, "preview_height": 640}]}})
        };
        let reel = |id: &str, code: &str| {
            json!({"id": id, "sender_fbid": "92", "timestamp_ms": "2000", "content_type": "MESSAGE_INLINE_SHARE", "text_body": "",
                "content": {"__typename": "SlideMessageXMAContent", "xma": {"target_url": format!("https://www.instagram.com/reel/{code}/?id=1"),
                    "preview_image": {"url": format!("{url}/img/fixe"), "width": 360, "height": 640}, "header_title_text": "zoe"}}})
        };
        etat.lock().unwrap().items = vec![reel("4", "PRIVE001"), reel("3", "PUBLIC01"), video("2", "directe"), video("1", "perdu")];
        let (mut hub, d) = relier(&url).await;
        let c = IdConv::new(Reseau::Instagram, "77");
        let media = |h: &Hub, id: &str| h.base().message(&c, id).unwrap().and_then(|m| m.media);
        attendre(&mut hub, "messages", |h, _| ["1", "2", "3", "4"].iter().all(|i| media(h, i).is_some())).await;
        let contenu = |h: &Hub, id: &str| media(h, id).unwrap().fichier.map(|f| String::from_utf8(h.medias().lire(&f).unwrap()).unwrap());
        let demander = |h: &Hub, id: &str, film: bool| {
            let (conv, id, media) = ("77".to_string(), id.to_string(), media(h, id).unwrap());
            assert_eq!(media.genre, Genre::Video);
            h.commander(
                Reseau::Instagram,
                if film { Commande::ChargerFilm { conv, id, media } } else { Commande::ChargerMedia { conv, id, media } },
            );
        };
        for id in ["2", "3", "4"] {
            demander(&hub, id, false);
            attendre(&mut hub, "image fixe", |h, _| contenu(h, id).is_some_and(|t| t == "GIF89a fixe")).await;
        }
        let compte = || etat.lock().unwrap().vues.iter().filter(|v| v.contains("PolarisPostRootQuery")).count();
        let fixe = media(&hub, "2").unwrap().fichier.unwrap();
        for (id, film, avec_le_compte) in [("2", "directe", 0), ("3", "public", 0), ("4", "prive", 1)] {
            demander(&hub, id, true);
            attendre(&mut hub, "vidéo", |h, _| contenu(h, id).is_some_and(|t| t.ends_with(&format!("ftyp /film/{film}")))).await;
            assert_eq!(compte(), avec_le_compte, "{id}");
        }
        assert!(hub.medias().lire(&fixe).is_err(), "l'image fixe remplacée est effacée");
        demander(&hub, "1", true);
        attendre(&mut hub, "échec", |_, r| r.medias_echec == [(c.clone(), "1".to_string())]).await;
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Une demande ratée laisse la session ouverte ; seules la boîte muette ou une vraie fermeture la coupent.
    #[tokio::test(flavor = "multi_thread")]
    async fn une_demande_ratee_ne_coupe_pas() {
        let etat = Arc::new(Mutex::new(Site { images: vec!["neuve".into()], ..Default::default() }));
        let url = site(etat.clone()).await;
        etat.lock().unwrap().items = vec![photo("2", 2000, &format!("{url}/img/neuve"))];
        let (mut hub, d) = relier(&url).await;
        let c = IdConv::new(Reseau::Instagram, "77");
        attendre(&mut hub, "image annoncée", |h, _| h.base().message(&c, "2").unwrap().is_some()).await;
        let pages = || etat.lock().unwrap().vues.iter().filter(|v| *v == "/direct/inbox/").count();
        let relie = |h: &Hub| matches!(h.etat(Reseau::Instagram), EtatConnexion::Connecte { .. });
        let media = hub.base().message(&c, "2").unwrap().unwrap().media.unwrap();
        let charger = |h: &Hub| {
            let media = Media { reference: format!("{url}/img/expiree"), ..media.clone() };
            h.commander(Reseau::Instagram, Commande::ChargerMedia { conv: "77".into(), id: "2".into(), media });
        };

        // Conversation illisible : l'image échoue, la session reste.
        etat.lock().unwrap().vides = vec!["IGDThreadDetailQuery"];
        charger(&hub);
        attendre(&mut hub, "échec", |_, r| r.medias_echec.len() == 1).await;
        assert!(relie(&hub) && pages() == 1);
        // Refus isolé qui ressemble à une session fermée : vérifié, et le cookie est gardé.
        {
            let mut e = etat.lock().unwrap();
            e.vides.clear();
            e.renvoyees = vec!["IGDThreadDetailQuery"];
        }
        charger(&hub);
        attendre(&mut hub, "second échec", |_, r| r.medias_echec.len() == 1).await;
        assert!(relie(&hub) && pages() == 2 && d.join("instagram.json").exists());
        // Le site répond de nouveau : « Réessayer » aboutit dans la même session.
        etat.lock().unwrap().renvoyees.clear();
        charger(&hub);
        attendre(&mut hub, "image", |h, _| h.base().message(&c, "2").unwrap().unwrap().media.unwrap().fichier.is_some()).await;
        assert_eq!(pages(), 2);

        // Boîte durablement muette : hors ligne. Session vraiment fermée : cookie effacé.
        etat.lock().unwrap().vides = vec!["PolarisDirectInboxQuery"];
        attendre(&mut hub, "hors ligne", |h, _| matches!(h.etat(Reseau::Instagram), EtatConnexion::HorsLigne(_))).await;
        etat.lock().unwrap().fermee = true;
        attendre(&mut hub, "fermée", |h, _| matches!(h.etat(Reseau::Instagram), EtatConnexion::Erreur(_))).await;
        assert!(!d.join("instagram.json").exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn photo_de_profil() {
        let images = ["a.jpg", "b.jpg"].iter().flat_map(|n| (0..200).map(move |i| format!("{n}?signature={i}"))).collect();
        let etat = Arc::new(Mutex::new(Site { images, photo: "a.jpg".into(), items: vec![recu("1", 1000, "a")], ..Default::default() }));
        let (mut hub, d) = relier(&site(etat.clone()).await).await;
        let avatar = |h: &Hub| {
            let f = h.conversations().unwrap()[0].avatar.clone();
            f.map(|f| String::from_utf8(h.medias().lire(&f).unwrap()).unwrap()).unwrap_or_default()
        };
        let vues = || etat.lock().unwrap().vues.iter().filter(|v| v.contains("/img/")).count();
        assert_eq!(vues(), 0, "rien sans demande");
        hub.commander(Reseau::Instagram, Commande::ChargerAvatar { conv: "77".into() });
        attendre(&mut hub, "photo", |h, _| avatar(h).starts_with("GIF89a a.jpg")).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(vues(), 1, "la signature change, pas l'image");
        etat.lock().unwrap().photo = "b.jpg".into();
        attendre(&mut hub, "photo changée", |h, _| avatar(h).starts_with("GIF89a b.jpg")).await;
        assert!(d.join("instagram-photos.json").exists());
        // Adresse absente : le site ne dit pas que la photo a été retirée, on garde la dernière.
        etat.lock().unwrap().photo.clear();
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.relever();
        assert!(avatar(&hub).starts_with("GIF89a b.jpg"));
        hub.deconnecter(Reseau::Instagram).unwrap();
        attendre(&mut hub, "déconnexion", |h, _| h.etat(Reseau::Instagram) == EtatConnexion::Absent).await;
        assert!(!d.join("instagram-photos.json").exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn photo_d_un_membre_de_groupe() {
        let images = (0..200).map(|i| format!("a.jpg?signature={i}")).collect();
        let items = vec![recu("1", 1000, "a")];
        let etat = Arc::new(Mutex::new(Site { images, photo: "a.jpg".into(), groupe: true, items, ..Default::default() }));
        let (mut hub, d) = relier(&site(etat).await).await;
        let g = IdConv::new(Reseau::Instagram, "77");
        attendre(&mut hub, "membre", |h, _| h.base().membres(&g).unwrap().contains_key("Noor")).await;
        let (adresse, photo) = hub.base().membres(&g).unwrap().remove("Noor").unwrap();
        assert_eq!(photo, None, "rien sans demande");
        let l = hub.base().participants(&g).unwrap();
        assert_eq!(l.iter().map(|p| (p.qui.nom.as_str(), p.qui.pseudo.as_str())).collect::<Vec<_>>(), [("Noor", "@noor")]);
        hub.commander(Reseau::Instagram, Commande::ChargerAvatar { conv: adresse });
        attendre(&mut hub, "photo", |h, _| h.base().membres(&g).unwrap()["Noor"].1.is_some()).await;
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reactions_modifications_retraits() {
        let texte = |id: &str, qui: &str, x: &str| dit(id, qui, id.parse::<i64>().unwrap() * 1000, x);
        let journal = |id: &str, t: i64| {
            json!({"id": id, "sender_fbid": "92", "timestamp_ms": t.to_string(), "content_type": "REACTION_LOG_XMAT",
            "content": {"__typename": "SlideMessageAdminText"}})
        };
        let items = vec![texte("5", "92", "e"), texte("4", "91", "d"), texte("3", "92", "c"), texte("2", "91", "b"), texte("1", "92", "a")];
        let etat = Arc::new(Mutex::new(Site { items, ..Default::default() }));
        let (mut hub, d) = relier(&site(etat.clone()).await).await;
        let c = IdConv::new(Reseau::Instagram, "77");
        let ids = |h: &Hub| h.base().messages(&c, 9).unwrap().into_iter().map(|m| m.id).collect::<Vec<_>>();
        let notes = |h: &Hub, id: &str| h.base().notes(&c).unwrap().remove(id).unwrap_or_default();
        let vues = |n: &str| etat.lock().unwrap().vues.iter().filter(|v| v.contains(n)).count();
        let coeur = vec![(contenu::COEUR.to_string(), 1, false)];
        assert_eq!(ids(&hub), ["1", "2", "3", "4", "5"]);

        // Le journal d'une réaction signale qu'il faut relire ; un texte différent aussi.
        {
            let mut e = etat.lock().unwrap();
            e.items[1]["reactions"] = json!([{"sender_fbid": "92", "reaction": "❤"}]);
            e.items.insert(0, journal("j1", 5100));
        }
        attendre(&mut hub, "réaction", |h, _| notes(h, "4").reactions == coeur).await;
        {
            let mut e = etat.lock().unwrap();
            e.items[3]["text_body"] = json!("c corrigé");
            e.items[3]["slide_edit_history"] = json!([{"body": "c"}]);
        }
        attendre(&mut hub, "modifié", |h, _| notes(h, "3").modifie && h.base().message(&c, "3").unwrap().unwrap().texte == "c corrigé")
            .await;
        // Rien n'a changé : la base n'est plus touchée. Une réaction posée à la main le montre.
        hub.base().reagir(&c, "5", "témoin", "👍").unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.relever();
        assert_eq!(notes(&hub, "5").reactions.len(), 1);

        // Modifier est refusé sans appel.
        hub.commander(Reseau::Instagram, Commande::Modifier { conv: "77".into(), id: "2".into(), texte: "z".into() });
        attendre(&mut hub, "refus", |_, r| r.avis.len() == 1).await;
        assert_eq!(vues("Mutation"), 0);
        // Je réagis, je change d'avis, je retire : les autres réactions restent.
        let chez_eux = |m: &str| etat.lock().unwrap().items.iter().find(|i| i["id"] == "4").unwrap()["reactions"].to_string().contains(m);
        hub.reagir(&c, "4", contenu::COEUR).unwrap();
        attendre(&mut hub, "cœur posé", |_, _| chez_eux(r#""91""#)).await;
        assert!(!chez_eux("\u{fe0f}"));
        hub.reagir(&c, "4", "😂").unwrap();
        attendre(&mut hub, "réaction changée", |_, _| chez_eux("😂")).await;
        hub.reagir(&c, "4", "").unwrap();
        attendre(&mut hub, "réaction ôtée", |_, _| !chez_eux(r#""91""#)).await;
        assert_eq!(vues("IGDirectReactionSendMutation"), 3);
        // Refusée : l'état d'Instagram revient.
        etat.lock().unwrap().vides = vec!["IGDirectReactionSendMutation"];
        hub.reagir(&c, "4", "👍").unwrap();
        attendre(&mut hub, "réaction refusée", |h, r| r.avis.len() == 1 && notes(h, "4").reactions == coeur).await;
        let mutations = vues("Mutation");
        {
            let mut e = etat.lock().unwrap();
            e.items[2]["reactions"] = json!(null);
            e.items.insert(0, journal("j2", 5200));
        }
        attendre(&mut hub, "réaction retirée", |h, _| notes(h, "4").reactions.is_empty()).await;

        // Absent de la boîte mais présent dans la conversation : gardé, et relu une seule fois.
        let avant = vues("IGDThreadDetailQuery");
        etat.lock().unwrap().cache = "3".into();
        attendre(&mut hub, "relecture", |_, _| vues("IGDThreadDetailQuery") == avant + 1).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.relever();
        assert_eq!((ids(&hub).len(), vues("IGDThreadDetailQuery")), (5, avant + 1));
        // Aux deux bords : aucune conclusion. Au milieu : retiré.
        etat.lock().unwrap().items.retain(|i| !["1", "5", "j1", "j2"].iter().any(|x| i["id"] == *x));
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.relever();
        assert_eq!(ids(&hub).len(), 5);
        {
            let mut e = etat.lock().unwrap();
            e.items.retain(|i| i["id"] != "4");
            e.items.insert(0, texte("6", "92", "f"));
        }
        // Le 5 aussi : il n'est plus au bord depuis l'arrivée du 6.
        attendre(&mut hub, "retraits", |h, _| ids(h) == ["1", "2", "3", "6"]).await;

        // Suppression : le dire, sans rien envoyer ni retirer.
        hub.commander(Reseau::Instagram, Commande::Supprimer { conv: "77".into(), id: "2".into() });
        attendre(&mut hub, "suppression refusée", |_, r| r.avis.len() == 1).await;
        assert!(ids(&hub).contains(&"2".to_string()) && vues("Mutation") == mutations);
        std::fs::remove_dir_all(d).unwrap();
    }
}
