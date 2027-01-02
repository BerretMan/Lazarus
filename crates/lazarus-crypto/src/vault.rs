//! Keys, sessions, contacts and sending queue. Each operation is a single transaction: the encryption state and the
//! message are written together, before anything is sent to the network and before any receipt to the relay.
use crate::key_store::{self, EC, KYBER, KeyStore, LAST, SIGNED_ONE, address, fingerprint};
use crate::piece::Piece;
use crate::{chance, hex};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use lazarus_core::base::{self, Base, ContactState};
use lazarus_core::call::Signal;
use lazarus_core::model::{ConvId, Conversation, Media, MediaKind, Message, Network, State, now_ms};
use lazarus_core::ticket::{Ticket, clean_name};
use libsignal_protocol::*;
use rand::{Rng, TryRngCore, rngs::OsRng};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::future::Future;
use std::path::Path;
use std::task::{Context, Poll, Waker};
use std::time::SystemTime;

const DAY: i64 = 86_400_000;
const ROTATION: i64 = 7 * DAY;
/// A former key stays accepted for as long as the relay may still deliver a message that uses it.
const FORMER_ONES: i64 = 45 * DAY;
const RESERVE: u32 = 60;
const THRESHOLD: u32 = 20;
const MAX_PLAIN: usize = 65_536;
/// A profile photo leaves for each contact: it must stay light.
pub const MAX_PHOTO: usize = 5 * 1024 * 1024;
/// Messages acknowledged in a single envelope.
const MAX_READS: usize = 500;
/// Kinds of envelopes in the queue (`lz_envois.genre`).
const MESSAGE: i64 = 0;
const PHOTO: i64 = 1;
const RECEIPT: i64 = 2;
const GESTURE: i64 = 3;
const CALL: i64 = 4;
/// Kinds of gestures (`lz_gestes_*.genre`).
const REACT_TO: i64 = 1;
const EDIT: i64 = 2;
const DELETE: i64 = 3;
/// Gestures kept per contact, waiting for their message or already applied.
const MAX_GESTURES: usize = 100;
/// The longest emoji in Unicode fits in 35 bytes.
const MAX_EMOJI: usize = 64;
/// Certificate signed by the sender themselves: its end date brings nothing.
const CERTIFICATE_END: Timestamp = Timestamp::from_epoch_millis(32_503_680_000_000);

#[derive(Debug)]
pub enum Error {
    /// No usable session: ask the relay for a key packet, then start again.
    NoSession,
    /// Final refusal, to show as it is.
    Refusal(String),
    /// Local failure: acknowledge nothing, try again later.
    Base(String),
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Self::Base(e.to_string())
    }
}

impl From<SignalProtocolError> for Error {
    fn from(e: SignalProtocolError) -> Self {
        match e {
            // Only the SQLite store produces this error.
            SignalProtocolError::ApplicationCallbackError(_, e) => Self::Base(e.to_string()),
            e => Self::Refusal(e.to_string()),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSession => f.write_str("no session"),
            Self::Refusal(t) => f.write_str(t),
            Self::Base(e) => write!(f, "local database: {e}"),
        }
    }
}

/// Turns curve errors, which libsignal doesn't expose, into its general error.
fn cb<T, E: Into<SignalProtocolError>>(r: Result<T, E>) -> Result<T, SignalProtocolError> {
    r.map_err(Into::into)
}

pub type Res<T> = Result<T, Error>;

fn refusal<T>(t: &str) -> Res<T> {
    Err(Error::Refusal(t.into()))
}

#[derive(Clone)]
pub struct Account {
    pub name: String,
    pub relay: String,
    pub mailbox: String,
    pub token: String,
    pub repository: String,
}

/// Encrypted envelope waiting to be dropped, with its destination.
pub struct Sending {
    pub n: i64,
    pub contact: String,
    pub local: Option<String>,
    pub envelope: String,
    pub body: String,
    pub address: Address,
    /// Profile photo or receipt: a refusal by the relay needn't bother the user.
    pub muted: bool,
    /// Reaction, edit or deletion.
    pub gesture: bool,
    /// Opening or closing of a call.
    pub call: bool,
}

/// File to drop on the relay before its envelope.
pub struct Repository {
    pub n: i64,
    pub contact: String,
    pub local: Option<String>,
    pub piece: Piece,
    pub file: String,
    pub done_ones: usize,
    pub address: Address,
}

/// What is sent to a contact.
#[derive(Clone, Copy)]
pub enum WhatPart<'a> {
    /// Simply getting in touch.
    Hello,
    Text(&'a str),
    File {
        caption: &'a str,
        media: &'a Media,
        piece: &'a Piece,
    },
    /// My profile photo (local name and piece), or its withdrawal.
    Photo {
        version: &'a str,
        photo: Option<(&'a str, &'a Piece)>,
    },
    /// Reaction, edit or deletion; `message` is the local identifier.
    Gesture {
        message: &'a str,
        action: Action<'a>,
    },
    /// Read receipt for everything read and not yet acknowledged.
    Reads,
    /// Opens or closes a call.
    Call(&'a Signal),
}

#[derive(Clone, Copy)]
pub enum Action<'a> {
    /// Empty: withdraws my reaction.
    ReactTo(&'a str),
    Edit(&'a str),
    Delete,
}

impl Action<'_> {
    fn line(&self) -> (i64, &str) {
        match self {
            Action::ReactTo(e) => (REACT_TO, e),
            Action::Edit(t) => (EDIT, t),
            Action::Delete => (DELETE, ""),
        }
    }
}

/// Message left without follow-up after a stop.
pub struct Orphan {
    pub contact: String,
    pub local: String,
    pub text: String,
    pub media: Option<Media>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    pub relay: String,
    pub mailbox: String,
    pub repository: String,
}

#[derive(Debug, PartialEq)]
pub enum Got {
    Message(Message),
    /// Someone unknown wants to write.
    Prompt(String),
    /// A contact removed their photo; name of the file that became useless.
    NoPhoto(Option<String>),
    /// From an accepted contact; the number is the age in milliseconds.
    Call(String, Signal, i64),
    /// Already seen, blocked or with nothing to show.
    Nothing,
}

/// Key packet given by the relay. Nothing in it is taken at its word: identity key and signatures are checked.
#[derive(Deserialize)]
pub struct Packet {
    #[serde(rename = "identite")]
    identity: String,
    #[serde(rename = "enregistrement")]
    registration: u32,
    #[serde(rename = "signee")]
    signed_one: Key,
    unique: Option<Key>,
    kyber: Key,
}

#[derive(Serialize, Deserialize)]
struct Key {
    id: u32,
    #[serde(rename = "cle")]
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sig: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Content {
    v: u8,
    id: String,
    date: i64,
    /// Absent: simply getting in touch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "texte")]
    text: Option<String>,
    /// My ticket, for as long as the other person has never written to me.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ticket: Option<String>,
    // Fields added after the first version, which ignores them: never make them mandatory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "fichier")]
    file: Option<Joint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    photo: Option<Photo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde(rename = "lus")]
    reads: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "geste")]
    gesture: Option<Gesture>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "appel")]
    call: Option<Signal>,
}

/// `id` is the `Content::id` of the message aimed at: both sides have known it since the first version.
#[derive(Serialize, Deserialize)]
struct Gesture {
    id: String,
    /// The message aimed at belongs to the one who makes the gesture.
    #[serde(rename = "mien")]
    mine_one: bool,
    n: i64,
    #[serde(rename = "genre")]
    kind: i64,
    #[serde(rename = "valeur")]
    value: String,
}

impl Gesture {
    fn valid(&self) -> bool {
        valid_id(&self.id)
            && match self.kind {
                REACT_TO => valid_emoji(&self.value),
                // Only the author of a message touches it. The local prefix follows from it (`target_one`): claiming to
                // be the author of one of mine only names a message received from them.
                EDIT | DELETE => self.mine_one,
                _ => false,
            }
    }

    fn target_one(&self) -> String {
        format!("{}{}", if self.mine_one { "r:" } else { "local:" }, self.id)
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|x| x.is_ascii_alphanumeric())
}

