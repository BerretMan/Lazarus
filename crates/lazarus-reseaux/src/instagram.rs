//! Messages privés Instagram par l'interface du site web, avec le cookie de session du navigateur.
//! Interface non documentée : elle peut changer sans prévenir, et le compte peut être suspendu.
//! D'où un rythme lent, aucune relance insistante, et l'arrêt complet à la moindre demande de vérification.
mod acces;
mod contenu;
mod medias;
#[cfg(not(target_os = "android"))]
mod navigateur;

use acces::Acces;
use contenu::{contenu, reactions};
use lazarus_core::connecteur::{Commande, Demande, Emetteur, EtatConnexion, Evenement};
use lazarus_core::dossiers::ecrire_prive;
use lazarus_core::modele::{Conversation, Etat, Genre, IdConv, Message, Reseau};
use lazarus_core::pilote::{Fin, Ordres, Reponse, Session, echec, questionner};
use medias::{Rate, Telechargeur, identifiant};
use reqwest::{Method, Url, header, redirect};
use serde_json::Value;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Instant;

const SITE: &str = "https://www.instagram.com";
/// Le site d'abord : une session de navigateur y est chez elle. Sans compte, impossible de savoir laquelle des deux
/// adresses sert les messages (404 sur l'une, refus sur l'autre), donc on essaie l'une puis l'autre.
const APIS: [&str; 2] = [SITE, "https://i.instagram.com"];
/// Identifiant public de l'application web, le même pour tous.
const APP: &str = "936619743392459";
const NAVIGATEUR: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
const MAX_REPONSE: usize = 8 * 1024 * 1024;
/// Une conversation relue sert à toutes ses images expirées pendant ce temps.
const FRAICHEUR: Duration = Duration::from_secs(600);
/// Pages relues au plus pour retrouver une image ancienne.
const MAX_PAGES: u8 = 3;

pub struct Instagram {
    fichier: PathBuf,
    sites: Vec<String>,
    /// Intervalle moyen entre deux relèves.
    rythme: Duration,
    /// Adresses de médias acceptées.
    permis: fn(&Url) -> bool,
}

impl Instagram {
    pub fn new(dossier: &Path) -> Self {
        Self {
            fichier: dossier.join("instagram.json"),
            sites: APIS.map(String::from).into(),
            rythme: Duration::from_secs(45),
            permis: medias::permis,
        }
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

fn compte(cookie: &str) -> String {
    let n: String = cookie.chars().take_while(char::is_ascii_digit).collect();
    if cookie[n.len()..].starts_with(['%', ':']) { n } else { String::new() }
}

#[derive(Debug, PartialEq)]
enum Panne {
    Passagere(String),
    /// Continuer aggraverait la situation : seul l'utilisateur peut débloquer.
    Arret {
        raison: String,
        efface: bool,
    },
}

impl From<Panne> for Result<Fin, String> {
    fn from(p: Panne) -> Self {
        match p {
            Panne::Passagere(t) => Err(t),
            Panne::Arret { raison, efface } => Ok(Fin::Arret { raison, efface }),
        }
    }
}

fn juger(status: u16, corps: &[u8]) -> Result<Value, Panne> {
    let v: Option<Value> = serde_json::from_slice(corps).ok();
    let champ = |k: &str| v.as_ref().map(|v| texte(&v[k])).unwrap_or_default();
    let motif = format!("{} {}", champ("message"), champ("error_type"));
    let vrai = |k: &str| v.as_ref().is_some_and(|v| v[k] == true);
    if motif.contains("challenge") || motif.contains("checkpoint") || motif.contains("consent_required") {
        let raison = "Instagram demande une vérification. Faites-la sur instagram.com, puis reliez le compte.".into();
        return Err(Panne::Arret { raison, efface: false });
    }
    if motif.contains("feedback_required") || vrai("spam") {
        let raison = "Instagram a limité ce compte. Attendez quelques jours avant de le relier.".into();
        return Err(Panne::Arret { raison, efface: false });
    }
    // Une redirection mène toujours à la page de connexion.
    if motif.contains("login_required") || vrai("require_login") || (300..400).contains(&status) || status == 401 {
        let raison = "Instagram a fermé cette session. Reliez le compte avec un nouveau cookie.".into();
        return Err(Panne::Arret { raison, efface: true });
    }
    match (status, v) {
        (429, _) => Err(Panne::Passagere("Instagram demande de ralentir.".into())),
        (200, Some(v)) if v["status"] == "ok" => Ok(v),
        (200, _) => Err(Panne::Passagere("Réponse d'Instagram inattendue : son site a peut-être changé.".into())),
        (400..=499, _) => Err(Panne::Passagere(format!("Instagram a refusé la demande ({status}) : cookie expiré, ou site modifié."))),
        _ => Err(Panne::Passagere(format!("Instagram a répondu par une erreur ({status})."))),
    }
}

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
}

impl Api {
    fn new(site: &str, acces: Acces) -> Result<Self, String> {
        let http = lazarus_core::net::client_builder()
            .user_agent(&acces.agent)
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { http, site: site.into(), acces })
    }

