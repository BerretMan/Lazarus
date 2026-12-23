//! Stockage libsignal dans SQLite. Rien n'y attend jamais : chaque `Future` est prêt au premier appel,
//! ce qui permet de tout faire dans une seule transaction, sans thread dédié (voir `coffre::prete`).
use async_trait::async_trait;
use libsignal_protocol::*;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lz_compte(
  un INTEGER PRIMARY KEY CHECK(un=1), nom TEXT NOT NULL, relais TEXT NOT NULL, boite TEXT NOT NULL,
  jeton TEXT NOT NULL, depot TEXT NOT NULL, identite BLOB NOT NULL, enregistrement INTEGER NOT NULL,
  prochain INTEGER NOT NULL, rotation INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS lz_cles(
  genre TEXT NOT NULL, id INTEGER NOT NULL, donnees BLOB NOT NULL, cree INTEGER NOT NULL,
  PRIMARY KEY(genre, id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lz_kyber_vus(
  kyber INTEGER NOT NULL, ec INTEGER NOT NULL, base BLOB NOT NULL, PRIMARY KEY(kyber, ec, base)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lz_identites(adresse TEXT PRIMARY KEY, cle BLOB NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lz_sessions(adresse TEXT PRIMARY KEY, donnees BLOB NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lz_envois(
  n INTEGER PRIMARY KEY AUTOINCREMENT, contact TEXT NOT NULL, local TEXT, enveloppe TEXT NOT NULL, corps TEXT NOT NULL);
-- Fichier à déposer avant l'enveloppe `envoi` ; `faits` : morceaux déjà déposés. La ligne disparaît avec la clé une fois fini.
CREATE TABLE IF NOT EXISTS lz_pieces(
  envoi INTEGER PRIMARY KEY, piece TEXT NOT NULL, fichier TEXT NOT NULL, faits INTEGER NOT NULL DEFAULT 0);
-- Ma photo de profil ; `version` est l'empreinte du fichier.
CREATE TABLE IF NOT EXISTS lz_photo(un INTEGER PRIMARY KEY CHECK(un=1), fichier TEXT NOT NULL, version TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS lz_photos_envoyees(contact TEXT PRIMARY KEY, version TEXT NOT NULL) WITHOUT ROWID;
-- Dernière photo annoncée par un contact ; `piece` est vide une fois téléchargée ou retirée.
CREATE TABLE IF NOT EXISTS lz_photos_recues(contact TEXT PRIMARY KEY, date INTEGER NOT NULL, piece TEXT NOT NULL) WITHOUT ROWID;
-- Fichiers devenus inutiles, à effacer du relais.
CREATE TABLE IF NOT EXISTS lz_effacements(id TEXT PRIMARY KEY) WITHOUT ROWID;
-- Fichiers que j'ai déposés chez un contact, à y effacer.
CREATE TABLE IF NOT EXISTS lz_retraits(contact TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY(contact, id)) WITHOUT ROWID;
-- Rang de mon dernier geste vers chaque contact : il les ordonne sans dépendre de l'horloge.
CREATE TABLE IF NOT EXISTS lz_rangs(contact TEXT PRIMARY KEY, n INTEGER NOT NULL) WITHOUT ROWID;
-- Geste (réaction, modification, suppression) porté par l'enveloppe `envoi`.
CREATE TABLE IF NOT EXISTS lz_gestes_envoyes(envoi INTEGER PRIMARY KEY, message TEXT NOT NULL, genre INTEGER NOT NULL, valeur TEXT NOT NULL);
-- Dernier geste reçu par message et par genre. `valeur` se vide une fois appliquée ; la ligne écarte ensuite un geste
-- plus ancien, ou un message supprimé qui reviendrait.
CREATE TABLE IF NOT EXISTS lz_gestes_recus(
  contact TEXT NOT NULL, message TEXT NOT NULL, genre INTEGER NOT NULL, n INTEGER NOT NULL, valeur TEXT NOT NULL,
  UNIQUE(contact, message, genre));
";
pub const TABLES: [&str; 15] = [
    "lz_compte",
    "lz_cles",
    "lz_kyber_vus",
    "lz_identites",
    "lz_sessions",
    "lz_envois",
    "lz_pieces",
    "lz_photo",
    "lz_photos_envoyees",
    "lz_photos_recues",
    "lz_effacements",
    "lz_retraits",
    "lz_rangs",
    "lz_gestes_envoyes",
    "lz_gestes_recus",
];

/// Une base de la première version n'a pas la colonne `genre`.
pub fn preparer(cx: &Connection) -> rusqlite::Result<()> {
    cx.execute_batch(SCHEMA)?;
    let la: bool = cx.query_row("SELECT count(*) FROM pragma_table_info('lz_envois') WHERE name='genre'", [], |r| r.get(0))?;
    if la { Ok(()) } else { cx.execute_batch("ALTER TABLE lz_envois ADD COLUMN genre INTEGER NOT NULL DEFAULT 0") }
}

/// Genres de clés : à usage unique (« ec », « kyber »), ou renouvelées (« signee », « dernier »).
pub const EC: &str = "ec";
pub const KYBER: &str = "kyber";
pub const SIGNEE: &str = "signee";
pub const DERNIER: &str = "dernier";

type R<T> = Result<T, SignalProtocolError>;

/// L'adresse d'une personne est l'empreinte de sa clé : changer de clé, c'est être quelqu'un d'autre.
pub fn empreinte(k: &IdentityKey) -> [u8; 32] {
    Sha256::digest(k.serialize()).into()
}

pub fn adresse(k: &IdentityKey) -> String {
    crate::hex(&empreinte(k))
}

#[derive(Clone, Copy)]
pub struct Magasin<'a>(pub &'a Connection);

/// libsignal exige une erreur `UnwindSafe`, ce que n'est pas celle de rusqlite.
#[derive(Debug)]
struct ErreurSql(String);

impl std::fmt::Display for ErreurSql {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ErreurSql {}

fn sql(e: rusqlite::Error) -> SignalProtocolError {
    SignalProtocolError::ApplicationCallbackError("sqlite", Box::new(ErreurSql(e.to_string())))
}

impl Magasin<'_> {
    fn cle(&self, genre: &str, id: u32) -> R<Option<Vec<u8>>> {
        self.0.query_row("SELECT donnees FROM lz_cles WHERE genre=?1 AND id=?2", params![genre, id], |r| r.get(0)).optional().map_err(sql)
    }

    pub fn garder(&self, genre: &str, id: u32, donnees: &[u8], cree: i64) -> R<()> {
        self.0.execute("INSERT OR REPLACE INTO lz_cles VALUES(?1,?2,?3,?4)", params![genre, id, donnees, cree]).map(drop).map_err(sql)
    }

    fn oublier(&self, genre: &str, id: u32) -> R<()> {
        self.0.execute("DELETE FROM lz_cles WHERE genre=?1 AND id=?2", params![genre, id]).map(drop).map_err(sql)
    }
}

#[async_trait(?Send)]
impl IdentityKeyStore for Magasin<'_> {
    async fn get_identity_key_pair(&self) -> R<IdentityKeyPair> {
        let b: Vec<u8> = self.0.query_row("SELECT identite FROM lz_compte", [], |r| r.get(0)).map_err(sql)?;
        IdentityKeyPair::try_from(b.as_slice())
    }

    async fn get_local_registration_id(&self) -> R<u32> {
        self.0.query_row("SELECT enregistrement FROM lz_compte", [], |r| r.get(0)).map_err(sql)
    }

    async fn save_identity(&mut self, a: &ProtocolAddress, k: &IdentityKey) -> R<IdentityChange> {
        if a.name() != adresse(k) {
            return Err(SignalProtocolError::UntrustedIdentity(a.clone()));
        }
        self.0.execute("INSERT OR IGNORE INTO lz_identites VALUES(?1,?2)", params![a.name(), &*k.serialize()]).map_err(sql)?;
        Ok(IdentityChange::NewOrUnchanged)
    }

    async fn is_trusted_identity(&self, a: &ProtocolAddress, k: &IdentityKey, _: Direction) -> R<bool> {
        Ok(a.name() == adresse(k))
    }

    async fn get_identity(&self, a: &ProtocolAddress) -> R<Option<IdentityKey>> {
        let sql_ = "SELECT cle FROM lz_identites WHERE adresse=?1";
        let b: Option<Vec<u8>> = self.0.query_row(sql_, [a.name()], |r| r.get(0)).optional().map_err(sql)?;
        b.map(|b| IdentityKey::decode(&b)).transpose()
    }
}

#[async_trait(?Send)]
impl SessionStore for Magasin<'_> {
    async fn load_session(&self, a: &ProtocolAddress) -> R<Option<SessionRecord>> {
        let sql_ = "SELECT donnees FROM lz_sessions WHERE adresse=?1";
        let b: Option<Vec<u8>> = self.0.query_row(sql_, [a.name()], |r| r.get(0)).optional().map_err(sql)?;
        b.map(|b| SessionRecord::deserialize(&b)).transpose()
    }

    async fn store_session(&mut self, a: &ProtocolAddress, s: &SessionRecord) -> R<()> {
        self.0.execute("INSERT OR REPLACE INTO lz_sessions VALUES(?1,?2)", params![a.name(), s.serialize()?]).map(drop).map_err(sql)
    }
}

#[async_trait(?Send)]
impl PreKeyStore for Magasin<'_> {
    async fn get_pre_key(&self, id: PreKeyId) -> R<PreKeyRecord> {
        PreKeyRecord::deserialize(&self.cle(EC, id.into())?.ok_or(SignalProtocolError::InvalidPreKeyId)?)
    }

    async fn save_pre_key(&mut self, id: PreKeyId, k: &PreKeyRecord) -> R<()> {
        self.garder(EC, id.into(), &k.serialize()?, 0)
    }

    async fn remove_pre_key(&mut self, id: PreKeyId) -> R<()> {
        self.oublier(EC, id.into())
    }
}

#[async_trait(?Send)]
impl SignedPreKeyStore for Magasin<'_> {
    async fn get_signed_pre_key(&self, id: SignedPreKeyId) -> R<SignedPreKeyRecord> {
        SignedPreKeyRecord::deserialize(&self.cle(SIGNEE, id.into())?.ok_or(SignalProtocolError::InvalidSignedPreKeyId)?)
    }

    async fn save_signed_pre_key(&mut self, id: SignedPreKeyId, k: &SignedPreKeyRecord) -> R<()> {
        self.garder(SIGNEE, id.into(), &k.serialize()?, k.timestamp()?.epoch_millis() as i64)
    }
}

#[async_trait(?Send)]
impl KyberPreKeyStore for Magasin<'_> {
    async fn get_kyber_pre_key(&self, id: KyberPreKeyId) -> R<KyberPreKeyRecord> {
        let id = id.into();
        let b = self.cle(KYBER, id)?.or(self.cle(DERNIER, id)?).ok_or(SignalProtocolError::InvalidKyberPreKeyId)?;
        KyberPreKeyRecord::deserialize(&b)
    }

    async fn save_kyber_pre_key(&mut self, id: KyberPreKeyId, k: &KyberPreKeyRecord) -> R<()> {
        self.garder(KYBER, id.into(), &k.serialize()?, k.timestamp()?.epoch_millis() as i64)
    }

    async fn mark_kyber_pre_key_used(&mut self, id: KyberPreKeyId, ec: SignedPreKeyId, base: &PublicKey) -> R<()> {
        let id: u32 = id.into();
        if self.cle(DERNIER, id)?.is_none() {
            return self.oublier(KYBER, id);
        }
        // La clé de dernier recours sert plusieurs fois, mais jamais deux fois avec la même clé de base (rejeu).
        let n = self
            .0
            .execute("INSERT OR IGNORE INTO lz_kyber_vus VALUES(?1,?2,?3)", params![id, u32::from(ec), &*base.serialize()])
            .map_err(sql)?;
        if n == 0 {
            Err(SignalProtocolError::InvalidMessage(CiphertextMessageType::PreKey, "clé de base déjà vue".into()))
        } else {
            Ok(())
        }
    }
}
