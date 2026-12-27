//! Liaison directe et chiffrée (iroh, QUIC) entre les appareils d'une même personne. Ici, seulement le transport et la
//! mise en relation ; ce qui circule est décidé par `lazarus_core::synchro`.
//!
//! Mise en relation : un appareil fabrique un ticket (son adresse et un secret), l'autre l'appelle avec ce secret et le
//! code à six chiffres que l'utilisateur recopie. L'identité de chacun est une clé iroh, vérifiée par TLS. Ensuite, seuls
//! les appareils de la liste sont acceptés.
use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr};
use lazarus_core::dossiers::ecrire_prive;
use lazarus_core::medias::MAX_ENVOI;
use lazarus_core::modele::maintenant;
use lazarus_core::synchro::{Appareil, Liaison, Nouvelle, Ordre, TicketAppareil, VALIDITE};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;

const SYNCHRO: &[u8] = b"lazarus/synchro/1";
const LIAISON: &[u8] = b"lazarus/liaison/1";
const DELAI: Duration = Duration::from_secs(20);
const ESSAIS: u8 = 3;
/// Un texte plus gros vient d'un pair défaillant.
const MAX_TEXTE: usize = 16 * 1024 * 1024;

type Res<T> = Result<T, String>;

fn dire(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn alea<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    getrandom::fill(&mut b).expect("générateur aléatoire du système");
    b
}

#[derive(Clone, Serialize, Deserialize)]
struct Connu {
    id: String,
    nom: String,
}

/// Ticket en cours : ne sert qu'une fois.
struct Attente {
    secret: String,
    code: String,
    essais: u8,
    fin: i64,
}

/// Numéro de la connexion, de quoi y écrire, et la connexion.
type Ouverte = (usize, mpsc::UnboundedSender<(String, Vec<u8>)>, Connection);

struct Partage {
    dossier: Option<PathBuf>,
    nom: String,
    /// Sans relais ni annuaire : essais seulement.
    local: bool,
    connus: Mutex<Vec<Connu>>,
    ouvertes: Mutex<HashMap<String, Ouverte>>,
    attente: Mutex<Option<Attente>>,
    vers: Box<dyn Fn(Nouvelle) + Send + Sync>,
}

fn verrou<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Partage {
    fn connu(&self, id: &str) -> bool {
        verrou(&self.connus).iter().any(|c| c.id == id)
    }

    fn retenir(&self, id: String, nom: &str) {
        let nom: String = nom.chars().filter(|c| !c.is_control()).take(40).collect();
        let mut l = verrou(&self.connus);
        l.retain(|c| c.id != id);
        l.push(Connu { id, nom });
        self.garder(&l);
        drop(l);
        self.annoncer();
    }

    fn garder(&self, l: &[Connu]) {
        let Some(d) = &self.dossier else { return };
        let r = serde_json::to_vec(l).map_err(std::io::Error::other).and_then(|b| ecrire_prive(&d.join("appareils.json"), &b));
        if let Err(e) = r {
            log::warn!("synchro : liste des appareils : {e}");
        }
    }

    fn annoncer(&self) {
        let ouvertes: HashSet<String> = verrou(&self.ouvertes).keys().cloned().collect();
        let l = verrou(&self.connus)
            .iter()
            .map(|c| Appareil { id: c.id.clone(), nom: c.nom.clone(), present: ouvertes.contains(&c.id) })
            .collect();
        (self.vers)(Nouvelle::Appareils(l));
    }

    /// Fait vivre une connexion jusqu'à sa coupure. Une plus récente la remplace.
    async fn suivre(self: &Arc<Self>, c: Connection, mut envoi: SendStream, mut lecture: RecvStream) {
        let id = c.remote_id().to_string();
        let (tx, mut rx) = mpsc::unbounded_channel::<(String, Vec<u8>)>();
        let rang = c.stable_id();
        if let Some((_, _, ancienne)) = verrou(&self.ouvertes).insert(id.clone(), (rang, tx, c.clone())) {
            ancienne.close(0u32.into(), b"remplacee");
        }
        self.annoncer();
        (self.vers)(Nouvelle::Ouverte(id.clone()));
        let ecrire = async {
            while let Some((t, b)) = rx.recv().await {
                if poster(&mut envoi, &t, &b).await.is_err() {
                    break;
                }
            }
        };
        let lire = async {
            while let Ok((texte, blob)) = relever(&mut lecture).await {
                (self.vers)(Nouvelle::Recu { pair: id.clone(), texte, blob });
            }
        };
        tokio::select! { _ = ecrire => {}, _ = lire => {}, _ = c.closed() => {} }
        c.close(0u32.into(), b"fin");
        let mienne = {
            let mut l = verrou(&self.ouvertes);
            let mienne = l.get(&id).is_some_and(|x| x.0 == rang);
            if mienne {
                l.remove(&id);
            }
            mienne
        };
        if mienne {
            (self.vers)(Nouvelle::Fermee(id));
            self.annoncer();
        }
    }

    /// Vérifie qui se présente avec un ticket. Dit pourquoi non.
    fn juger(&self, d: &Demande) -> Result<(), &'static str> {
        let mut g = verrou(&self.attente);
        let Some(a) = g.as_mut().filter(|a| a.fin > maintenant()) else { return Err("La demande a expiré. Recommencez.") };
        if a.secret == d.secret && a.code == d.code {
            *g = None;
            return Ok(());
        }
        a.essais += 1;
        if a.essais >= ESSAIS {
            *g = None;
            return Err("Trop d'essais. Recommencez depuis l'autre appareil.");
        }
        Err("Ce n'est pas le bon code.")
    }
}