    /// Ouvre la session à la première adresse qui l'accepte, et rend la boîte de réception.
    async fn ouvrir(sites: &[String], acces: &Acces) -> Result<(Self, Value), Panne> {
        let mut pire = Panne::Passagere("Instagram injoignable.".into());
        for (n, site) in sites.iter().enumerate() {
            let api = Self::new(site, acces.clone()).map_err(Panne::Passagere)?;
            match api.boite().await {
                Ok(b) => return Ok((api, b)),
                // Vérification ou limite : insister ailleurs aggraverait les choses.
                Err(p @ Panne::Arret { efface: false, .. }) => return Err(p),
                Err(p) => {
                    log::warn!("instagram : adresse {} : {p:?}", n + 1);
                    // Une session fermée l'est vraiment si aucune adresse ne dit autre chose que « refusé ».
                    if n == 0 || matches!(p, Panne::Arret { .. }) {
                        pire = p;
                    }
                }
            }
        }
        Err(pire)
    }

    async fn appel(&self, m: Method, chemin: &str, forme: Option<&[(&str, &str)]>) -> Result<Value, Panne> {
        // Sans l'erreur d'origine : elle contient l'adresse, donc l'identifiant de la conversation.
        let coupe = |_: reqwest::Error| Panne::Passagere("Instagram injoignable.".into());
        let mut cookies = header::HeaderValue::from_str(&self.acces.entete()).map_err(|_| Panne::Passagere("Cookie invalide.".into()))?;
        cookies.set_sensitive(true);
        let mut r = self
            .http
            .request(m, format!("{}/api/v1/{chemin}", self.site))
            .header(header::COOKIE, cookies)
            .header(header::REFERER, format!("{SITE}/direct/inbox/"))
            .header("x-ig-app-id", APP)
            .header("x-csrftoken", self.acces.jeton())
            .header("sec-fetch-dest", "empty")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-site", if self.site == SITE { "same-origin" } else { "same-site" })
            .header("x-requested-with", "XMLHttpRequest");
        if let Some(f) = forme {
            r = r.header(header::ORIGIN, SITE).form(f);
        }
        let mut r = r.send().await.map_err(coupe)?;
        let mut b = vec![];
        while let Some(c) = r.chunk().await.map_err(coupe)? {
            if b.len() + c.len() > MAX_REPONSE {
                return Err(Panne::Passagere("Réponse d'Instagram trop grosse.".into()));
            }
            b.extend_from_slice(&c);
        }
        juger(r.status().as_u16(), &b)
    }

