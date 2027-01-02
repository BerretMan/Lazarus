//! Direct connection of a call (iroh, QUIC). Each call has its own key, thrown away afterwards. The offer, which
//! carries the caller's public key and a secret, travels in a message encrypted by libsignal: TLS proves to the person
//! called that they really are talking to the caller, and the secret, known only to them, proves the reverse. An iroh
//! relay, if any, only sees encrypted data.
//!
//! The address isn't published in any directory: only the contact being called receives it.
use crate::buffer::Buffer;
use crate::motor;
use crate::sound::{Exchange, lock_guard};
use crate::{SettingsTable, Tools};
use iroh::endpoint::{Connection, ConnectionError, QuicTransportConfig, presets};
use iroh::{Endpoint, EndpointAddr, RelayMode};
use lazarus_core::call::{Offer, RINGTONE};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

const PROTOCOL: &[u8] = b"lazarus/appel/1";
const DELAY: Duration = Duration::from_secs(20);
/// Without news for this long, the call is lost.
const SILENCE: Duration = Duration::from_secs(15);
const SECRET: usize = 32;

/// Why the connection stopped by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The other side hung up.
    HungUp,
    NoAnswer,
    Unreachable,
    Lost,
    NoMic,
}

pub enum News {
    /// To pass on to the contact, who can then answer.
    ReadyOne(Offer),
    Established,
    FinishedOne(End),
}

pub struct Station {
    pub tools: Arc<Tools>,
    pub settings_table: Arc<SettingsTable>,
    pub tell: Box<dyn Fn(News) + Send + Sync>,
}

impl Station {
    /// `offer`: the one I am answering; `None`: I am calling. Lives until the end of the call, or until `halt`.
    pub async fn live(self, offer: Option<Offer>, mut halt: oneshot::Receiver<()>) {
        let mic = self.tools.mic;
        let allowed = tokio::select! {
            m = tokio::task::spawn_blocking(mic) => m.unwrap_or(false),
            _ = &mut halt => return,
        };
        if !allowed {
            return (self.tell)(News::FinishedOne(End::NoMic));
        }
        let Some(e) = open(self.tools.local).await else { return (self.tell)(News::FinishedOne(End::Unreachable)) };
        let link_up = async {
            match offer {
                Some(o) => join(&e, &o).await.ok_or(End::Unreachable),
                None => self.await_it(&e).await,
            }
        };
        let end = tokio::select! {
            r = link_up => match r {
                Ok(c) => self.talk(c, &mut halt).await,
                Err(f) => Some(f),
            },
            _ = &mut halt => None,
        };
        // Lets the goodbye leave.
        let _ = timeout(Duration::from_secs(2), e.close()).await;
        if let Some(f) = end {
            (self.tell)(News::FinishedOne(f));
        }
    }

    async fn await_it(&self, e: &Endpoint) -> Result<Connection, End> {
        if !self.tools.local {
            // The relay makes it reachable from outside the same network.
            let _ = timeout(Duration::from_secs(8), e.online()).await;
        }
        let secret: String = crate::chance();
        let Ok(address) = serde_json::to_string(&e.addr()) else { return Err(End::Unreachable) };
        (self.tell)(News::ReadyOne(Offer { address, secret: secret.clone() }));
        let first = async {
            loop {
                let Some(i) = e.accept().await else { return Err(End::Unreachable) };
                if let Ok(Some(c)) = timeout(DELAY, verify(i, &secret)).await {
                    return Ok(c);
                }
            }
        };
        timeout(Duration::from_millis(RINGTONE as u64), first).await.unwrap_or(Err(End::NoAnswer))
    }

    /// Voice in both directions. `None`: I hung up.
    async fn talk(&self, c: Connection, halt: &mut oneshot::Receiver<()>) -> Option<End> {
        let (sending, mut to_send) = mpsc::channel(8);
        let buffer = Arc::new(Mutex::new(Buffer::default()));
        self.settings_table.heard();
        (self.tell)(News::Established);
        let _sound = (self.tools.talk)(Exchange { sending, buffer: buffer.clone(), settings_table: self.settings_table.clone() });
        loop {
            tokio::select! {
                Some(p) = to_send.recv() => drop(c.send_datagram(p.into())),
                r = c.read_datagram() => match r {
                    Ok(p) => if let Some((n, v)) = motor::open(&p) {
                        self.settings_table.heard();
                        lock_guard(&buffer).add(n, v);
                    },
                    Err(ConnectionError::ApplicationClosed(_)) => return Some(End::HungUp),
                    Err(e) => {
                        log::info!("call: link lost: {e}");
                        return Some(End::Lost);
                    }
                },
                _ = &mut *halt => {
                    c.close(0u32.into(), b"fin");
                    return None;
                }
            }
        }
    }
}

async fn open(local: bool) -> Option<Endpoint> {
    let t = QuicTransportConfig::builder()
        .max_idle_timeout(SILENCE.try_into().ok())
        .keep_alive_interval(Duration::from_secs(4))
        // About half a second of voice: beyond that, it is stale.
        .datagram_send_buffer_size(3000)
        .build();
    let relay = if local { RelayMode::Disabled } else { RelayMode::Default };
    let b = Endpoint::builder(presets::Minimal).relay_mode(relay).transport_config(t).alpns(vec![PROTOCOL.to_vec()]);
    b.bind().await.map_err(|e| log::warn!("call: link: {e}")).ok()
}

/// Only the contact the offer was meant for knows the secret.
async fn verify(i: iroh::endpoint::Incoming, secret: &str) -> Option<Connection> {
    let c = i.await.ok()?;
    let (mut sending, mut playback) = c.accept_bi().await.ok()?;
    let mut read_it = [0; SECRET];
    playback.read_exact(&mut read_it).await.ok()?;
    if read_it != secret.as_bytes() {
        c.close(403u32.into(), b"inconnu");
        return None;
    }
    sending.write_all(&[1]).await.ok()?;
    sending.finish().ok()?;
    Some(c)
}

async fn join(e: &Endpoint, o: &Offer) -> Option<Connection> {
    let address: EndpointAddr = serde_json::from_str(&o.address).ok()?;
    let attempt = async {
        // The caller is waiting: a fickle network deserves more than one attempt.
        let c = loop {
            match e.connect(address.clone(), PROTOCOL).await {
                Ok(c) => break c,
                Err(x) => log::info!("call: link attempt: {x}"),
            }
            sleep(Duration::from_millis(500)).await;
        };
        let (mut sending, mut playback) = c.open_bi().await.ok()?;
        sending.write_all(o.secret.as_bytes()).await.ok()?;
        sending.finish().ok()?;
        let mut ok = [0];
        playback.read_exact(&mut ok).await.ok()?;
        Some(c)
    };
    timeout(DELAY, attempt).await.ok().flatten()
}