async fn poster(s: &mut SendStream, t: &str, b: &[u8]) -> Res<()> {
    s.write_all(&(t.len() as u32).to_be_bytes()).await.map_err(dire)?;
    s.write_all(&(b.len() as u32).to_be_bytes()).await.map_err(dire)?;
    s.write_all(t.as_bytes()).await.map_err(dire)?;
    s.write_all(b).await.map_err(dire)
}

async fn relever(r: &mut RecvStream) -> Res<(String, Vec<u8>)> {
    let mut n = [0; 8];
    r.read_exact(&mut n).await.map_err(dire)?;
    let [t, b] = [&n[..4], &n[4..]].map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]) as usize);
    if t > MAX_TEXTE || b > MAX_ENVOI {
        return Err("message trop gros".into());
    }
    let mut texte = vec![0; t];
    r.read_exact(&mut texte).await.map_err(dire)?;
    let mut blob = vec![0; b];
    r.read_exact(&mut blob).await.map_err(dire)?;
    Ok((String::from_utf8(texte).map_err(dire)?, blob))
}

#[derive(Serialize, Deserialize)]
struct Demande {
    secret: String,
    code: String,
    nom: String,
}

#[derive(Serialize, Deserialize)]
struct Reponse {
    nom: String,
    refus: Option<String>,
}

macro_rules! protocole {
    ($nom:ident, $f:ident) => {
        #[derive(Clone)]
        struct $nom(Arc<Partage>);
        impl std::fmt::Debug for $nom {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(stringify!($nom))
            }
        }
        impl ProtocolHandler for $nom {
            async fn accept(&self, c: Connection) -> Result<(), AcceptError> {
                $f(&self.0, c).await.map_err(|e| AcceptError::from_err(std::io::Error::other(e)))
            }
        }
    };
}
protocole!(Synchro, accueillir);
protocole!(Relier, relier_demandeur);

async fn accueillir(p: &Arc<Partage>, c: Connection) -> Res<()> {
    // Avant toute lecture : un appareil inconnu n'obtient rien.
    if !p.connu(&c.remote_id().to_string()) {
        c.close(403u32.into(), b"inconnu");
        return Err("appareil inconnu".into());
    }
    let (envoi, mut lecture) = timeout(DELAI, c.accept_bi()).await.map_err(dire)?.map_err(dire)?;
    // Premier message vide : il ne sert qu'à ouvrir le flux.
    timeout(DELAI, relever(&mut lecture)).await.map_err(dire)??;
    p.suivre(c, envoi, lecture).await;
    Ok(())
}

async fn relier_demandeur(p: &Arc<Partage>, c: Connection) -> Res<()> {
    let (mut envoi, mut lecture) = timeout(DELAI, c.accept_bi()).await.map_err(dire)?.map_err(dire)?;
    let (t, _) = timeout(DELAI, relever(&mut lecture)).await.map_err(dire)??;
    let d: Demande = serde_json::from_str(&t).map_err(dire)?;
    let r = p.juger(&d);
    if r.is_ok() {
        p.retenir(c.remote_id().to_string(), &d.nom);
        (p.vers)(Nouvelle::Lie(d.nom));
    }
    let rep = Reponse { nom: p.nom.clone(), refus: r.err().map(str::to_string) };
    poster(&mut envoi, &serde_json::to_string(&rep).map_err(dire)?, &[]).await?;
    envoi.finish().map_err(dire)?;
    let _ = timeout(Duration::from_secs(5), c.closed()).await;
    Ok(())
}

