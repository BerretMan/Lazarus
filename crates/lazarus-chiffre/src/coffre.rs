//! Clés, sessions, contacts et file d'envoi. Chaque opération est une transaction unique : l'état de chiffrement
//! et le message sont écrits ensemble, avant tout envoi réseau et avant tout accusé au relais.
use crate::magasin::{self, DERNIER, EC, KYBER, Magasin, SIGNEE, adresse, empreinte};
use crate::ticket::{Ticket, nettoyer_nom};
use crate::{hasard, hex};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use lazarus_core::base::{self, EtatContact};
use lazarus_core::modele::{Conversation, Etat, IdConv, Message, Reseau, maintenant};
use libsignal_protocol::*;
use rand::{Rng, TryRngCore, rngs::OsRng};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::future::Future;
use std::path::Path;
use std::task::{Context, Poll, Waker};
use std::time::SystemTime;

const JOUR: i64 = 86_400_000;
const ROTATION: i64 = 7 * JOUR;
/// Une ancienne clé reste acceptée tant que le relais peut encore livrer un message qui l'utilise.
const ANCIENNES: i64 = 45 * JOUR;
const RESERVE: u32 = 60;
const SEUIL: u32 = 20;
const MAX_CLAIR: usize = 65_536;
/// Certificat signé par l'expéditeur lui-même : sa date de fin n'apporte rien.
const FIN_CERTIFICAT: Timestamp = Timestamp::from_epoch_millis(32_503_680_000_000);

#[derive(Debug)]
pub enum Erreur {
    /// Aucune session utilisable : demander un paquet de clés au relais, puis recommencer.
    SansSession,
    /// Refus définitif, à montrer tel quel.
    Refus(String),
    /// Panne locale : ne rien accuser, réessayer plus tard.
    Base(String),
}

impl From<rusqlite::Error> for Erreur {
    fn from(e: rusqlite::Error) -> Self {
        Self::Base(e.to_string())
    }
}

impl From<SignalProtocolError> for Erreur {
    fn from(e: SignalProtocolError) -> Self {
        match e {
            // Seul le magasin SQLite produit cette erreur.
            SignalProtocolError::ApplicationCallbackError(_, e) => Self::Base(e.to_string()),
            e => Self::Refus(e.to_string()),
        }
    }
}

impl std::fmt::Display for Erreur {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SansSession => f.write_str("aucune session"),
            Self::Refus(t) => f.write_str(t),
            Self::Base(e) => write!(f, "base locale : {e}"),
        }
    }
}

/// Ramène les erreurs de courbe, que libsignal n'expose pas, à son erreur générale.
fn cb<T, E: Into<SignalProtocolError>>(r: Result<T, E>) -> Result<T, SignalProtocolError> {
    r.map_err(Into::into)
}

pub type Res<T> = Result<T, Erreur>;

fn refus<T>(t: &str) -> Res<T> {
    Err(Erreur::Refus(t.into()))
}

pub struct Compte {
    pub nom: String,
    pub relais: String,
    pub boite: String,
    pub jeton: String,
    pub depot: String,
}

