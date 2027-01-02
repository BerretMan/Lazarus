//! Sync between the devices of one person: what travels, and how each one takes it in.
//!
//! The database keeps a journal: an increasing number for each item changed. Each device asks the other for the rest of
//! its journal, network by network, and only for the accounts it has too. Applying the same thing twice changes
//! nothing, so nothing goes round in circles.
//!
//! The Lazarus account is an exception: its encryption keys can only live in one place. The other device is a “guest”:
//! it shows everything, and entrusts what it sends to the one that has the keys (`Gesture`).
//!
//! An account linked on a single device serves the others in the same way: they go through it (`relayed`), until they
//! have their own session. Instagram copies its own, Telegram opens one (`Command::Twin`); WhatsApp and SMS stay
//! relayed.
use crate::base::{self, Base, Res};
use crate::connector::{Command, ConnectionState, HubEvent};
use crate::hub::{Hub, PollResult};
use crate::model::{ConvId, Conversation, Media, MediaKind, Message, Network, State, now_ms};
use base64::Engine;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::mpsc;

/// Lifetime of a link request, in milliseconds.
pub const VALIDITY: i64 = 10 * 60_000;
const PREFIX: &str = "lazarus-appareil1:";
/// Items per sending.
const BATCH: usize = 300;
/// Subject shared by all devices: groupings and drafts.
const COMMON: &str = "*";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS journal(
  n INTEGER PRIMARY KEY AUTOINCREMENT, genre INTEGER NOT NULL, reseau TEXT NOT NULL, conv TEXT NOT NULL, id TEXT NOT NULL,
  UNIQUE(genre, reseau, conv, id));
CREATE INDEX IF NOT EXISTS journal_suite ON journal(reseau, n);
-- Deleted messages: a device that lags behind must not bring them back.
CREATE TABLE IF NOT EXISTS morts(reseau TEXT NOT NULL, conv TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY(reseau, conv, id)) WITHOUT ROWID;
-- Shared values: the most recent one wins.
CREATE TABLE IF NOT EXISTS partages(cle TEXT PRIMARY KEY, valeur TEXT NOT NULL, date INTEGER NOT NULL) WITHOUT ROWID;
-- Guest device: what the other one must do for it, in order.
CREATE TABLE IF NOT EXISTS gestes(n INTEGER PRIMARY KEY AUTOINCREMENT, geste TEXT NOT NULL, fichier TEXT NOT NULL DEFAULT '');
-- Messages sent for another device: the identifier it gives them, and the network's once known.
CREATE TABLE IF NOT EXISTS relayes(
  reseau TEXT NOT NULL, conv TEXT NOT NULL, local TEXT NOT NULL, distant TEXT NOT NULL DEFAULT '', PRIMARY KEY(reseau, conv, local)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS relayes_distant ON relayes(reseau, conv, distant);
-- Delete then insert: an outer INSERT OR IGNORE would impose its rule on an OR REPLACE written here.
CREATE TRIGGER IF NOT EXISTS journal_message AFTER INSERT ON messages WHEN NEW.reseau='lazarus' OR NEW.id NOT LIKE 'local:%'
  BEGIN DELETE FROM journal WHERE genre=1 AND reseau=NEW.reseau AND conv=NEW.conv AND id=NEW.id;
  INSERT INTO journal(genre,reseau,conv,id) VALUES(1,NEW.reseau,NEW.conv,NEW.id); END;
CREATE TRIGGER IF NOT EXISTS journal_message_change AFTER UPDATE ON messages
  WHEN (NEW.reseau='lazarus' OR NEW.id NOT LIKE 'local:%')
    AND (OLD.id<>NEW.id OR OLD.texte<>NEW.texte OR OLD.etat<>NEW.etat OR OLD.modifie<>NEW.modifie OR OLD.m_genre<>NEW.m_genre)
  BEGIN DELETE FROM journal WHERE genre=1 AND reseau=NEW.reseau AND conv=NEW.conv AND id=NEW.id;
  INSERT INTO journal(genre,reseau,conv,id) VALUES(1,NEW.reseau,NEW.conv,NEW.id); END;
CREATE TRIGGER IF NOT EXISTS journal_reaction AFTER INSERT ON reactions
  BEGIN DELETE FROM journal WHERE genre=1 AND reseau=NEW.reseau AND conv=NEW.conv AND id=NEW.message;
  INSERT INTO journal(genre,reseau,conv,id) VALUES(1,NEW.reseau,NEW.conv,NEW.message); END;
CREATE TRIGGER IF NOT EXISTS journal_reaction_fin AFTER DELETE ON reactions
  BEGIN DELETE FROM journal WHERE genre=1 AND reseau=OLD.reseau AND conv=OLD.conv AND id=OLD.message;
  INSERT INTO journal(genre,reseau,conv,id) VALUES(1,OLD.reseau,OLD.conv,OLD.message); END;
CREATE TRIGGER IF NOT EXISTS journal_conv AFTER INSERT ON conversations
  BEGIN DELETE FROM journal WHERE genre=2 AND reseau=NEW.reseau AND conv=NEW.id AND id='';
  INSERT INTO journal(genre,reseau,conv,id) VALUES(2,NEW.reseau,NEW.id,''); END;
-- Created again: at first it only followed the counters and the photos of Lazarus.
DROP TRIGGER IF EXISTS journal_conv_change;
CREATE TRIGGER journal_conv_change AFTER UPDATE ON conversations
  WHEN OLD.titre<>NEW.titre OR OLD.groupe<>NEW.groupe OR OLD.non_lus<>NEW.non_lus OR OLD.avatar<>NEW.avatar
  BEGIN DELETE FROM journal WHERE genre=2 AND reseau=NEW.reseau AND conv=NEW.id AND id='';
  INSERT INTO journal(genre,reseau,conv,id) VALUES(2,NEW.reseau,NEW.id,''); END;
CREATE TRIGGER IF NOT EXISTS journal_contact AFTER INSERT ON contacts
  BEGIN DELETE FROM journal WHERE genre=3 AND reseau='lazarus' AND conv=NEW.id AND id='';
  INSERT INTO journal(genre,reseau,conv,id) VALUES(3,'lazarus',NEW.id,''); END;
CREATE TRIGGER IF NOT EXISTS journal_contact_change AFTER UPDATE ON contacts
  WHEN OLD.nom<>NEW.nom OR OLD.etat<>NEW.etat OR OLD.verifie<>NEW.verifie OR OLD.securite<>NEW.securite
  BEGIN DELETE FROM journal WHERE genre=3 AND reseau='lazarus' AND conv=NEW.id AND id='';
  INSERT INTO journal(genre,reseau,conv,id) VALUES(3,'lazarus',NEW.id,''); END;
CREATE TRIGGER IF NOT EXISTS journal_mort AFTER INSERT ON morts
  BEGIN DELETE FROM journal WHERE genre=4 AND reseau=NEW.reseau AND conv=NEW.conv AND id=NEW.id;
  INSERT INTO journal(genre,reseau,conv,id) VALUES(4,NEW.reseau,NEW.conv,NEW.id); END;
CREATE TRIGGER IF NOT EXISTS journal_valeur AFTER INSERT ON partages
  BEGIN DELETE FROM journal WHERE genre=5 AND reseau='*' AND conv=NEW.cle AND id='';
  INSERT INTO journal(genre,reseau,conv,id) VALUES(5,'*',NEW.cle,''); END;
CREATE TRIGGER IF NOT EXISTS journal_valeur_change AFTER UPDATE ON partages WHEN OLD.valeur<>NEW.valeur
  BEGIN DELETE FROM journal WHERE genre=5 AND reseau='*' AND conv=NEW.cle AND id='';
  INSERT INTO journal(genre,reseau,conv,id) VALUES(5,'*',NEW.cle,''); END;
";

/// Called when opening, in the upgrade transaction. The first time, what already exists enters the journal.
pub(crate) fn prepare(cx: &Connection) -> Res<()> {
    let known: bool = cx.query_row("SELECT count(*) FROM sqlite_master WHERE name='journal'", [], |r| r.get(0))?;
    cx.execute_batch(SCHEMA)?;
    let la: bool = cx.query_row("SELECT count(*) FROM pragma_table_info('gestes') WHERE name='reseau'", [], |r| r.get(0))?;
    if !la {
        cx.execute_batch("ALTER TABLE gestes ADD COLUMN reseau TEXT NOT NULL DEFAULT 'lazarus'")?;
    }
    if known {
        return Ok(());
    }
    cx.execute_batch(
        "INSERT INTO journal(genre,reseau,conv,id) SELECT 3,'lazarus',id,'' FROM contacts;
         INSERT INTO journal(genre,reseau,conv,id) SELECT 2,reseau,id,'' FROM conversations;
         INSERT INTO journal(genre,reseau,conv,id) SELECT 1,reseau,conv,id FROM messages WHERE reseau='lazarus' OR id NOT LIKE 'local:%' ORDER BY date;",
    )?;
    note_people(cx)
}

// ------------------------------------------------------------------ linking devices

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Reached right now.
    pub attendee: bool,
}

