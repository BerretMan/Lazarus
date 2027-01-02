//! Direct and encrypted connection (iroh, QUIC) between one person's devices. Only the transport and the pairing are
//! here; what travels is decided by `lazarus_core::sync`.
//!
//! Pairing: a device makes a ticket (its address and a secret), the other calls it with this secret and the six-digit
//! code the user types. The identity of each is an iroh key, checked by TLS. Afterwards, only the devices on the list
//! are accepted.
use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr};
use lazarus_core::folders::write_private;
use lazarus_core::medias::MAX_SENDING;
use lazarus_core::model::now_ms;
use lazarus_core::sync::{Device, DeviceTicket, Directive, LinkUp, News, VALIDITY};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;

const SYNC: &[u8] = b"lazarus/synchro/1";
const LINK_UP: &[u8] = b"lazarus/liaison/1";
const DELAY: Duration = Duration::from_secs(20);
const ATTEMPTS: u8 = 3;
/// A bigger text comes from a faulty peer.
const MAX_TEXT: usize = 16 * 1024 * 1024;

type Res<T> = Result<T, String>;

fn tell(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn random_name<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("system random generator");
    b
}

#[derive(Clone, Serialize, Deserialize)]
struct Known {
    id: String,
    #[serde(rename = "nom")]
    name: String,
}

/// Current ticket: only used once.
struct Wait {
    secret: String,
    code: String,
    attempts: u8,
    end: i64,
}

/// Number of the connection, what it takes to write to it, and the connection.
type Opened = (usize, mpsc::UnboundedSender<(String, Vec<u8>)>, Connection);

struct Sharing {
    folder: Option<PathBuf>,
    name: String,
    /// Without a relay or a directory: tests only.
    local: bool,
    known_ones: Mutex<Vec<Known>>,
    open_ones: Mutex<HashMap<String, Opened>>,
    wait: Mutex<Option<Wait>>,
    toward: Box<dyn Fn(News) + Send + Sync>,
}

fn lock_guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Sharing {
    fn known(&self, id: &str) -> bool {
        lock_guard(&self.known_ones).iter().any(|c| c.id == id)
    }

    fn hold_back(&self, id: String, name: &str) {
        let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
        let mut l = lock_guard(&self.known_ones);
        l.retain(|c| c.id != id);
        l.push(Known { id, name });
        self.keep(&l);
        drop(l);
        self.announce();
    }

    fn keep(&self, l: &[Known]) {
        let Some(d) = &self.folder else { return };
        let r = serde_json::to_vec(l).map_err(std::io::Error::other).and_then(|b| write_private(&d.join("appareils.json"), &b));
        if let Err(e) = r {
            log::warn!("sync: device list: {e}");
        }
    }

    fn announce(&self) {
        let open_ones: HashSet<String> = lock_guard(&self.open_ones).keys().cloned().collect();
        let l = lock_guard(&self.known_ones)
            .iter()
            .map(|c| Device { id: c.id.clone(), name: c.name.clone(), attendee: open_ones.contains(&c.id) })
            .collect();
        (self.toward)(News::Devices(l));
    }

    /// Keeps a connection going until it is cut. A more recent one replaces it.
    async fn follow_up(self: &Arc<Self>, c: Connection, mut sending: SendStream, mut playback: RecvStream) {
        let id = c.remote_id().to_string();
        let (tx, mut rx) = mpsc::unbounded_channel::<(String, Vec<u8>)>();
        let rank = c.stable_id();
        if let Some((_, _, former_one)) = lock_guard(&self.open_ones).insert(id.clone(), (rank, tx, c.clone())) {
            former_one.close(0u32.into(), b"remplacee");
        }
        self.announce();
        (self.toward)(News::Opened(id.clone()));
        let write = async {
            while let Some((t, b)) = rx.recv().await {
                if poster(&mut sending, &t, &b).await.is_err() {
                    break;
                }
            }
        };
        let read = async {
            while let Ok((text, blob)) = poll(&mut playback).await {
                (self.toward)(News::Got { pair: id.clone(), text, blob });
            }
        };
        tokio::select! { _ = write => {}, _ = read => {}, _ = c.closed() => {} }
        c.close(0u32.into(), b"fin");
        let my_one = {
            let mut l = lock_guard(&self.open_ones);
            let my_one = l.get(&id).is_some_and(|x| x.0 == rank);
            if my_one {
                l.remove(&id);
            }
            my_one
        };
        if my_one {
            (self.toward)(News::Closed(id));
            self.announce();
        }
    }

    /// Checks who turns up with a ticket. Says why not.
    fn judge(&self, d: &Prompt) -> Result<(), &'static str> {
        let mut g = lock_guard(&self.wait);
        let Some(a) = g.as_mut().filter(|a| a.end > now_ms()) else { return Err("The request has expired. Start again.") };
        if a.secret == d.secret && a.code == d.code {
            *g = None;
            return Ok(());
        }
        a.attempts += 1;
        if a.attempts >= ATTEMPTS {
            *g = None;
            return Err("Too many attempts. Start again from the other device.");
        }
        Err("That isn't the right code.")
    }
}