/// Enveloppe chiffrée en attente de dépôt, avec sa destination.
pub struct Envoi {
    pub n: i64,
    pub contact: String,
    pub local: Option<String>,
    pub enveloppe: String,
    pub corps: String,
    pub adresse: Adresse,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adresse {
    pub relais: String,
    pub boite: String,
    pub depot: String,
}

#[derive(Debug, PartialEq)]
pub enum Recu {
    Message(Message),
    /// Quelqu'un d'inconnu veut écrire.
    Demande(String),
    /// Déjà vu, bloqué ou sans rien à montrer.
    Rien,
}

/// Paquet de clés donné par le relais. Rien n'y est cru sur parole : clé d'identité et signatures sont vérifiées.
#[derive(Deserialize)]
pub struct Paquet {
    identite: String,
    enregistrement: u32,
    signee: Cle,
    unique: Option<Cle>,
    kyber: Cle,
}

#[derive(Serialize, Deserialize)]
struct Cle {
    id: u32,
    cle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sig: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Contenu {
    v: u8,
    id: String,
    date: i64,
    /// Absent : simple prise de contact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    texte: Option<String>,
    /// Mon ticket, tant que l'autre ne m'a jamais écrit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ticket: Option<String>,
}

/// Le magasin SQLite répond toujours tout de suite.
pub(crate) fn prete<T>(f: impl Future<Output = T>) -> T {
    match std::pin::pin!(f).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => v,
        Poll::Pending => unreachable!("le magasin local n'attend jamais"),
    }
}

/// Complète à une puissance de deux : la taille d'un message ne dit presque rien de sa longueur.
fn completer(mut b: Vec<u8>) -> Option<Vec<u8>> {
    b.push(0x80);
    let n = b.len().next_power_of_two().max(512);
    b.resize(n, 0);
    (n <= MAX_CLAIR).then_some(b)
}

fn decompleter(b: &[u8]) -> Option<&[u8]> {
    let n = b.iter().rposition(|x| *x != 0)?;
    (b[n] == 0x80).then(|| &b[..n])
}

fn adr(nom: &str) -> ProtocolAddress {
    ProtocolAddress::new(nom.into(), DeviceId::new(1).expect("1 est un appareil valide"))
}

fn dec(s: &str) -> Res<Vec<u8>> {
    B64.decode(s).map_err(|_| Erreur::Refus("clé illisible".into()))
}

impl Paquet {
    fn ouvrir(&self) -> Res<PreKeyBundle> {
        let sig = |c: &Cle| dec(c.sig.as_deref().unwrap_or_default());
        let unique = match &self.unique {
            Some(c) => Some((c.id.into(), cb(PublicKey::deserialize(&dec(&c.cle)?))?)),
            None => None,
        };
        Ok(PreKeyBundle::new(
            self.enregistrement,
            DeviceId::new(1).expect("1 est un appareil valide"),
            unique,
            self.signee.id.into(),
            cb(PublicKey::deserialize(&dec(&self.signee.cle)?))?,
            sig(&self.signee)?,
            self.kyber.id.into(),
            kem::PublicKey::deserialize(&dec(&self.kyber.cle)?)?,
            sig(&self.kyber)?,
            IdentityKey::decode(&dec(&self.identite)?)?,
        )?)
    }
}

pub struct Coffre {
    cx: Connection,
}

impl Coffre {
    /// Même fichier que l'historique : une seule transaction couvre la session et le message.
    pub fn ouvrir(fichier: &Path) -> rusqlite::Result<Self> {
        let cx = base::ouvrir_connexion(fichier)?;
        cx.execute_batch(magasin::SCHEMA)?;
        Ok(Self { cx })
    }

    fn tx(&mut self) -> rusqlite::Result<Transaction<'_>> {
        self.cx.transaction_with_behavior(TransactionBehavior::Immediate)
    }

    /// Compte déclaré auprès du relais.
    pub fn compte(&self) -> rusqlite::Result<Option<Compte>> {
        self.cx
            .query_row("SELECT nom,relais,boite,jeton,depot FROM lz_compte WHERE boite<>''", [], |r| {
                Ok(Compte { nom: r.get(0)?, relais: r.get(1)?, boite: r.get(2)?, jeton: r.get(3)?, depot: r.get(4)? })
            })
            .optional()
    }

