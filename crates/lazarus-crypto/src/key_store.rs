//! libsignal storage in SQLite. Nothing ever waits in it: each `Future` is ready at the first call, which makes it
//! possible to do everything in a single transaction, without a dedicated thread (see `vault::ready_one`).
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
-- File to drop before the envelope `envoi`; `faits`: chunks already dropped. The row goes away with the key once done.
CREATE TABLE IF NOT EXISTS lz_pieces(
  envoi INTEGER PRIMARY KEY, piece TEXT NOT NULL, fichier TEXT NOT NULL, faits INTEGER NOT NULL DEFAULT 0);
-- My profile photo; `version` is the fingerprint of the file.
CREATE TABLE IF NOT EXISTS lz_photo(un INTEGER PRIMARY KEY CHECK(un=1), fichier TEXT NOT NULL, version TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS lz_photos_envoyees(contact TEXT PRIMARY KEY, version TEXT NOT NULL) WITHOUT ROWID;
-- Last photo announced by a contact; `piece` is empty once downloaded or withdrawn.
CREATE TABLE IF NOT EXISTS lz_photos_recues(contact TEXT PRIMARY KEY, date INTEGER NOT NULL, piece TEXT NOT NULL) WITHOUT ROWID;
-- Files that became useless, to erase from the relay.
CREATE TABLE IF NOT EXISTS lz_effacements(id TEXT PRIMARY KEY) WITHOUT ROWID;
-- Files I dropped at a contact's, to erase there.
CREATE TABLE IF NOT EXISTS lz_retraits(contact TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY(contact, id)) WITHOUT ROWID;
-- Rank of my last gesture towards each contact: it orders them without relying on the clock.
CREATE TABLE IF NOT EXISTS lz_rangs(contact TEXT PRIMARY KEY, n INTEGER NOT NULL) WITHOUT ROWID;
-- Gesture (reaction, edit, deletion) carried by the envelope `envoi`.
CREATE TABLE IF NOT EXISTS lz_gestes_envoyes(envoi INTEGER PRIMARY KEY, message TEXT NOT NULL, genre INTEGER NOT NULL, valeur TEXT NOT NULL);
-- Last gesture received per message and per kind. `valeur` is emptied once applied; the row then keeps out an older
-- gesture, or a deleted message that would come back.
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

/// A database of the first version doesn't have the `genre` column.
pub fn prepare(cx: &Connection) -> rusqlite::Result<()> {
    cx.execute_batch(SCHEMA)?;
    let la: bool = cx.query_row("SELECT count(*) FROM pragma_table_info('lz_envois') WHERE name='genre'", [], |r| r.get(0))?;
    if la { Ok(()) } else { cx.execute_batch("ALTER TABLE lz_envois ADD COLUMN genre INTEGER NOT NULL DEFAULT 0") }
}

/// Kinds of keys: one-time (“ec”, “kyber”), or renewed (“signee”, “dernier”).
pub const EC: &str = "ec";
pub const KYBER: &str = "kyber";
pub const SIGNED_ONE: &str = "signee";
pub const LAST: &str = "dernier";

type R<T> = Result<T, SignalProtocolError>;

/// A person's address is the fingerprint of their key: changing keys means being someone else.
pub fn fingerprint(k: &IdentityKey) -> [u8; 32] {
    Sha256::digest(k.serialize()).into()
}

pub fn address(k: &IdentityKey) -> String {
    crate::hex(&fingerprint(k))
}

#[derive(Clone, Copy)]
pub struct KeyStore<'a>(pub &'a Connection);

/// libsignal requires an `UnwindSafe` error, which rusqlite's isn't.
#[derive(Debug)]
struct SqlError(String);

impl std::fmt::Display for SqlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SqlError {}

fn sql(e: rusqlite::Error) -> SignalProtocolError {
    SignalProtocolError::ApplicationCallbackError("sqlite", Box::new(SqlError(e.to_string())))
}

impl KeyStore<'_> {
    fn key(&self, kind: &str, id: u32) -> R<Option<Vec<u8>>> {
        self.0.query_row("SELECT donnees FROM lz_cles WHERE genre=?1 AND id=?2", params![kind, id], |r| r.get(0)).optional().map_err(sql)
    }

    pub fn keep(&self, kind: &str, id: u32, data: &[u8], created: i64) -> R<()> {
        self.0.execute("INSERT OR REPLACE INTO lz_cles VALUES(?1,?2,?3,?4)", params![kind, id, data, created]).map(drop).map_err(sql)
    }

    fn forget(&self, kind: &str, id: u32) -> R<()> {
        self.0.execute("DELETE FROM lz_cles WHERE genre=?1 AND id=?2", params![kind, id]).map(drop).map_err(sql)
    }
}

