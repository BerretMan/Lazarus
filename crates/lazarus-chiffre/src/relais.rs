//! Client HTTP du relais. Le relais n'est jamais cru sur parole : réponses bornées, identifiants vérifiés.
use crate::coffre::{Adresse, Compte, Paquet, octets};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use reqwest::{Method, RequestBuilder, StatusCode, header, redirect};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::time::Duration;

/// Relais proposé d'office (`server/` déployé) : c'est ici, et seulement ici, que son adresse est écrite, par exemple
/// `https://lazarus-relais.<sous-domaine>.workers.dev`. Vide : l'appli demande l'adresse à l'inscription.
/// `LAZARUS_RELAIS`, au lancement puis à la compilation, passe avant.
pub const RELAIS_PUBLIC: &str = "https://lazarus-relais.cydera-classement.workers.dev";

const MAX_REPONSE: usize = 8 * 1024 * 1024;
/// Près d'un Mio sur un réseau mobile faible.
const DELAI_MORCEAU: Duration = Duration::from_secs(180);

#[derive(Debug)]
pub enum Panne {
    /// Réessayer plus tard.
    Passagere(String),
    /// Le relais a compris et refuse.
    Refus(StatusCode),
}

impl From<reqwest::Error> for Panne {
    fn from(e: reqwest::Error) -> Self {
        // Sans l'adresse : elle n'a rien à faire dans un journal ni à l'écran.
        log::debug!("relais : {}", e.without_url());
        Self::Passagere("Relais injoignable.".into())
    }
}

type Res<T> = Result<T, Panne>;

#[derive(Clone)]
pub struct Relais {
    http: reqwest::Client,
    /// HTTP/1.1, sans délai global : pour la WebSocket.
    long: reqwest::Client,
}

pub struct Enveloppe {
    pub id: String,
    pub corps: Vec<u8>,
}

impl Relais {
    pub fn new() -> Result<Self, String> {
        let b = || lazarus_core::net::client_builder().redirect(redirect::Policy::none()).connect_timeout(Duration::from_secs(15));
        Ok(Self {
            http: b().timeout(Duration::from_secs(30)).build().map_err(|e| e.to_string())?,
            long: b().http1_only().build().map_err(|e| e.to_string())?,
        })
    }

    async fn envoyer<T: DeserializeOwned>(&self, r: RequestBuilder) -> Res<T> {
        let mut r = r.send().await?;
        let s = r.status();
        if s.is_server_error() && s != StatusCode::INSUFFICIENT_STORAGE || s == StatusCode::TOO_MANY_REQUESTS {
            return Err(Panne::Passagere(format!("Relais indisponible ({}).", s.as_u16())));
        }
        if !s.is_success() {
            return Err(Panne::Refus(s));
        }
        let mut b = vec![];
        while let Some(c) = r.chunk().await? {
            if b.len() + c.len() > MAX_REPONSE {
                return Err(Panne::Passagere("Réponse du relais trop grosse.".into()));
            }
            b.extend_from_slice(&c);
        }
        serde_json::from_slice(&b).map_err(|_| Panne::Passagere("Réponse du relais illisible.".into()))
    }

    fn mien(&self, m: Method, c: &Compte, chemin: &str) -> RequestBuilder {
        self.http.request(m, format!("{}{chemin}", c.relais)).bearer_auth(&c.jeton)
    }

    pub async fn inscrire(&self, relais: &str, corps: &Value) -> Res<String> {
        #[derive(Deserialize)]
        struct R {
            id: String,
        }
        let r: R = self.envoyer(self.http.post(format!("{relais}/comptes")).json(corps)).await?;
        if octets::<16>(&r.id).is_none() {
            return Err(Panne::Passagere("Réponse du relais illisible.".into()));
        }
        Ok(r.id)
    }

    pub async fn desinscrire(&self, c: &Compte) -> Res<()> {
        self.envoyer::<Value>(self.mien(Method::DELETE, c, "/comptes")).await.map(drop)
    }

    /// Clés à usage unique restantes : (ec, kyber).
    pub async fn reserve(&self, c: &Compte) -> Res<(u32, u32)> {
        #[derive(Deserialize)]
        struct R {
            ec: u32,
            kyber: u32,
        }
        let r: R = self.envoyer(self.mien(Method::GET, c, "/cles")).await?;
        Ok((r.ec, r.kyber))
    }