/// Without a list of emojis to keep up to date: short, without Latin letters, spaces, or invisible characters that turn
/// the text around.
fn valid_emoji(e: &str) -> bool {
    let forbidden = |c: char| {
        c.is_control() || c.is_whitespace() || c.is_ascii_alphabetic() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    e.len() <= MAX_EMOJI && !e.chars().any(forbidden)
}

#[derive(Serialize, Deserialize)]
struct Joint {
    piece: Piece,
    #[serde(rename = "genre")]
    kind: i64,
    #[serde(rename = "largeur")]
    width: u32,
    #[serde(rename = "hauteur")]
    height: u32,
    #[serde(rename = "legende")]
    caption: String,
}

/// `piece` absent: photo removed.
#[derive(Serialize, Deserialize)]
struct Photo {
    piece: Option<Piece>,
}

/// The SQLite store always answers at once.
pub(crate) fn ready_one<T>(f: impl Future<Output = T>) -> T {
    match std::pin::pin!(f).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => v,
        Poll::Pending => unreachable!("the local store never waits"),
    }
}

/// Fills up to a power of two: the size of a message says almost nothing about its length.
fn completer(mut b: Vec<u8>) -> Option<Vec<u8>> {
    b.push(0x80);
    let n = b.len().next_power_of_two().max(512);
    b.resize(n, 0);
    (n <= MAX_PLAIN).then_some(b)
}

fn make_incomplete(b: &[u8]) -> Option<&[u8]> {
    let n = b.iter().rposition(|x| *x != 0)?;
    (b[n] == 0x80).then(|| &b[..n])
}

fn adr(name: &str) -> ProtocolAddress {
    ProtocolAddress::new(name.into(), DeviceId::new(1).expect("1 is a valid device"))
}

fn dec(s: &str) -> Res<Vec<u8>> {
    B64.decode(s).map_err(|_| Error::Refusal("unreadable key".into()))
}

impl Packet {
    fn open(&self) -> Res<PreKeyBundle> {
        let sig = |c: &Key| dec(c.sig.as_deref().unwrap_or_default());
        let unique = match &self.unique {
            Some(c) => Some((c.id.into(), cb(PublicKey::deserialize(&dec(&c.key)?))?)),
            None => None,
        };
        Ok(PreKeyBundle::new(
            self.registration,
            DeviceId::new(1).expect("1 is a valid device"),
            unique,
            self.signed_one.id.into(),
            cb(PublicKey::deserialize(&dec(&self.signed_one.key)?))?,
            sig(&self.signed_one)?,
            self.kyber.id.into(),
            kem::PublicKey::deserialize(&dec(&self.kyber.key)?)?,
            sig(&self.kyber)?,
            IdentityKey::decode(&dec(&self.identity)?)?,
        )?)
    }
}

pub struct Vault {
    /// Its methods, called during a transaction of the vault, are part of it: it is the same connection.
    b: Base,
}

impl Vault {
    /// Same file as the history: a single transaction covers the session and the message.
    pub fn open(file: &Path) -> rusqlite::Result<Self> {
        let b = Base::open(file)?;
        key_store::prepare(&b.cx)?;
        Ok(Self { b })
    }