/// What it takes to reach the device that asks for a link. Secret: neither `Debug` nor log.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceTicket {
    /// Specific to the transport.
    #[serde(rename = "adresse")]
    pub address: serde_json::Value,
    pub secret: String,
    #[serde(rename = "nom")]
    pub name: String,
    pub date: i64,
}

impl DeviceTicket {
    pub fn write(&self) -> String {
        let j = serde_json::to_vec(self).unwrap_or_default();
        format!("{PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(j))
    }

    /// Finds a ticket that is still valid in a text.
    pub fn read(text: &str) -> Option<Self> {
        let s = text.split_once(PREFIX)?.1.split_whitespace().next()?;
        let j = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).ok()?;
        let t: Self = serde_json::from_slice(&j).ok()?;
        ((now_ms() - t.date).abs() < VALIDITY).then_some(t)
    }
}

pub enum Directive {
    /// Wait for another device: answers with `News::Ticket`.
    Propose,
    Cancel,
    /// Answer another device's request, with the code it shows.
    BindTo(DeviceTicket, String),
    Forget(String),
    Send {
        pair: String,
        text: String,
        blob: Vec<u8>,
    },
}

pub enum News {
    Devices(Vec<Device>),
    /// Ticket to pass on, and code to show.
    Ticket(DeviceTicket, String),
    Lie(String),
    Failure(String),
    Opened(String),
    Closed(String),
    Got {
        pair: String,
        text: String,
        blob: Vec<u8>,
    },
}

/// Transport towards the other devices (`lazarus-sync`).
pub trait LinkUp: Send {
    fn put_in_order(&self, o: Directive);
}

/// Has just arrived: to be announced, even if the other device knew it first.
fn recent(m: &Message) -> bool {
    !m.mine && now_ms() - m.date < 120_000
}

/// Stored sessions, which the device can entrust to another. Only Instagram allows it.
pub trait Accounts: Send {
    fn owns(&self, r: Network) -> bool;
    fn read(&self, r: Network) -> Option<String>;
    fn put_down(&self, r: Network, data: &str) -> bool;
}

// ------------------------------------------------------------------ messages exchanged

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Hello {
    /// Changes if the database is rebuilt: the journal's numbers then start from zero again.
    base: String,
    /// Network and linked account: two devices only exchange if it is the same one.
    #[serde(rename = "comptes")]
    accounts: Vec<(String, String)>,
    /// Has the keys of the Lazarus account.
    lazarus: bool,
    ticket: Option<String>,
    /// Networks linked here, which the other can use through this device. Absent from versions that can't do it.
    #[serde(default)]
    #[serde(rename = "relais")]
    relay: Vec<String>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum WhatPart {
    #[serde(rename = "Historique")]
    History,
    Avatar,
}

#[derive(Serialize, Deserialize)]
enum Sending {
    #[serde(rename = "Bonjour")]
    Hello(Hello),
    #[serde(rename = "Demande")]
    Prompt {
        #[serde(rename = "sujet")]
        subject: String,
        #[serde(rename = "depuis")]
        from: i64,
    },
    #[serde(rename = "Lot")]
    Batch {
        #[serde(rename = "sujet")]
        subject: String,
        articles: Vec<Article>,
        #[serde(rename = "jusqua")]
        up_to: i64,
        #[serde(rename = "fini")]
        finished: bool,
    },
    #[serde(rename = "Compte")]
    Account(String),
    #[serde(rename = "Acces")]
    Access {
        #[serde(rename = "reseau")]
        network: String,
        #[serde(rename = "donnees")]
        data: String,
    },
    #[serde(rename = "Fichier")]
    File {
        #[serde(rename = "reseau")]
        network: String,
        conv: String,
        id: String,
        /// The video itself, and not its still image.
        #[serde(default)]
        film: bool,
    },
    /// The content follows; empty if the device doesn't have it. Empty `id`: profile photo.
    #[serde(rename = "Contenu")]
    Content {
        #[serde(rename = "reseau")]
        network: String,
        conv: String,
        id: String,
    },
    #[serde(rename = "Geste")]
    Gesture {
        n: i64,
        #[serde(rename = "geste")]
        gesture: Gesture,
        /// Absent: Lazarus.
        #[serde(default)]
        #[serde(rename = "reseau")]
        network: Option<String>,
    },
    #[serde(rename = "Fait")]
    Done { n: i64 },
    /// The guest is showing this conversation: ask the network for what it lacks.
    #[serde(rename = "Charger")]
    Load {
        #[serde(rename = "reseau")]
        network: String,
        conv: String,
        #[serde(rename = "quoi")]
        what_part: WhatPart,
    },
    /// Connection token to approve, so that the other device has its own session.
    #[serde(rename = "Jeton")]
    Token {
        #[serde(rename = "reseau")]
        network: String,
        #[serde(rename = "jeton")]
        token: Vec<u8>,
    },
}

#[derive(Serialize, Deserialize)]
struct Piece {
    #[serde(rename = "genre")]
    kind: i64,
    #[serde(rename = "largeur")]
    width: u32,
    #[serde(rename = "hauteur")]
    height: u32,
    reference: String,
}

#[derive(Serialize, Deserialize)]
enum Article {
    Message {
        conv: String,
        id: String,
        #[serde(rename = "auteur")]
        author: String,
        #[serde(rename = "moi")]
        mine: bool,
        #[serde(rename = "texte")]
        text: String,
        date: i64,
        #[serde(rename = "etat")]
        state: i64,
        #[serde(rename = "modifie")]
        edited: bool,
        media: Option<Piece>,
        reactions: Vec<(String, String, u32)>,
        /// Identifier the guest had given it when writing it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[serde(rename = "provisoire")]
        temporary: Option<String>,
    },
    Conversation {
        conv: String,
        #[serde(rename = "titre")]
        title: String,
        #[serde(rename = "groupe")]
        is_group: bool,
        #[serde(rename = "non_lus")]
        unread: u32,
        #[serde(rename = "dernier")]
        last: i64,
        #[serde(rename = "apercu")]
        preview: String,
        avatar: String,
    },
    Contact {
        id: String,
        #[serde(rename = "nom")]
        name: String,
        #[serde(rename = "etat")]
        state: i64,
        #[serde(rename = "verifie")]
        verified: bool,
        #[serde(rename = "securite")]
        safety: String,
    },
    #[serde(rename = "Mort")]
    Dead { conv: String, id: String },
    #[serde(rename = "Valeur")]
    Value {
        #[serde(rename = "cle")]
        key: String,
        #[serde(rename = "valeur")]
        value: String,
        date: i64,
    },
}

/// What the guest asks of the device that has the keys.
#[derive(Serialize, Deserialize)]
enum Gesture {
    #[serde(rename = "Envoyer")]
    Send {
        conv: String,
        id: String,
        #[serde(rename = "texte")]
        text: String,
        date: i64,
        media: Option<Piece>,
    },
    #[serde(rename = "Retirer")]
    Withdraw { conv: String, id: String },
    #[serde(rename = "Reagir")]
    ReactTo { conv: String, id: String, emoji: String },
    #[serde(rename = "Supprimer")]
    Delete { conv: String, id: String },
    #[serde(rename = "Modifier")]
    Edit {
        conv: String,
        id: String,
        #[serde(rename = "texte")]
        text: String,
    },
    #[serde(rename = "Lire")]
    Read { conv: String },
    #[serde(rename = "Ajouter")]
    Add {
        ticket: String,
        #[serde(rename = "origine")]
        origin: Option<(String, String)>,
    },
    #[serde(rename = "Accepter")]
    Accept { conv: String },
    #[serde(rename = "Bloquer")]
    BlockOut { conv: String },
    #[serde(rename = "Verifier")]
    Verify {
        conv: String,
        #[serde(rename = "oui")]
        yes: bool,
    },
}

// ------------------------------------------------------------------ database

fn value(cx: &Connection, key: &str, v: &str, date: i64) -> Res<bool> {
    let sql = "INSERT INTO partages VALUES(?1,?2,?3) ON CONFLICT(cle) DO UPDATE SET valeur=?2,date=?3 WHERE ?3>date AND valeur<>?2";
    Ok(cx.execute(sql, params![key, v, date])? > 0)
}

#[derive(Serialize, Deserialize)]
struct Groupings {
    /// Networks the device knows: it says nothing about the others.
    #[serde(rename = "reseaux")]
    networks: Vec<String>,
    #[serde(rename = "groupes")]
    groups: Vec<Vec<(String, String)>>,
}

/// To be called after each grouping wanted by the user.
pub(crate) fn note_people(cx: &Connection) -> Res<()> {
    let mut s = cx.prepare("SELECT personne,reseau,conv FROM personnes ORDER BY personne,reseau,conv")?;
    let mut groups: BTreeMap<i64, Vec<(String, String)>> = BTreeMap::new();
    for x in s.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))? {
        let (p, c) = x?;
        groups.entry(p).or_default().push(c);
    }
    let networks = cx.prepare("SELECT DISTINCT reseau FROM conversations")?.query_map([], |r| r.get(0))?.collect::<Res<_>>()?;
    let v = Groupings { networks, groups: groups.into_values().collect() };
    let nothing = v.groups.is_empty() && cx.query_row("SELECT count(*)=0 FROM partages WHERE cle='personnes'", [], |r| r.get(0))?;
    if nothing {
        return Ok(());
    }
    value(cx, "personnes", &serde_json::to_string(&v).unwrap_or_default(), now_ms()).map(drop)
}