    /// Crée une identité neuve et rend la demande d'inscription à envoyer au relais.
    pub fn creer(&mut self, nom: &str, relais: &str) -> Res<Value> {
        let nom = nettoyer_nom(nom);
        if nom.is_empty() {
            return refus("Le nom est vide.");
        }
        let tx = self.tx()?;
        for t in magasin::TABLES {
            tx.execute(&format!("DELETE FROM {t}"), [])?;
        }
        let mut rng = OsRng.unwrap_err();
        let id = IdentityKeyPair::generate(&mut rng);
        let (jeton, depot) = (hex(&hasard::<32>()), hex(&hasard::<32>()));
        let enregistrement: u32 = rng.random_range(1..16380);
        // Premier identifiant de clé au hasard, comme le recommande Signal.
        let prochain: u32 = rng.random_range(1..0x0fff_ffff) & 0x7f_ffff;
        tx.execute(
            "INSERT INTO lz_compte VALUES(1,?1,?2,'',?3,?4,?5,?6,?7,0)",
            params![nom, relais, jeton, depot, &*id.serialize(), enregistrement, prochain.max(1)],
        )?;
        let cles = fabriquer(&tx, RESERVE, RESERVE, maintenant())?;
        tx.commit()?;
        let mut v = json!({
            "jeton": jeton, "depot": depot, "enregistrement": enregistrement, "identite": B64.encode(id.identity_key().serialize()),
        });
        if let (Value::Object(v), Value::Object(c)) = (&mut v, cles) {
            v.extend(c);
        }
        Ok(v)
    }

    pub fn inscrit(&mut self, boite: &str) -> Res<()> {
        self.cx.execute("UPDATE lz_compte SET boite=?1", [boite])?;
        Ok(())
    }

    /// Clés à publier s'il en manque ou si les clés signées ont vieilli.
    pub fn renouveler(&mut self, ec: u32, kyber: u32) -> Res<Option<Value>> {
        let t = maintenant();
        let rotation: i64 = self.cx.query_row("SELECT rotation FROM lz_compte", [], |r| r.get(0))?;
        let manque = |n: u32| if n < SEUIL { RESERVE - n } else { 0 };
        if manque(ec) == 0 && manque(kyber) == 0 && t - rotation < ROTATION {
            return Ok(None);
        }
        let tx = self.tx()?;
        let v = fabriquer(&tx, manque(ec), manque(kyber), t)?;
        tx.execute("DELETE FROM lz_cles WHERE genre IN (?1,?2) AND cree<?3", params![SIGNEE, DERNIER, t - ANCIENNES])?;
        tx.execute("DELETE FROM lz_kyber_vus WHERE kyber NOT IN (SELECT id FROM lz_cles WHERE genre=?1)", [DERNIER])?;
        tx.commit()?;
        Ok(Some(v))
    }

    /// Les clés signées ne sont tenues pour renouvelées qu'une fois acceptées par le relais.
    pub fn renouvele(&mut self) -> Res<()> {
        self.cx.execute("UPDATE lz_compte SET rotation=?1", [maintenant()])?;
        Ok(())
    }

    pub fn ticket(&self) -> Res<Ticket> {
        ticket(&self.cx)
    }

    /// Ajoute un contact ; rend son identifiant, et s'il faut le prévenir.
    pub fn ajouter(&mut self, texte: &str) -> Res<(String, bool)> {
        let Some(t) = Ticket::lire(texte) else { return refus("Ce ticket n'est pas valide. Copiez-le en entier.") };
        let id = hex(&t.empreinte);
        let tx = self.tx()?;
        if id == moi(&tx)?.0 {
            return refus("C'est votre propre ticket.");
        }
        let avant = etat(&tx, &id)?;
        ranger(&tx, &id, &t, EtatContact::Accepte)?;
        tx.execute("UPDATE contacts SET etat=?2 WHERE id=?1", params![id, EtatContact::Accepte as i64])?;
        ouvrir_conversation(&tx, &id, &t.nom, "", None)?;
        securiser(&tx, &id)?;
        tx.commit()?;
        Ok((id, avant != Some(EtatContact::Accepte)))
    }

    pub fn accepter(&mut self, id: &str) -> Res<()> {
        let n = self.cx.execute("UPDATE contacts SET etat=?2 WHERE id=?1 AND boite<>''", params![id, EtatContact::Accepte as i64])?;
        if n == 0 { refus("Ce contact n'a pas donné son adresse.") } else { Ok(()) }
    }