    pub async fn publier(&self, c: &Compte, cles: &Value) -> Res<()> {
        self.envoyer::<Value>(self.mien(Method::PUT, c, "/cles").json(cles)).await.map(drop)
    }

    pub async fn cles(&self, a: &Adresse) -> Res<Paquet> {
        self.envoyer(self.http.post(format!("{}/cles/{}", a.relais, a.boite)).header("x-depot", &a.depot)).await
    }

    pub async fn deposer(&self, a: &Adresse, id: &str, corps: &str) -> Res<()> {
        let r = self.http.post(format!("{}/boite/{}", a.relais, a.boite)).header("x-depot", &a.depot);
        self.envoyer::<Value>(r.json(&json!({ "id": id, "corps": corps }))).await.map(drop)
    }

    pub async fn relever(&self, c: &Compte) -> Res<Vec<Enveloppe>> {
        #[derive(Deserialize)]
        struct M {
            id: String,
            corps: String,
        }
        #[derive(Deserialize)]
        struct R {
            messages: Vec<M>,
        }
        let r: R = self.envoyer(self.mien(Method::GET, c, "/boite")).await?;
        // Un corps illisible devient vide : il sera refusé puis effacé, au lieu de boucher la boîte.
        let lire = |m: M| octets::<16>(&m.id).map(|_| Enveloppe { id: m.id, corps: B64.decode(m.corps).unwrap_or_default() });
        Ok(r.messages.into_iter().filter_map(lire).collect())
    }

    pub async fn accuser(&self, c: &Compte, id: &str) -> Res<()> {
        self.envoyer::<Value>(self.mien(Method::DELETE, c, &format!("/boite/{id}"))).await.map(drop)
    }

    /// Dépose un morceau. Redéposer le même est sans effet.
    pub async fn deposer_morceau(&self, a: &Adresse, id: &str, n: usize, morceau: &[u8]) -> Res<()> {
        let r = self.http.post(format!("{}/fichiers/{}", a.relais, a.boite)).header("x-depot", &a.depot).timeout(DELAI_MORCEAU);
        self.envoyer::<Value>(r.json(&json!({ "id": id, "n": n, "corps": B64.encode(morceau) }))).await.map(drop)
    }

    pub async fn morceau(&self, c: &Compte, id: &str, n: usize) -> Res<Vec<u8>> {
        #[derive(Deserialize)]
        struct R {
            corps: String,
        }
        let r: R = self.envoyer(self.mien(Method::GET, c, &format!("/fichiers/{id}?n={n}")).timeout(DELAI_MORCEAU)).await?;
        // Illisible : vide, donc de la mauvaise taille, donc refusé par l'appelant.
        Ok(B64.decode(r.corps).unwrap_or_default())
    }

    pub async fn effacer_fichier(&self, c: &Compte, id: &str) -> Res<()> {
        self.envoyer::<Value>(self.mien(Method::DELETE, c, &format!("/fichiers/{id}"))).await.map(drop)
    }

    /// Reprend un fichier que j'ai déposé chez quelqu'un : connaître son nom, tiré au hasard, suffit à le prouver.
    pub async fn reprendre_fichier(&self, a: &Adresse, id: &str) -> Res<()> {
        let r = self.http.delete(format!("{}/fichiers/{}?id={id}", a.relais, a.boite)).header("x-depot", &a.depot);
        self.envoyer::<Value>(r).await.map(drop)
    }

    /// WebSocket qui signale l'arrivée d'un message (sans le contenir).
    pub async fn ecouter(&self, c: &Compte) -> Res<tokio_websockets::WebSocketStream<reqwest::Upgraded>> {
        let r = self
            .long
            .get(format!("{}/reveil", c.relais))
            .bearer_auth(&c.jeton)
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, B64.encode(crate::hasard::<16>()));
        let r =
            tokio::time::timeout(Duration::from_secs(20), r.send()).await.map_err(|_| Panne::Passagere("Relais trop lent.".into()))??;
        if r.status() != StatusCode::SWITCHING_PROTOCOLS {
            return Err(Panne::Refus(r.status()));
        }
        let limites = tokio_websockets::Limits::default().max_payload_len(Some(1024));
        Ok(tokio_websockets::ClientBuilder::new().limits(limites).take_over(r.upgrade().await?))
    }
}