fn put_people(cx: &Connection, v: &str) -> Res<()> {
    let Ok(v) = serde_json::from_str::<Groupings>(v) else { return Ok(()) };
    let mut s = cx.prepare("SELECT personne,reseau,conv FROM personnes")?;
    let before: Vec<(i64, (String, String))> = s.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?.collect::<Res<_>>()?;
    for r in &v.networks {
        cx.execute("DELETE FROM personnes WHERE reseau=?1", [r])?;
    }
    for g in &v.groups {
        let p: i64 = cx.query_row("SELECT ifnull(max(personne),0)+1 FROM personnes", [], |r| r.get(0))?;
        for (r, c) in g.iter().filter(|(r, _)| Network::from_key(r).is_some()) {
            cx.execute("INSERT OR REPLACE INTO personnes VALUES(?1,?2,?3)", params![r, c, p])?;
        }
        // An account the other device doesn't know keeps its place in the group.
        for (_, (r, c)) in
            before.iter().filter(|(n, (r, _))| !v.networks.contains(r) && before.iter().any(|(m, x)| m == n && g.contains(x)))
        {
            cx.execute("UPDATE personnes SET personne=?3 WHERE reseau=?1 AND conv=?2", params![r, c, p])?;
        }
    }
    Ok(())
}

impl Base {
    pub(crate) fn note_draft(&self, c: &ConvId, t: &str) -> Res<()> {
        value(&self.cx, &format!("brouillon/{}/{}", c.network.key(), c.id), t, now_ms()).map(drop)
    }

    fn dead(&self, r: &str, conv: &str, id: &str) -> Res<bool> {
        self.cx.query_row("SELECT EXISTS(SELECT 1 FROM morts WHERE reseau=?1 AND conv=?2 AND id=?3)", [r, conv, id], |r| r.get(0))
    }

    fn last_number(&self) -> Res<i64> {
        self.cx.query_row("SELECT ifnull(max(n),0) FROM journal", [], |r| r.get(0))
    }