async fn poster(s: &mut SendStream, t: &str, b: &[u8]) -> Res<()> {
    s.write_all(&(t.len() as u32).to_be_bytes()).await.map_err(tell)?;
    s.write_all(&(b.len() as u32).to_be_bytes()).await.map_err(tell)?;
    s.write_all(t.as_bytes()).await.map_err(tell)?;
    s.write_all(b).await.map_err(tell)
}

async fn poll(r: &mut RecvStream) -> Res<(String, Vec<u8>)> {
    let mut n = [0; 8];
    r.read_exact(&mut n).await.map_err(tell)?;
    let [t, b] = [&n[..4], &n[4..]].map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]) as usize);
    if t > MAX_TEXT || b > MAX_SENDING {
        return Err("message too big".into());
    }
    let mut text = vec![0; t];
    r.read_exact(&mut text).await.map_err(tell)?;
    let mut blob = vec![0; b];
    r.read_exact(&mut blob).await.map_err(tell)?;
    Ok((String::from_utf8(text).map_err(tell)?, blob))
}

#[derive(Serialize, Deserialize)]
struct Prompt {
    secret: String,
    code: String,
    #[serde(rename = "nom")]
    name: String,
}

#[derive(Serialize, Deserialize)]
struct Answer {
    #[serde(rename = "nom")]
    name: String,
    #[serde(rename = "refus")]
    refusal: Option<String>,
}

macro_rules! protocol {
    ($name:ident, $f:ident) => {
        #[derive(Clone)]
        struct $name(Arc<Sharing>);
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(stringify!($name))
            }
        }
        impl ProtocolHandler for $name {
            async fn accept(&self, c: Connection) -> Result<(), AcceptError> {
                $f(&self.0, c).await.map_err(|e| AcceptError::from_err(std::io::Error::other(e)))
            }
        }
    };
}
protocol!(DeviceSync, welcome_in);
protocol!(LinkTo, link_requester);

async fn welcome_in(p: &Arc<Sharing>, c: Connection) -> Res<()> {
    // Before reading anything: an unknown device gets nothing.
    if !p.known(&c.remote_id().to_string()) {
        c.close(403u32.into(), b"inconnu");
        return Err("unknown device".into());
    }
    let (sending, mut playback) = timeout(DELAY, c.accept_bi()).await.map_err(tell)?.map_err(tell)?;
    // First message empty: it only serves to open the stream.
    timeout(DELAY, poll(&mut playback)).await.map_err(tell)??;
    p.follow_up(c, sending, playback).await;
    Ok(())
}

async fn link_requester(p: &Arc<Sharing>, c: Connection) -> Res<()> {
    let (mut sending, mut playback) = timeout(DELAY, c.accept_bi()).await.map_err(tell)?.map_err(tell)?;
    let (t, _) = timeout(DELAY, poll(&mut playback)).await.map_err(tell)??;
    let d: Prompt = serde_json::from_str(&t).map_err(tell)?;
    let r = p.judge(&d);
    if r.is_ok() {
        p.hold_back(c.remote_id().to_string(), &d.name);
        (p.toward)(News::Lie(d.name));
    }
    let rep = Answer { name: p.name.clone(), refusal: r.err().map(str::to_string) };
    poster(&mut sending, &serde_json::to_string(&rep).map_err(tell)?, &[]).await?;
    sending.finish().map_err(tell)?;
    let _ = timeout(Duration::from_secs(5), c.closed()).await;
    Ok(())
}