    fn tx(&self) -> rusqlite::Result<Transaction<'_>> {
        Transaction::new_unchecked(&self.b.cx, TransactionBehavior::Immediate)
    }

    /// Account declared to the relay.
    pub fn account(&self) -> rusqlite::Result<Option<Account>> {
        self.b
            .cx
            .query_row("SELECT nom,relais,boite,jeton,depot FROM lz_compte WHERE boite<>''", [], |r| {
                Ok(Account { name: r.get(0)?, relay: r.get(1)?, mailbox: r.get(2)?, token: r.get(3)?, repository: r.get(4)? })
            })
            .optional()
    }

    /// Creates a new identity and returns the sign-up request to send to the relay.
    pub fn create(&mut self, name: &str, relay: &str) -> Res<Value> {
        let name = clean_name(name);
        if name.is_empty() {
            return refusal("The name is empty.");
        }
        let tx = self.tx()?;
        // My photo stays: it may have been chosen before creating the account.
        for t in key_store::TABLES.iter().filter(|t| **t != "lz_photo") {
            tx.execute(&format!("DELETE FROM {t}"), [])?;
        }
        let mut rng = OsRng.unwrap_err();
        let id = IdentityKeyPair::generate(&mut rng);
        let (token, repository) = (hex(&chance::<32>()), hex(&chance::<32>()));
        let registration: u32 = rng.random_range(1..16380);
        // First key identifier at random, as Signal recommends.
        let next_one: u32 = rng.random_range(1..0x0fff_ffff) & 0x7f_ffff;
        tx.execute(
            "INSERT INTO lz_compte VALUES(1,?1,?2,'',?3,?4,?5,?6,?7,0)",
            params![name, relay, token, repository, &*id.serialize(), registration, next_one.max(1)],
        )?;
        let keys = make(&tx, RESERVE, RESERVE, now_ms())?;
        tx.commit()?;
        let mut v = json!({
            "jeton": token, "depot": repository, "enregistrement": registration, "identite": B64.encode(id.identity_key().serialize()),
        });
        if let (Value::Object(v), Value::Object(c)) = (&mut v, keys) {
            v.extend(c);
        }
        Ok(v)
    }

    pub fn signed_up(&mut self, mailbox: &str) -> Res<()> {
        self.b.cx.execute("UPDATE lz_compte SET boite=?1", [mailbox])?;
        Ok(())
    }

    /// Keys to publish if some are missing or if the signed keys have aged.
    pub fn renew(&mut self, ec: u32, kyber: u32) -> Res<Option<Value>> {
        let t = now_ms();
        let rotation: i64 = self.b.cx.query_row("SELECT rotation FROM lz_compte", [], |r| r.get(0))?;
        let missing = |n: u32| if n < THRESHOLD { RESERVE - n } else { 0 };
        if missing(ec) == 0 && missing(kyber) == 0 && t - rotation < ROTATION {
            return Ok(None);
        }
        let tx = self.tx()?;
        let v = make(&tx, missing(ec), missing(kyber), t)?;
        tx.execute("DELETE FROM lz_cles WHERE genre IN (?1,?2) AND cree<?3", params![SIGNED_ONE, LAST, t - FORMER_ONES])?;
        tx.execute("DELETE FROM lz_kyber_vus WHERE kyber NOT IN (SELECT id FROM lz_cles WHERE genre=?1)", [LAST])?;
        tx.commit()?;
        Ok(Some(v))
    }

    /// The signed keys only count as renewed once the relay has accepted them.
    pub fn renewed(&mut self) -> Res<()> {
        self.b.cx.execute("UPDATE lz_compte SET rotation=?1", [now_ms()])?;
        Ok(())
    }

    pub fn ticket(&self) -> Res<Ticket> {
        ticket(&self.b.cx)
    }

    /// Adds a contact; returns their identifier, and whether they must be told.
    pub fn add(&mut self, text: &str) -> Res<(String, bool)> {
        let Some(t) = Ticket::read(text) else { return refusal("This ticket isn't valid. Copy all of it.") };
        let id = hex(&t.fingerprint);
        let tx = self.tx()?;
        if id == mine(&tx)?.0 {
            return refusal("This is your own ticket.");
        }
        let before = state(&tx, &id)?;
        put_away(&tx, &id, &t, ContactState::Accepted)?;
        tx.execute("UPDATE contacts SET etat=?2 WHERE id=?1", params![id, ContactState::Accepted as i64])?;
        open_conversation(&tx, &id, &t.name, "", None)?;
        secure(&tx, &id)?;
        tx.commit()?;
        Ok((id, before != Some(ContactState::Accepted)))
    }

    pub fn accept(&mut self, id: &str) -> Res<()> {
        let n = self.b.cx.execute("UPDATE contacts SET etat=?2 WHERE id=?1 AND boite<>''", params![id, ContactState::Accepted as i64])?;
        if n == 0 { refusal("This contact hasn't given their address.") } else { Ok(()) }
    }

    /// Erases everything that comes from the contact; returns the local files to delete.
    pub fn block_out(&mut self, id: &str) -> Res<Vec<String>> {
        let tx = self.tx()?;
        let lz = Network::Lazarus.key();
        tx.execute("UPDATE contacts SET etat=?2 WHERE id=?1", params![id, ContactState::Blocked as i64])?;
        // What wasn't downloaded is still waiting on the relay.
        let mut references = texts(&tx, "SELECT m_ref FROM messages WHERE reseau=?1 AND conv=?2 AND moi=0 AND m_ref<>''", [lz, id])?;
        references.extend(texts(&tx, "SELECT piece FROM lz_photos_recues WHERE contact=?1", [id])?);
        for p in references.iter().filter_map(|r| read_piece(r)) {
            to_erase(&tx, &p.id)?;
        }
        let mut files = texts(
            &tx,
            "SELECT m_fichier FROM messages WHERE reseau=?1 AND conv=?2 UNION SELECT avatar FROM conversations WHERE reseau=?1 AND id=?2
             UNION SELECT image FROM apercus WHERE reseau=?1 AND conv=?2 UNION SELECT film FROM apercus WHERE reseau=?1 AND conv=?2",
            [lz, id],
        )?;
        for sql in [
            "DELETE FROM lz_pieces WHERE envoi IN (SELECT n FROM lz_envois WHERE contact=?1)",
            "DELETE FROM lz_gestes_envoyes WHERE envoi IN (SELECT n FROM lz_envois WHERE contact=?1)",
            "DELETE FROM lz_gestes_recus WHERE contact=?1",
            "DELETE FROM lz_retraits WHERE contact=?1",
            "DELETE FROM lz_envois WHERE contact=?1",
            "DELETE FROM lz_photos_envoyees WHERE contact=?1",
            "DELETE FROM lz_photos_recues WHERE contact=?1",
        ] {
            tx.execute(sql, [id])?;
        }
        for sql in [
            "DELETE FROM reactions WHERE reseau=?1 AND conv=?2",
            "DELETE FROM messages WHERE reseau=?1 AND conv=?2",
            "DELETE FROM conversations WHERE reseau=?1 AND id=?2",
        ] {
            tx.execute(sql, params![lz, id])?;
        }
        // The same image may also have been sent to someone else.
        let again: HashSet<String> = texts(&tx, "SELECT DISTINCT m_fichier FROM messages WHERE m_fichier<>''", [])?.into_iter().collect();
        files.retain(|f| !f.is_empty() && !again.contains(f));
        tx.commit()?;
        Ok(files)
    }

    pub fn address(&self, id: &str) -> Res<Address> {
        let sql = "SELECT relais,boite,depot FROM contacts WHERE id=?1 AND etat=?2 AND boite<>''";
        let read = |r: &rusqlite::Row<'_>| Ok(Address { relay: r.get(0)?, mailbox: r.get(1)?, repository: r.get(2)? });
        match self.b.cx.query_row(sql, params![id, ContactState::Accepted as i64], read).optional()? {
            Some(a) => Ok(a),
            None => refusal("This contact isn't accepted."),
        }
    }

    /// Encrypts and queues; returns false if there was nothing to do. Called again with the same `local`, does nothing
    /// more.
    pub fn encrypt(&mut self, contact: &str, what_part: WhatPart<'_>, local: Option<&str>, packet: Option<&Packet>) -> Res<bool> {
        self.address(contact)?;
        let tx = self.tx()?;
        let lz = Network::Lazarus.key();
        if let Some(l) = local {
            let already = "SELECT EXISTS(SELECT 1 FROM lz_envois WHERE local=?1)
                OR EXISTS(SELECT 1 FROM messages WHERE reseau=?2 AND conv=?3 AND id=?1 AND etat>=?4)";
            if tx.query_row(already, params![l, lz, contact, State::Sent as i64], |r| r.get(0))? {
                return Ok(false);
            }
        }
        let mut reads = vec![];
        if let WhatPart::Reads = what_part {
            // A message received becomes “Read” once acknowledged. An unread one: it arrived after the user looked.
            reads = texts(
                &tx,
                &format!(
                    "SELECT m.id FROM messages m JOIN conversations c ON c.reseau=m.reseau AND c.id=m.conv
                     WHERE m.reseau=?1 AND m.conv=?2 AND c.non_lus=0 AND m.moi=0 AND m.etat={} AND m.id LIKE 'r:%'
                     ORDER BY m.date DESC LIMIT {MAX_READS}",
                    State::Sent as i64
                ),
                [lz, contact],
            )?;
            if reads.is_empty() {
                return Ok(false);
            }
        }
        let gesture = match what_part {
            WhatPart::Gesture { message, action } => match prepare_gesture(&tx, contact, message, action)? {
                Some(g) => Some((message, g)),
                None => return Ok(false),
            },
            _ => None,
        };
        let (mine, keys) = mine(&tx)?;
        let (a, b) = (adr(&mine), adr(contact));
        let (mut s, mut i, now, mut rng) = (KeyStore(&tx), KeyStore(&tx), SystemTime::now(), OsRng.unwrap_err());
        if let Some(p) = packet {
            let p = p.open()?;
            if address(p.identity_key()?) != contact {
                return refusal("The relay presented a different key from the one in the ticket. Message not sent.");
            }
            ready_one(process_prekey_bundle(&b, &a, &mut s, &mut i, &p, now, &mut rng))?;
        }
        let requires = SessionUsabilityRequirements::EstablishedWithPqxdh | SessionUsabilityRequirements::Spqr;
        let session = ready_one(s.load_session(&b))?;
        if !session.is_some_and(|x| x.has_usable_sender_chain(now, requires | SessionUsabilityRequirements::NotStale).unwrap_or(false)) {
            return if packet.is_some() {
                refusal("A post-quantum session isn't possible with this contact.")
            } else {
                Err(Error::NoSession)
            };
        }
        let known: bool = tx.query_row("SELECT vu FROM contacts WHERE id=?1", [contact], |r| r.get(0))?;
        let c = Content {
            v: 1,
            id: local.map_or_else(|| hex(&chance::<16>()), |l| l.trim_start_matches("local:").to_string()),
            date: now_ms(),
            text: match what_part {
                WhatPart::Text(t) => Some(t.to_string()),
                // Only read by a version that doesn't know `fichier`.
                WhatPart::File { caption, media, .. } => {
                    Some(format!("{caption}\n[{}: update Lazarus to open it]", media.kind.name()).trim().into())
                }
                // Also read by a version that doesn't know calls.
                WhatPart::Call(s) if s.offer.is_some() => Some("[voice call: update Lazarus to answer]".into()),
                _ => None,
            },
            ticket: if known { None } else { Some(ticket(&tx)?.write()) },
            file: match what_part {
                WhatPart::File { caption, media: m, piece } => {
                    Some(Joint { piece: piece.clone(), kind: m.kind as i64, width: m.width, height: m.height, caption: caption.into() })
                }
                _ => None,
            },
            photo: match what_part {
                WhatPart::Photo { photo, .. } => Some(Photo { piece: photo.map(|(_, p)| p.clone()) }),
                _ => None,
            },
            reads: reads.iter().filter_map(|l| l.strip_prefix("r:")).map(str::to_string).collect(),
            gesture: gesture.as_ref().map(|(_, g)| Gesture { id: g.id.clone(), value: g.value.clone(), ..*g }),
            call: if let WhatPart::Call(s) = what_part { Some(s.clone()) } else { None },
        };
        let plain = serde_json::to_vec(&c).map_err(|e| Error::Refusal(e.to_string()))?;
        let Some(plain) = completer(plain) else { return refusal("The message is too long. Split it into several parts.") };
        let srv = ServerCertificate::new(1, *keys.public_key(), keys.private_key(), &mut rng)?;
        let cert =
            SenderCertificate::new(mine, None, *keys.public_key(), a.device_id(), CERTIFICATE_END, srv, keys.private_key(), &mut rng)?;
        let env = ready_one(sealed_sender_encrypt(&b, &cert, &plain, &mut s, &mut i, now, &mut rng))?;
        let kind = match what_part {
            WhatPart::Photo { .. } => PHOTO,
            WhatPart::Reads => RECEIPT,
            WhatPart::Gesture { .. } => GESTURE,
            WhatPart::Call(_) => CALL,
            _ => MESSAGE,
        };
        tx.execute(
            "INSERT INTO lz_envois(contact,local,enveloppe,corps,genre) VALUES(?1,?2,?3,?4,?5)",
            params![contact, local, hex(&chance::<16>()), B64.encode(env), kind],
        )?;
        let n = tx.last_insert_rowid();
        let to_drop = match what_part {
            WhatPart::File { media, piece, .. } => Some((media.file.as_deref().unwrap_or_default(), piece)),
            WhatPart::Photo { photo, .. } => photo,
            _ => None,
        };
        if let Some((file, piece)) = to_drop {
            tx.execute("INSERT INTO lz_pieces(envoi,piece,fichier) VALUES(?1,?2,?3)", params![n, write_piece(piece), file])?;
            // Remembered to be able to erase it from the relay if I delete the message.
            let sql = "UPDATE messages SET m_ref=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND moi=1";
            tx.execute(sql, params![lz, contact, local, piece.id])?;
        }
        if let Some((message, g)) = &gesture {
            tx.execute("INSERT INTO lz_gestes_envoyes VALUES(?1,?2,?3,?4)", params![n, message, g.kind, g.value])?;
        }
        if let WhatPart::Photo { version, .. } = what_part {
            tx.execute("INSERT OR REPLACE INTO lz_photos_envoyees VALUES(?1,?2)", [contact, version])?;
        }
        for l in &reads {
            let sql = "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND id=?3";
            tx.execute(sql, params![lz, contact, l, State::ReadIt as i64])?;
        }
        secure(&tx, contact)?;
        tx.commit()?;
        Ok(true)
    }

    /// Envelopes that are ready: those whose file isn't dropped yet are waiting.
    pub fn sendings(&self) -> Res<Vec<Sending>> {
        let mut s = self.b.cx.prepare_cached(
            "SELECT e.n,e.contact,e.local,e.enveloppe,e.corps,c.relais,c.boite,c.depot,e.genre
             FROM lz_envois e JOIN contacts c ON c.id=e.contact
             WHERE NOT EXISTS(SELECT 1 FROM lz_pieces p WHERE p.envoi=e.n) ORDER BY e.n LIMIT 1000",
        )?;
        let l = s.query_map([], |r| {
            Ok(Sending {
                n: r.get(0)?,
                contact: r.get(1)?,
                local: r.get(2)?,
                envelope: r.get(3)?,
                body: r.get(4)?,
                address: Address { relay: r.get(5)?, mailbox: r.get(6)?, repository: r.get(7)? },
                muted: matches!(r.get(8)?, PHOTO | RECEIPT),
                gesture: r.get::<_, i64>(8)? == GESTURE,
                call: r.get::<_, i64>(8)? == CALL,
            })
        })?;
        Ok(l.collect::<rusqlite::Result<_>>()?)
    }

    /// End of a sending. The state of the message changes with the queue: a stop right after doesn't send it again.
    pub fn withdraw(&mut self, n: i64, state: State) -> Res<()> {
        let tx = self.tx()?;
        let read_it = tx
            .query_row("SELECT contact,local,genre FROM lz_envois WHERE n=?1", [n], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?))
            })
            .optional()?;
        let Some((contact, local, kind)) = read_it else { return Ok(()) };
        tx.execute("DELETE FROM lz_envois WHERE n=?1", [n])?;
        tx.execute("DELETE FROM lz_pieces WHERE envoi=?1", [n])?;
        if let Some(l) = local {
            let sql = "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND etat=?5";
            tx.execute(sql, params![Network::Lazarus.key(), contact, l, state as i64, State::InProgress as i64])?;
        }
        if kind == GESTURE {
            self.finish_gesture(&tx, &contact, n, state)?;
        }
        if kind == PHOTO && state == State::Failure {
            // Another attempt at the next connection.
            tx.execute("DELETE FROM lz_photos_envoyees WHERE contact=?1", [contact])?;
        }
        Ok(tx.commit()?)
    }

    /// An edit or a deletion only shows here once entrusted to the relay: what we see is what the other person will
    /// get. A reaction is already shown; it is taken off if it didn't leave.
    fn finish_gesture(&self, tx: &Connection, contact: &str, sending: i64, state: State) -> Res<()> {
        let sql = "DELETE FROM lz_gestes_envoyes WHERE envoi=?1 RETURNING message,genre,valeur";
        let read_it =
            tx.query_row(sql, [sending], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))).optional()?;
        let Some((message, kind, value)) = read_it else { return Ok(()) };
        let conv = ConvId::new(Network::Lazarus, contact);
        match (kind, state) {
            (REACT_TO, State::Failure) if last_gesture(tx, contact, &message, REACT_TO)?.is_none() => {
                self.b.react_to(&conv, &message, "", "")?
            }
            (EDIT, State::Sent) => self.b.edit(&conv, &message, &value)?,
            (DELETE, State::Sent) => {
                // The message may still be waiting for its file: it no longer has to leave.
                let file = "SELECT n FROM lz_envois WHERE contact=?1 AND (local=?2 OR n IN (SELECT envoi FROM lz_gestes_envoyes WHERE message=?2))";
                let file: Vec<i64> = tx.prepare(file)?.query_map([contact, &message], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
                for n in file {
                    for sql in [
                        "DELETE FROM lz_pieces WHERE envoi=?1",
                        "DELETE FROM lz_gestes_envoyes WHERE envoi=?1",
                        "DELETE FROM lz_envois WHERE n=?1",
                    ] {
                        tx.execute(sql, [n])?;
                    }
                }
                let m_ref = self.b.message(&conv, &message)?.and_then(|m| m.media).map(|m| m.reference);
                if let Some(id) = m_ref.filter(|r| bytes::<16>(r).is_some()) {
                    to_withdraw(tx, contact, &id)?;
                }
                self.b.withdraw(Network::Lazarus, Some(contact), &message)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// File dropped at a contact's that no longer has a purpose.
    pub fn plan_withdrawal(&mut self, contact: &str, id: &str) -> Res<()> {
        to_withdraw(&self.b.cx, contact, id)
    }

    pub fn withdrawals(&self) -> Res<Vec<(String, String, Address)>> {
        let mut s = self.b.cx.prepare_cached(
            "SELECT r.contact,r.id,c.relais,c.boite,c.depot FROM lz_retraits r JOIN contacts c ON c.id=r.contact WHERE c.etat=?1 LIMIT 100",
        )?;
        let l = s.query_map([ContactState::Accepted as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, Address { relay: r.get(2)?, mailbox: r.get(3)?, repository: r.get(4)? }))
        })?;
        Ok(l.collect::<rusqlite::Result<_>>()?)
    }

    pub fn withdrawal_done(&mut self, contact: &str, id: &str) -> Res<()> {
        self.b.cx.execute("DELETE FROM lz_retraits WHERE contact=?1 AND id=?2", [contact, id])?;
        Ok(())
    }

    /// Applies a gesture received from an accepted contact, or keeps it if it comes ahead of its message.
    fn receive_gesture(&self, tx: &Connection, de: &str, g: &Gesture) -> Res<()> {
        let target_one = g.target_one();
        let sql = "SELECT EXISTS(SELECT 1 FROM lz_gestes_recus WHERE contact=?1 AND message=?2 AND (genre=?3 OR (genre=?4 AND n>?5)))";
        if tx.query_row(sql, params![de, target_one, DELETE, g.kind, g.n], |r| r.get(0))? {
            return Ok(());
        }
        let conv = ConvId::new(Network::Lazarus, de);
        let m = self.b.message(&conv, &target_one)?;
        match &m {
            Some(m) => self.apply_gesture(tx, m, g.kind, &g.value)?,
            // A message of mine that I no longer have: nothing to wait for.
            None if !g.mine_one => return Ok(()),
            None => {}
        }
        if g.kind == DELETE {
            tx.execute("DELETE FROM lz_gestes_recus WHERE contact=?1 AND message=?2", [de, &target_one])?;
        }
        let value = if m.is_some() { "" } else { &g.value };
        tx.execute("INSERT OR REPLACE INTO lz_gestes_recus VALUES(?1,?2,?3,?4,?5)", params![de, target_one, g.kind, g.n, value])?;
        let sql = "DELETE FROM lz_gestes_recus WHERE contact=?1 AND rowid NOT IN
                   (SELECT rowid FROM lz_gestes_recus WHERE contact=?1 ORDER BY rowid DESC LIMIT ?2)";
        tx.execute(sql, params![de, MAX_GESTURES as i64])?;
        Ok(())
    }

    fn apply_gesture(&self, tx: &Connection, m: &Message, kind: i64, value: &str) -> Res<()> {
        match kind {
            REACT_TO => self.b.react_to(&m.conv, &m.id, &m.conv.id, value)?,
            // Only a caption can become empty.
            EDIT if !value.is_empty() || m.media.is_some() => self.b.edit(&m.conv, &m.id, value)?,
            DELETE => {
                if let Some(p) = m.media.as_ref().and_then(|k| read_piece(&k.reference)) {
                    to_erase(tx, &p.id)?;
                }
                // Not seen yet: it no longer counts as unread.
                tx.execute(
                    "UPDATE conversations SET non_lus=non_lus-1 WHERE reseau=?1 AND id=?2 AND non_lus>
                     (SELECT count(*) FROM messages WHERE reseau=?1 AND conv=?2 AND moi=0 AND (date>?3 OR (date=?3 AND id>?4)))",
                    params![Network::Lazarus.key(), m.conv.id, m.date, m.id],
                )?;
                self.b.withdraw(Network::Lazarus, Some(&m.conv.id), &m.id)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Messages stored by the app but never queued (stop in between). Taking them up again is safe: their identifier
    /// doesn't change, the recipient sets aside a duplicate.
    pub fn orphans(&self) -> Res<Vec<Orphan>> {
        let mut s = self.b.cx.prepare_cached(
            "SELECT m.conv,m.id,m.texte,m.m_genre,m.m_large,m.m_haut,m.m_fichier FROM messages m JOIN contacts c ON c.id=m.conv AND c.etat=?3
             WHERE m.reseau=?1 AND m.moi=1 AND m.etat=?2 AND NOT EXISTS(SELECT 1 FROM lz_envois e WHERE e.local=m.id) ORDER BY m.date",
        )?;
        let l = s.query_map(params![Network::Lazarus.key(), State::InProgress as i64, ContactState::Accepted as i64], |r| {
            let media = match MediaKind::from(r.get(3)?) {
                Some(kind) => Some(Media { kind, width: r.get(4)?, height: r.get(5)?, reference: String::new(), file: Some(r.get(6)?) }),
                None => None,
            };
            Ok(Orphan { contact: r.get(0)?, local: r.get(1)?, text: r.get(2)?, media })
        })?;
        Ok(l.collect::<rusqlite::Result<_>>()?)
    }

    /// Next file to drop, messages first. `dead_ones`: relays to leave aside for now.
    pub fn next_drop(&self, dead_ones: &HashSet<String>) -> Res<Option<Repository>> {
        let mut s = self.b.cx.prepare_cached(
            "SELECT e.n,e.contact,e.local,p.piece,p.fichier,p.faits,c.relais,c.boite,c.depot
             FROM lz_pieces p JOIN lz_envois e ON e.n=p.envoi JOIN contacts c ON c.id=e.contact ORDER BY e.genre, e.n",
        )?;
        let mut l = s.query([])?;
        while let Some(r) = l.next()? {
            let address = Address { relay: r.get(6)?, mailbox: r.get(7)?, repository: r.get(8)? };
            if dead_ones.contains(&address.relay) {
                continue;
            }
            let Some(piece) = read_piece(&r.get::<_, String>(3)?) else { return Err(Error::Base("unreadable queued file".into())) };
            return Ok(Some(Repository {
                n: r.get(0)?,
                contact: r.get(1)?,
                local: r.get(2)?,
                piece,
                file: r.get(4)?,
                done_ones: r.get::<_, u32>(5)? as usize,
                address,
            }));
        }
        Ok(None)
    }

    /// Notes the progress; false if the sending was abandoned in the meantime (contact blocked, photo replaced).
    pub fn chunk_dropped(&mut self, n: i64, done_ones: usize) -> Res<bool> {
        Ok(self.b.cx.execute("UPDATE lz_pieces SET faits=?2 WHERE envoi=?1", params![n, done_ones as u32])? > 0)
    }

    /// The file is whole on the relay: its envelope can leave.
    pub fn dropped_file(&mut self, n: i64) -> Res<()> {
        self.b.cx.execute("DELETE FROM lz_pieces WHERE envoi=?1", [n])?;
        Ok(())
    }

    /// Piece of a message received, read in the database and not in the request. `None`: nothing to download, or
    /// contact not accepted.
    pub fn media_to_load(&self, contact: &str, id: &str) -> Res<Option<Piece>> {
        let sql = "SELECT m.m_ref FROM messages m JOIN contacts c ON c.id=m.conv
                   WHERE m.reseau=?1 AND m.conv=?2 AND m.id=?3 AND m.moi=0 AND m.m_fichier='' AND c.etat=?4";
        let r: Option<String> = self
            .b
            .cx
            .query_row(sql, params![Network::Lazarus.key(), contact, id, ContactState::Accepted as i64], |r| r.get(0))
            .optional()?;
        Ok(r.as_deref().and_then(read_piece))
    }

    /// Local file of a message, if it is already there.
    pub fn media_present(&self, contact: &str, id: &str) -> Res<Option<String>> {
        let sql = "SELECT m_fichier FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3 AND m_fichier<>''";
        Ok(self.b.cx.query_row(sql, params![Network::Lazarus.key(), contact, id], |r| r.get(0)).optional()?)
    }

    /// Stores the downloaded file, forgets its key and plans its erasure from the relay. False if the message no longer
    /// exists.
    pub fn media_charge(&mut self, contact: &str, id: &str, piece: &Piece, file: &str) -> Res<bool> {
        let tx = self.tx()?;
        let sql = "UPDATE messages SET m_fichier=?4,m_ref='' WHERE reseau=?1 AND conv=?2 AND id=?3 AND moi=0 AND m_fichier=''";
        if tx.execute(sql, params![Network::Lazarus.key(), contact, id, file])? == 0 {
            return Ok(false);
        }
        to_erase(&tx, &piece.id)?;
        tx.commit()?;
        Ok(true)
    }

    /// My photo: local name and fingerprint. `None` if I have none.
    pub fn my_photo(&self) -> Res<Option<(String, String)>> {
        Ok(self.b.cx.query_row("SELECT fichier,version FROM lz_photo", [], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    pub fn change_photo(&mut self, photo: Option<(&str, &str)>) -> Res<()> {
        let before = self.my_photo()?.map(|p| p.1);
        let tx = self.tx()?;
        if before.as_deref() != photo.map(|p| p.1) {
            // The former photo no longer has to leave.
            tx.execute("DELETE FROM lz_envois WHERE genre=?1 AND n IN (SELECT envoi FROM lz_pieces)", [PHOTO])?;
            tx.execute("DELETE FROM lz_pieces WHERE envoi NOT IN (SELECT n FROM lz_envois)", [])?;
        }
        match photo {
            Some((f, v)) => tx.execute("INSERT OR REPLACE INTO lz_photo VALUES(1,?1,?2)", [f, v])?,
            None => tx.execute("DELETE FROM lz_photo", [])?,
        };
        Ok(tx.commit()?)
    }

    /// Accepted contacts that don't have my current photo.
    pub fn contacts_without_my_photo(&self) -> Res<Vec<String>> {
        texts(
            &self.b.cx,
            &format!(
                "SELECT c.id FROM contacts c LEFT JOIN lz_photos_envoyees p ON p.contact=c.id
                 WHERE c.etat={} AND c.boite<>'' AND ifnull(p.version,'')<>ifnull((SELECT version FROM lz_photo),'')",
                ContactState::Accepted as i64
            ),
            [],
        )
    }

    /// Photos announced by accepted contacts, not downloaded yet.
    pub fn photos_to_load(&self) -> Res<Vec<(String, Piece)>> {
        let mut s = self.b.cx.prepare_cached(
            "SELECT p.contact,p.piece FROM lz_photos_recues p JOIN contacts c ON c.id=p.contact WHERE c.etat=?1 AND p.piece<>''",
        )?;
        let l = s.query_map([ContactState::Accepted as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let l: Vec<_> = l.collect::<rusqlite::Result<_>>()?;
        Ok(l.into_iter().filter_map(|(c, p)| Some((c, read_piece(&p)?))).collect())
    }

    /// End of the download of a photo; `file` absent: not found or refused, we stop trying. Returns the local file that
    /// became useless: the former one, or the new one if another photo replaced it in the meantime.
    pub fn photo_loaded(&mut self, contact: &str, piece: &Piece, file: Option<&str>) -> Res<Option<String>> {
        let tx = self.tx()?;
        let n = tx.execute("UPDATE lz_photos_recues SET piece='' WHERE contact=?1 AND piece=?2", [contact, &write_piece(piece)])?;
        let (Some(f), true) = (file, n > 0) else {
            tx.commit()?;
            return Ok(file.map(str::to_string));
        };
        to_erase(&tx, &piece.id)?;
        let former = change_avatar(&tx, contact, f)?;
        tx.commit()?;
        Ok(former)
    }

    /// Conversations already read whose receipt the other person hasn't got (read offline).
    pub fn reads_to_acknowledge(&self) -> Res<Vec<String>> {
        texts(
            &self.b.cx,
            &format!(
                "SELECT v.id FROM conversations v JOIN contacts c ON c.id=v.id AND c.etat={}
                 WHERE v.reseau=?1 AND v.non_lus=0
                   AND EXISTS(SELECT 1 FROM messages m WHERE m.reseau=?1 AND m.conv=v.id AND m.moi=0 AND m.etat={} AND m.id LIKE 'r:%')",
                ContactState::Accepted as i64,
                State::Sent as i64
            ),
            [Network::Lazarus.key()],
        )
    }

    /// Files to erase from the relay.
    pub fn erasures(&self) -> Res<Vec<String>> {
        texts(&self.b.cx, "SELECT id FROM lz_effacements LIMIT 100", [])
    }

    pub fn erased(&mut self, id: &str) -> Res<()> {
        self.b.cx.execute("DELETE FROM lz_effacements WHERE id=?1", [id])?;
        Ok(())
    }

    /// Decrypts an envelope and stores its message. If an error occurs, nothing has changed.
    pub fn receive(&mut self, envelope: &[u8]) -> Res<Got> {
        let tx = self.tx()?;
        let (mine, _) = mine(&tx)?;
        let m = KeyStore(&tx);
        let u = ready_one(sealed_sender_decrypt_to_usmc(envelope, &m))?;
        let cert = u.sender()?;
        let de = cert.sender_uuid()?.to_string();
        let key = cert.key()?;
        // The certificate only commits its author: the address must derive from the key that signed it.
        if de != address(&IdentityKey::new(key)) || !cert.validate(&key, Timestamp::from_epoch_millis(now_ms().max(0) as u64))? {
            return refusal("sender not proven");
        }
        if de == mine || cert.sender_device_id()? != adr(&de).device_id() {
            return refusal("invalid sender");
        }
        let before = state(&tx, &de)?;
        if before == Some(ContactState::Blocked) {
            return Ok(Got::Nothing);
        }
        let encrypted = match u.msg_type()? {
            CiphertextMessageType::PreKey => CiphertextMessage::PreKeySignalMessage(PreKeySignalMessage::try_from(u.contents()?)?),
            CiphertextMessageType::Whisper => CiphertextMessage::SignalMessage(SignalMessage::try_from(u.contents()?)?),
            _ => return refusal("unexpected message type"),
        };
        let (a, b) = (adr(&de), adr(&mine));
        let (mut s, mut i, mut p, mut k) = (m, m, m, m);
        let plain = match ready_one(message_decrypt(&encrypted, &a, &b, &mut s, &mut i, &mut p, &m, &mut k, &mut OsRng.unwrap_err())) {
            Err(SignalProtocolError::DuplicatedMessage(..)) => return Ok(Got::Nothing),
            r => r?,
        };
        let session = ready_one(m.load_session(&a))?;
        if !session.is_some_and(|x| {
            x.has_usable_sender_chain(SystemTime::now(), SessionUsabilityRequirements::EstablishedWithPqxdh).unwrap_or(false)
        }) {
            return refusal("session refused: not post-quantum");
        }
        let c: Content = match make_incomplete(&plain).map(serde_json::from_slice) {
            Some(Ok(c)) => c,
            _ => return refusal("unreadable content"),
        };
        if c.v != 1 || !valid_id(&c.id) {
            return refusal("content from an unknown version");
        }

        // The attached ticket is only kept if it really names the sender.
        let t = c.ticket.as_deref().and_then(Ticket::read).filter(|t| hex(&t.fingerprint) == de);
        let name = t.as_ref().map_or_else(|| format!("Unknown {}", &de[..8]), |t| t.name.clone());
        match &t {
            Some(t) => put_away(&tx, &de, t, ContactState::Prompt)?,
            None if before.is_none() => {
                tx.execute("INSERT INTO contacts(id,nom,etat) VALUES(?1,?2,?3)", params![de, name, ContactState::Prompt as i64])?;
            }
            None => {}
        }
        tx.execute("UPDATE contacts SET vu=1 WHERE id=?1", [&de])?;
        secure(&tx, &de)?;
        if before.is_none() {
            open_conversation(&tx, &de, &name, "Contact request", c.text.is_none().then_some(1))?;
        }
        let name: String = tx.query_row("SELECT nom FROM contacts WHERE id=?1", [&de], |r| r.get(0))?;
        let mut got = if before.is_none() { Got::Prompt(name.clone()) } else { Got::Nothing };
        let date = c.date.clamp(0, now_ms()); // a clock running ahead must not stay at the bottom of the chat
        if before == Some(ContactState::Accepted) {
            for l in &c.reads {
                let sql = "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND moi=1";
                tx.execute(sql, params![Network::Lazarus.key(), de, format!("local:{l}"), State::ReadIt as i64])?;
            }
        }
        if let Some(g) = c.gesture.filter(|g| before == Some(ContactState::Accepted) && g.valid()) {
            self.receive_gesture(&tx, &de, &g)?;
        }
        // Kept even from a stranger, but only downloaded once accepted.
        if let Some(p) = c.photo.filter(|p| p.piece.as_ref().is_none_or(|p| p.valid() && p.size() <= MAX_PHOTO)) {
            let sql = "SELECT date,piece FROM lz_photos_recues WHERE contact=?1";
            let view: Option<(i64, String)> = tx.query_row(sql, [&de], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            if view.as_ref().is_none_or(|v| v.0 <= date) {
                if let Some(p) = view.and_then(|v| read_piece(&v.1)) {
                    to_erase(&tx, &p.id)?;
                }
                let piece = p.piece.as_ref().map(write_piece).unwrap_or_default();
                tx.execute("INSERT OR REPLACE INTO lz_photos_recues VALUES(?1,?2,?3)", params![de, date, piece])?;
                if p.piece.is_none() && before.is_some() {
                    got = Got::NoPhoto(change_avatar(&tx, &de, "")?);
                }
            }
        }
        // A stranger doesn't make it ring. The text of a call is only meant for older versions.
        if let Some(s) = c.call {
            tx.commit()?;
            let rings = before == Some(ContactState::Accepted) && s.valid();
            return Ok(if rings { Got::Call(de, s, now_ms() - c.date) } else { got });
        }
        // An unknown kind comes from a newer version: `text` then says what to do.
        let joint = c.file.and_then(|j| Some((MediaKind::from(j.kind)?, j))).filter(|(_, j)| j.piece.valid());
        let (text, media) = match joint {
            Some((kind, j)) => {
                let reference = write_piece(&j.piece);
                (Some(j.caption), Some(Media { kind, width: j.width, height: j.height, reference, file: None }))
            }
            None => (c.text, None),
        };
        if let Some(text) = text {
            let mut msg = Message {
                conv: ConvId::new(Network::Lazarus, &*de),
                id: format!("r:{}", c.id),
                author: name,
                mine: false,
                text,
                date,
                state: State::Sent,
                media,
            };
            let gestures: Vec<(i64, String)> = tx
                .prepare_cached("SELECT genre,valeur FROM lz_gestes_recus WHERE contact=?1 AND message=?2")?
                .query_map([&de, &msg.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            if gestures.iter().any(|g| g.0 == DELETE) {
                // Deleted before it arrived: it will never have existed here.
                if let Some(p) = msg.media.as_ref().and_then(|k| read_piece(&k.reference)) {
                    to_erase(&tx, &p.id)?;
                }
            } else if base::store_message(&tx, &msg, true)? {
                for (kind, value) in &gestures {
                    self.apply_gesture(&tx, &msg, *kind, value)?;
                }
                tx.execute("UPDATE lz_gestes_recus SET valeur='' WHERE contact=?1 AND message=?2", [&de, &msg.id])?;
                if let Some(m) = self.b.message(&msg.conv, &msg.id)? {
                    msg = m;
                }
                if before.is_some() {
                    got = Got::Message(msg);
                }
            }
        }
        tx.commit()?;
        Ok(got)
    }

    pub fn erase(&mut self) -> Res<()> {
        let tx = self.tx()?;
        for t in key_store::TABLES {
            tx.execute(&format!("DELETE FROM {t}"), [])?;
        }
        tx.execute("DELETE FROM contacts", [])?;
        Ok(tx.commit()?)
    }
}

/// Checks the right to make this gesture and gives it its rank. `None`: already on its way, or without effect.
fn prepare_gesture(cx: &Connection, contact: &str, message: &str, action: Action<'_>) -> Res<Option<Gesture>> {
    let (kind, value) = action.line();
    let sql = "SELECT moi,etat,texte,m_genre FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3";
    let read_it = cx
        .query_row(sql, params![Network::Lazarus.key(), contact, message], |r| {
            Ok((r.get::<_, bool>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?))
        })
        .optional()?;
    let Some((mine_one, state, text, media)) = read_it else { return refusal("This message no longer exists.") };
    let id = message.strip_prefix(if mine_one { "local:" } else { "r:" }).filter(|id| valid_id(id));
    let Some(id) = id else { return refusal("This message can't be changed.") };
    if state == State::Failure as i64 {
        return refusal("This message hasn't been sent.");
    }
    if kind != REACT_TO && !mine_one {
        return refusal("Only the author of a message can change it.");
    }
    if kind == REACT_TO && !valid_emoji(value) {
        return refusal("This reaction isn't an emoji.");
    }
    let value = if kind == EDIT { value.trim() } else { value };
    if kind == EDIT && value.is_empty() && media == 0 {
        return refusal("A message can't become empty. Delete it instead.");
    }
    if last_gesture(cx, contact, message, DELETE)?.is_some() {
        return Ok(None);
    }
    match last_gesture(cx, contact, message, kind)? {
        Some(v) if v == value => return Ok(None),
        None if kind == EDIT && value == text => return Ok(None),
        _ => {}
    }
    let sql = "INSERT INTO lz_rangs VALUES(?1,1) ON CONFLICT(contact) DO UPDATE SET n=n+1 RETURNING n";
    let n = cx.query_row(sql, [contact], |r| r.get(0))?;
    Ok(Some(Gesture { id: id.into(), mine_one, n, kind, value: value.into() }))
}

/// Value of the last gesture of this kind still in the queue.
fn last_gesture(cx: &Connection, contact: &str, message: &str, kind: i64) -> Res<Option<String>> {
    let sql = "SELECT g.valeur FROM lz_gestes_envoyes g JOIN lz_envois e ON e.n=g.envoi
               WHERE e.contact=?1 AND g.message=?2 AND g.genre=?3 ORDER BY g.envoi DESC LIMIT 1";
    Ok(cx.query_row(sql, params![contact, message, kind], |r| r.get(0)).optional()?)
}

fn to_withdraw(cx: &Connection, contact: &str, id: &str) -> Res<()> {
    cx.execute("INSERT OR IGNORE INTO lz_retraits VALUES(?1,?2)", [contact, id])?;
    Ok(())
}

fn mine(cx: &Connection) -> Res<(String, IdentityKeyPair)> {
    let k = ready_one(KeyStore(cx).get_identity_key_pair())?;
    Ok((address(k.identity_key()), k))
}

fn ticket(cx: &Connection) -> Res<Ticket> {
    let (_, k) = mine(cx)?;
    let read_it = cx.query_row("SELECT nom,relais,boite,depot FROM lz_compte", [], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })?;
    let (Some(mailbox), Some(repository)) = (bytes(&read_it.2), bytes(&read_it.3)) else {
        return refusal("The Lazarus account is incomplete.");
    };
    Ok(Ticket { name: read_it.0, relay: read_it.1, mailbox, repository, fingerprint: fingerprint(k.identity_key()) })
}

pub(crate) fn bytes<const N: usize>(h: &str) -> Option<[u8; N]> {
    let mut b = [0; N];
    if h.len() != 2 * N || !h.is_ascii() {
        return None;
    }
    for (i, x) in b.iter_mut().enumerate() {
        *x = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(b)
}

fn texts(cx: &Connection, sql: &str, p: impl rusqlite::Params) -> Res<Vec<String>> {
    Ok(cx.prepare_cached(sql)?.query_map(p, |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

fn write_piece(p: &Piece) -> String {
    serde_json::to_string(p).expect("a piece can always be written as JSON")
}

fn read_piece(s: &str) -> Option<Piece> {
    serde_json::from_str(s).ok().filter(Piece::valid)
}

fn to_erase(cx: &Connection, id: &str) -> Res<()> {
    cx.execute("INSERT OR IGNORE INTO lz_effacements VALUES(?1)", [id])?;
    Ok(())
}

/// Changes the photo of a contact (empty: none); returns the former file. Written here rather than through
/// `HubEvent::Avatar`: the photo must be in the database before the relay erases its copy.
fn change_avatar(cx: &Connection, contact: &str, file: &str) -> Res<Option<String>> {
    let lz = Network::Lazarus.key();
    let sql = "SELECT avatar FROM conversations WHERE reseau=?1 AND id=?2";
    let Some(before) = cx.query_row(sql, [lz, contact], |r| r.get::<_, String>(0)).optional()? else {
        return Ok(Some(file.to_string()).filter(|f| !f.is_empty()));
    };
    cx.execute("UPDATE conversations SET avatar=?3 WHERE reseau=?1 AND id=?2", [lz, contact, file])?;
    Ok(Some(before).filter(|a| !a.is_empty()))
}

fn state(cx: &Connection, id: &str) -> Res<Option<ContactState>> {
    Ok(cx.query_row("SELECT etat FROM contacts WHERE id=?1", [id], |r| r.get(0)).optional()?.map(ContactState::from))
}

/// Creates the contact with the given state, or updates their drop address without changing their state or name.
fn put_away(cx: &Connection, id: &str, t: &Ticket, e: ContactState) -> Res<()> {
    cx.execute(
        "INSERT INTO contacts(id,nom,etat,relais,boite,depot) VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(id) DO UPDATE SET relais=?4, boite=?5, depot=?6",
        params![id, t.name, e as i64, t.relay, hex(&t.mailbox), hex(&t.repository)],
    )?;
    Ok(())
}

fn open_conversation(cx: &Connection, id: &str, name: &str, preview: &str, unread: Option<u32>) -> Res<()> {
    let key = ConvId::new(Network::Lazarus, id);
    let c = Conversation { key, title: name.into(), is_group: false, unread: 0, last: now_ms(), preview: preview.into(), avatar: None };
    Ok(base::store_conversation(cx, &c, unread)?)
}

/// Computes the safety number (60 digits) once, as soon as the contact's key is known.
fn secure(cx: &Connection, id: &str) -> Res<()> {
    let empty: bool = cx.query_row("SELECT securite='' FROM contacts WHERE id=?1", [id], |r| r.get(0))?;
    let Some(theirs) = ready_one(KeyStore(cx).get_identity(&adr(id)))?.filter(|_| empty) else { return Ok(()) };
    let (mine, k) = mine(cx)?;
    let n = Fingerprint::new(2, 5200, mine.as_bytes(), k.identity_key(), id.as_bytes(), &theirs)
        .and_then(|f| f.display_string())
        .map_err(|e| Error::Refusal(e.to_string()))?;
    cx.execute("UPDATE contacts SET securite=?2 WHERE id=?1", params![id, n])?;
    Ok(())
}

/// Makes, stores and returns in publishable form: a signed key, a last-resort Kyber key, and one-time keys.
fn make(cx: &Connection, ec: u32, kyber: u32, t: i64) -> Res<Value> {
    let (_, mine) = mine(cx)?;
    let mut m = KeyStore(cx);
    let mut rng = OsRng.unwrap_err();
    let beginning: u32 = cx.query_row("SELECT prochain FROM lz_compte", [], |r| r.get(0))?;
    // 24 bits at most, never zero.
    let next_up = |n: u32| (n % 0xff_ffff) + 1;
    let mut id = beginning;
    let when = Timestamp::from_epoch_millis(t.max(0) as u64);
    let publish = |id: u32, key: &[u8], sig: Option<&[u8]>| Key { id, key: B64.encode(key), sig: sig.map(|s| B64.encode(s)) };

    let fresh_kyber = |id: u32, kind: &str| -> Res<Key> {
        let k = kem::KeyPair::generate(kem::KeyType::Kyber1024, &mut OsRng.unwrap_err());
        let s = cb(mine.private_key().calculate_signature(&k.public_key.serialize(), &mut OsRng.unwrap_err()))?;
        KeyStore(cx).keep(kind, id, &KyberPreKeyRecord::new(id.into(), when, &k, &s).serialize()?, t)?;
        Ok(publish(id, &k.public_key.serialize(), Some(&s)))
    };
    let last = fresh_kyber(id, LAST)?;
    let mut kybers = vec![];
    for _ in 0..kyber {
        id = next_up(id);
        kybers.push(fresh_kyber(id, KYBER)?);
    }

    let signed_one = KeyPair::generate(&mut rng);
    let sig = cb(mine.private_key().calculate_signature(&signed_one.public_key.serialize(), &mut rng))?;
    ready_one(m.save_signed_pre_key(beginning.into(), &SignedPreKeyRecord::new(beginning.into(), when, &signed_one, &sig)))?;
    let mut one_time = vec![];
    let mut ide = beginning;
    for _ in 0..ec {
        ide = next_up(ide);
        let k = KeyPair::generate(&mut rng);
        m.keep(EC, ide, &PreKeyRecord::new(ide.into(), &k).serialize()?, t)?;
        one_time.push(publish(ide, &k.public_key.serialize(), None));
    }
    cx.execute("UPDATE lz_compte SET prochain=?1", [next_up(id.max(ide))])?;
    Ok(json!({
        "signee": publish(beginning, &signed_one.public_key.serialize(), Some(&sig)),
        "kyber": last, "uniques": one_time, "kyber_uniques": kybers,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filling() {
        for n in [0, 1, 510, 511, 512, 4000] {
            let b = vec![7u8; n];
            let c = completer(b.clone()).unwrap();
            assert!(c.len().is_power_of_two() && c.len() >= 512);
            assert_eq!(make_incomplete(&c), Some(&b[..]));
        }
        assert!(completer(vec![1; MAX_PLAIN]).is_none());
        assert_eq!(make_incomplete(&[0; 9]), None);
        assert_eq!(make_incomplete(&[1, 0]), None);
    }

    /// Both directions of the compatibility with the first version, which ignores the fields it doesn't know.
    #[test]
    fn contents_of_another_version() {
        let c: Content = serde_json::from_str(r#"{"v":1,"id":"ab","date":5,"texte":"salut"}"#).unwrap();
        assert!(c.text.as_deref() == Some("salut") && c.file.is_none() && c.photo.is_none() && c.reads.is_empty());
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v, json!({"v": 1, "id": "ab", "date": 5, "texte": "salut"}));
    }

    /// What the first version reads of a gesture, a photo or a receipt: getting in touch, with nothing to show.
    #[test]
    fn older_client_shows_nothing() {
        #[derive(Deserialize)]
        struct Former {
            v: u8,
            id: String,
            date: i64,
            #[serde(default)]
            #[serde(rename = "texte")]
            text: Option<String>,
            #[serde(default)]
            ticket: Option<String>,
        }
        let mut c: Content = serde_json::from_str(r#"{"v":1,"id":"ab","date":5}"#).unwrap();
        c.gesture = Some(gesture("cd", true, 1, EDIT, "neuf"));
        let a: Former = serde_json::from_slice(&serde_json::to_vec(&c).unwrap()).unwrap();
        assert_eq!((a.v, a.id.as_str(), a.date, a.text, a.ticket), (1, "ab", 5, None, None));
    }

    fn gesture(id: &str, mine_one: bool, n: i64, kind: i64, value: &str) -> Gesture {
        Gesture { id: id.into(), mine_one, n, kind, value: value.into() }
    }

    #[test]
    fn invalid_gestures() {
        for e in ["👍", "", "1️⃣", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "👩🏽‍❤️‍💋‍👨🏿", "🅰️", "🇫🇷"] {
            assert!(gesture("ab", false, 1, REACT_TO, e).valid(), "{e}");
        }
        for e in ["ok", "👍 👍", "\n", "\u{202e}👍", &"👍".repeat(17)] {
            assert!(!gesture("ab", false, 1, REACT_TO, e).valid(), "{e:?}");
        }
        // Nobody touches someone else's message.
        for g in [EDIT, DELETE] {
            assert!(gesture("ab", true, 1, g, "x").valid() && !gesture("ab", false, 1, g, "x").valid());
        }
        assert!(!gesture("ab", true, 1, 9, "x").valid() && !gesture("a:b", true, 1, DELETE, "").valid());
    }

    /// A contact can lie about everything, except who they are.
    #[test]
    fn gestures_out_of_order_and_bounded() {
        let f = std::env::temp_dir().join(format!("lazarus-gestes-{}.db", hex(&chance::<8>())));
        let c = Vault::open(&f).unwrap();
        let conv = ConvId::new(Network::Lazarus, "de");
        let note_down = |id: &str, mine: bool| {
            let m = Message {
                conv: conv.clone(),
                id: id.into(),
                author: String::new(),
                mine,
                text: "origine".into(),
                date: 1,
                state: State::Sent,
                media: None,
            };
            base::store_message(&c.b.cx, &m, true).unwrap();
        };
        let text = |id: &str| c.b.message(&conv, id).unwrap().map(|m| m.text);
        let act = |g: Gesture| {
            assert!(g.valid());
            c.receive_gesture(&c.b.cx, "de", &g).unwrap();
        };
        note_down("r:ab", false);
        note_down("local:ab", true);
        act(gesture("ab", true, 7, EDIT, "deux"));
        act(gesture("ab", true, 6, EDIT, "un"));
        assert_eq!(text("r:ab").as_deref(), Some("deux"), "the most recent wins, whatever the order of arrival");
        act(gesture("ab", true, 8, EDIT, ""));
        assert_eq!(text("r:ab").as_deref(), Some("deux"));
        assert_eq!(c.b.conversations().unwrap()[0].unread, 1);
        act(gesture("ab", true, 9, DELETE, ""));
        assert_eq!((text("r:ab"), text("local:ab").as_deref()), (None, Some("origine")), "mine stays");
        assert_eq!(c.b.conversations().unwrap()[0].unread, 0);
        act(gesture("ab", true, 10, EDIT, "revenant"));
        assert_eq!(text("r:ab"), None);

        let count_up = || c.b.cx.query_row("SELECT count(*) FROM lz_gestes_recus", [], |r| r.get::<_, i64>(0)).unwrap();
        act(gesture("inconnu", false, 11, REACT_TO, "👍"));
        assert_eq!(count_up(), 1, "reaction to a message I never had: nothing to keep");
        for i in 0..300 {
            act(gesture(&format!("x{i}"), true, 12 + i, EDIT, "z"));
        }
        assert_eq!(count_up(), MAX_GESTURES as i64);
        drop(c);
        for s in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{s}", f.display()));
        }
    }
}