    /// Rest of the journal for a subject, and the number where it stops.
    fn rest_part(&self, subject: &str, from: i64) -> Res<(Vec<Article>, i64, bool)> {
        let mut s = self.cx.prepare_cached("SELECT n,genre,conv,id FROM journal WHERE reseau=?1 AND n>?2 ORDER BY n LIMIT ?3")?;
        let l: Vec<(i64, i64, String, String)> =
            s.query_map(params![subject, from, BATCH as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Res<_>>()?;
        let (up_to, finished) = (l.last().map_or(from, |x| x.0), l.len() < BATCH);
        let mut articles = vec![];
        for (_, kind, conv, id) in l {
            articles.extend(self.article(subject, kind, conv, id)?);
        }
        Ok((articles, up_to, finished))
    }

    /// `None`: the item no longer exists.
    fn article(&self, subject: &str, kind: i64, conv: String, id: String) -> Res<Option<Article>> {
        let cx = &self.cx;
        match kind {
            1 => {
                let Some(r) = Network::from_key(subject) else { return Ok(None) };
                let Some(m) = self.message(&ConvId::new(r, conv.clone()), &id)? else { return Ok(None) };
                let key = params![subject, conv, id];
                let edited = cx.query_row("SELECT modifie FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3", key, |r| r.get(0))?;
                let reactions = reactions(cx, subject, &conv, &id)?;
                let media = m.media.map(|k| Piece { kind: k.kind as i64, width: k.width, height: k.height, reference: k.reference });
                let (author, mine, text, date, state) = (m.author, m.mine, m.text, m.date, m.state as i64);
                let sql = "SELECT local FROM relayes WHERE reseau=?1 AND conv=?2 AND distant=?3";
                let temporary = cx.prepare_cached(sql)?.query_row(key, |r| r.get(0)).optional()?;
                Ok(Some(Article::Message { conv, id, author, mine, text, date, state, edited, media, reactions, temporary }))
            }
            2 => cx
                .query_row(
                    "SELECT titre,groupe,non_lus,dernier,apercu,avatar FROM conversations WHERE reseau=?1 AND id=?2",
                    [subject, &conv],
                    |r| {
                        Ok(Article::Conversation {
                            conv: conv.clone(),
                            title: r.get(0)?,
                            is_group: r.get(1)?,
                            unread: r.get(2)?,
                            last: r.get(3)?,
                            preview: r.get(4)?,
                            avatar: r.get(5)?,
                        })
                    },
                )
                .optional(),
            3 => {
                let c = self.contact(&conv)?;
                Ok(c.map(|c| Article::Contact { id: conv, name: c.name, state: c.state as i64, verified: c.verified, safety: c.safety }))
            }
            4 => Ok(Some(Article::Dead { conv, id })),
            _ => cx
                .query_row("SELECT valeur,date FROM partages WHERE cle=?1", [&conv], |r| {
                    Ok(Article::Value { key: conv.clone(), value: r.get(0)?, date: r.get(1)? })
                })
                .optional(),
        }
    }

    /// `master`: the other device is the reference (Lazarus account whose keys it has). Otherwise, the network is the
    /// reference and we only fill in the gaps. Returns the message if it was unknown.
    fn integrate(&self, subject: &str, a: Article, master: bool) -> Res<Option<Message>> {
        let cx = &self.cx;
        if let Article::Value { key, value: v, date } = a {
            if subject == COMMON && value(cx, &key, &v, date.min(now_ms() + 60_000))? {
                if key == "personnes" {
                    put_people(cx, &v)?;
                } else if let Some((r, c)) = key.strip_prefix("brouillon/").and_then(|x| x.split_once('/')) {
                    cx.execute("UPDATE conversations SET brouillon=?3 WHERE reseau=?1 AND id=?2", [r, c, &v])?;
                }
            }
            return Ok(None);
        }
        let Some(network) = Network::from_key(subject) else { return Ok(None) };
        match a {
            Article::Message { conv, id, author, mine, text, date, state, edited, media, reactions: reac, temporary } => {
                if self.dead(subject, &conv, &id)? {
                    return Ok(None);
                }
                let c = ConvId::new(network, conv);
                // Written here, sent from there: it takes its final identifier.
                if let Some(p) = temporary.filter(|_| master)
                    && self.message(&c, &p)?.is_some()
                {
                    self.acknowledge(&c, &p, Some(&id), State::from(state))?;
                }
                let media = media.and_then(|p| {
                    Some(Media { kind: MediaKind::from(p.kind)?, width: p.width, height: p.height, reference: p.reference, file: None })
                });
                let known = self.message(&c, &id)?;
                if let Some(m) = &known {
                    if !master {
                        return Ok(None);
                    }
                    let sql = "UPDATE messages SET etat=?4,modifie=?5 WHERE reseau=?1 AND conv=?2 AND id=?3 AND (etat<>?4 OR modifie<>?5)";
                    cx.execute(sql, params![subject, c.id, id, state, edited])?;
                    if m.text != text {
                        self.edit(&c, &id, &text)?;
                    }
                }
                let m = Message { conv: c.clone(), id, author, mine, text, date, state: State::from(state), media };
                if known.is_none() {
                    // Lazarus: the counter comes with the conversation.
                    base::store_message(cx, &m, !master && recent(&m))?;
                    if edited {
                        cx.execute("UPDATE messages SET modifie=1 WHERE reseau=?1 AND conv=?2 AND id=?3", [subject, &c.id, &m.id])?;
                    }
                }
                if reactions(cx, subject, &c.id, &m.id)? != reac {
                    cx.execute("DELETE FROM reactions WHERE reseau=?1 AND conv=?2 AND message=?3", [subject, &c.id, &m.id])?;
                    for (author, emoji, n) in &reac {
                        let sql = "INSERT OR REPLACE INTO reactions VALUES(?1,?2,?3,?4,?5,?6)";
                        cx.execute(sql, params![subject, c.id, m.id, author, emoji, n])?;
                    }
                }
                return Ok(known.is_none().then_some(m));
            }
            Article::Conversation { conv, title, is_group, unread, last, preview, .. } => {
                let key = ConvId::new(network, conv);
                let sql = "SELECT EXISTS(SELECT 1 FROM conversations WHERE reseau=?1 AND id=?2)";
                let known_one: bool = cx.query_row(sql, [subject, &key.id], |r| r.get(0))?;
                if master || !known_one {
                    let c = Conversation { key, title, is_group, unread, last, preview, avatar: None };
                    base::store_conversation(cx, &c, Some(unread))?;
                }
            }
            Article::Contact { id, name, state, verified, safety } if master => {
                cx.execute(
                    "INSERT INTO contacts(id,nom,etat,verifie,securite) VALUES(?1,?2,?3,?4,?5)
                     ON CONFLICT(id) DO UPDATE SET nom=?2,etat=?3,verifie=?4,securite=?5",
                    params![id, name, state, verified, safety],
                )?;
            }
            Article::Dead { conv, id } => {
                self.withdraw(network, Some(&conv), &id)?;
                cx.execute("INSERT OR IGNORE INTO morts VALUES(?1,?2,?3)", [subject, &conv, &id])?;
            }
            _ => {}
        }
        Ok(None)
    }

    fn has_the_keys(&self) -> bool {
        self.cx.query_row("SELECT count(*)>0 FROM lz_compte WHERE boite<>''", [], |r| r.get(0)).unwrap_or(false)
    }
}

pub(crate) fn reactions(cx: &Connection, r: &str, conv: &str, id: &str) -> Res<Vec<(String, String, u32)>> {
    let sql = "SELECT auteur,emoji,nombre FROM reactions WHERE reseau=?1 AND conv=?2 AND message=?3 ORDER BY auteur,emoji";
    cx.prepare_cached(sql)?.query_map([r, conv, id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
}

// ------------------------------------------------------------------ hub

#[derive(Default)]
struct Pair {
    /// Up to where it has received everything, by subject it follows.
    positions: BTreeMap<String, i64>,
    /// What it was asked.
    tracked: HashSet<String>,
    said: Option<Hello>,
    got: Option<Hello>,
    account_requested: bool,
}

#[derive(Default)]
pub struct DeviceSync {
    link_up: Option<Box<dyn LinkUp>>,
    accounts: Option<Box<dyn Accounts>>,
    rx: Option<mpsc::Receiver<News>>,
    pairs: HashMap<String, Pair>,
    devices: Vec<Device>,
    /// Request from another device, received through WhatsApp or pasted.
    prompt: Option<DeviceTicket>,
    /// My request: ticket to pass on and code to show.
    ticket: Option<(DeviceTicket, String)>,
    by_whatsapp: bool,
    /// The transport is preparing my request, or answering someone else's.
    in_progress: bool,
    /// WhatsApp message that carries my request: (local identifier, the network's).
    announcement: Option<(String, Option<String>)>,
    /// Device that each network not linked here goes through.
    pub(crate) primaries: BTreeMap<Network, String>,
    /// States announced to the interface for these networks.
    states_seen: BTreeMap<Network, ConnectionState>,
    /// Device to ask to approve my connection, and those already asked.
    twin_device: Option<String>,
    twins_tried: HashSet<String>,
    files: HashSet<(ConvId, String)>,
    /// Among them, those whose video is wanted.
    films: RefCell<HashSet<(ConvId, String)>>,
    /// Files I am downloading for another device.
    all_expected: Vec<(String, ConvId, String)>,
    gesture_on_its_way: Option<i64>,
    number: i64,
    /// During a transaction: nothing leaves before it is written.
    held_back: RefCell<Option<Vec<Directive>>>,
}

fn setting(pair: &str, subject: &str) -> String {
    format!("synchro/{pair}/{subject}")
}

/// Setting: account linked to this network, the phone number for WhatsApp.
fn account_of(r: Network) -> String {
    format!("synchro:compte:{}", r.key())
}

/// Setting: device that this network goes through. `Base::interrupted_sendings` relies on it too.
fn primary_of(r: Network) -> String {
    if r == Network::Lazarus { "synchro:principal".into() } else { format!("synchro:principal:{}", r.key()) }
}

/// Setting: this network has its own session here.
fn held(r: Network) -> String {
    format!("synchro:tenu:{}", r.key())
}

fn is_mp4(o: &[u8]) -> bool {
    o.get(4..8) == Some(b"ftyp")
}

impl Hub {
    /// Plugs in the sync. `rx`: what the transport says.
    pub fn synchronise(&mut self, l: Box<dyn LinkUp>, c: Box<dyn Accounts>, rx: mpsc::Receiver<News>) -> Res<()> {
        let mut primaries = BTreeMap::new();
        for r in Network::all() {
            if let Some(p) = self.base().setting(&primary_of(r))?.filter(|p| !p.is_empty()) {
                primaries.insert(r, p);
            }
        }
        self.sync = DeviceSync { link_up: Some(l), accounts: Some(c), rx: Some(rx), primaries, ..Default::default() };
        Ok(())
    }

    pub fn devices(&self) -> &[Device] {
        &self.sync.devices
    }

    /// Another device wants to link: its name.
    pub fn link_request(&self) -> Option<&str> {
        self.sync.prompt.as_ref().map(|t| t.name.as_str())
    }

    /// My own request in progress: text to pass on and code to show.
    pub fn my_request(&self) -> Option<(String, &str, bool)> {
        self.sync.ticket.as_ref().map(|(t, c)| (t.write(), c.as_str(), self.sync.by_whatsapp))
    }

    /// `by_whatsapp`: the request leaves in my chat with myself, which only my devices read.
    pub fn search_devices(&mut self, by_whatsapp: bool) {
        self.sync.by_whatsapp = by_whatsapp && self.identity().is_some();
        self.sync.in_progress = true;
        self.to_link_up(Directive::Propose);
    }

    pub fn link_up_in_progress(&self) -> bool {
        self.sync.in_progress
    }

    pub fn cancel_search(&mut self) {
        self.sync.ticket = None;
        self.erase_announcement();
        self.to_link_up(Directive::Cancel);
    }

    /// Request pasted by hand.
    pub fn read_request(&mut self, t: &str) -> bool {
        self.sync.prompt = DeviceTicket::read(t);
        self.sync.prompt.is_some()
    }

    pub fn answer_request(&mut self, code: Option<&str>) {
        match code {
            None => self.sync.prompt = None,
            Some(c) => {
                let c = c.chars().filter(char::is_ascii_digit).collect();
                if let Some(t) = self.sync.prompt.clone() {
                    self.sync.in_progress = true;
                    self.to_link_up(Directive::BindTo(t, c));
                }
            }
        }
    }

    pub fn forget_device(&mut self, id: &str) -> Res<()> {
        self.to_link_up(Directive::Forget(id.into()));
        self.base().cx.execute("DELETE FROM reglages WHERE cle LIKE ?1", [format!("synchro/{id}/%")])?;
        self.sync.pairs.remove(id);
        self.sync.twins_tried.remove(id);
        for r in Network::all() {
            if self.goes_through(r, id) {
                self.leave_primary(r)?;
            }
        }
        Ok(())
    }

    /// This device goes through another one for Lazarus.
    pub fn is_guest(&self) -> bool {
        self.relayed(Network::Lazarus)
    }

    /// This network isn't linked here: it goes through another of my devices.
    pub fn relayed(&self, r: Network) -> bool {
        self.sync.primaries.contains_key(&r)
    }

    fn goes_through(&self, r: Network, pair: &str) -> bool {
        self.sync.primaries.get(&r).is_some_and(|p| p == pair)
    }

    /// A network has just been added by an extension: it may already go through another device.
    pub(crate) fn recall_relay(&mut self, r: Network) {
        if let Some(p) = self.base().setting(&primary_of(r)).ok().flatten().filter(|p| !p.is_empty()) {
            self.sync.primaries.insert(r, p);
        }
    }

    /// This network has its own session here.
    fn owns(&self, r: Network) -> Res<bool> {
        let said = |c: String| -> Res<bool> { Ok(self.base().setting(&c)?.is_some_and(|v| !v.is_empty())) };
        Ok(!self.relayed(r) && (said(held(r))? || said(account_of(r))?))
    }

    pub(crate) fn note_session(&self, r: Network, yes: bool) -> Res<()> {
        self.base().set_setting(&held(r), if yes { "1" } else { "" })
    }

    /// Accounts linked on another of my devices, if it is reached.
    pub fn accounts_of(&self, id: &str) -> Vec<Network> {
        let Some(b) = self.sync.pairs.get(id).and_then(|p| p.got.as_ref()) else { return vec![] };
        let a = |r: &Network| {
            if *r == Network::Lazarus { b.lazarus } else { b.relay.iter().chain(b.accounts.iter().map(|c| &c.0)).any(|c| c == r.key()) }
        };
        Network::all().into_iter().filter(a).collect()
    }

    /// Network disconnected here, but linked on another device: the name of that one.
    pub fn available_elsewhere(&self, r: Network) -> Option<&str> {
        if r == Network::Lazarus || self.relayed(r) || self.state(r) != ConnectionState::Absent {
            return None;
        }
        let pair = self.who_relays(r)?;
        self.sync.devices.iter().find(|a| a.id == pair).map(|a| a.name.as_str())
    }

    /// Uses the account linked on another device again.
    pub fn take_over(&mut self, r: Network) -> Res<()> {
        self.refuse_account(r, false)?;
        self.sync.twins_tried.clear();
        self.completer()?;
        self.follow_up()
    }

    /// Opens a session of this device's own here. What came from the other one is erased, then comes back with it.
    pub fn link_here(&mut self, r: Network) -> Res<()> {
        if r != Network::Lazarus && self.relayed(r) {
            self.leave_primary(r)?;
        }
        self.order(r, Command::Connect);
        Ok(())
    }

    fn who_relays(&self, r: Network) -> Option<String> {
        self.sync.pairs.iter().find(|(_, p)| p.got.as_ref().is_some_and(|b| b.relay.iter().any(|x| x == r.key()))).map(|x| x.0.clone())
    }

    /// Networks absent from here and linked on another device: make use of them.
    fn completer(&mut self) -> Res<()> {
        for r in Network::all().into_iter().filter(|r| *r != Network::Lazarus) {
            if self.relayed(r) || self.own_state(r) != ConnectionState::Absent || self.refuse(r) || self.owns(r)? {
                continue;
            }
            let Some(pair) = self.who_relays(r) else { continue };
            // Telegram can open a real session, approved by the other one. Failing that, it goes through it like the
            // rest.
            if r == Network::Telegram && self.sync.twins_tried.insert(pair.clone()) {
                self.sync.twin_device = Some(pair);
                self.order(r, Command::Twin);
                // Until the connector answers, this network is no longer “absent”.
                self.force_state(r, ConnectionState::InProgress);
            } else {
                self.become_guest(r, &pair)?;
            }
        }
        Ok(())
    }

    /// My connector is waiting for this token to be approved by a device already connected.
    pub(crate) fn get_approved(&self, r: Network, token: Vec<u8>) {
        if let Some(pair) = &self.sync.twin_device {
            self.tell(pair, &Sending::Token { network: r.key().into(), token }, vec![]);
        }
    }

    pub(crate) fn relayed_state(&self, r: Network) -> Option<ConnectionState> {
        let p = self.sync.primaries.get(&r)?;
        let name = self.sync.devices.iter().find(|a| a.id == *p).map_or("the other device", |a| &a.name);
        Some(if self.sync.pairs.contains_key(p) {
            ConnectionState::Connected { account: format!("through {name}") }
        } else {
            ConnectionState::Offline(format!("Open Lazarus on {name}: your messages will leave then."))
        })
    }

    /// Remembers which account is linked. If it changed, the rest of the other device's journal no longer makes sense.
    pub(crate) fn note_account(&mut self, r: Network, account: &str) -> Res<()> {
        let before = self.base().setting(&account_of(r))?.unwrap_or_default();
        if before != account {
            self.base().set_setting(&account_of(r), account)?;
            self.forget_position(r)?;
        }
        Ok(())
    }

    pub(crate) fn leave_primary(&mut self, r: Network) -> Res<()> {
        self.stop_relaying(r)?;
        self.base().forget_network(r)
    }

    /// This network now has its session here: the conversations already received stay.
    pub(crate) fn stop_relaying(&mut self, r: Network) -> Res<()> {
        self.sync.primaries.remove(&r);
        self.base().set_setting(&primary_of(r), "")?;
        self.base().cx.execute("DELETE FROM gestes WHERE reseau=?1", [r.key()])?;
        self.sync.gesture_on_its_way = None;
        self.forget_position(r)
    }

    /// The network starts from zero here: ask for everything again the day it comes back.
    pub(crate) fn forget_position(&mut self, r: Network) -> Res<()> {
        self.sync.pairs.values_mut().for_each(|p| {
            p.tracked.remove(r.key());
        });
        let sql = "DELETE FROM reglages WHERE cle LIKE ?1 OR cle LIKE ?2";
        self.base().cx.execute(sql, [format!("synchro/%/{}", r.key()), format!("synchro/%/photo/{}/%", r.key())]).map(drop)
    }

    /// Disconnection on purpose: don't take up the other device's session. Lifted at the next connection.
    pub(crate) fn refuse_account(&self, r: Network, yes: bool) -> Res<()> {
        self.base().set_setting(&format!("synchro:refus:{}", r.key()), if yes { "1" } else { "" })
    }

    fn to_link_up(&self, o: Directive) {
        if let Some(l) = self.sync.held_back.borrow_mut().as_mut() {
            l.push(o);
            return;
        }
        if let Some(l) = &self.sync.link_up {
            l.put_in_order(o);
        }
    }

    fn tell(&self, pair: &str, e: &Sending, blob: Vec<u8>) {
        if let Ok(text) = serde_json::to_string(e) {
            self.to_link_up(Directive::Send { pair: pair.into(), text, blob });
        }
    }

    /// WhatsApp message sent by me: is it the request of one of my devices? It is then not kept.
    pub(crate) fn request_received(&mut self, m: &Message) -> bool {
        if !m.mine || m.conv.network != Network::WhatsApp || !m.text.contains(PREFIX) {
            return false;
        }
        if let Some(t) = DeviceTicket::read(&m.text) {
            let my_one = self.sync.ticket.as_ref().is_some_and(|(x, _)| x.secret == t.secret);
            if !my_one && self.sync.link_up.is_some() {
                self.sync.prompt = Some(t);
            }
        }
        true
    }

    /// The sending of my request is confirmed: remember its identifier, to be able to erase it.
    pub(crate) fn announcement_sent(&mut self, local: &str, remote: Option<&str>, state: State, rel: &mut PollResult) -> bool {
        let Some((l, d)) = self.sync.announcement.as_mut().filter(|a| a.0 == local) else { return false };
        if state == State::Failure {
            log::warn!("sync: request not sent ({l})");
            self.sync.announcement = None;
            self.sync.by_whatsapp = false;
            rel.notice.push((Network::WhatsApp, "the request didn't go out. Copy it by hand to the other device.".into()));
        } else if let Some(x) = remote {
            *d = Some(x.into());
        }
        true
    }

    fn myself(&self) -> Option<String> {
        self.identity().map(|(_, n)| format!("{n}@s.whatsapp.net"))
    }

    fn erase_announcement(&mut self) {
        if let (Some((_, Some(id))), Some(conv)) = (self.sync.announcement.take(), self.myself()) {
            self.order(Network::WhatsApp, Command::Delete { conv, id });
        }
    }

    /// Command for an account linked on another device.
    pub(crate) fn entrust(&self, r: Network, c: Command) -> Res<()> {
        let file = |m: &Option<Media>| m.as_ref().and_then(|m| m.file.clone()).unwrap_or_default();
        let (gesture, f) = match c {
            Command::Send { conv, text, local, media } => {
                let date = self.base().message(&ConvId::new(r, conv.clone()), &local)?.map_or_else(now_ms, |m| m.date);
                let f = file(&media);
                let media = media.map(|m| Piece { kind: m.kind as i64, width: m.width, height: m.height, reference: String::new() });
                (Gesture::Send { conv, id: local, text, date, media }, f)
            }
            Command::ReactTo { conv, id, emoji } => (Gesture::ReactTo { conv, id, emoji }, String::new()),
            Command::Delete { conv, id } => (Gesture::Delete { conv, id }, String::new()),
            Command::Edit { conv, id, text } => (Gesture::Edit { conv, id, text }, String::new()),
            Command::MarkRead { conv } => (Gesture::Read { conv }, String::new()),
            Command::AcceptContact { conv } => (Gesture::Accept { conv }, String::new()),
            Command::BlockContact { conv } => (Gesture::BlockOut { conv }, String::new()),
            Command::AddContact(ticket, o) => (Gesture::Add { ticket, origin: o.map(|o| (o.network.key().into(), o.id)) }, String::new()),
            c @ (Command::LoadMedia { .. } | Command::LoadFilm { .. }) => {
                let film = matches!(c, Command::LoadFilm { .. });
                let (Command::LoadMedia { conv, id, .. } | Command::LoadFilm { conv, id, .. }) = c else { return Ok(()) };
                if film {
                    self.sync.films.borrow_mut().insert((ConvId::new(r, conv.clone()), id.clone()));
                }
                // Continued in `Hub::apply_to`: the file is on the other device.
                self.emitter(r).emit(HubEvent::MediaFailed { conv, id });
                return Ok(());
            }
            // Of no interest once the screen has moved on: don't add it to the queue if the other device is absent.
            Command::LoadHistory { conv } => return self.have_loaded(r, conv, WhatPart::History),
            Command::LoadAvatar { conv } => return self.have_loaded(r, conv, WhatPart::Avatar),
            _ => return Ok(()),
        };
        self.put_in_queue(r, &gesture, &f)
    }

    fn have_loaded(&self, r: Network, conv: String, what_part: WhatPart) -> Res<()> {
        // Lazarus has no history to ask for, and its photos follow by themselves.
        if let Some(p) = self.sync.primaries.get(&r).filter(|p| r != Network::Lazarus && self.sync.pairs.contains_key(*p)) {
            self.tell(p, &Sending::Load { network: r.key().into(), conv, what_part }, vec![]);
        }
        Ok(())
    }

    pub fn verify_contact(&self, id: &str, yes: bool) -> Res<()> {
        self.base().verify_contact(id, yes)?;
        if self.is_guest() { self.put_in_queue(Network::Lazarus, &Gesture::Verify { conv: id.into(), yes }, "") } else { Ok(()) }
    }

    fn put_in_queue(&self, r: Network, g: &Gesture, file: &str) -> Res<()> {
        let g = serde_json::to_string(g).unwrap_or_default();
        self.base().cx.execute("INSERT INTO gestes(geste,fichier,reseau) VALUES(?1,?2,?3)", [g.as_str(), file, r.key()])?;
        (self.wake)();
        Ok(())
    }

    /// A failed message is erased before being sent again: the other device must forget it too.
    pub(crate) fn withdraw_at_primary(&self, c: &ConvId, id: &str) -> Res<()> {
        if self.relayed(c.network) {
            self.put_in_queue(c.network, &Gesture::Withdraw { conv: c.id.clone(), id: id.into() }, "")?;
        }
        Ok(())
    }

    /// Asks another device for a file. False if none can be reached or if it is already in progress.
    pub(crate) fn ask_file(&mut self, c: &ConvId, id: &str) -> bool {
        let film = self.sync.films.borrow_mut().remove(&(c.clone(), id.to_string()));
        let pair = match (c.network, self.sync.primaries.get(&c.network)) {
            (_, Some(p)) => Some(p.clone()).filter(|p| self.sync.pairs.contains_key(p)),
            (Network::Lazarus, None) => None,
            _ => self.sync.pairs.iter().find(|(_, p)| p.tracked.contains(c.network.key()) && p.got.is_some()).map(|x| x.0.clone()),
        };
        let Some(pair) = pair else { return false };
        if self.sync.files.insert((c.clone(), id.into())) {
            self.tell(&pair, &Sending::File { network: c.network.key().into(), conv: c.id.clone(), id: id.into(), film }, vec![]);
        }
        true
    }

    /// Called at each pass of the interface.
    pub(crate) fn poll_sync(&mut self, rel: &mut PollResult) -> Res<()> {
        let Some(rx) = &self.sync.rx else { return Ok(()) };
        // A little at a time: a first sync must not freeze the interface.
        let l: Vec<_> = rx.try_iter().take(8).collect();
        if l.len() == 8 {
            (self.wake)();
        }
        if !l.is_empty() {
            rel.change = true;
            let is_group = self.base().cx.execute_batch("BEGIN IMMEDIATE").is_ok();
            *self.sync.held_back.borrow_mut() = Some(vec![]);
            for n in l {
                if let Err(e) = self.news(n, rel) {
                    log::error!("sync: {e}");
                }
            }
            let orders = self.sync.held_back.take();
            if is_group {
                self.base().cx.execute_batch("COMMIT")?;
            }
            orders.into_iter().flatten().for_each(|o| self.to_link_up(o));
        }
        if self.sync.ticket.as_ref().is_some_and(|(t, _)| now_ms() - t.date > VALIDITY) {
            self.cancel_search();
        }
        // The account here has just been closed (`adopt_account`): the other device's takes its place. We wait until it
        // really is, otherwise closing it would erase what the other one is already sending.
        if !self.is_guest()
            && self.state(Network::Lazarus) == ConnectionState::Absent
            && !self.sync.pairs.is_empty()
            && !self.base().has_the_keys()
        {
            let pair = self.sync.pairs.iter().find(|(_, p)| p.got.as_ref().is_some_and(|b| b.lazarus)).map(|x| x.0.clone());
            if let Some(pair) = pair {
                self.become_guest(Network::Lazarus, &pair)?;
            }
        }
        if rel.change {
            self.completer()?;
        }
        for r in Network::all() {
            let state = self.relayed_state(r);
            if state.as_ref() != self.sync.states_seen.get(&r) {
                // The interface only asks for the missing images of a linked account.
                match state {
                    Some(e) => self.sync.states_seen.insert(r, e),
                    None => self.sync.states_seen.remove(&r),
                };
                rel.states.push(r);
            }
        }
        if self.sync.pairs.is_empty() {
            return Ok(());
        }
        if self.is_guest() && self.base().has_the_keys() {
            // An account has just been created here: it is no longer a guest.
            self.sync.primaries.remove(&Network::Lazarus);
            self.base().set_setting(&primary_of(Network::Lazarus), "")?;
        }
        if rel.change {
            self.introduce_self()?;
            self.follow_up()?;
        }
        self.push_out()?;
        self.entrust_next()
    }

    fn hello(&self) -> Res<Hello> {
        let base = match self.base().setting("synchro:base")? {
            Some(b) => b,
            None => {
                let b = crate::model::id_local();
                self.base().set_setting("synchro:base", &b)?;
                b
            }
        };
        let (mut accounts, mut relay) = (vec![], vec![]);
        for r in Network::all().into_iter().filter(|r| *r != Network::Lazarus) {
            if self.owns(r)? {
                relay.push(r.key().to_string());
            }
            if let Some(c) = self.base().setting(&account_of(r))?.filter(|c| !c.is_empty()) {
                accounts.push((r.key().to_string(), c));
            }
        }
        let lazarus = self.base().has_the_keys();
        Ok(Hello { base, accounts, lazarus, ticket: self.ticket().filter(|_| lazarus).map(str::to_string), relay })
    }

    fn introduce_self(&mut self) -> Res<()> {
        let b = self.hello()?;
        let to_say: Vec<String> = self.sync.pairs.iter().filter(|(_, p)| p.said.as_ref() != Some(&b)).map(|x| x.0.clone()).collect();
        for pair in to_say {
            self.tell(&pair, &Sending::Hello(b.clone()), vec![]);
            if let Some(p) = self.sync.pairs.get_mut(&pair) {
                p.said = Some(b.clone());
            }
        }
        Ok(())
    }

    /// Asks for the rest of the subjects this device can show.
    fn follow_up(&mut self) -> Res<()> {
        let Some(mine) = self.sync.pairs.values().find_map(|p| p.said.clone()) else { return Ok(()) };
        let mut prompts = vec![];
        for (id, p) in &self.sync.pairs {
            let Some(him) = &p.got else { continue };
            let mut l: Vec<&str> = him.accounts.iter().filter(|r| mine.accounts.contains(r)).map(|r| r.0.as_str()).collect();
            l.push(COMMON);
            l.extend(self.sync.primaries.iter().filter(|x| x.1 == id).map(|x| x.0.key()));
            prompts.extend(l.into_iter().filter(|s| !p.tracked.contains(*s)).map(|s| (id.clone(), s.to_string())));
        }
        for (id, subject) in prompts {
            let from = self.base().setting(&setting(&id, &subject))?.and_then(|n| n.parse().ok()).unwrap_or(0);
            self.tell(&id, &Sending::Prompt { subject: subject.clone(), from }, vec![]);
            if let Some(p) = self.sync.pairs.get_mut(&id) {
                p.tracked.insert(subject);
            }
        }
        Ok(())
    }

    /// Sends what has changed to the devices already up to date.
    fn push_out(&mut self) -> Res<()> {
        let n = self.base().last_number()?;
        if n == self.sync.number {
            return Ok(());
        }
        self.sync.number = n;
        let l: Vec<(String, String, i64)> =
            self.sync.pairs.iter().flat_map(|(id, p)| p.positions.iter().map(move |(s, n)| (id.clone(), s.clone(), *n))).collect();
        for (id, subject, from) in l {
            self.send_rest(&id, subject, from, false)?;
        }
        Ok(())
    }

    fn send_rest(&mut self, id: &str, subject: String, from: i64, even_empty: bool) -> Res<()> {
        let (articles, up_to, finished) = self.base().rest_part(&subject, from)?;
        if up_to == from && !even_empty {
            return Ok(());
        }
        if let Some(p) = self.sync.pairs.get_mut(id) {
            // Not finished: it will ask for the rest itself, once this is stored.
            if finished {
                p.positions.insert(subject.clone(), up_to)
            } else {
                p.positions.remove(&subject)
            };
        }
        self.tell(id, &Sending::Batch { subject, articles, up_to, finished }, vec![]);
        Ok(())
    }

    /// One gesture at a time: the next one leaves when the previous one is done.
    fn entrust_next(&mut self) -> Res<()> {
        if self.sync.gesture_on_its_way.is_some() {
            return Ok(());
        }
        // An absent device doesn't hold back what goes to another.
        let attachments: Vec<_> = self.sync.primaries.iter().filter(|x| self.sync.pairs.contains_key(x.1)).collect();
        let list = attachments.iter().map(|x| format!("'{}'", x.0.key())).collect::<Vec<_>>().join(",");
        let sql = format!("SELECT n,geste,fichier,reseau FROM gestes WHERE reseau IN ({list}) ORDER BY n LIMIT 1");
        let read = |r: &rusqlite::Row| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
        let g: Option<(i64, String, String, String)> = self.base().cx.query_row(&sql, [], read).optional()?;
        let Some((n, g, file, network)) = g else { return Ok(()) };
        let Some(p) = attachments.iter().find(|x| x.0.key() == network).map(|x| x.1.clone()) else { return Ok(()) };
        match serde_json::from_str(&g) {
            Ok(gesture) => {
                let blob = if file.is_empty() { vec![] } else { self.medias().read(&file).unwrap_or_default() };
                self.tell(&p, &Sending::Gesture { n, gesture, network: Some(network) }, blob);
                self.sync.gesture_on_its_way = Some(n);
            }
            Err(_) => drop(self.base().cx.execute("DELETE FROM gestes WHERE n=?1", [n])?),
        }
        Ok(())
    }

    fn news(&mut self, n: News, rel: &mut PollResult) -> Res<()> {
        match n {
            News::Devices(l) => self.sync.devices = l,
            News::Ticket(t, code) => {
                self.sync.in_progress = false;
                if let Some(conv) = self.myself().filter(|_| self.sync.by_whatsapp) {
                    let local = crate::model::id_local();
                    let text = format!("Lazarus is linking one of your devices. This message will delete itself.\n\n{}", t.write());
                    self.sync.announcement = Some((local.clone(), None));
                    self.order(Network::WhatsApp, Command::Send { conv, text, local, media: None });
                }
                self.sync.ticket = Some((t, code));
            }
            News::Lie(name) => {
                self.sync.in_progress = false;
                (self.sync.ticket, self.sync.prompt) = (None, None);
                // Linking a device means wanting to find everything on it.
                self.base().cx.execute("DELETE FROM reglages WHERE cle LIKE 'synchro:refus:%'", [])?;
                self.erase_announcement();
                rel.sync.push(format!("Linked to “{name}”. Syncing has started."));
            }
            News::Failure(t) => {
                self.sync.in_progress = false;
                rel.sync.push(t);
            }
            News::Opened(id) => {
                self.sync.pairs.insert(id, Pair::default());
                (self.sync.gesture_on_its_way, self.sync.number) = (None, -1);
            }
            News::Closed(id) => {
                self.sync.pairs.remove(&id);
                self.sync.all_expected.retain(|a| a.0 != id);
                self.sync.gesture_on_its_way = None;
                // The images we were waiting for will no longer come.
                rel.medias_failed.extend(self.sync.files.drain());
            }
            News::Got { pair, text, blob } => {
                if !self.sync.pairs.contains_key(&pair) {
                    return Ok(());
                }
                match serde_json::from_str(&text) {
                    Ok(e) => self.receive(&pair, e, blob, rel)?,
                    // A newer version may say things unknown here.
                    Err(_) => log::warn!("sync: message not understood"),
                }
            }
        }
        Ok(())
    }

    fn receive(&mut self, pair: &str, e: Sending, blob: Vec<u8>, rel: &mut PollResult) -> Res<()> {
        match e {
            Sending::Hello(b) => self.get_to_know(pair, b)?,
            Sending::Prompt { subject, from } => {
                // Lazarus: only the device that has the keys answers.
                if subject != Network::Lazarus.key() || self.base().has_the_keys() {
                    self.send_rest(pair, subject, from, true)?;
                }
            }
            Sending::Batch { subject, articles, up_to, finished } => {
                let network = Network::from_key(&subject);
                let master = network.is_some_and(|r| self.goes_through(r, pair));
                let tracking = self.sync.pairs.get(pair).is_some_and(|p| p.tracked.contains(&subject));
                if !tracking || (network == Some(Network::Lazarus) && !master) {
                    return Ok(());
                }
                let mut photos = vec![];
                for a in articles {
                    if let Article::Conversation { conv, avatar, .. } = &a
                        && master
                    {
                        photos.push((conv.clone(), avatar.clone()));
                    }
                    match self.base().integrate(&subject, a, master) {
                        Ok(Some(m)) if recent(&m) => self.arrived(m, true, rel)?,
                        Ok(_) => {}
                        // An item refused by the database must not block all the next ones.
                        Err(x) => log::error!("sync: {x}"),
                    }
                }
                if let Some(r) = network {
                    for (conv, avatar) in photos {
                        self.photo_of_the_primary(pair, ConvId::new(r, conv), &avatar)?;
                    }
                }
                self.base().set_setting(&setting(pair, &subject), &up_to.to_string())?;
                if !finished {
                    self.tell(pair, &Sending::Prompt { subject, from: up_to }, vec![]);
                }
            }
            Sending::Account(r) => {
                let r = Network::from_key(&r);
                if let Some((r, data)) = r.and_then(|r| Some((r, self.sync.accounts.as_ref()?.read(r)?))) {
                    self.tell(pair, &Sending::Access { network: r.key().into(), data }, vec![]);
                }
            }
            Sending::Access { network, data } => {
                let expected = self.sync.pairs.get(pair).is_some_and(|p| p.account_requested);
                if let (Some(r), Some(c), true) = (Network::from_key(&network), &self.sync.accounts, expected)
                    && !c.owns(r)
                    && c.put_down(r, &data)
                {
                    if self.relayed(r) {
                        self.stop_relaying(r)?;
                    }
                    self.order(r, Command::Connect);
                }
            }
            Sending::File { network, conv, id, film } => {
                let c = Network::from_key(&network).map(|r| ConvId::new(r, conv.clone()));
                let f = Network::from_key(&network).map(|r| ConvId::new(r, conv.clone()));
                let f = match f {
                    Some(c) if id.is_empty() => self.base().conversations()?.into_iter().find(|x| x.key == c).and_then(|x| x.avatar),
                    Some(c) => self.base().message(&c, &id)?.and_then(|m| m.media?.file),
                    None => None,
                };
                let blob = f.and_then(|f| self.medias().read(&f).ok()).unwrap_or_default();
                if let Some(c) = c.filter(|_| blob.is_empty() || (film && !is_mp4(&blob)))
                    && self.download_for(pair, c, &id, film)?
                {
                    return Ok(());
                }
                self.tell(pair, &Sending::Content { network, conv, id }, blob);
            }
            Sending::Content { network, conv, id } => {
                let Some(c) = Network::from_key(&network).map(|r| ConvId::new(r, conv)) else { return Ok(()) };
                if !self.sync.files.remove(&(c.clone(), id.clone())) {
                    return Ok(());
                }
                match self.medias().put_away(c.network, &blob) {
                    Ok(f) if id.is_empty() => {
                        if let Some(former) = self.base().change_avatar(&c, Some(&f))? {
                            self.medias().delete(&former);
                        }
                    }
                    Ok(f) => self.base().media_ready(&c, &id, &f)?,
                    Err(_) if id.is_empty() => {}
                    Err(_) => rel.medias_failed.push((c, id)),
                }
            }
            Sending::Gesture { n, gesture, network } => {
                let Some(r) = network.map_or(Some(Network::Lazarus), |r| Network::from_key(&r)) else { return Ok(()) };
                if if r == Network::Lazarus { self.base().has_the_keys() } else { self.owns(r)? } {
                    self.do_it(r, gesture, blob)?;
                    self.tell(pair, &Sending::Done { n }, vec![]);
                }
            }
            Sending::Load { network, conv, what_part } => {
                if let Some(r) = Network::from_key(&network).filter(|r| *r != Network::Lazarus)
                    && self.owns(r)?
                {
                    self.order(
                        r,
                        match what_part {
                            WhatPart::History => Command::LoadHistory { conv },
                            WhatPart::Avatar => Command::LoadAvatar { conv },
                        },
                    );
                }
            }
            Sending::Token { network, token } => {
                // Only a device linked by code gets this far; Telegram also tells the account about any connection.
                if network == Network::Telegram.key() && token.len() <= 256 && self.owns(Network::Telegram)? {
                    let name = self.sync.devices.iter().find(|a| a.id == pair).map_or("your other device", |a| &a.name);
                    rel.sync.push(format!("Telegram is also being linked on “{name}”."));
                    self.order(Network::Telegram, Command::Approve(token));
                }
            }
            Sending::Done { n } => {
                self.base().cx.execute("DELETE FROM gestes WHERE n=?1", [n])?;
                self.sync.gesture_on_its_way = None;
            }
        }
        Ok(())
    }

    fn get_to_know(&mut self, pair: &str, b: Hello) -> Res<()> {
        let key = setting(pair, "base");
        if self.base().setting(&key)?.is_some_and(|x| x != b.base) {
            self.base().cx.execute("DELETE FROM reglages WHERE cle LIKE ?1", [format!("synchro/{pair}/%")])?;
        }
        self.base().set_setting(&key, &b.base)?;
        if b.lazarus && !self.base().has_the_keys() && !self.is_guest() {
            self.become_guest(Network::Lazarus, pair)?;
        }
        for r in Network::all() {
            let la = if r == Network::Lazarus { b.lazarus } else { b.relay.iter().any(|x| x == r.key()) };
            if !la && self.goes_through(r, pair) {
                // The account was closed over there.
                self.leave_primary(r)?;
            }
        }
        if self.goes_through(Network::Lazarus, pair) {
            self.ticket.clone_from(&b.ticket);
        }
        let ig = Network::Instagram;
        let ask_for =
            b.accounts.iter().any(|r| r.0 == ig.key()) && !self.refuse(ig) && self.sync.accounts.as_ref().is_some_and(|c| !c.owns(ig));
        let mut to_ask = false;
        if let Some(p) = self.sync.pairs.get_mut(pair) {
            to_ask = ask_for && !p.account_requested;
            p.account_requested |= ask_for;
            p.got = Some(b);
        }
        if to_ask {
            self.tell(pair, &Sending::Account(ig.key().into()), vec![]);
        }
        Ok(())
    }

    fn refuse(&self, r: Network) -> bool {
        self.base().setting(&format!("synchro:refus:{}", r.key())).ok().flatten().is_some_and(|v| v == "1")
    }

    /// Goes through `pair` for this network, unless the user wanted to disconnect from it here.
    fn become_guest(&mut self, r: Network, pair: &str) -> Res<()> {
        if self.refuse(r) {
            return Ok(());
        }
        self.base().set_setting(&primary_of(r), pair)?;
        self.sync.primaries.insert(r, pair.into());
        if r != Network::Lazarus {
            return Ok(());
        }
        self.ticket = self.sync.pairs.get(pair).and_then(|p| p.got.as_ref()).and_then(|b| b.ticket.clone());
        Ok(())
    }

    /// Another of my devices has its own Lazarus account: its name. My contacts then see me twice.
    pub fn doubled_account(&self) -> Option<&str> {
        let a = self.sync.devices.iter().find(|a| self.sync.pairs.get(&a.id).and_then(|p| p.got.as_ref()).is_some_and(|b| b.lazarus))?;
        self.base().has_the_keys().then_some(a.name.as_str())
    }

    /// Closes the Lazarus account here, conversations included, to use the other device's.
    pub fn adopt_account(&mut self) -> Res<()> {
        if self.doubled_account().is_none() {
            return Ok(());
        }
        self.disconnect(Network::Lazarus)?;
        self.refuse_account(Network::Lazarus, false)
    }

    /// Downloads a file the guest asks for and that I don't have yet. False: nothing to wait for.
    fn download_for(&mut self, pair: &str, c: ConvId, id: &str, film: bool) -> Res<bool> {
        // Linked on both sides, it has already looked for it itself: each would ask the other for it endlessly.
        let linked = |p: &Pair| p.got.as_ref().is_none_or(|b| b.relay.iter().any(|r| r == c.network.key()));
        if id.is_empty() || c.network == Network::Lazarus || self.sync.pairs.get(pair).is_none_or(linked) || !self.owns(c.network)? {
            return Ok(false);
        }
        let Some(media) = self.base().message(&c, id)?.and_then(|m| m.media).filter(|k| !k.reference.is_empty()) else { return Ok(false) };
        let (conv, id) = (c.id.clone(), id.to_string());
        self.sync.all_expected.push((pair.into(), c.clone(), id.clone()));
        let o = if film { Command::LoadFilm { conv, id, media } } else { Command::LoadMedia { conv, id, media } };
        self.order(c.network, o);
        Ok(true)
    }

    /// A download ends: hand it to whoever was waiting for it. True if it was for another device.
    pub(crate) fn hand_over(&mut self, c: &ConvId, id: &str, file: Option<&str>) -> bool {
        let l: Vec<_> = self.sync.all_expected.extract_if(.., |a| a.1 == *c && a.2 == id).collect();
        for (pair, c, id) in &l {
            let blob = file.and_then(|f| self.medias().read(f).ok()).unwrap_or_default();
            self.tell(pair, &Sending::Content { network: c.network.key().into(), conv: c.id.clone(), id: id.clone() }, blob);
        }
        !l.is_empty()
    }

    /// Outcome of a sending made for another device: tell it what became of it, even if it is absent for now.
    pub(crate) fn relayed_receipt(&self, c: &ConvId, local: &str, remote: Option<&str>) -> Res<()> {
        let (cx, r) = (&self.base().cx, c.network.key());
        let id = remote.unwrap_or(local);
        let sql = "UPDATE relayes SET distant=?4 WHERE reseau=?1 AND conv=?2 AND local=?3";
        if cx.execute(sql, params![r, c.id, local, id])? > 0 {
            cx.execute("DELETE FROM journal WHERE genre=1 AND reseau=?1 AND conv=?2 AND id=?3", params![r, c.id, id])?;
            cx.execute("INSERT INTO journal(genre,reseau,conv,id) VALUES(1,?1,?2,?3)", params![r, c.id, id])?;
        }
        Ok(())
    }

    /// Photo of a contact: asked for again when its file has changed over there.
    fn photo_of_the_primary(&mut self, pair: &str, c: ConvId, avatar: &str) -> Res<()> {
        let at_where = if c.network == Network::Lazarus { String::new() } else { format!("{}/", c.network.key()) };
        let key = setting(pair, &format!("photo/{at_where}{}", c.id));
        if self.base().setting(&key)?.unwrap_or_default() == avatar {
            return Ok(());
        }
        self.base().set_setting(&key, avatar)?;
        if avatar.is_empty() {
            if let Some(f) = self.base().change_avatar(&c, None)? {
                self.medias().delete(&f);
            }
        } else {
            self.ask_file(&c, "");
        }
        Ok(())
    }

    /// Carries out here what the guest asked. Doing the same sending twice has no effect.
    fn do_it(&mut self, l: Network, g: Gesture, blob: Vec<u8>) -> Res<()> {
        let key = |c: &str| ConvId::new(l, c);
        match g {
            Gesture::Send { conv, id, text, date, media } => {
                let c = key(&conv);
                if self.base().message(&c, &id)?.is_some() || self.base().dead(l.key(), &conv, &id)? {
                    return Ok(());
                }
                if l != Network::Lazarus {
                    // Elsewhere than on Lazarus, the identifier changes once the message has left: this line is what
                    // recognises a sending already done.
                    let sql = "INSERT OR IGNORE INTO relayes(reseau,conv,local) VALUES(?1,?2,?3)";
                    if self.base().cx.execute(sql, [l.key(), &conv, &id])? == 0 {
                        return Ok(());
                    }
                }
                let expected = media.is_some();
                let media = media.and_then(|p| {
                    let file = self.medias().put_away(l, &blob).ok()?;
                    let (width, height) = (p.width, p.height);
                    Some(Media { kind: MediaKind::from(p.kind)?, width, height, reference: String::new(), file: Some(file) })
                });
                let m = Message { conv: c, id, author: String::new(), mine: true, text, date, state: State::InProgress, media };
                base::store_message(&self.base().cx, &m, false)?;
                // Its attachment got lost: a visible failure is better than a truncated message.
                if expected && m.media.is_none() {
                    self.base().acknowledge(&m.conv, &m.id, None, State::Failure)?;
                    return self.relayed_receipt(&m.conv, &m.id, None);
                }
                self.order(l, Command::Send { conv, text: m.text, local: m.id, media: m.media });
            }
            Gesture::Withdraw { conv, id } => self.base().withdraw(l, Some(&conv), &id)?,
            Gesture::ReactTo { conv, id, emoji } => self.react_to(&key(&conv), &id, &emoji)?,
            Gesture::Delete { conv, id } => self.order(l, Command::Delete { conv, id }),
            Gesture::Edit { conv, id, text } => self.order(l, Command::Edit { conv, id, text }),
            Gesture::Read { conv } => self.read(&key(&conv))?,
            Gesture::Add { ticket, origin } => {
                let origin = origin.and_then(|(r, c)| Some(ConvId::new(Network::from_key(&r)?, c)));
                self.order(l, Command::AddContact(ticket, origin));
            }
            Gesture::Accept { conv } => self.order(l, Command::AcceptContact { conv }),
            Gesture::BlockOut { conv } => self.order(l, Command::BlockContact { conv }),
            Gesture::Verify { conv, yes } => self.base().verify_contact(&conv, yes)?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