async fn link_to(e: &Endpoint, p: &Sharing, t: &DeviceTicket, code: String) -> Res<String> {
    let address: EndpointAddr = serde_json::from_value(t.address.clone()).map_err(|_| "The request can't be read.".to_string())?;
    let id = address.id.to_string();
    let absent = |_| "The other device isn't answering. Keep Lazarus open on it, then try again.".to_string();
    let c = timeout(DELAY, e.connect(address, LINK_UP)).await.map_err(|x| absent(x.to_string()))?.map_err(|x| absent(x.to_string()))?;
    let (mut sending, mut playback) = c.open_bi().await.map_err(tell)?;
    let d = Prompt { secret: t.secret.clone(), code, name: p.name.clone() };
    poster(&mut sending, &serde_json::to_string(&d).map_err(tell)?, &[]).await?;
    let (r, _) = timeout(DELAY, poll(&mut playback)).await.map_err(|x| absent(x.to_string()))??;
    c.close(0u32.into(), b"fin");
    let r: Answer = serde_json::from_str(&r).map_err(tell)?;
    if let Some(x) = r.refusal {
        return Err(x);
    }
    p.hold_back(id, &r.name);
    Ok(r.name)
}

/// Short address: the relay and two local addresses at most. The rest is found through the directory.
fn short_one(mut a: EndpointAddr) -> EndpointAddr {
    let mut n = 0;
    a.addrs.retain(|t| match t {
        TransportAddr::Ip(s) => match s.ip() {
            std::net::IpAddr::V4(v) if !v.is_link_local() && !v.is_unspecified() && n < 2 => {
                n += 1;
                true
            }
            _ => false,
        },
        _ => true,
    });
    a
}

/// Key of the device: its identity on the network, created on first use.
fn key(folder: Option<&Path>) -> Res<SecretKey> {
    let Some(f) = folder.map(|d| d.join("appareil.cle")) else { return Ok(SecretKey::from_bytes(&random_name())) };
    if let Some(b) = std::fs::read(&f).ok().and_then(|b| <[u8; 32]>::try_from(b).ok()) {
        return Ok(SecretKey::from_bytes(&b));
    }
    let b = random_name();
    write_private(&f, &b).map_err(tell)?;
    Ok(SecretKey::from_bytes(&b))
}

/// Name shown to the other device.
fn device_name() -> String {
    if cfg!(target_os = "android") {
        return "Phone".into();
    }
    let n = std::fs::read_to_string("/etc/hostname").unwrap_or_default().trim().to_string();
    if n.is_empty() { "PC".into() } else { n }
}

pub struct Motor {
    tx: mpsc::UnboundedSender<Directive>,
}

impl LinkUp for Motor {
    fn put_in_order(&self, o: Directive) {
        let _ = self.tx.send(o);
    }
}

impl Motor {
    /// No connection as long as no device is linked or looked for. `toward`: called from a network thread.
    pub fn new(folder: &Path, rt: &tokio::runtime::Handle, toward: impl Fn(News) + Send + Sync + 'static) -> Self {
        Self::launch(Some(folder.into()), device_name(), false, rt, toward)
    }

    /// Same network only, nothing on the disk.
    pub fn attempt(name: &str, rt: &tokio::runtime::Handle, toward: impl Fn(News) + Send + Sync + 'static) -> Self {
        Self::launch(None, name.into(), true, rt, toward)
    }

    fn launch(
        folder: Option<PathBuf>,
        name: String,
        local: bool,
        rt: &tokio::runtime::Handle,
        toward: impl Fn(News) + Send + Sync + 'static,
    ) -> Self {
        let known_ones = folder.as_ref().and_then(|d| std::fs::read(d.join("appareils.json")).ok());
        let known_ones = known_ones.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let p = Sharing {
            folder,
            name,
            local,
            known_ones: Mutex::new(known_ones),
            open_ones: Mutex::default(),
            wait: Mutex::default(),
            toward: Box::new(toward),
        };
        let (tx, rx) = mpsc::unbounded_channel();
        rt.spawn(drive(Arc::new(p), rx));
        Self { tx }
    }
}

async fn start(p: &Arc<Sharing>) -> Res<Router> {
    let b = if p.local {
        Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
    } else {
        // On the same network, devices find each other without going through the Internet.
        Endpoint::builder(presets::N0).address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder().service_name("lazarus"))
    };
    let e = b.secret_key(key(p.folder.as_deref())?).bind().await.map_err(tell)?;
    Ok(Router::builder(e).accept(SYNC, DeviceSync(p.clone())).accept(LINK_UP, LinkTo(p.clone())).spawn())
}

