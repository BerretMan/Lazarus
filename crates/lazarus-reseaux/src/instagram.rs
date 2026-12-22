//! Messages privés Instagram par l'interface du site web, avec le cookie de session du navigateur.
//! Interface non documentée : elle peut changer sans prévenir, et le compte peut être suspendu.
//! D'où un rythme lent, aucune relance insistante, et l'arrêt complet à la moindre demande de vérification.
use lazarus_core::connecteur::{Commande, Emetteur, EtatConnexion, Evenement};
use lazarus_core::dossiers::ecrire_prive;
use lazarus_core::modele::{Conversation, Etat, IdConv, Message, Reseau};
use lazarus_core::pilote::{Fin, Ordres, Session, demander, echec};
use reqwest::{Method, header, redirect};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

const SITE: &str = "https://www.instagram.com";
/// Les routes des messages répondent ici ; sur `www`, elles donnent 404 (constaté sans compte, décembre 2026).
const API: &str = "https://i.instagram.com";
/// Identifiant public de l'application web, le même pour tous.
const APP: &str = "936619743392459";
const NAVIGATEUR: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
const MAX_REPONSE: usize = 8 * 1024 * 1024;

pub struct Instagram {
    fichier: PathBuf,
    site: String,
    /// Intervalle moyen entre deux relèves.
    rythme: Duration,
}

impl Instagram {
    pub fn new(dossier: &Path) -> Self {
        Self { fichier: dossier.join("instagram.json"), site: API.into(), rythme: Duration::from_secs(45) }
    }
}

fn hasard<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    let _ = getrandom::fill(&mut b);
    b
}

