//! HTTP client of the relay. The relay is never taken at its word: bounded answers, checked identifiers.
use crate::vault::{Account, Address, Packet, bytes};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use reqwest::{Method, RequestBuilder, StatusCode, header, redirect};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::time::Duration;

/// Relay offered by default (`server/` deployed): here, and only here, is where its address is written, for example
/// `https://lazarus-relais.<subdomain>.workers.dev`. Empty: the app asks for the address when signing up.
/// `LAZARUS_RELAIS`, at start and then at compile time, goes first.
pub const PUBLIC_RELAY: &str = "https://lazarus-relais.cydera-classement.workers.dev";

const MAX_ANSWER: usize = 8 * 1024 * 1024;
/// Nearly one MiB on a weak mobile network.
const CHUNK_DELAY: Duration = Duration::from_secs(180);

#[derive(Debug)]
pub enum Breakdown {
    /// Try again later.
    Transient(String),
    /// The relay understood and refuses.
    Refusal(StatusCode),
}

impl From<reqwest::Error> for Breakdown {
    fn from(e: reqwest::Error) -> Self {
        // Without the address: it has no business in a log or on the screen.
        log::debug!("relay: {}", e.without_url());
        Self::Transient("The relay can't be reached.".into())
    }
}

type Res<T> = Result<T, Breakdown>;

#[derive(Clone)]
pub struct Relay {
    http: reqwest::Client,
    /// HTTP/1.1, without a global timeout: for the WebSocket.
    long: reqwest::Client,
}

pub struct Envelope {
    pub id: String,
    pub body: Vec<u8>,
}

impl Relay {
    pub fn new() -> Result<Self, String> {
        let b = || lazarus_core::net::client_builder().redirect(redirect::Policy::none()).connect_timeout(Duration::from_secs(15));
        Ok(Self {
            http: b().timeout(Duration::from_secs(30)).build().map_err(|e| e.to_string())?,
            long: b().http1_only().build().map_err(|e| e.to_string())?,
        })
    }

    async fn send<T: DeserializeOwned>(&self, r: RequestBuilder) -> Res<T> {
        let mut r = r.send().await?;
        let s = r.status();
        if s.is_server_error() && s != StatusCode::INSUFFICIENT_STORAGE || s == StatusCode::TOO_MANY_REQUESTS {
            return Err(Breakdown::Transient(format!("The relay is unavailable ({}).", s.as_u16())));
        }
        if !s.is_success() {
            return Err(Breakdown::Refusal(s));
        }
        let mut b = vec![];
        while let Some(c) = r.chunk().await? {
            if b.len() + c.len() > MAX_ANSWER {
                return Err(Breakdown::Transient("The relay's answer is too big.".into()));
            }
            b.extend_from_slice(&c);
        }
        serde_json::from_slice(&b).map_err(|_| Breakdown::Transient("The relay's answer can't be read.".into()))
    }

    fn mine_one(&self, m: Method, c: &Account, path: &str) -> RequestBuilder {
        self.http.request(m, format!("{}{path}", c.relay)).bearer_auth(&c.token)
    }

    pub async fn sign_up(&self, relay: &str, body: &Value) -> Res<String> {
        #[derive(Deserialize)]
        struct R {
            id: String,
        }
        let r: R = self.send(self.http.post(format!("{relay}/comptes")).json(body)).await?;
        if bytes::<16>(&r.id).is_none() {
            return Err(Breakdown::Transient("The relay's answer can't be read.".into()));
        }
        Ok(r.id)
    }

    pub async fn unsubscribe(&self, c: &Account) -> Res<()> {
        self.send::<Value>(self.mine_one(Method::DELETE, c, "/comptes")).await.map(drop)
    }

    /// One-time keys left: (ec, kyber).
    pub async fn reserve(&self, c: &Account) -> Res<(u32, u32)> {
        #[derive(Deserialize)]
        struct R {
            ec: u32,
            kyber: u32,
        }
        let r: R = self.send(self.mine_one(Method::GET, c, "/cles")).await?;
        Ok((r.ec, r.kyber))
    }