    pub fn bloquer(&mut self, id: &str) -> Res<()> {
        let tx = self.tx()?;
        tx.execute("UPDATE contacts SET etat=?2 WHERE id=?1", params![id, EtatContact::Bloque as i64])?;
        tx.execute("DELETE FROM lz_envois WHERE contact=?1", [id])?;
        for sql in ["DELETE FROM messages WHERE reseau=?1 AND conv=?2", "DELETE FROM conversations WHERE reseau=?1 AND id=?2"] {
            tx.execute(sql, params![Reseau::Lazarus.cle(), id])?;
        }
        Ok(tx.commit()?)
    }

    pub fn adresse(&self, id: &str) -> Res<Adresse> {
        let sql = "SELECT relais,boite,depot FROM contacts WHERE id=?1 AND etat=?2 AND boite<>''";
        let lire = |r: &rusqlite::Row<'_>| Ok(Adresse { relais: r.get(0)?, boite: r.get(1)?, depot: r.get(2)? });
        match self.cx.query_row(sql, params![id, EtatContact::Accepte as i64], lire).optional()? {
            Some(a) => Ok(a),
            None => refus("Ce contact n'est pas accepté."),
        }
    }

    /// Chiffre et met en file. `texte` absent : prise de contact. Rappelée avec le même `local`, ne fait rien de plus.
    pub fn chiffrer(&mut self, contact: &str, texte: Option<&str>, local: Option<&str>, paquet: Option<&Paquet>) -> Res<()> {
        self.adresse(contact)?;
        let tx = self.tx()?;
        if let Some(l) = local
            && tx.query_row("SELECT 1 FROM lz_envois WHERE local=?1", [l], |_| Ok(())).optional()?.is_some()
        {
            return Ok(());
        }
        let (moi, cles) = moi(&tx)?;
        let (a, b) = (adr(&moi), adr(contact));
        let (mut s, mut i, now, mut rng) = (Magasin(&tx), Magasin(&tx), SystemTime::now(), OsRng.unwrap_err());
        if let Some(p) = paquet {
            let p = p.ouvrir()?;
            if adresse(p.identity_key()?) != contact {
                return refus("Le relais a présenté une autre clé que celle du ticket. Message non envoyé.");
            }
            prete(process_prekey_bundle(&b, &a, &mut s, &mut i, &p, now, &mut rng))?;
        }
        let exige = SessionUsabilityRequirements::EstablishedWithPqxdh | SessionUsabilityRequirements::Spqr;
        let session = prete(s.load_session(&b))?;
        if !session.is_some_and(|x| x.has_usable_sender_chain(now, exige | SessionUsabilityRequirements::NotStale).unwrap_or(false)) {
            return if paquet.is_some() { refus("Session post-quantique impossible avec ce contact.") } else { Err(Erreur::SansSession) };
        }
        let connu: bool = tx.query_row("SELECT vu FROM contacts WHERE id=?1", [contact], |r| r.get(0))?;
        let c = Contenu {
            v: 1,
            id: local.map_or_else(|| hex(&hasard::<16>()), |l| l.trim_start_matches("local:").to_string()),
            date: maintenant(),
            texte: texte.map(str::to_string),
            ticket: if connu { None } else { Some(ticket(&tx)?.ecrire()) },
        };
        let clair = serde_json::to_vec(&c).map_err(|e| Erreur::Refus(e.to_string()))?;
        let Some(clair) = completer(clair) else { return refus("Message trop long. Coupez-le en plusieurs parties.") };
        let srv = ServerCertificate::new(1, *cles.public_key(), cles.private_key(), &mut rng)?;
        let cert = SenderCertificate::new(moi, None, *cles.public_key(), a.device_id(), FIN_CERTIFICAT, srv, cles.private_key(), &mut rng)?;
        let env = prete(sealed_sender_encrypt(&b, &cert, &clair, &mut s, &mut i, now, &mut rng))?;
        tx.execute(
            "INSERT INTO lz_envois(contact,local,enveloppe,corps) VALUES(?1,?2,?3,?4)",
            params![contact, local, hex(&hasard::<16>()), B64.encode(env)],
        )?;
        securiser(&tx, contact)?;
        Ok(tx.commit()?)
    }