/// Accepte la valeur seule de `sessionid`, ou toute une ligne de cookies.
fn lire_cookie(s: &str) -> Option<String> {
    let v = s.split(';').map(str::trim).find_map(|p| p.strip_prefix("sessionid=")).unwrap_or(s.trim()).trim_matches('"');
    let sur = |c: char| c.is_ascii_alphanumeric() || "%:-_.".contains(c);
    // La valeur commence par l'identifiant du compte : « 123456%3A… ».
    (v.len() >= 20 && v.len() < 500 && v.chars().all(sur) && !compte(v).is_empty()).then(|| v.to_string())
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

/// Dates en microsecondes.
fn date(v: &Value) -> i64 {
    texte(v).parse::<i64>().unwrap_or(0) / 1000
}

fn contenu(i: &Value) -> Option<String> {
    let t = |v: &Value| texte(v).trim().to_string();
    let genre = i["item_type"].as_str().unwrap_or_default();
    let etiquette = match genre {
        "text" => return Some(t(&i["text"])).filter(|t| !t.is_empty()),
        "link" => return Some(t(&i["link"]["text"])).filter(|t| !t.is_empty()),
        "like" => return Some("❤".into()),
        "action_log" | "video_call_event" | "" => return None,
        "media" | "raven_media" => "[photo ou vidéo]",
        "voice_media" => "[vocal]",
        "animated_media" => "[GIF]",
        "reel_share" | "story_share" | "xma_story_share" | "xma_reel_mention" => "[story]",
        "clip" | "xma_clip" => "[reel]",
        "media_share" | "xma_media_share" => "[publication]",
        "profile" | "xma_profile" => "[profil]",
        "location" => "[position]",
        _ => "[contenu à voir sur Instagram]",
    };
    let suite = [&i["text"], &i["reel_share"]["text"], &i["story_share"]["text"]].map(t).into_iter().find(|t| !t.is_empty());
    Some(suite.map_or_else(|| etiquette.into(), |s| format!("{etiquette} {s}")))
}

struct Api {
    http: reqwest::Client,
    site: String,
    cookie: String,
    jeton: String,
}

impl Api {
    fn new(site: &str, cookie: String) -> Result<Self, String> {
        let http = lazarus_core::net::client_builder()
            .user_agent(NAVIGATEUR)
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        let jeton = hasard::<16>().iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self { http, site: site.into(), cookie, jeton })
    }

    async fn appel(&self, m: Method, chemin: &str, forme: Option<&[(&str, &str)]>) -> Result<Value, Panne> {
        // Sans l'erreur d'origine : elle contient l'adresse, donc l'identifiant de la conversation.
        let coupe = |_: reqwest::Error| Panne::Passagere("Instagram injoignable.".into());
        let cookies = format!("sessionid={}; ds_user_id={}; csrftoken={}", self.cookie, compte(&self.cookie), self.jeton);
        let mut cookies = header::HeaderValue::from_str(&cookies).map_err(|_| Panne::Passagere("Cookie invalide.".into()))?;
        cookies.set_sensitive(true);
        let mut r = self
            .http
            .request(m, format!("{}/api/v1/{chemin}", self.site))
            .header(header::COOKIE, cookies)
            .header(header::REFERER, format!("{SITE}/direct/inbox/"))
            .header("x-ig-app-id", APP)
            .header("x-csrftoken", &self.jeton)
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

impl Session for Instagram {
    fn enregistree(&self) -> bool {
        self.fichier.exists()
    }

    fn effacer(&self) {
        // Pas de déconnexion côté Instagram : elle fermerait aussi la session du navigateur, qui partage ce cookie.
        let _ = std::fs::remove_file(&self.fichier);
    }

    async fn vivre(self: Arc<Self>, mut ordres: Ordres, e: Emetteur) -> Result<Fin, String> {
        let connu = std::fs::read(&self.fichier).ok().and_then(|b| serde_json::from_slice::<String>(&b).ok());
        let cookie = match connu.as_deref().and_then(lire_cookie) {
            Some(c) => c,
            None => {
                let mut aide = "Dans votre navigateur, connecté à instagram.com : touche F12, onglet Stockage ou Application, \
                                Cookies, puis copiez la valeur de « sessionid ». Elle donne accès au compte : ne la donnez à personne.";
                loop {
                    let Some(c) = demander(&mut ordres, &e, "Cookie de session", aide, true).await else { return Ok(Fin::Deconnecte) };
                    match lire_cookie(&c) {
                        Some(c) => break c,
                        None => aide = "Ce n'est pas un cookie « sessionid ». Il commence par des chiffres, suivis de %3A.",
                    }
                }
            }
        };
        let mut v = Vie { api: Api::new(&self.site, cookie.clone())?, e, rythme: self.rythme, ..Vie::vide()? };
        let boite = match v.api.boite().await {
            Ok(b) => b,
            Err(p) => return p.into(),
        };
        let b = serde_json::to_vec(&cookie).map_err(|x| x.to_string())?;
        ecrire_prive(&self.fichier, &b).map_err(|x| x.to_string())?;
        v.appliquer(&boite, true);
        let nom = texte(&boite["viewer"]["username"]);
        v.e.etat(EtatConnexion::Connecte { compte: if nom.is_empty() { "Instagram".into() } else { nom } });
        v.boucle(&mut ordres).await
    }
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
}

impl Vie {
    fn vide() -> Result<Self, String> {
        let (tx, _) = std::sync::mpsc::channel();
        Ok(Self {
            api: Api::new(API, String::new())?,
            e: Emetteur::new(Reseau::Instagram, tx, Arc::new(|| {})),
            rythme: Duration::ZERO,
            vus: HashSet::new(),
            non_lus: HashSet::new(),
            derniers: HashMap::new(),
            partis: HashMap::new(),
        })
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
                        Ok(b) => { self.appliquer(&b, false); Ok(()) }
                        Err(p) => Err(p),
                    }
                }
                c = ordres.recv() => match c {
                    None => return Err("appli fermée".into()),
                    Some(Commande::Deconnecter) => return Ok(Fin::Deconnecte),
                    Some(Commande::Envoyer { conv, texte, local, .. }) => self.envoyer(conv, texte, local).await,
                    Some(Commande::MarquerLu { conv }) => self.marquer_lu(&conv).await,
                    Some(Commande::ChargerHistorique { conv }) if chiffres(&conv) => {
                        match self.api.appel(Method::GET, &format!("direct_v2/threads/{conv}/?limit=20"), None).await {
                            Ok(v) => { self.fil(&v["thread"], &texte(&v["thread"]["viewer_id"]), true); Ok(()) }
                            Err(p) => Err(p),
                        }
                    }
                    Some(_) => Ok(()),
                }
            };
            if let Err(p) = r {
                return p.into();
            }
        }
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
            self.fil(f, &moi, debut);
        }
    }

    /// `histoire` : messages déjà anciens, sans notification.
    fn fil(&mut self, f: &Value, moi: &str, histoire: bool) {
        let conv = texte(&f["thread_id"]);
        if !chiffres(&conv) {
            return;
        }
        let moi = if moi.is_empty() { compte(&self.api.cookie) } else { moi.to_string() };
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

        // Reçus du plus récent au plus ancien.
        let items: Vec<&Value> = f["items"].as_array().into_iter().flatten().collect();
        if let Some(i) = items.iter().find(|i| texte(&i["user_id"]) != moi) {
            self.derniers.insert(conv.clone(), texte(&i["item_id"]));
        }
        for i in items.iter().rev() {
            let id = texte(&i["item_id"]);
            if id.is_empty() || !self.vus.insert(id.clone()) {
                continue;
            }
            let Some(t) = contenu(i) else { continue };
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
                media: None,
            };
            self.e.emettre(Evenement::Message { msg, nouveau: !histoire && !de_moi });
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
    use lazarus_core::hub::Hub;
    use lazarus_core::pilote::Pilote;
    use serde_json::json;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const COOKIE: &str = "1000%3AAbCdEfGhIjKlMn%3A12%3AAYxyz";

    #[test]
    fn cookie() {
        assert_eq!(lire_cookie(COOKIE).as_deref(), Some(COOKIE));
        assert_eq!(lire_cookie(&format!("mid=abc; sessionid={COOKIE}; rur=x")).as_deref(), Some(COOKIE));
        for x in ["", "bonjour", "motdepasse-assez-long-ici", "1000%3Aabc\r\nX: injecté-dans-l-en-tête", "12345678901234567890123"] {
            assert_eq!(lire_cookie(x), None, "{x}");
        }
    }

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

    #[test]
    fn contenus() {
        let c = |v: Value| contenu(&v);
        assert_eq!(c(json!({"item_type": "text", "text": "yo"})).as_deref(), Some("yo"));
        assert_eq!(c(json!({"item_type": "voice_media"})).as_deref(), Some("[vocal]"));
        assert_eq!(c(json!({"item_type": "reel_share", "reel_share": {"text": "joli"}})).as_deref(), Some("[story] joli"));
        assert_eq!(c(json!({"item_type": "nouveauté"})).as_deref(), Some("[contenu à voir sur Instagram]"));
        assert_eq!(c(json!({"item_type": "action_log"})), None);
    }

    /// Faux site : une conversation, dont le contenu évolue avec les envois.
    async fn site(items: Arc<Mutex<Vec<Value>>>, bloque: Arc<Mutex<bool>>) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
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
                assert!(req.contains(&format!("sessionid={COOKIE}; ds_user_id=1000; csrftoken=")));
                let (code, v) = if *bloque.lock().unwrap() {
                    (400, json!({"message": "challenge_required", "status": "fail"}))
                } else if req.starts_with("POST /api/v1/direct_v2/threads/broadcast/text/ ") {
                    assert!(req.contains("text=salut+%26+%C3%A0+toi") && req.contains("thread_ids=%5B77%5D"), "{req}");
                    items.lock().unwrap().insert(
                        0,
                        json!({"item_id": "3", "user_id": 1000, "timestamp": 3_000_000, "item_type": "text", "text": "salut & à toi"}),
                    );
                    (200, json!({"status": "ok", "payload": {"item_id": "3"}}))
                } else {
                    let fil = json!({"thread_id": "77", "thread_title": "noor", "is_group": false, "read_state": 1,
                        "users": [{"pk": "2000", "username": "noor", "full_name": "Noor"}],
                        "last_seen_at": {"2000": {"timestamp": "3000000"}}, "items": *items.lock().unwrap()});
                    (200, json!({"status": "ok", "viewer": {"pk": 1000, "username": "moi"}, "inbox": {"threads": [fil]}, "thread": fil}))
                };
                let v = v.to_string();
                let _ = s
                    .write_all(format!("HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{v}", v.len()).as_bytes())
                    .await;
            }
        });
        url
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn parcours_complet() {
        let recu = |id: &str, t: i64, x: &str| json!({"item_id": id, "user_id": 2000, "timestamp": t, "item_type": "text", "text": x});
        let items = Arc::new(Mutex::new(vec![recu("1", 1_000_000, "coucou")]));
        let bloque = Arc::new(Mutex::new(false));
        let url = site(items.clone(), bloque.clone()).await;
        let d = std::env::temp_dir().join(format!("lazarus-ig-{:x}", u64::from_ne_bytes(hasard())));
        std::fs::create_dir_all(&d).unwrap();
        let ig = Instagram { fichier: d.join("instagram.json"), site: url, rythme: Duration::from_millis(150) };
        let mut hub = Hub::new(Base::memoire().unwrap(), Arc::new(|| {})).unwrap();
        hub.ajouter(Box::new(Pilote::new(ig, hub.emetteur(Reseau::Instagram), &tokio::runtime::Handle::current())));
        let c = IdConv::new(Reseau::Instagram, "77");
        let mut nouveaux = vec![];
        let mut attendre = async |hub: &mut Hub, quoi: &str, f: &dyn Fn(&Hub, &[Message]) -> bool| {
            for _ in 0..300 {
                nouveaux.extend(hub.relever().nouveaux);
                if f(hub, &nouveaux) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("trop long : {quoi} ({:?})", hub.etat(Reseau::Instagram));
        };

        hub.commander(Reseau::Instagram, Commande::Connecter);
        attendre(&mut hub, "question", &|h, _| matches!(h.etat(Reseau::Instagram), EtatConnexion::Attend(d) if d.secret)).await;
        hub.commander(Reseau::Instagram, Commande::Repondre(COOKIE.into()));
        let relie = EtatConnexion::Connecte { compte: "moi".into() };
        attendre(&mut hub, "connexion", &|h, n| h.etat(Reseau::Instagram) == relie && n.is_empty()).await;
        let l = hub.conversations().unwrap();
        assert_eq!((l[0].titre.as_str(), l[0].non_lus, l[0].apercu.as_str()), ("Noor", 1, "coucou"));

        items.lock().unwrap().insert(0, recu("2", 2_000_000, "tu es là ?"));
        attendre(&mut hub, "message en direct", &|_, n| n.len() == 1 && n[0].texte == "tu es là ?").await;
        hub.envoyer(&c, "salut & à toi").unwrap();
        attendre(&mut hub, "lu", &|h, _| h.base().messages(&c, 9).unwrap().iter().any(|m| m.moi && m.etat == Etat::Lu)).await;
        tokio::time::sleep(Duration::from_millis(400)).await; // plusieurs relèves : aucun doublon
        hub.relever();
        assert_eq!(hub.base().messages(&c, 9).unwrap().len(), 3);

        *bloque.lock().unwrap() = true;
        attendre(&mut hub, "arrêt", &|h, _| matches!(h.etat(Reseau::Instagram), EtatConnexion::Erreur(t) if t.contains("vérification")))
            .await;
        std::fs::remove_dir_all(d).unwrap();
    }
}