#[async_trait(?Send)]
impl IdentityKeyStore for KeyStore<'_> {
    async fn get_identity_key_pair(&self) -> R<IdentityKeyPair> {
        let b: Vec<u8> = self.0.query_row("SELECT identite FROM lz_compte", [], |r| r.get(0)).map_err(sql)?;
        IdentityKeyPair::try_from(b.as_slice())
    }

    async fn get_local_registration_id(&self) -> R<u32> {
        self.0.query_row("SELECT enregistrement FROM lz_compte", [], |r| r.get(0)).map_err(sql)
    }

    async fn save_identity(&mut self, a: &ProtocolAddress, k: &IdentityKey) -> R<IdentityChange> {
        if a.name() != address(k) {
            return Err(SignalProtocolError::UntrustedIdentity(a.clone()));
        }
        self.0.execute("INSERT OR IGNORE INTO lz_identites VALUES(?1,?2)", params![a.name(), &*k.serialize()]).map_err(sql)?;
        Ok(IdentityChange::NewOrUnchanged)
    }

    async fn is_trusted_identity(&self, a: &ProtocolAddress, k: &IdentityKey, _: Direction) -> R<bool> {
        Ok(a.name() == address(k))
    }

    async fn get_identity(&self, a: &ProtocolAddress) -> R<Option<IdentityKey>> {
        let sql_ = "SELECT cle FROM lz_identites WHERE adresse=?1";
        let b: Option<Vec<u8>> = self.0.query_row(sql_, [a.name()], |r| r.get(0)).optional().map_err(sql)?;
        b.map(|b| IdentityKey::decode(&b)).transpose()
    }
}

#[async_trait(?Send)]
impl SessionStore for KeyStore<'_> {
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
impl PreKeyStore for KeyStore<'_> {
    async fn get_pre_key(&self, id: PreKeyId) -> R<PreKeyRecord> {
        PreKeyRecord::deserialize(&self.key(EC, id.into())?.ok_or(SignalProtocolError::InvalidPreKeyId)?)
    }

    async fn save_pre_key(&mut self, id: PreKeyId, k: &PreKeyRecord) -> R<()> {
        self.keep(EC, id.into(), &k.serialize()?, 0)
    }

    async fn remove_pre_key(&mut self, id: PreKeyId) -> R<()> {
        self.forget(EC, id.into())
    }
}

#[async_trait(?Send)]
impl SignedPreKeyStore for KeyStore<'_> {
    async fn get_signed_pre_key(&self, id: SignedPreKeyId) -> R<SignedPreKeyRecord> {
        SignedPreKeyRecord::deserialize(&self.key(SIGNED_ONE, id.into())?.ok_or(SignalProtocolError::InvalidSignedPreKeyId)?)
    }

    async fn save_signed_pre_key(&mut self, id: SignedPreKeyId, k: &SignedPreKeyRecord) -> R<()> {
        self.keep(SIGNED_ONE, id.into(), &k.serialize()?, k.timestamp()?.epoch_millis() as i64)
    }
}

#[async_trait(?Send)]
impl KyberPreKeyStore for KeyStore<'_> {
    async fn get_kyber_pre_key(&self, id: KyberPreKeyId) -> R<KyberPreKeyRecord> {
        let id = id.into();
        let b = self.key(KYBER, id)?.or(self.key(LAST, id)?).ok_or(SignalProtocolError::InvalidKyberPreKeyId)?;
        KyberPreKeyRecord::deserialize(&b)
    }

    async fn save_kyber_pre_key(&mut self, id: KyberPreKeyId, k: &KyberPreKeyRecord) -> R<()> {
        self.keep(KYBER, id.into(), &k.serialize()?, k.timestamp()?.epoch_millis() as i64)
    }

    async fn mark_kyber_pre_key_used(&mut self, id: KyberPreKeyId, ec: SignedPreKeyId, base: &PublicKey) -> R<()> {
        let id: u32 = id.into();
        if self.key(LAST, id)?.is_none() {
            return self.forget(KYBER, id);
        }
        // The last-resort key is used several times, but never twice with the same base key (replay).
        let n = self
            .0
            .execute("INSERT OR IGNORE INTO lz_kyber_vus VALUES(?1,?2,?3)", params![id, u32::from(ec), &*base.serialize()])
            .map_err(sql)?;
        if n == 0 {
            Err(SignalProtocolError::InvalidMessage(CiphertextMessageType::PreKey, "base key already seen".into()))
        } else {
            Ok(())
        }
    }
}
