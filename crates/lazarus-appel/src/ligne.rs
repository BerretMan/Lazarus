//! Liaison directe d'un appel (iroh, QUIC). Chaque appel a sa propre clé, jetée ensuite. L'offre, qui porte la clé publique
//! de l'appelant et un secret, voyage dans un message chiffré par libsignal : TLS prouve à l'appelé qu'il parle bien à
//! l'appelant, et le secret, que lui seul connaît, prouve le contraire. Un relais iroh éventuel ne voit que du chiffré.
//!
//! L'adresse n'est publiée dans aucun annuaire : seul le contact appelé la reçoit.
use crate::moteur;
use crate::son::{Echange, verrou};
use crate::tampon::Tampon;
use crate::{Outils, Reglages};
use iroh::endpoint::{Connection, ConnectionError, QuicTransportConfig, presets};
use iroh::{Endpoint, EndpointAddr, RelayMode};
use lazarus_core::appel::{Offre, SONNERIE};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

const PROTOCOLE: &[u8] = b"lazarus/appel/1";
const DELAI: Duration = Duration::from_secs(20);
/// Sans nouvelles pendant ce temps, l'appel est perdu.
const SILENCE: Duration = Duration::from_secs(15);
const SECRET: usize = 32;

/// Pourquoi la liaison s'est arrêtée d'elle-même.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fin {
    /// L'autre a raccroché.
    Raccroche,
    SansReponse,
    Injoignable,
    Perdue,
    SansMicro,
}

pub enum Nouvelle {
    /// À transmettre au contact ; il peut alors répondre.
    Prete(Offre),
    Etablie,
    Finie(Fin),
}

pub struct Poste {
    pub outils: Arc<Outils>,
    pub reglages: Arc<Reglages>,
    pub dire: Box<dyn Fn(Nouvelle) + Send + Sync>,
}

impl Poste {
    /// `offre` : celle à laquelle je réponds ; `None` : j'appelle. Vit jusqu'à la fin de l'appel, ou jusqu'à `arret`.
    pub async fn vivre(self, offre: Option<Offre>, mut arret: oneshot::Receiver<()>) {
        let micro = self.outils.micro;
        let permis = tokio::select! {
            m = tokio::task::spawn_blocking(micro) => m.unwrap_or(false),
            _ = &mut arret => return,
        };
        if !permis {
            return (self.dire)(Nouvelle::Finie(Fin::SansMicro));
        }
        let Some(e) = ouvrir(self.outils.local).await else { return (self.dire)(Nouvelle::Finie(Fin::Injoignable)) };
        let liaison = async {
            match offre {
                Some(o) => rejoindre(&e, &o).await.ok_or(Fin::Injoignable),
                None => self.attendre(&e).await,
            }
        };
        let fin = tokio::select! {
            r = liaison => match r {
                Ok(c) => self.parler(c, &mut arret).await,
                Err(f) => Some(f),
            },
            _ = &mut arret => None,
        };
        // Laisse partir l'adieu.
        let _ = timeout(Duration::from_secs(2), e.close()).await;
        if let Some(f) = fin {
            (self.dire)(Nouvelle::Finie(f));
        }
    }

    async fn attendre(&self, e: &Endpoint) -> Result<Connection, Fin> {
        if !self.outils.local {
            // Le relais rend joignable hors du même réseau.
            let _ = timeout(Duration::from_secs(8), e.online()).await;
        }
        let secret: String = crate::hasard();
        let Ok(adresse) = serde_json::to_string(&e.addr()) else { return Err(Fin::Injoignable) };
        (self.dire)(Nouvelle::Prete(Offre { adresse, secret: secret.clone() }));
        let premier = async {
            loop {
                let Some(i) = e.accept().await else { return Err(Fin::Injoignable) };
                if let Ok(Some(c)) = timeout(DELAI, verifier(i, &secret)).await {
                    return Ok(c);
                }
            }
        };
        timeout(Duration::from_millis(SONNERIE as u64), premier).await.unwrap_or(Err(Fin::SansReponse))
    }

    /// Voix dans les deux sens. `None` : j'ai raccroché.
    async fn parler(&self, c: Connection, arret: &mut oneshot::Receiver<()>) -> Option<Fin> {
        let (envoi, mut a_envoyer) = mpsc::channel(8);
        let tampon = Arc::new(Mutex::new(Tampon::default()));
        self.reglages.entendu();
        (self.dire)(Nouvelle::Etablie);
        let _son = (self.outils.parler)(Echange { envoi, tampon: tampon.clone(), reglages: self.reglages.clone() });
        loop {
            tokio::select! {
                Some(p) = a_envoyer.recv() => drop(c.send_datagram(p.into())),
                r = c.read_datagram() => match r {
                    Ok(p) => if let Some((n, v)) = moteur::ouvrir(&p) {
                        self.reglages.entendu();
                        verrou(&tampon).ajouter(n, v);
                    },
                    Err(ConnectionError::ApplicationClosed(_)) => return Some(Fin::Raccroche),
                    Err(e) => {
                        log::info!("appel : liaison perdue : {e}");
                        return Some(Fin::Perdue);
                    }
                },
                _ = &mut *arret => {
                    c.close(0u32.into(), b"fin");
                    return None;
                }
            }
        }
    }
}

async fn ouvrir(local: bool) -> Option<Endpoint> {
    let t = QuicTransportConfig::builder()
        .max_idle_timeout(SILENCE.try_into().ok())
        .keep_alive_interval(Duration::from_secs(4))
        // Environ une demi-seconde de voix : au-delà, elle est périmée.
        .datagram_send_buffer_size(3000)
        .build();
    let relais = if local { RelayMode::Disabled } else { RelayMode::Default };
    let b = Endpoint::builder(presets::Minimal).relay_mode(relais).transport_config(t).alpns(vec![PROTOCOLE.to_vec()]);
    b.bind().await.map_err(|e| log::warn!("appel : liaison : {e}")).ok()
}

/// Seul le contact à qui l'offre était destinée connaît le secret.
async fn verifier(i: iroh::endpoint::Incoming, secret: &str) -> Option<Connection> {
    let c = i.await.ok()?;
    let (mut envoi, mut lecture) = c.accept_bi().await.ok()?;
    let mut lu = [0; SECRET];
    lecture.read_exact(&mut lu).await.ok()?;
    if lu != secret.as_bytes() {
        c.close(403u32.into(), b"inconnu");
        return None;
    }
    envoi.write_all(&[1]).await.ok()?;
    envoi.finish().ok()?;
    Some(c)
}

async fn rejoindre(e: &Endpoint, o: &Offre) -> Option<Connection> {
    let adresse: EndpointAddr = serde_json::from_str(&o.adresse).ok()?;
    let essai = async {
        // L'appelant attend : un réseau capricieux mérite plus d'un essai.
        let c = loop {
            match e.connect(adresse.clone(), PROTOCOLE).await {
                Ok(c) => break c,
                Err(x) => log::info!("appel : essai de liaison : {x}"),
            }
            sleep(Duration::from_millis(500)).await;
        };
        let (mut envoi, mut lecture) = c.open_bi().await.ok()?;
        envoi.write_all(o.secret.as_bytes()).await.ok()?;
        envoi.finish().ok()?;
        let mut ok = [0];
        lecture.read_exact(&mut ok).await.ok()?;
        Some(c)
    };
    timeout(DELAI, essai).await.ok().flatten()
}