    async fn boite(&self) -> Result<Value, Panne> {
        self.appel(Method::GET, "direct_v2/inbox/?persistentBadging=true&folder=&limit=20&thread_message_limit=10", None).await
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
                Ok(a) => match Api::ouvrir(&self.sites, &a).await {
                    Ok(x) => return Ok(Ok(x)),
                    Err(Panne::Arret { raison, efface: false }) => return Ok(Err(Fin::Arret { raison, efface: false })),
                    Err(Panne::Arret { .. }) => "Instagram ne reconnaît pas cette session : cookie incomplet, expiré ou déjà fermé.".into(),
                    Err(Panne::Passagere(t)) => format!("La connexion a échoué. {t}"),
                },
            };
        }
    }

    /// `None` : l'utilisateur renonce.
    #[cfg(not(target_os = "android"))]
    async fn par_navigateur(&self, programme: &Path, ordres: &mut Ordres, e: &Emetteur) -> Result<Option<Acces>, String> {
        let mut f = navigateur::Fenetre::ouvrir(programme, self.fichier.with_file_name("instagram-navigateur"))?;
        let aide = "Connectez-vous dans la fenêtre qui vient de s'ouvrir, sur le site d'Instagram. Lazarus prendra la suite \
                    en une minute au plus. Pour aller plus vite, fermez cette fenêtre une fois connecté.";
        e.etat(EtatConnexion::Ailleurs { aide: aide.into() });
        let r = loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {
                    // L'ordre compte : à la fermeture, le navigateur écrit ses derniers cookies puis s'arrête.
                    let fermee = f.fermee();
                    if let Some(a) = f.acces() {
                        break Ok(Some(a));
                    }
                    if fermee {
                        break Err("La fenêtre s'est fermée avant la connexion.".to_string());
                    }
                }
                c = ordres.recv() => match c {
                    None | Some(Commande::Deconnecter) => break Ok(None),
                    Some(Commande::Envoyer { conv, local, .. }) => echec(e, conv, local),
                    Some(_) => {}
                }
            }
        };
        f.finir().await;
        e.etat(EtatConnexion::EnCours);
        r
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
            Some(a) => match Api::ouvrir(&self.sites, &a).await {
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
        let mut v = Vie::new(api, e, self.rythme, Telechargeur::new(self.permis)?, self.photos());
        v.appliquer(&boite, true);
        let nom = texte(&boite["viewer"]["username"]);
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
enum Pour {
    Message { conv: String, id: String, adresse: String, relu: bool },
    Avatar { conv: String, image: String },
}

/// Message vu pendant cette session, tel qu'Instagram le montrait la dernière fois.
struct Connu {
    /// En microsecondes, comme Instagram.
    quand: i64,
    moi: bool,
    reactions: Vec<(String, u32, bool)>,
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
    /// Absences déjà vérifiées, pour ne pas relire la conversation sans fin.
    verifies: HashSet<String>,
    /// Conversations où un message manque : à relire avant de conclure.
    douteuses: HashSet<String>,
}

impl Vie {
    fn new(api: Api, e: Emetteur, rythme: Duration, tel: Telechargeur, fichier_rangees: PathBuf) -> Self {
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
            douteuses: HashSet::new(),
        }
    }

    /// ± 30 %, pour ne pas relever tous les comptes au même instant.
    fn prochaine(&self) -> Instant {
        Instant::now() + self.rythme.mul_f32(0.7 + f32::from(hasard::<1>()[0]) / 425.0)
    }

    async fn boucle(&mut self, ordres: &mut Ordres) -> Result<Fin, String> {
        let mut prochaine = self.prochaine();
        loop {
            let r = tokio::select! {
                _ = tokio::time::sleep_until(prochaine) => {
                    prochaine = self.prochaine();
                    match self.api.boite().await {
                        Ok(b) => { self.appliquer(&b, false); self.verifier().await }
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
                    Some(Commande::Envoyer { conv, local, media: Some(m), .. }) => { self.refuser_image(conv, local, m.genre); Ok(()) }
                    Some(Commande::Envoyer { conv, texte, local, media: None }) => self.envoyer(conv, texte, local).await,
                    Some(Commande::ChargerMedia { conv, id, media }) => {
                        if self.en_cours.insert((conv.clone(), id.clone())) {
                            self.telecharger(Pour::Message { conv, id, adresse: media.reference.clone(), relu: false }, media.reference);
                        }
                        Ok(())
                    }
                    Some(Commande::ChargerAvatar { conv }) => { self.charger_avatar(conv); Ok(()) }
                    Some(Commande::MarquerLu { conv }) => self.marquer_lu(&conv).await,
                    Some(Commande::ChargerHistorique { conv }) if chiffres(&conv) => {
                        self.lire_fil(&conv, true).await
                    }
                    Some(Commande::Supprimer { conv, id }) => self.supprimer(conv, id).await,
                    Some(Commande::Reagir { conv, id, .. }) => { self.refuser_reaction(conv, id); Ok(()) }
                    Some(Commande::Modifier { .. }) => {
                        self.e.emettre(Evenement::Avis("Lazarus ne sait pas encore modifier un message Instagram. Rien n'a changé.".into()));
                        Ok(())
                    }
                    Some(_) => Ok(()),
                }
            };
            if let Err(p) = r {
                return p.into();
            }
        }
    }

    async fn lire_fil(&mut self, conv: &str, histoire: bool) -> Result<(), Panne> {
        let v = self.api.appel(Method::GET, &format!("direct_v2/threads/{conv}/?limit=20"), None).await?;
        self.fil(&v["thread"], &texte(&v["thread"]["viewer_id"]), histoire, true);
        Ok(())
    }

    /// Relit une conversation où un message manque. Une seule par relève : aucune urgence.
    async fn verifier(&mut self) -> Result<(), Panne> {
        let Some(conv) = self.douteuses.iter().next().cloned() else { return Ok(()) };
        self.douteuses.remove(&conv);
        self.lire_fil(&conv, false).await
    }

    /// Retire un de mes messages chez tout le monde.
    async fn supprimer(&mut self, conv: String, id: String) -> Result<(), Panne> {
        let autrui = self.connus.get(&conv).and_then(|l| l.get(&id)).is_some_and(|c| !c.moi);
        if autrui || !chiffres(&conv) || !chiffres(&id) {
            self.e.emettre(Evenement::Avis("Ce message ne peut pas être supprimé sur Instagram.".into()));
            return Ok(());
        }
        match self.api.appel(Method::POST, &format!("direct_v2/threads/{conv}/items/{id}/delete/"), Some(&[])).await {
            Ok(_) => {
                self.retirer(&conv, id);
                Ok(())
            }
            Err(p) => {
                // Réponse perdue ou refus : le message reste affiché, car il est peut-être encore chez l'autre.
                self.e
                    .emettre(Evenement::Avis("Instagram n'a pas confirmé la suppression. Le message est peut-être encore visible.".into()));
                match p {
                    Panne::Passagere(_) => Ok(()),
                    p => Err(p),
                }
            }
        }
    }

    fn retirer(&mut self, conv: &str, id: String) {
        if let Some(l) = self.connus.get_mut(conv) {
            l.remove(&id);
        }
        self.retires.insert(id.clone());
        self.e.emettre(Evenement::Supprime { conv: Some(conv.into()), id });
    }

    /// La seule route décrite pour un cookie de navigateur demande les jetons internes d'une page du site ; l'autre est
    /// celle de l'appli mobile. L'interface a déjà affiché la réaction : on remet ce qu'Instagram montre.
    fn refuser_reaction(&self, conv: String, id: String) {
        self.e.emettre(Evenement::Avis("Lazarus ne sait pas encore réagir sur Instagram. Rien n'est parti.".into()));
        self.e.emettre(Evenement::Reaction { conv: conv.clone(), id: id.clone(), auteur: String::new(), emoji: String::new() });
        if let Some(c) = self.connus.get(&conv).and_then(|l| l.get(&id)).filter(|c| !c.reactions.is_empty()) {
            self.e.emettre(Evenement::Reactions { conv, id, liste: c.reactions.clone() });
        }
    }

    /// Réactions et modifications : n'annonce que ce qui a changé depuis la dernière fois.
    fn suivre(&mut self, conv: &str, id: String, i: &Value, moi: &str) {
        let modifs = texte(&i["edit_count"]).parse().unwrap_or(0);
        let neuf = Connu { quand: micros(i), moi: texte(&i["user_id"]) == moi, reactions: reactions(i, moi), modifs };
        let connu = self.connus.entry(conv.into()).or_default().entry(id.clone());
        let (avant, deja) = match connu {
            Entry::Occupied(mut o) => (Some(o.insert(neuf)), o.into_mut()),
            Entry::Vacant(v) => (None, v.insert(neuf)),
        };
        // Première fois dans cette session : la base a pu garder un état ancien, même s'il n'y a plus de réaction.
        if avant.as_ref().is_none_or(|a| a.reactions != deja.reactions) {
            self.e.emettre(Evenement::Reactions { conv: conv.into(), id: id.clone(), liste: deja.reactions.clone() });
        }
        if modifs > avant.map_or(0, |a| a.modifs)
            && i["item_type"] == "text"
            && let Some((texte, _)) = contenu(i)
        {
            self.e.emettre(Evenement::Modifie { conv: conv.into(), id, texte });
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
            } else if self.verifies.insert(id) {
                self.douteuses.insert(conv.into());
            }
        }
    }

    fn telecharger(&mut self, pour: Pour, adresse: String) {
        let (tel, avatar) = (self.tel.clone(), matches!(pour, Pour::Avatar { .. }));
        let places = if avatar { self.place_avatar.clone() } else { self.places.clone() };
        self.taches.spawn(async move {
            let _place = places.acquire_owned().await;
            let res = tel.lire(&adresse).await;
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
            (Pour::Message { conv, id, adresse, relu: false }, Err(Rate::Expiree)) => {
                // Une panne ici arrête la session, qui rend alors toutes les images en cours.
                match self.relire(&conv, &id).await?.filter(|n| *n != adresse) {
                    Some(n) => self.telecharger(Pour::Message { conv, id, adresse: n.clone(), relu: true }, n),
                    None => self.media_echec(conv, id),
                }
            }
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
            let suite = if c.is_empty() { c } else { format!("&direction=older&cursor={c}") };
            let v = self.api.appel(Method::GET, &format!("direct_v2/threads/{conv}/?limit=20{suite}"), None).await?;
            let f = &v["thread"];
            for i in f["items"].as_array().into_iter().flatten() {
                if let Some((_, Some(m))) = contenu(i) {
                    r.adresses.insert(texte(&i["item_id"]), m.reference);
                }
            }
            let sur = |c: &String| !c.is_empty() && c.len() < 500 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_=".contains(&b));
            r.suite = Some(texte(&f["oldest_cursor"])).filter(|c| f["has_older"] == true && sur(c));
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

    /// L'ancienne route web (`configure_photo`) est fermée. Les deux qui la remplacent demandent de se faire passer pour
    /// l'appli mobile, ou les jetons internes d'une page du site : on refuse donc avant tout appel, légende comprise.
    fn refuser_image(&self, conv: String, local: String, g: Genre) {
        echec(&self.e, conv, local);
        let quoi = if g == Genre::Gif { "de GIF" } else { "d'images" };
        let avis = format!("Lazarus ne sait pas encore envoyer {quoi} sur Instagram. Rien n'est parti, légende comprise.");
        self.e.emettre(Evenement::Avis(avis));
    }

    async fn envoyer(&mut self, conv: String, t: String, local: String) -> Result<(), Panne> {
        if !chiffres(&conv) {
            echec(&self.e, conv, local);
            return Ok(());
        }
        let contexte = (u64::from_ne_bytes(hasard()) >> 1).to_string();
        let fils = format!("[{conv}]");
        let forme = [
            ("action", "send_item"),
            ("thread_ids", &fils),
            ("text", &t),
            ("client_context", &contexte),
            ("mutation_token", &contexte),
            ("offline_threading_id", &contexte),
        ];
        match self.api.appel(Method::POST, "direct_v2/threads/broadcast/text/", Some(&forme)).await {
            Ok(v) => {
                let id = texte(&v["payload"]["item_id"]);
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
                Err(p)
            }
        }
    }

    async fn marquer_lu(&mut self, conv: &str) -> Result<(), Panne> {
        let Some(id) = self.derniers.get(conv).filter(|i| chiffres(i) && chiffres(conv)) else { return Ok(()) };
        if !self.non_lus.remove(conv) {
            return Ok(()); // déjà lu : pas d'appel inutile
        }
        let forme = [("action", "mark_seen"), ("thread_id", conv), ("item_id", id.as_str())];
        match self.api.appel(Method::POST, &format!("direct_v2/threads/{conv}/items/{id}/seen/"), Some(&forme)).await {
            Err(Panne::Passagere(_)) => Ok(()), // un accusé perdu ne vaut pas une coupure
            r => r.map(drop),
        }
    }

    fn appliquer(&mut self, v: &Value, debut: bool) {
        let moi = texte(&v["viewer"]["pk"]);
        for f in v["inbox"]["threads"].as_array().into_iter().flatten() {
            self.fil(f, &moi, debut, false);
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

        // Un groupe a parfois une image ; à deux, c'est la photo de l'autre.
        let photo = match &f["users"][0] {
            _ if groupe => contenu::image(&f["thread_image"], Genre::Image).map(|m| m.reference),
            u if u["has_anonymous_profile_picture"] == true => None,
            u => Some(texte(&u["profile_pic_url"])),
        };
        self.voir_photo(&conv, photo);

        // Reçus du plus récent au plus ancien.
        let items: Vec<&Value> = f["items"].as_array().into_iter().flatten().collect();
        if let Some(i) = items.iter().find(|i| texte(&i["user_id"]) != moi) {
            self.derniers.insert(conv.clone(), texte(&i["item_id"]));
        }
        self.absences(&conv, &items, page);
        for i in items.iter().rev() {
            let id = texte(&i["item_id"]);
            if id.is_empty() || self.retires.contains(&id) || !self.vus.insert(id.clone()) {
                continue;
            }
            let Some((t, media)) = contenu(i) else { continue };
            let auteur = texte(&i["user_id"]);
            let de_moi = auteur == moi;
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
            self.e.emettre(Evenement::Message { msg, nouveau: !histoire && !de_moi });
        }
        // Après les messages : une réaction ne s'attache qu'à un message déjà enregistré.
        for i in items.iter().filter(|i| contenu(i).is_some()) {
            let id = texte(&i["item_id"]);
            if !id.is_empty() && !self.retires.contains(&id) {
                self.suivre(&conv, id, i, &moi);
            }
        }
        // Lu par l'autre, à deux seulement.
        if let (false, Some(autre)) = (groupe, gens.keys().next()) {
            let vu = date(&f["last_seen_at"][autre]["timestamp"]);
            for i in items.iter().filter(|i| texte(&i["user_id"]) == moi && date(&i["timestamp"]) <= vu) {
                self.e.emettre(Evenement::Accuse { conv: conv.clone(), local: texte(&i["item_id"]), distant: None, etat: Etat::Lu });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lazarus_core::base::Base;
    use lazarus_core::hub::{Hub, Releve};
    use lazarus_core::modele::Media;
    use lazarus_core::pilote::Pilote;
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const COOKIE: &str = "1000%3AAbCdEfGhIjKlMn%3A12%3AAYxyz";

    #[test]
    fn reponses_jugees() {
        let arret = |s, v: Value| match juger(s, v.to_string().as_bytes()) {
            Err(Panne::Arret { efface, .. }) => Some(efface),
            _ => None,
        };
        assert_eq!(arret(400, json!({"message": "challenge_required"})), Some(false));
        assert_eq!(arret(400, json!({"message": "checkpoint_required", "status": "fail"})), Some(false));
        assert_eq!(arret(400, json!({"message": "feedback_required", "spam": true})), Some(false));
        assert_eq!(arret(403, json!({"message": "login_required"})), Some(true));
        assert_eq!(arret(302, json!(null)), Some(true));
        assert!(matches!(juger(429, b""), Err(Panne::Passagere(_))));
        assert!(matches!(juger(200, b"<html>"), Err(Panne::Passagere(_))));
        assert!(juger(200, br#"{"status":"ok"}"#).is_ok());
    }

    /// État du faux site, que le test fait évoluer.
    #[derive(Default)]
    struct Site {
        items: Vec<Value>,
        bloque: bool,
        /// Nom du fichier de la photo de profil ; vide : la personne n'en a pas.
        photo: String,
        /// Images servies ; toute autre adresse a « expiré ».
        images: Vec<String>,
        /// La boîte de réception oublie ce message, que la conversation montre toujours.
        cache: String,
        refus: bool,
        /// Première ligne de chaque requête reçue.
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
                    e.vues.push(req.lines().next().unwrap().to_string());
                    if let Some(chemin) = req.strip_prefix("GET /img/") {
                        let bas = req.to_lowercase();
                        assert!(
                            !bas.contains("cookie") && !bas.contains("sessionid") && !bas.contains("x-ig-") && !req.contains(COOKIE),
                            "{req}"
                        );
                        let nom = chemin.split(' ').next().unwrap();
                        if e.images.iter().any(|i| i == nom) { (200, format!("GIF89a {nom}")) } else { (403, String::new()) }
                    } else {
                        assert!(
                            req.contains(&format!("ds_user_id=1000; sessionid={COOKIE}\r\n")) && req.contains("cookie: csrftoken="),
                            "{req}"
                        );
                        if e.bloque {
                            (400, json!({"message": "challenge_required", "status": "fail"}).to_string())
                        } else if req.starts_with("POST /api/v1/direct_v2/threads/broadcast/text/ ") {
                            assert!(req.contains("text=salut+%26+%C3%A0+toi") && req.contains("thread_ids=%5B77%5D"), "{req}");
                            let envoye = json!({"item_id": "3", "user_id": 1000, "timestamp": 3_000_000, "item_type": "text", "text": "salut & à toi"});
                            e.items.insert(0, envoye);
                            (200, json!({"status": "ok", "payload": {"item_id": "3"}}).to_string())
                        } else if req.starts_with("POST ") {
                            let id = req.strip_prefix("POST /api/v1/direct_v2/threads/77/items/").and_then(|r| r.split_once("/delete/ "));
                            let id = id.expect("route inconnue").0;
                            if e.refus {
                                (400, json!({"status": "fail"}).to_string())
                            } else {
                                e.items.retain(|i| i["item_id"] != id);
                                (200, json!({"status": "ok"}).to_string())
                            }
                        } else {
                            // La page suivante ne contient que l'image ancienne.
                            let suite = req.contains("cursor=c1");
                            let items = if suite { vec![photo("0", 500_000, &format!("{ici}/img/ancienne"))] } else { e.items.clone() };
                            let boite = req.starts_with("GET /api/v1/direct_v2/inbox/");
                            let items: Vec<Value> = items.into_iter().filter(|i| !boite || i["item_id"] != e.cache.as_str()).collect();
                            let fil = json!({"thread_id": "77", "thread_title": "noor", "is_group": false, "read_state": 1,
                                "users": [{"pk": "2000", "username": "noor", "full_name": "Noor", "has_anonymous_profile_picture": e.photo.is_empty(),
                                    "profile_pic_url": format!("{ici}/img/{}?signature={}", e.photo, e.vues.len())}],
                                "last_seen_at": {"2000": {"timestamp": "3000000"}}, "items": items, "has_older": !suite, "oldest_cursor": "c1"});
                            let v = json!({"status": "ok", "viewer": {"pk": 1000, "username": "moi"}, "inbox": {"threads": [fil]}, "thread": fil});
                            (200, v.to_string())
                        }
                    }
                };
                let _ = s
                    .write_all(format!("HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{v}", v.len()).as_bytes())
                    .await;
            }
        });
        url
    }

    fn recu(id: &str, t: i64, x: &str) -> Value {
        json!({"item_id": id, "user_id": 2000, "timestamp": t, "item_type": "text", "text": x})
    }

    fn photo(id: &str, t: i64, adresse: &str) -> Value {
        json!({"item_id": id, "user_id": 2000, "timestamp": t, "item_type": "media", "media": {"media_type": 1,
            "image_versions2": {"candidates": [{"url": adresse, "width": 640, "height": 480}]}}})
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
    async fn adresses_et_refus_expliques() {
        let a = Acces::lire(COOKIE).unwrap();
        let bon = site(Arc::new(Mutex::new(Site { items: vec![recu("1", 1_000_000, "a")], ..Default::default() }))).await;
        let (absent, _) = mur(404, "<html>").await;
        let (ferme, _) = mur(403, r#"{"message":"login_required"}"#).await;
        // La première adresse ne sert pas les messages : la seconde prend le relais, pour toute la session.
        for mauvais in [&absent, &ferme] {
            let (api, _) = Api::ouvrir(&[mauvais.clone(), bon.clone()], &a).await.ok().unwrap();
            assert_eq!(api.site, bon);
        }
        let echec = async |l: &[String]| Api::ouvrir(l, &a).await.err().unwrap();
        assert!(matches!(echec(&[absent.clone(), ferme.clone()]).await, Panne::Arret { efface: true, .. }));
        assert!(matches!(echec(&[absent.clone(), absent.clone()]).await, Panne::Passagere(_)));
        // Vérification demandée : la seconde adresse n'est même pas essayée.
        let (garde, _) = mur(400, r#"{"message":"challenge_required"}"#).await;
        let (jamais, visites) = mur(200, r#"{"status":"ok"}"#).await;
        assert!(matches!(echec(&[garde, jamais]).await, Panne::Arret { efface: false, .. }));
        assert_eq!(*visites.lock().unwrap(), 0);

        // Un cookie refusé ramène à la question, avec la raison.
        let d = std::env::temp_dir().join(format!("lazarus-ig-{:x}", u64::from_ne_bytes(hasard())));
        let ig = Instagram { fichier: d.join("instagram.json"), sites: vec![absent], rythme: Duration::from_secs(9), permis: |_| false };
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
        let ig = Instagram { fichier: d.join("instagram.json"), sites: vec![url.into()], rythme: Duration::from_millis(150), permis };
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
        let etat = Arc::new(Mutex::new(Site { items: vec![recu("1", 1_000_000, "coucou")], ..Default::default() }));
        let (mut hub, d) = relier(&site(etat.clone()).await).await;
        let c = IdConv::new(Reseau::Instagram, "77");
        let l = hub.conversations().unwrap();
        assert_eq!((l[0].titre.as_str(), l[0].non_lus, l[0].apercu.as_str()), ("Noor", 1, "coucou"));

        etat.lock().unwrap().items.insert(0, recu("2", 2_000_000, "tu es là ?"));
        attendre(&mut hub, "message en direct", |_, r| r.nouveaux.len() == 1 && r.nouveaux[0].texte == "tu es là ?").await;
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
    async fn images_recues_et_envoi_refuse() {
        let etat = Arc::new(Mutex::new(Site { images: ["neuve", "ancienne"].map(String::from).into(), ..Default::default() }));
        let url = site(etat.clone()).await;
        etat.lock().unwrap().items =
            vec![photo("2", 2_000_000, &format!("{url}/img/neuve")), photo("1", 1_000_000, &format!("{url}/img/perdue"))];
        let (mut hub, d) = relier(&url).await;
        let c = IdConv::new(Reseau::Instagram, "77");
        assert_eq!(hub.conversations().unwrap()[0].apercu, "Photo");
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
        assert_eq!((vue("/img/perdue"), vue("threads/77/")), (1, 2), "une seule relecture pour les trois");

        // Envoi d'image : refusé sans aucun appel, légende comprise.
        let fichier = Some(hub.medias().ranger(Reseau::Instagram, b"GIF89a").unwrap());
        let m = Media { genre: Genre::Image, largeur: 1, hauteur: 1, reference: String::new(), fichier };
        hub.envoyer_media(&c, "regarde", Some(m)).unwrap();
        attendre(&mut hub, "refus", |h, r| {
            r.avis.len() == 1 && h.base().messages(&c, 9).unwrap().iter().any(|m| m.texte == "regarde" && m.etat == Etat::Echec)
        })
        .await;
        assert_eq!(vue("POST"), 0);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn photo_de_profil() {
        let images = ["a.jpg", "b.jpg"].iter().flat_map(|n| (0..200).map(move |i| format!("{n}?signature={i}"))).collect();
        let etat =
            Arc::new(Mutex::new(Site { images, photo: "a.jpg".into(), items: vec![recu("1", 1_000_000, "a")], ..Default::default() }));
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
        etat.lock().unwrap().photo.clear();
        attendre(&mut hub, "photo retirée", |h, _| avatar(h).is_empty()).await;
        hub.deconnecter(Reseau::Instagram).unwrap();
        attendre(&mut hub, "déconnexion", |h, _| h.etat(Reseau::Instagram) == EtatConnexion::Absent).await;
        assert!(!d.join("instagram-photos.json").exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reactions_modifications_retraits() {
        let texte = |id: &str, qui: i64, x: &str| json!({"item_id": id, "user_id": qui, "timestamp": id.parse::<i64>().unwrap() * 1_000_000, "item_type": "text", "text": x});
        let items = vec![texte("5", 2000, "e"), texte("4", 1000, "d"), texte("3", 2000, "c"), texte("2", 1000, "b"), texte("1", 2000, "a")];
        let etat = Arc::new(Mutex::new(Site { items, ..Default::default() }));
        let (mut hub, d) = relier(&site(etat.clone()).await).await;
        let c = IdConv::new(Reseau::Instagram, "77");
        let ids = |h: &Hub| h.base().messages(&c, 9).unwrap().into_iter().map(|m| m.id).collect::<Vec<_>>();
        let notes = |h: &Hub, id: &str| h.base().notes(&c).unwrap().remove(id).unwrap_or_default();
        let vues = |n: &str| etat.lock().unwrap().vues.iter().filter(|v| v.contains(n)).count();
        let coeur = vec![("❤".to_string(), 1, false)];
        assert_eq!(ids(&hub), ["1", "2", "3", "4", "5"]);

        // Réaction ajoutée, message modifié, puis réaction retirée.
        etat.lock().unwrap().items[1]["reactions"] = json!({"emojis": [{"sender_id": 2000, "emoji": "❤"}]});
        attendre(&mut hub, "réaction", |h, _| notes(h, "4").reactions == coeur).await;
        {
            let mut e = etat.lock().unwrap();
            e.items[2]["text"] = json!("c corrigé");
            e.items[2]["edit_count"] = json!(1);
        }
        attendre(&mut hub, "modifié", |h, _| notes(h, "3").modifie && h.base().message(&c, "3").unwrap().unwrap().texte == "c corrigé")
            .await;
        // Rien n'a changé : la base n'est plus touchée. Une réaction posée à la main le montre.
        hub.base().reagir(&c, "5", "témoin", "👍").unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.relever();
        assert_eq!(notes(&hub, "5").reactions.len(), 1);

        // Ma réaction et ma modification sont refusées sans appel, et l'état d'Instagram revient.
        hub.reagir(&c, "4", "😂").unwrap();
        hub.commander(Reseau::Instagram, Commande::Modifier { conv: "77".into(), id: "2".into(), texte: "z".into() });
        attendre(&mut hub, "refus", |h, r| r.avis.len() == 2 && notes(h, "4").reactions == coeur).await;
        assert_eq!(vues("POST"), 0);
        etat.lock().unwrap().items[1]["reactions"] = json!(null);
        attendre(&mut hub, "réaction retirée", |h, _| notes(h, "4").reactions.is_empty()).await;

        // Absent de la boîte mais présent dans la conversation : gardé, et relu une seule fois.
        etat.lock().unwrap().cache = "3".into();
        attendre(&mut hub, "relecture", |_, _| vues("threads/77/") == 1).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.relever();
        assert_eq!((ids(&hub).len(), vues("threads/77/")), (5, 1));
        // Aux deux bords : aucune conclusion. Au milieu : retiré.
        etat.lock().unwrap().items.retain(|i| i["item_id"] != "1" && i["item_id"] != "5");
        tokio::time::sleep(Duration::from_millis(500)).await;
        hub.relever();
        assert_eq!(ids(&hub).len(), 5);
        {
            let mut e = etat.lock().unwrap();
            e.items.retain(|i| i["item_id"] != "4");
            e.items.insert(0, texte("6", 2000, "f"));
        }
        // Le 5 aussi : il n'est plus au bord depuis l'arrivée du 6.
        attendre(&mut hub, "retraits", |h, _| ids(h) == ["1", "2", "3", "6"]).await;

        // Mes suppressions : celle d'un message reçu est refusée sans appel, un refus d'Instagram ne coupe rien.
        let supprimer = |h: &Hub, id: &str| h.commander(Reseau::Instagram, Commande::Supprimer { conv: "77".into(), id: id.into() });
        supprimer(&hub, "6");
        attendre(&mut hub, "pas à moi", |_, r| r.avis.len() == 1).await;
        assert_eq!(vues("POST"), 0);
        etat.lock().unwrap().refus = true;
        supprimer(&hub, "2");
        attendre(&mut hub, "refusée", |_, r| r.avis.len() == 1).await;
        assert!(ids(&hub).contains(&"2".to_string()) && matches!(hub.etat(Reseau::Instagram), EtatConnexion::Connecte { .. }));
        etat.lock().unwrap().refus = false;
        supprimer(&hub, "2");
        attendre(&mut hub, "supprimé", |h, _| ids(h) == ["1", "3", "6"]).await;
        // Vérification demandée pendant une suppression : tout s'arrête.
        etat.lock().unwrap().bloque = true;
        supprimer(&hub, "2");
        attendre(&mut hub, "arrêt", |h, _| matches!(h.etat(Reseau::Instagram), EtatConnexion::Erreur(_))).await;
        std::fs::remove_dir_all(d).unwrap();
    }
}