    pub fn envois(&self) -> Res<Vec<Envoi>> {
        let mut s = self.cx.prepare_cached(
            "SELECT e.n,e.contact,e.local,e.enveloppe,e.corps,c.relais,c.boite,c.depot
             FROM lz_envois e JOIN contacts c ON c.id=e.contact ORDER BY e.n LIMIT 100",
        )?;
        let l = s.query_map([], |r| {
            Ok(Envoi {
                n: r.get(0)?,
                contact: r.get(1)?,
                local: r.get(2)?,
                enveloppe: r.get(3)?,
                corps: r.get(4)?,
                adresse: Adresse { relais: r.get(5)?, boite: r.get(6)?, depot: r.get(7)? },
            })
        })?;
        Ok(l.collect::<rusqlite::Result<_>>()?)
    }

    pub fn retirer(&mut self, n: i64) -> Res<()> {
        self.cx.execute("DELETE FROM lz_envois WHERE n=?1", [n])?;
        Ok(())
    }

    /// Déchiffre une enveloppe et enregistre son message. Si une erreur survient, rien n'a changé.
    pub fn recevoir(&mut self, enveloppe: &[u8]) -> Res<Recu> {
        let tx = self.tx()?;
        let (moi, _) = moi(&tx)?;
        let m = Magasin(&tx);
        let u = prete(sealed_sender_decrypt_to_usmc(enveloppe, &m))?;
        let cert = u.sender()?;
        let de = cert.sender_uuid()?.to_string();
        let cle = cert.key()?;
        // Le certificat n'engage que son auteur : on exige que l'adresse découle de la clé qui l'a signé.
        if de != adresse(&IdentityKey::new(cle)) || !cert.validate(&cle, Timestamp::from_epoch_millis(maintenant().max(0) as u64))? {
            return refus("expéditeur non prouvé");
        }
        if de == moi || cert.sender_device_id()? != adr(&de).device_id() {
            return refus("expéditeur invalide");
        }
        let avant = etat(&tx, &de)?;
        if avant == Some(EtatContact::Bloque) {
            return Ok(Recu::Rien);
        }
        let chiffre = match u.msg_type()? {
            CiphertextMessageType::PreKey => CiphertextMessage::PreKeySignalMessage(PreKeySignalMessage::try_from(u.contents()?)?),
            CiphertextMessageType::Whisper => CiphertextMessage::SignalMessage(SignalMessage::try_from(u.contents()?)?),
            _ => return refus("type de message inattendu"),
        };
        let (a, b) = (adr(&de), adr(&moi));
        let (mut s, mut i, mut p, mut k) = (m, m, m, m);
        let clair = match prete(message_decrypt(&chiffre, &a, &b, &mut s, &mut i, &mut p, &m, &mut k, &mut OsRng.unwrap_err())) {
            Err(SignalProtocolError::DuplicatedMessage(..)) => return Ok(Recu::Rien),
            r => r?,
        };
        let session = prete(m.load_session(&a))?;
        if !session.is_some_and(|x| {
            x.has_usable_sender_chain(SystemTime::now(), SessionUsabilityRequirements::EstablishedWithPqxdh).unwrap_or(false)
        }) {
            return refus("session non post-quantique refusée");
        }
        let c: Contenu = match decompleter(&clair).map(serde_json::from_slice) {
            Some(Ok(c)) => c,
            _ => return refus("contenu illisible"),
        };
        if c.v != 1 || c.id.is_empty() || c.id.len() > 64 || !c.id.bytes().all(|x| x.is_ascii_alphanumeric()) {
            return refus("contenu d'une version inconnue");
        }

        // Le ticket joint n'est retenu que s'il désigne bien l'expéditeur.
        let t = c.ticket.as_deref().and_then(Ticket::lire).filter(|t| hex(&t.empreinte) == de);
        let nom = t.as_ref().map_or_else(|| format!("Inconnu {}", &de[..8]), |t| t.nom.clone());
        match &t {
            Some(t) => ranger(&tx, &de, t, EtatContact::Demande)?,
            None if avant.is_none() => {
                tx.execute("INSERT INTO contacts(id,nom,etat) VALUES(?1,?2,?3)", params![de, nom, EtatContact::Demande as i64])?;
            }
            None => {}
        }
        tx.execute("UPDATE contacts SET vu=1 WHERE id=?1", [&de])?;
        securiser(&tx, &de)?;
        if avant.is_none() {
            ouvrir_conversation(&tx, &de, &nom, "Demande de contact", c.texte.is_none().then_some(1))?;
        }
        let nom: String = tx.query_row("SELECT nom FROM contacts WHERE id=?1", [&de], |r| r.get(0))?;
        let mut recu = if avant.is_none() { Recu::Demande(nom.clone()) } else { Recu::Rien };
        if let Some(texte) = c.texte {
            let msg = Message {
                conv: IdConv::new(Reseau::Lazarus, &*de),
                id: format!("r:{}", c.id),
                auteur: nom,
                moi: false,
                texte,
                date: c.date.clamp(0, maintenant()), // une horloge en avance ne doit pas rester en bas du fil
                etat: Etat::Envoye,
                media: None,
            };
            if base::enregistrer_message(&tx, &msg, true)? && avant.is_some() {
                recu = Recu::Message(msg);
            }
        }
        tx.commit()?;
        Ok(recu)
    }