async fn drive(p: Arc<Sharing>, mut rx: mpsc::UnboundedReceiver<Directive>) {
    p.announce();
    let mut router: Option<Router> = None;
    // Addresses received with a ticket: useful as long as the directory doesn't know them.
    let mut addresses: HashMap<String, EndpointAddr> = HashMap::new();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(if p.local { 1 } else { 8 }));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let in_call: Arc<Mutex<HashSet<String>>> = Arc::default();
    loop {
        let o = tokio::select! {
            o = rx.recv() => match o { Some(o) => Some(o), None => break },
            _ = heartbeat.tick() => None,
        };
        let wanted_one = matches!(o, Some(Directive::Propose | Directive::BindTo(..))) || !lock_guard(&p.known_ones).is_empty();
        if router.is_none() && wanted_one {
            match start(&p).await {
                Ok(r) => router = Some(r),
                Err(e) => {
                    log::warn!("sync: start: {e}");
                    if o.is_some() {
                        (p.toward)(News::Failure("Syncing won't start. Check the connection.".into()));
                    }
                    continue;
                }
            }
        }
        let Some(e) = router.as_ref().map(|r| r.endpoint().clone()) else { continue };
        match o {
            None => {
                let mine = e.id().to_string();
                let l: Vec<String> = lock_guard(&p.known_ones).iter().map(|c| c.id.clone()).collect();
                for id in l {
                    // Only one of the two calls, otherwise two connections would cross.
                    if mine > id || lock_guard(&p.open_ones).contains_key(&id) || !lock_guard(&in_call).insert(id.clone()) {
                        continue;
                    }
                    let Ok(target_one) = id.parse::<EndpointId>() else { continue };
                    let target_one = addresses.get(&id).cloned().unwrap_or_else(|| target_one.into());
                    let (p, e, in_call) = (p.clone(), e.clone(), in_call.clone());
                    tokio::spawn(async move {
                        if let Ok(Ok(c)) = timeout(DELAY, e.connect(target_one, SYNC)).await
                            && let Ok((mut sending, playback)) = c.open_bi().await
                            && poster(&mut sending, "", &[]).await.is_ok()
                        {
                            p.follow_up(c, sending, playback).await;
                        }
                        lock_guard(&in_call).remove(&id);
                    });
                }
            }
            Some(Directive::Propose) => {
                if !p.local {
                    // The relay makes the device reachable from outside the same network.
                    let _ = timeout(Duration::from_secs(8), e.online()).await;
                }
                // 128 bits: this way the ticket fits in a QR code that is easy to scan.
                let secret = random_name::<16>().iter().map(|b| format!("{b:02x}")).collect::<String>();
                let code = format!("{:06}", u32::from_be_bytes(random_name()) % 1_000_000);
                let date = now_ms();
                *lock_guard(&p.wait) = Some(Wait { secret: secret.clone(), code: code.clone(), attempts: 0, end: date + VALIDITY });
                match serde_json::to_value(short_one(e.addr())) {
                    Ok(address) => (p.toward)(News::Ticket(DeviceTicket { address, secret, name: p.name.clone(), date }, code)),
                    Err(x) => (p.toward)(News::Failure(x.to_string())),
                }
            }
            Some(Directive::Cancel) => *lock_guard(&p.wait) = None,
            Some(Directive::BindTo(t, code)) => {
                if let Ok(a) = serde_json::from_value::<EndpointAddr>(t.address.clone()) {
                    addresses.insert(a.id.to_string(), a);
                }
                let (p, e) = (p.clone(), e.clone());
                tokio::spawn(async move {
                    (p.toward)(match link_to(&e, &p, &t, code).await {
                        Ok(name) => News::Lie(name),
                        Err(x) => News::Failure(x),
                    });
                });
            }
            Some(Directive::Forget(id)) => {
                {
                    let mut l = lock_guard(&p.known_ones);
                    l.retain(|c| c.id != id);
                    p.keep(&l);
                }
                if let Some((_, _, c)) = lock_guard(&p.open_ones).get(&id) {
                    c.close(0u32.into(), b"retire");
                }
                p.announce();
            }
            Some(Directive::Send { pair, text, blob }) => {
                if let Some((_, tx, _)) = lock_guard(&p.open_ones).get(&pair) {
                    let _ = tx.send((text, blob));
                }
            }
        }
    }
    if let Some(r) = router {
        let _ = r.shutdown().await;
    }
}