async fn relier(e: &Endpoint, p: &Partage, t: &TicketAppareil, code: String) -> Res<String> {
    let adresse: EndpointAddr = serde_json::from_value(t.adresse.clone()).map_err(|_| "Demande illisible.".to_string())?;
    let id = adresse.id.to_string();
    let absent = |_| "L'autre appareil ne répond pas. Gardez Lazarus ouvert dessus, puis réessayez.".to_string();
    let c = timeout(DELAI, e.connect(adresse, LIAISON)).await.map_err(|x| absent(x.to_string()))?.map_err(|x| absent(x.to_string()))?;
    let (mut envoi, mut lecture) = c.open_bi().await.map_err(dire)?;
    let d = Demande { secret: t.secret.clone(), code, nom: p.nom.clone() };
    poster(&mut envoi, &serde_json::to_string(&d).map_err(dire)?, &[]).await?;
    let (r, _) = timeout(DELAI, relever(&mut lecture)).await.map_err(|x| absent(x.to_string()))??;
    c.close(0u32.into(), b"fin");
    let r: Reponse = serde_json::from_str(&r).map_err(dire)?;
    if let Some(x) = r.refus {
        return Err(x);
    }
    p.retenir(id, &r.nom);
    Ok(r.nom)
}

/// Adresse courte : le relais et deux adresses locales au plus. Le reste se retrouve par l'annuaire.
fn courte(mut a: EndpointAddr) -> EndpointAddr {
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

/// Clé de l'appareil : son identité sur le réseau, créée au premier usage.
fn cle(dossier: Option<&Path>) -> Res<SecretKey> {
    let Some(f) = dossier.map(|d| d.join("appareil.cle")) else { return Ok(SecretKey::from_bytes(&alea())) };
    if let Some(b) = std::fs::read(&f).ok().and_then(|b| <[u8; 32]>::try_from(b).ok()) {
        return Ok(SecretKey::from_bytes(&b));
    }
    let b = alea();
    ecrire_prive(&f, &b).map_err(dire)?;
    Ok(SecretKey::from_bytes(&b))
}

/// Nom montré à l'autre appareil.
fn nom_appareil() -> String {
    if cfg!(target_os = "android") {
        return "Téléphone".into();
    }
    let n = std::fs::read_to_string("/etc/hostname").unwrap_or_default().trim().to_string();
    if n.is_empty() { "PC".into() } else { n }
}

pub struct Moteur {
    tx: mpsc::UnboundedSender<Ordre>,
}

impl Liaison for Moteur {
    fn ordonner(&self, o: Ordre) {
        let _ = self.tx.send(o);
    }
}

impl Moteur {
    /// Aucune connexion tant qu'aucun appareil n'est relié ni recherché. `vers` : appelé depuis un fil réseau.
    pub fn new(dossier: &Path, rt: &tokio::runtime::Handle, vers: impl Fn(Nouvelle) + Send + Sync + 'static) -> Self {
        Self::lancer(Some(dossier.into()), nom_appareil(), false, rt, vers)
    }

    /// Même réseau seulement, rien sur le disque.
    pub fn essai(nom: &str, rt: &tokio::runtime::Handle, vers: impl Fn(Nouvelle) + Send + Sync + 'static) -> Self {
        Self::lancer(None, nom.into(), true, rt, vers)
    }

    fn lancer(
        dossier: Option<PathBuf>,
        nom: String,
        local: bool,
        rt: &tokio::runtime::Handle,
        vers: impl Fn(Nouvelle) + Send + Sync + 'static,
    ) -> Self {
        let connus = dossier.as_ref().and_then(|d| std::fs::read(d.join("appareils.json")).ok());
        let connus = connus.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let p = Partage {
            dossier,
            nom,
            local,
            connus: Mutex::new(connus),
            ouvertes: Mutex::default(),
            attente: Mutex::default(),
            vers: Box::new(vers),
        };
        let (tx, rx) = mpsc::unbounded_channel();
        rt.spawn(piloter(Arc::new(p), rx));
        Self { tx }
    }
}

async fn demarrer(p: &Arc<Partage>) -> Res<Router> {
    let b = if p.local {
        Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
    } else {
        // Sur le même réseau, les appareils se trouvent sans passer par Internet.
        Endpoint::builder(presets::N0).address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder().service_name("lazarus"))
    };
    let e = b.secret_key(cle(p.dossier.as_deref())?).bind().await.map_err(dire)?;
    Ok(Router::builder(e).accept(SYNCHRO, Synchro(p.clone())).accept(LIAISON, Relier(p.clone())).spawn())
}