    pub fn effacer(&mut self) -> Res<()> {
        let tx = self.tx()?;
        for t in magasin::TABLES {
            tx.execute(&format!("DELETE FROM {t}"), [])?;
        }
        tx.execute("DELETE FROM contacts", [])?;
        Ok(tx.commit()?)
    }
}

fn moi(cx: &Connection) -> Res<(String, IdentityKeyPair)> {
    let k = prete(Magasin(cx).get_identity_key_pair())?;
    Ok((adresse(k.identity_key()), k))
}

fn ticket(cx: &Connection) -> Res<Ticket> {
    let (_, k) = moi(cx)?;
    let lu = cx.query_row("SELECT nom,relais,boite,depot FROM lz_compte", [], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })?;
    let (Some(boite), Some(depot)) = (octets(&lu.2), octets(&lu.3)) else { return refus("Compte Lazarus incomplet.") };
    Ok(Ticket { nom: lu.0, relais: lu.1, boite, depot, empreinte: empreinte(k.identity_key()) })
}

pub(crate) fn octets<const N: usize>(h: &str) -> Option<[u8; N]> {
    let mut b = [0; N];
    if h.len() != 2 * N || !h.is_ascii() {
        return None;
    }
    for (i, x) in b.iter_mut().enumerate() {
        *x = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(b)
}

fn etat(cx: &Connection, id: &str) -> Res<Option<EtatContact>> {
    Ok(cx.query_row("SELECT etat FROM contacts WHERE id=?1", [id], |r| r.get(0)).optional()?.map(EtatContact::depuis))
}

/// Crée le contact avec l'état donné, ou met à jour son adresse de dépôt sans changer son état ni son nom.
fn ranger(cx: &Connection, id: &str, t: &Ticket, e: EtatContact) -> Res<()> {
    cx.execute(
        "INSERT INTO contacts(id,nom,etat,relais,boite,depot) VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(id) DO UPDATE SET relais=?4, boite=?5, depot=?6",
        params![id, t.nom, e as i64, t.relais, hex(&t.boite), hex(&t.depot)],
    )?;
    Ok(())
}

fn ouvrir_conversation(cx: &Connection, id: &str, nom: &str, apercu: &str, non_lus: Option<u32>) -> Res<()> {
    let cle = IdConv::new(Reseau::Lazarus, id);
    let c = Conversation { cle, titre: nom.into(), groupe: false, non_lus: 0, dernier: maintenant(), apercu: apercu.into(), avatar: None };
    Ok(base::enregistrer_conversation(cx, &c, non_lus)?)
}

/// Calcule une fois le numéro de sécurité (60 chiffres), dès que la clé du contact est connue.
fn securiser(cx: &Connection, id: &str) -> Res<()> {
    let vide: bool = cx.query_row("SELECT securite='' FROM contacts WHERE id=?1", [id], |r| r.get(0))?;
    let Some(leur) = prete(Magasin(cx).get_identity(&adr(id)))?.filter(|_| vide) else { return Ok(()) };
    let (moi, k) = moi(cx)?;
    let n = Fingerprint::new(2, 5200, moi.as_bytes(), k.identity_key(), id.as_bytes(), &leur)
        .and_then(|f| f.display_string())
        .map_err(|e| Erreur::Refus(e.to_string()))?;
    cx.execute("UPDATE contacts SET securite=?2 WHERE id=?1", params![id, n])?;
    Ok(())
}

/// Fabrique, range et rend sous forme publiable : une clé signée, une clé Kyber de dernier recours, et des clés à usage unique.
fn fabriquer(cx: &Connection, ec: u32, kyber: u32, t: i64) -> Res<Value> {
    let (_, moi) = moi(cx)?;
    let mut m = Magasin(cx);
    let mut rng = OsRng.unwrap_err();
    let debut: u32 = cx.query_row("SELECT prochain FROM lz_compte", [], |r| r.get(0))?;
    // 24 bits au plus, jamais zéro.
    let suivant = |n: u32| (n % 0xff_ffff) + 1;
    let mut id = debut;
    let quand = Timestamp::from_epoch_millis(t.max(0) as u64);
    let publier = |id: u32, cle: &[u8], sig: Option<&[u8]>| Cle { id, cle: B64.encode(cle), sig: sig.map(|s| B64.encode(s)) };

    let kyber_neuve = |id: u32, genre: &str| -> Res<Cle> {
        let k = kem::KeyPair::generate(kem::KeyType::Kyber1024, &mut OsRng.unwrap_err());
        let s = cb(moi.private_key().calculate_signature(&k.public_key.serialize(), &mut OsRng.unwrap_err()))?;
        Magasin(cx).garder(genre, id, &KyberPreKeyRecord::new(id.into(), quand, &k, &s).serialize()?, t)?;
        Ok(publier(id, &k.public_key.serialize(), Some(&s)))
    };
    let dernier = kyber_neuve(id, DERNIER)?;
    let mut kybers = vec![];
    for _ in 0..kyber {
        id = suivant(id);
        kybers.push(kyber_neuve(id, KYBER)?);
    }

    let signee = KeyPair::generate(&mut rng);
    let sig = cb(moi.private_key().calculate_signature(&signee.public_key.serialize(), &mut rng))?;
    prete(m.save_signed_pre_key(debut.into(), &SignedPreKeyRecord::new(debut.into(), quand, &signee, &sig)))?;
    let mut uniques = vec![];
    let mut ide = debut;
    for _ in 0..ec {
        ide = suivant(ide);
        let k = KeyPair::generate(&mut rng);
        m.garder(EC, ide, &PreKeyRecord::new(ide.into(), &k).serialize()?, t)?;
        uniques.push(publier(ide, &k.public_key.serialize(), None));
    }
    cx.execute("UPDATE lz_compte SET prochain=?1", [suivant(id.max(ide))])?;
    Ok(json!({
        "signee": publier(debut, &signee.public_key.serialize(), Some(&sig)),
        "kyber": dernier, "uniques": uniques, "kyber_uniques": kybers,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remplissage() {
        for n in [0, 1, 510, 511, 512, 4000] {
            let b = vec![7u8; n];
            let c = completer(b.clone()).unwrap();
            assert!(c.len().is_power_of_two() && c.len() >= 512);
            assert_eq!(decompleter(&c), Some(&b[..]));
        }
        assert!(completer(vec![1; MAX_CLAIR]).is_none());
        assert_eq!(decompleter(&[0; 9]), None);
        assert_eq!(decompleter(&[1, 0]), None);
    }
}