    pub async fn publish(&self, c: &Account, keys: &Value) -> Res<()> {
        self.send::<Value>(self.mine_one(Method::PUT, c, "/cles").json(keys)).await.map(drop)
    }

    pub async fn keys(&self, a: &Address) -> Res<Packet> {
        self.send(self.http.post(format!("{}/cles/{}", a.relay, a.mailbox)).header("x-depot", &a.repository)).await
    }

    pub async fn drop_off(&self, a: &Address, id: &str, body: &str) -> Res<()> {
        let r = self.http.post(format!("{}/boite/{}", a.relay, a.mailbox)).header("x-depot", &a.repository);
        self.send::<Value>(r.json(&json!({ "id": id, "corps": body }))).await.map(drop)
    }

    pub async fn poll(&self, c: &Account) -> Res<Vec<Envelope>> {
        #[derive(Deserialize)]
        struct M {
            id: String,
            #[serde(rename = "corps")]
            body: String,
        }
        #[derive(Deserialize)]
        struct R {
            messages: Vec<M>,
        }
        let r: R = self.send(self.mine_one(Method::GET, c, "/boite")).await?;
        // An unreadable body becomes empty: it will be refused then erased, instead of clogging the mailbox.
        let read = |m: M| bytes::<16>(&m.id).map(|_| Envelope { id: m.id, body: B64.decode(m.body).unwrap_or_default() });
        Ok(r.messages.into_iter().filter_map(read).collect())
    }

    pub async fn acknowledge(&self, c: &Account, id: &str) -> Res<()> {
        self.send::<Value>(self.mine_one(Method::DELETE, c, &format!("/boite/{id}"))).await.map(drop)
    }

    /// Drops a chunk. Dropping the same one again has no effect.
    pub async fn drop_chunk(&self, a: &Address, id: &str, n: usize, chunk: &[u8]) -> Res<()> {
        let r = self.http.post(format!("{}/fichiers/{}", a.relay, a.mailbox)).header("x-depot", &a.repository).timeout(CHUNK_DELAY);
        self.send::<Value>(r.json(&json!({ "id": id, "n": n, "corps": B64.encode(chunk) }))).await.map(drop)
    }

    pub async fn chunk(&self, c: &Account, id: &str, n: usize) -> Res<Vec<u8>> {
        #[derive(Deserialize)]
        struct R {
            #[serde(rename = "corps")]
            body: String,
        }
        let r: R = self.send(self.mine_one(Method::GET, c, &format!("/fichiers/{id}?n={n}")).timeout(CHUNK_DELAY)).await?;
        // Unreadable: empty, hence the wrong size, hence refused by the caller.
        Ok(B64.decode(r.body).unwrap_or_default())
    }

    pub async fn erase_file(&self, c: &Account, id: &str) -> Res<()> {
        self.send::<Value>(self.mine_one(Method::DELETE, c, &format!("/fichiers/{id}"))).await.map(drop)
    }

    /// Takes back a file I dropped at someone's: knowing its name, drawn at random, is enough to prove it.
    pub async fn take_up_file(&self, a: &Address, id: &str) -> Res<()> {
        let r = self.http.delete(format!("{}/fichiers/{}?id={id}", a.relay, a.mailbox)).header("x-depot", &a.repository);
        self.send::<Value>(r).await.map(drop)
    }

    /// WebSocket that signals the arrival of a message (without containing it).
    pub async fn listen(&self, c: &Account) -> Res<tokio_websockets::WebSocketStream<reqwest::Upgraded>> {
        let r = self
            .long
            .get(format!("{}/reveil", c.relay))
            .bearer_auth(&c.token)
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, B64.encode(crate::chance::<16>()));
        let r = tokio::time::timeout(Duration::from_secs(20), r.send())
            .await
            .map_err(|_| Breakdown::Transient("The relay is too slow.".into()))??;
        if r.status() != StatusCode::SWITCHING_PROTOCOLS {
            return Err(Breakdown::Refusal(r.status()));
        }
        let limits = tokio_websockets::Limits::default().max_payload_len(Some(1024));
        Ok(tokio_websockets::ClientBuilder::new().limits(limits).take_over(r.upgrade().await?))
    }
}