async fn piloter(p: Arc<Partage>, mut rx: mpsc::UnboundedReceiver<Ordre>) {
    p.annoncer();
    let mut routeur: Option<Router> = None;
    // Adresses reçues avec un ticket : utiles tant que l'annuaire ne les connaît pas.
    let mut adresses: HashMap<String, EndpointAddr> = HashMap::new();
    let mut battement = tokio::time::interval(Duration::from_secs(if p.local { 1 } else { 8 }));
    battement.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let en_appel: Arc<Mutex<HashSet<String>>> = Arc::default();
    loop {
        let o = tokio::select! {
            o = rx.recv() => match o { Some(o) => Some(o), None => break },
            _ = battement.tick() => None,
        };
        let voulu = matches!(o, Some(Ordre::Proposer | Ordre::Lier(..))) || !verrou(&p.connus).is_empty();
        if routeur.is_none() && voulu {
            match demarrer(&p).await {
                Ok(r) => routeur = Some(r),
                Err(e) => {
                    log::warn!("synchro : démarrage : {e}");
                    if o.is_some() {
                        (p.vers)(Nouvelle::Echec("La synchronisation ne démarre pas. Vérifiez la connexion.".into()));
                    }
                    continue;
                }
            }
        }
        let Some(e) = routeur.as_ref().map(|r| r.endpoint().clone()) else { continue };
        match o {
            None => {
                let moi = e.id().to_string();
                let l: Vec<String> = verrou(&p.connus).iter().map(|c| c.id.clone()).collect();
                for id in l {
                    // Un seul des deux appelle, sinon deux connexions se croiseraient.
                    if moi > id || verrou(&p.ouvertes).contains_key(&id) || !verrou(&en_appel).insert(id.clone()) {
                        continue;
                    }
                    let Ok(cible) = id.parse::<EndpointId>() else { continue };
                    let cible = adresses.get(&id).cloned().unwrap_or_else(|| cible.into());
                    let (p, e, en_appel) = (p.clone(), e.clone(), en_appel.clone());
                    tokio::spawn(async move {
                        if let Ok(Ok(c)) = timeout(DELAI, e.connect(cible, SYNCHRO)).await
                            && let Ok((mut envoi, lecture)) = c.open_bi().await
                            && poster(&mut envoi, "", &[]).await.is_ok()
                        {
                            p.suivre(c, envoi, lecture).await;
                        }
                        verrou(&en_appel).remove(&id);
                    });
                }
            }
            Some(Ordre::Proposer) => {
                if !p.local {
                    // Le relais rend l'appareil joignable hors du même réseau.
                    let _ = timeout(Duration::from_secs(8), e.online()).await;
                }
                // 128 bits : le ticket tient ainsi dans un QR code facile à scanner.
                let secret = alea::<16>().iter().map(|b| format!("{b:02x}")).collect::<String>();
                let code = format!("{:06}", u32::from_be_bytes(alea()) % 1_000_000);
                let date = maintenant();
                *verrou(&p.attente) = Some(Attente { secret: secret.clone(), code: code.clone(), essais: 0, fin: date + VALIDITE });
                match serde_json::to_value(courte(e.addr())) {
                    Ok(adresse) => (p.vers)(Nouvelle::Ticket(TicketAppareil { adresse, secret, nom: p.nom.clone(), date }, code)),
                    Err(x) => (p.vers)(Nouvelle::Echec(x.to_string())),
                }
            }
            Some(Ordre::Annuler) => *verrou(&p.attente) = None,
            Some(Ordre::Lier(t, code)) => {
                if let Ok(a) = serde_json::from_value::<EndpointAddr>(t.adresse.clone()) {
                    adresses.insert(a.id.to_string(), a);
                }
                let (p, e) = (p.clone(), e.clone());
                tokio::spawn(async move {
                    (p.vers)(match relier(&e, &p, &t, code).await {
                        Ok(nom) => Nouvelle::Lie(nom),
                        Err(x) => Nouvelle::Echec(x),
                    });
                });
            }
            Some(Ordre::Oublier(id)) => {
                {
                    let mut l = verrou(&p.connus);
                    l.retain(|c| c.id != id);
                    p.garder(&l);
                }
                if let Some((_, _, c)) = verrou(&p.ouvertes).get(&id) {
                    c.close(0u32.into(), b"retire");
                }
                p.annoncer();
            }
            Some(Ordre::Envoyer { pair, texte, blob }) => {
                if let Some((_, tx, _)) = verrou(&p.ouvertes).get(&pair) {
                    let _ = tx.send((texte, blob));
                }
            }
        }
    }
    if let Some(r) = routeur {
        let _ = r.shutdown().await;
    }
}
