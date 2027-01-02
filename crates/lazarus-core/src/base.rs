//! Local SQLite database. All writes are idempotent: replaying an event changes nothing.
use crate::medias::Medias;
use crate::model::{ConvId, Conversation, Landmark, Media, MediaKind, Message, Network, Notes, Participant, State};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub type Res<T> = rusqlite::Result<T>;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS conversations(
  reseau TEXT NOT NULL, id TEXT NOT NULL, titre TEXT NOT NULL, groupe INTEGER NOT NULL DEFAULT 0,
  non_lus INTEGER NOT NULL DEFAULT 0, dernier INTEGER NOT NULL DEFAULT 0, apercu TEXT NOT NULL DEFAULT '',
  brouillon TEXT NOT NULL DEFAULT '', PRIMARY KEY(reseau, id)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS messages(
  reseau TEXT NOT NULL, conv TEXT NOT NULL, id TEXT NOT NULL, auteur TEXT NOT NULL, moi INTEGER NOT NULL,
  texte TEXT NOT NULL, date INTEGER NOT NULL, etat INTEGER NOT NULL, PRIMARY KEY(reseau, conv, id)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS messages_date ON messages(reseau, conv, date);
CREATE TABLE IF NOT EXISTS contacts(
  id TEXT PRIMARY KEY, nom TEXT NOT NULL, etat INTEGER NOT NULL, verifie INTEGER NOT NULL DEFAULT 0, securite TEXT NOT NULL DEFAULT '',
  relais TEXT NOT NULL DEFAULT '', boite TEXT NOT NULL DEFAULT '', depot TEXT NOT NULL DEFAULT '', vu INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS reactions(
  reseau TEXT NOT NULL, conv TEXT NOT NULL, message TEXT NOT NULL, auteur TEXT NOT NULL, emoji TEXT NOT NULL,
  nombre INTEGER NOT NULL DEFAULT 1, PRIMARY KEY(reseau, conv, message, auteur, emoji)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS personnes(
  reseau TEXT NOT NULL, conv TEXT NOT NULL, personne INTEGER NOT NULL, PRIMARY KEY(reseau, conv)) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS personnes_oubli AFTER DELETE ON conversations
  BEGIN DELETE FROM personnes WHERE reseau=OLD.reseau AND conv=OLD.id; END;
CREATE TABLE IF NOT EXISTS invitations(
  reseau TEXT NOT NULL, conv TEXT NOT NULL, date INTEGER NOT NULL, PRIMARY KEY(reseau, conv)) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS invitations_oubli AFTER DELETE ON conversations
  BEGIN DELETE FROM invitations WHERE reseau=OLD.reseau AND conv=OLD.id; END;
CREATE TABLE IF NOT EXISTS apercus(
  reseau TEXT NOT NULL, conv TEXT NOT NULL, message TEXT NOT NULL, url TEXT NOT NULL, site TEXT NOT NULL, titre TEXT NOT NULL,
  description TEXT NOT NULL, image TEXT NOT NULL, film TEXT NOT NULL, large INTEGER NOT NULL, haut INTEGER NOT NULL,
  lisible INTEGER NOT NULL, PRIMARY KEY(reseau, conv, message)) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS apercus_oubli AFTER DELETE ON messages
  BEGIN DELETE FROM apercus WHERE reseau=OLD.reseau AND conv=OLD.conv AND message=OLD.id; END;
CREATE TRIGGER IF NOT EXISTS apercus_suivi AFTER UPDATE OF id ON messages
  BEGIN UPDATE OR REPLACE apercus SET message=NEW.id WHERE reseau=OLD.reseau AND conv=OLD.conv AND message=OLD.id; END;
-- Who is behind a name in a group. Empty address: two people have this name there.
CREATE TABLE IF NOT EXISTS membres(
  reseau TEXT NOT NULL, conv TEXT NOT NULL, nom TEXT NOT NULL, adresse TEXT NOT NULL, PRIMARY KEY(reseau, conv, nom)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS participants(
  reseau TEXT NOT NULL, conv TEXT NOT NULL, adresse TEXT NOT NULL, nom TEXT NOT NULL, pseudo TEXT NOT NULL,
  PRIMARY KEY(reseau, conv, adresse)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS participants_adresse ON participants(reseau, adresse);
CREATE TRIGGER IF NOT EXISTS participants_oubli AFTER DELETE ON conversations
  BEGIN DELETE FROM participants WHERE reseau=OLD.reseau AND conv=OLD.id; END;
CREATE TABLE IF NOT EXISTS visages(
  reseau TEXT NOT NULL, adresse TEXT NOT NULL, fichier TEXT NOT NULL DEFAULT '', PRIMARY KEY(reseau, adresse)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS extensions(id TEXT PRIMARY KEY, module BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS reglages(cle TEXT PRIMARY KEY, valeur TEXT NOT NULL) WITHOUT ROWID;
";

/// Columns added after the first version: an existing database gets them when opened.
const ADDITIONS: [(&str, &str, &str); 7] = [
    ("messages", "modifie", "INTEGER NOT NULL DEFAULT 0"),
    ("messages", "m_genre", "INTEGER NOT NULL DEFAULT 0"),
    ("messages", "m_large", "INTEGER NOT NULL DEFAULT 0"),
    ("messages", "m_haut", "INTEGER NOT NULL DEFAULT 0"),
    ("messages", "m_ref", "TEXT NOT NULL DEFAULT ''"),
    ("messages", "m_fichier", "TEXT NOT NULL DEFAULT ''"),
    ("conversations", "avatar", "TEXT NOT NULL DEFAULT ''"),
];

const COLUMNS: &str = "id,auteur,moi,texte,date,etat,m_genre,m_large,m_haut,m_ref,m_fichier";

fn prepare(cx: &Connection) -> Res<()> {
    cx.execute_batch(SCHEMA)?;
    // Write lock: two connections may open at the same time.
    cx.execute_batch("BEGIN IMMEDIATE")?;
    let r = ADDITIONS.iter().try_for_each(|(table, col, def)| {
        let la: i64 = cx.query_row("SELECT count(*) FROM pragma_table_info(?1) WHERE name=?2", [table, col], |r| r.get(0))?;
        if la == 0 { cx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {def}")) } else { Ok(()) }
    });
    let r = r.and_then(|()| crate::sync::prepare(cx));
    cx.execute_batch(if r.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
    r
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContactState {
    /// Stranger who wrote: waiting for my decision.
    Prompt = 0,
    Accepted = 1,
    Blocked = 2,
}

impl ContactState {
    pub fn from(n: i64) -> Self {
        match n {
            1 => Self::Accepted,
            2 => Self::Blocked,
            _ => Self::Prompt,
        }
    }
}

/// Lazarus contact, as the interface sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contact {
    pub name: String,
    pub state: ContactState,
    pub verified: bool,
    /// Safety number (60 digits); empty as long as the contact's key isn't known.
    pub safety: String,
}

/// Member of a conversation, as the profile shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attendee {
    pub who_is: Participant,
    pub photo: Option<String>,
    /// My one-to-one conversation with this person.
    pub conv: Option<String>,
}

pub struct Base {
    pub cx: Connection,
    pub medias: Arc<Medias>,
}

/// Opens a connection set up properly (several connections on the same file are allowed).
pub fn open_connection(p: &Path) -> Res<Connection> {
    crate::folders::private_file(p).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let cx = Connection::open(p)?;
    cx.busy_timeout(Duration::from_secs(5))?;
    cx.pragma_update(None, "journal_mode", "WAL")?;
    // FULL: a confirmed encryption state must not disappear after a power cut.
    cx.pragma_update(None, "synchronous", "FULL")?;
    cx.pragma_update(None, "secure_delete", "ON")?;
    prepare(&cx)?;
    Ok(cx)
}

impl Base {
    pub fn open(p: &Path) -> Res<Self> {
        Ok(Self { cx: open_connection(p)?, medias: Arc::new(Medias::new(p.with_file_name("medias"))) })
    }

    pub fn in_memory() -> Res<Self> {
        let cx = Connection::open_in_memory()?;
        prepare(&cx)?;
        Ok(Self { cx, medias: Arc::new(Medias::temporary()) })
    }

    pub fn conversations(&self) -> Res<Vec<Conversation>> {
        let mut s = self.cx.prepare_cached(
            "SELECT reseau,id,titre,groupe,non_lus,dernier,apercu,avatar FROM conversations ORDER BY dernier DESC, titre",
        )?;
        let l = s.query_map([], |r| {
            let Some(network) = Network::from_key(&r.get::<_, String>(0)?) else { return Ok(None) };
            Ok(Some(Conversation {
                key: ConvId::new(network, r.get::<_, String>(1)?),
                title: r.get(2)?,
                is_group: r.get(3)?,
                unread: r.get(4)?,
                last: r.get(5)?,
                preview: r.get(6)?,
                avatar: Some(r.get::<_, String>(7)?).filter(|a| !a.is_empty()),
            }))
        })?;
        l.filter_map(Res::transpose).collect()
    }

    /// The last `max` messages, from the oldest to the most recent.
    pub fn messages(&self, c: &ConvId, max: u32) -> Res<Vec<Message>> {
        let mut s = self
            .cx
            .prepare_cached(&format!("SELECT {COLUMNS} FROM messages WHERE reseau=?1 AND conv=?2 ORDER BY date DESC, id DESC LIMIT ?3"))?;
        let mut l = s.query_map(params![c.network.key(), c.id, max], |r| read_message(c, r))?.collect::<Res<Vec<_>>>()?;
        l.reverse();
        Ok(l)
    }

    pub fn draft(&self, c: &ConvId) -> Res<String> {
        let r = self
            .cx
            .query_row("SELECT brouillon FROM conversations WHERE reseau=?1 AND id=?2", params![c.network.key(), c.id], |r| r.get(0))
            .optional()?;
        Ok(r.unwrap_or_default())
    }

    pub fn keep_draft(&self, c: &ConvId, t: &str) -> Res<()> {
        let sql = "UPDATE conversations SET brouillon=?3 WHERE reseau=?1 AND id=?2 AND brouillon<>?3";
        if self.cx.execute(sql, params![c.network.key(), c.id, t])? > 0 { self.note_draft(c, t) } else { Ok(()) }
    }

    pub fn mark_read(&self, c: &ConvId) -> Res<()> {
        self.cx.execute("UPDATE conversations SET non_lus=0 WHERE reseau=?1 AND id=?2", params![c.network.key(), c.id]).map(drop)
    }

    /// At start: we don't know whether an interrupted sending left. We say so, without sending it again by ourselves
    /// (duplicate). Lazarus is apart: its connector keeps a durable sending queue. The same goes for a network that
    /// goes through another device.
    pub fn interrupted_sendings(&self) -> Res<usize> {
        self.cx.execute(
            "UPDATE messages SET etat=?1 WHERE etat=?2 AND reseau<>?3
             AND NOT EXISTS(SELECT 1 FROM reglages WHERE cle='synchro:principal:'||reseau AND valeur<>'')",
            params![State::Failure as i64, State::InProgress as i64, Network::Lazarus.key()],
        )
    }

    pub fn message(&self, c: &ConvId, id: &str) -> Res<Option<Message>> {
        let sql = format!("SELECT {COLUMNS} FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3");
        self.cx.query_row(&sql, params![c.network.key(), c.id, id], |r| read_message(c, r)).optional()
    }

    /// Messages kept with only the label of their media, by a version that didn't download it or for lack of a key. A
    /// landmark covers the `page` messages before it; from the most recent to the oldest, `max` at most.
    pub fn lost_medias(&self, c: &ConvId, page: usize, max: usize) -> Res<Vec<Landmark>> {
        let mut s = self.cx.prepare_cached(
            "SELECT id,moi,date,m_genre=0 AND texte NOT LIKE '%à vue unique%' AND texte NOT LIKE '%view once%'
               AND (texte LIKE '[photo]%' OR texte LIKE '[vidéo]%' OR texte LIKE '[autocollant]%'
                    OR texte LIKE '[vocal]%' OR texte LIKE '[audio]%' OR texte LIKE '[video]%'
                    OR texte LIKE '[sticker]%' OR texte LIKE '[voice message]%')
             FROM messages WHERE reseau=?1 AND conv=?2 AND id NOT LIKE 'local:%' ORDER BY date DESC, id DESC",
        )?;
        let l: Vec<(Landmark, bool)> = s
            .query_map(params![c.network.key(), c.id], |r| Ok((Landmark { id: r.get(0)?, mine: r.get(1)?, date: r.get(2)? }, r.get(3)?)))?
            .collect::<Res<_>>()?;
        let (mut landmarks, mut covered) = (vec![], 0);
        for (i, (m, _)) in l.iter().enumerate().filter(|(_, x)| x.1) {
            if i < covered {
                continue;
            }
            if landmarks.len() == max {
                break;
            }
            // Strictly more recent: within the same second, the network might not return the message. Failing that, the
            // message itself: it will wait for the next one, but those before it come back.
            let r = l[..i].iter().rposition(|x| x.0.date > m.date).unwrap_or(i);
            covered = r + 1 + page;
            landmarks.push(l[r].0.clone());
            // Landmark too far (many messages within the same second): don't ask for the same page again.
            covered = covered.max(i + 1);
        }
        Ok(landmarks)
    }

    pub fn delete_message(&self, c: &ConvId, id: &str) -> Res<()> {
        self.cx.execute("DELETE FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3", params![c.network.key(), c.id, id])?;
        refresh(&self.cx, c)
    }

    /// `remote` replaces the local identifier. The network's echo may have come before: only one message is then kept.
    pub fn acknowledge(&self, c: &ConvId, local: &str, remote: Option<&str>, state: State) -> Res<()> {
        let r = c.network.key();
        let tx = &self.cx;
        let id = match remote {
            Some(d) if d != local => {
                let n =
                    tx.execute("UPDATE OR IGNORE messages SET id=?4 WHERE reseau=?1 AND conv=?2 AND id=?3", params![r, c.id, local, d])?;
                if n == 0 {
                    // The file I have just sent saves downloading it again.
                    tx.execute(
                        "UPDATE messages SET m_fichier=(SELECT m_fichier FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3)
                         WHERE reseau=?1 AND conv=?2 AND id=?4 AND m_fichier=''",
                        params![r, c.id, local, d],
                    )?;
                    tx.execute("DELETE FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3", params![r, c.id, local])?;
                }
                tx.execute(
                    "UPDATE OR REPLACE reactions SET message=?4 WHERE reseau=?1 AND conv=?2 AND message=?3",
                    params![r, c.id, local, d],
                )?;
                d
            }
            _ => local,
        };
        // A “Read” received before a late “Sent” must not go back; a failure only overwrites a sending in progress.
        tx.execute(
            "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND moi=1 AND (etat<?4 OR (?4=0 AND etat=1))",
            params![r, c.id, id, state as i64],
        )
        .map(drop)
    }

    /// Message taken back by its author: the line, its reactions and its file.
    pub fn withdraw(&self, network: Network, conv: Option<&str>, id: &str) -> Res<()> {
        let r = network.key();
        // Without a conversation: Telegram numbers its channels and supergroups separately (keys below -1000000000000),
        // whose deletions always say where.
        let sql = "SELECT conv,m_fichier FROM messages WHERE reseau=?1 AND id=?2 AND (conv=?3 OR (?3 IS NULL AND CAST(conv AS INTEGER) > -1000000000000))";
        let l: Vec<(String, String)> =
            self.cx.prepare_cached(sql)?.query_map(params![r, id, conv], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Res<_>>()?;
        for (conv, file) in l {
            self.cx.execute("DELETE FROM reactions WHERE reseau=?1 AND conv=?2 AND message=?3", params![r, conv, id])?;
            self.cx.execute("INSERT OR IGNORE INTO morts VALUES(?1,?2,?3)", params![r, conv, id])?;
            let c = ConvId::new(network, conv);
            self.forget_preview(&c, id)?;
            self.delete_message(&c, id)?;
            self.medias.delete(&file);
        }
        Ok(())
    }

    pub fn edit(&self, c: &ConvId, id: &str, text: &str) -> Res<()> {
        let sql = "UPDATE messages SET texte=?4,modifie=1 WHERE reseau=?1 AND conv=?2 AND id=?3 AND texte<>?4";
        match self.cx.execute(sql, params![c.network.key(), c.id, id, text])? {
            0 => Ok(()),
            _ => refresh(&self.cx, c),
        }
    }

    /// Empty `author`: me. Empty `emoji`: withdraws their reaction.
    pub fn react_to(&self, c: &ConvId, id: &str, author: &str, emoji: &str) -> Res<()> {
        let r = c.network.key();
        self.cx.execute("DELETE FROM reactions WHERE reseau=?1 AND conv=?2 AND message=?3 AND auteur=?4", params![r, c.id, id, author])?;
        if !emoji.is_empty() {
            self.cx.execute("INSERT INTO reactions VALUES(?1,?2,?3,?4,?5,1)", params![r, c.id, id, author, emoji])?;
        }
        Ok(())
    }

    /// Totals given by the network: the other people are counted together, under the author “*”.
    pub fn reactions(&self, c: &ConvId, id: &str, list: &[(String, u32, bool)]) -> Res<()> {
        let r = c.network.key();
        // Read again at each pass: write nothing if nothing has changed.
        let mut wanted_one = vec![];
        for (emoji, n, mine) in list.iter().filter(|l| !l.0.is_empty()) {
            let n = [("", u32::from(*mine)), ("*", n.saturating_sub(u32::from(*mine)))];
            wanted_one.extend(n.into_iter().filter(|x| x.1 > 0).map(|(a, n)| (a.to_string(), emoji.clone(), n)));
        }
        wanted_one.sort();
        if crate::sync::reactions(&self.cx, r, &c.id, id)? == wanted_one {
            return Ok(());
        }
        self.cx.execute("DELETE FROM reactions WHERE reseau=?1 AND conv=?2 AND message=?3", params![r, c.id, id])?;
        for (author, emoji, n) in wanted_one {
            self.cx.execute("INSERT OR REPLACE INTO reactions VALUES(?1,?2,?3,?4,?5,?6)", params![r, c.id, id, author, emoji, n])?;
        }
        Ok(())
    }

    /// Reactions and “edited” mention of the messages of a conversation.
    pub fn notes(&self, c: &ConvId) -> Res<HashMap<String, Notes>> {
        let mut l: HashMap<String, Notes> = HashMap::new();
        let key = params![c.network.key(), c.id];
        let mut s = self.cx.prepare_cached("SELECT id FROM messages WHERE reseau=?1 AND conv=?2 AND modifie=1")?;
        for id in s.query_map(key, |r| r.get::<_, String>(0))? {
            l.entry(id?).or_default().edited = true;
        }
        let mut s = self.cx.prepare_cached(
            "SELECT message,emoji,sum(nombre),max(auteur='') FROM reactions WHERE reseau=?1 AND conv=?2
             GROUP BY message,emoji ORDER BY message,sum(nombre) DESC,emoji",
        )?;
        for x in s.query_map(key, |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))? {
            let (id, r) = x?;
            l.entry(id).or_default().reactions.push(r);
        }
        Ok(l)
    }

    pub fn media_ready(&self, c: &ConvId, id: &str, file: &str) -> Res<()> {
        let key = params![c.network.key(), c.id, id];
        // The video takes the place of its still image.
        let sql = "SELECT m_fichier FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3 AND m_fichier<>''";
        let former: Option<String> = self.cx.query_row(sql, key, |r| r.get(0)).optional()?;
        let sql = "UPDATE messages SET m_fichier=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND m_genre<>0";
        self.cx.execute(sql, params![c.network.key(), c.id, id, file])?;
        if let Some(a) = former.filter(|a| a != file) {
            let sql = "SELECT EXISTS(SELECT 1 FROM messages WHERE m_fichier=?1)";
            if !self.cx.query_row(sql, [&a], |r| r.get::<_, bool>(0))? {
                self.medias.delete(&a);
            }
        }
        Ok(())
    }

    /// Replaces the profile photo; returns the former file, which became useless.
    pub fn change_avatar(&self, c: &ConvId, file: Option<&str>) -> Res<Option<String>> {
        let key = params![c.network.key(), c.id];
        let before: Option<String> =
            self.cx.query_row("SELECT avatar FROM conversations WHERE reseau=?1 AND id=?2", key, |r| r.get(0)).optional()?;
        let f = file.unwrap_or_default();
        self.cx.execute("UPDATE conversations SET avatar=?3 WHERE reseau=?1 AND id=?2", params![c.network.key(), c.id, f])?;
        Ok(before.filter(|a| !a.is_empty() && a != f))
    }

    /// Two people with the same name in a group: we no longer know which one is writing, hence no photo.
    pub fn note_member(&self, c: &ConvId, name: &str, address: &str) -> Res<()> {
        if name.is_empty() || address.is_empty() {
            return Ok(());
        }
        let sql = "INSERT INTO membres VALUES(?1,?2,?3,?4) ON CONFLICT DO UPDATE SET adresse='' WHERE adresse<>excluded.adresse";
        self.cx.prepare_cached(sql)?.execute(params![c.network.key(), c.id, name, address])?;
        let sql = "INSERT OR IGNORE INTO visages(reseau,adresse) VALUES(?1,?2)";
        self.cx.prepare_cached(sql)?.execute([c.network.key(), address]).map(drop)
    }

    /// Name → (address, photo) for the recognised members of a group.
    pub fn members(&self, c: &ConvId) -> Res<HashMap<String, (String, Option<String>)>> {
        // A one-to-one conversation with the same person may already have their photo.
        let sql = "SELECT m.nom, m.adresse, coalesce(nullif(v.fichier,''), c.avatar, '') FROM membres m
            LEFT JOIN visages v ON v.reseau=m.reseau AND v.adresse=m.adresse
            LEFT JOIN conversations c ON c.reseau=m.reseau AND c.id=m.adresse AND c.groupe=0
            WHERE m.reseau=?1 AND m.conv=?2 AND m.adresse<>''";
        let line = |r: &rusqlite::Row| Ok((r.get(0)?, (r.get(1)?, Some(r.get::<_, String>(2)?).filter(|f| !f.is_empty()))));
        self.cx.prepare_cached(sql)?.query_map([c.network.key(), &c.id], line)?.collect()
    }

    /// Replaces the list of members: those who left don't stay in it.
    pub fn note_participants(&self, c: &ConvId, l: &[Participant]) -> Res<()> {
        let r = c.network.key();
        self.cx.execute("DELETE FROM participants WHERE reseau=?1 AND conv=?2", [r, &c.id])?;
        let mut s = self.cx.prepare_cached("INSERT OR IGNORE INTO participants VALUES(?1,?2,?3,?4,?5)")?;
        let mut v = self.cx.prepare_cached("INSERT OR IGNORE INTO visages(reseau,adresse) VALUES(?1,?2)")?;
        for p in l.iter().filter(|p| !p.address.is_empty()) {
            s.execute([r, &c.id, &p.address, &p.name, &p.handle_name])?;
            v.execute([r, &p.address])?;
        }
        Ok(())
    }

    /// In alphabetical order, those whose name is unknown at the end.
    pub fn participants(&self, c: &ConvId) -> Res<Vec<Attendee>> {
        // The address is that of our one-to-one conversation, or else that conversation has the same person as its
        // member.
        let sql = "SELECT p.adresse, p.nom, p.pseudo, coalesce(nullif(v.fichier,''), k.avatar, ''), coalesce(k.id,'') FROM participants p
            LEFT JOIN visages v ON v.reseau=p.reseau AND v.adresse=p.adresse
            LEFT JOIN conversations k ON k.reseau=p.reseau AND k.groupe=0 AND k.id=coalesce(
                (SELECT id FROM conversations WHERE reseau=p.reseau AND id=p.adresse AND groupe=0),
                (SELECT q.conv FROM participants q JOIN conversations d ON d.reseau=q.reseau AND d.id=q.conv AND d.groupe=0
                 WHERE q.reseau=p.reseau AND q.adresse=p.adresse LIMIT 1))
            WHERE p.reseau=?1 AND p.conv=?2";
        let full_shape = |t: String| Some(t).filter(|t| !t.is_empty());
        let line = |r: &Row| {
            let who_is = Participant { address: r.get(0)?, name: r.get(1)?, handle_name: r.get(2)? };
            Ok(Attendee { who_is, photo: full_shape(r.get(3)?), conv: full_shape(r.get(4)?) })
        };
        let mut l: Vec<Attendee> = self.cx.prepare_cached(sql)?.query_map([c.network.key(), &c.id], line)?.collect::<Res<_>>()?;
        l.sort_by_cached_key(|p| (p.who_is.name.is_empty(), crate::persons::simple(&p.who_is.name), p.who_is.handle_name.clone()));
        Ok(l)
    }

    /// Photo of a conversation or a person. Erases the files that are no longer used.
    pub fn change_photo(&self, c: &ConvId, file: Option<&str>) -> Res<()> {
        let f = file.unwrap_or_default();
        let key = [c.network.key(), &c.id];
        let sql =
            "SELECT avatar FROM conversations WHERE reseau=?1 AND id=?2 UNION SELECT fichier FROM visages WHERE reseau=?1 AND adresse=?2";
        let formers: Vec<String> = self.cx.prepare_cached(sql)?.query_map(key, |r| r.get(0))?.collect::<Res<_>>()?;
        self.change_avatar(c, file)?;
        self.cx.execute("UPDATE visages SET fichier=?3 WHERE reseau=?1 AND adresse=?2", [key[0], key[1], f])?;
        // Neither a conversation nor a person at this address: the new file is of no use either.
        let useless = if formers.is_empty() { file.map(str::to_string) } else { None };
        formers.into_iter().filter(|a| !a.is_empty() && a != f).chain(useless).for_each(|a| self.medias.delete(&a));
        Ok(())
    }

    pub fn name_it(&self, c: &ConvId, name: &str) -> Res<()> {
        self.cx.execute("UPDATE conversations SET titre=?3 WHERE reseau=?1 AND id=?2", params![c.network.key(), c.id, name]).map(drop)
    }

    pub fn read_up_to(&self, c: &ConvId, id: i64) -> Res<()> {
        self.cx
            .execute(
                "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND moi=1 AND etat=?5 AND id NOT LIKE 'local:%' AND CAST(id AS INTEGER)<=?3",
                params![c.network.key(), c.id, id, State::ReadIt as i64, State::Sent as i64],
            )
            .map(drop)
    }

    pub fn contact(&self, id: &str) -> Res<Option<Contact>> {
        self.cx
            .query_row("SELECT nom,etat,verifie,securite FROM contacts WHERE id=?1", [id], |r| {
                Ok(Contact { name: r.get(0)?, state: ContactState::from(r.get(1)?), verified: r.get(2)?, safety: r.get(3)? })
            })
            .optional()
    }

    pub fn verify_contact(&self, id: &str, yes: bool) -> Res<()> {
        self.cx.execute("UPDATE contacts SET verifie=?2 WHERE id=?1 AND securite<>''", params![id, yes]).map(drop)
    }

    pub fn forget_network(&self, r: Network) -> Res<()> {
        // SAVEPOINT and not BEGIN: also called in the middle of a batch of events.
        self.cx.execute_batch("SAVEPOINT oubli")?;
        for sql in [
            "DELETE FROM reactions WHERE reseau=?1",
            "DELETE FROM messages WHERE reseau=?1",
            "DELETE FROM conversations WHERE reseau=?1",
            "DELETE FROM morts WHERE reseau=?1",
            "DELETE FROM membres WHERE reseau=?1",
            "DELETE FROM participants WHERE reseau=?1",
            "DELETE FROM visages WHERE reseau=?1",
            "DELETE FROM relayes WHERE reseau=?1",
            "DELETE FROM journal WHERE reseau=?1",
            "DELETE FROM partages WHERE cle LIKE 'brouillon/'||?1||'/%'",
        ] {
            self.cx.execute(sql, [r.key()])?;
        }
        if r == Network::Lazarus {
            self.cx.execute("DELETE FROM contacts", [])?;
        }
        self.medias.forget(r);
        self.cx.execute_batch("RELEASE oubli")
    }

    pub fn setting(&self, key: &str) -> Res<Option<String>> {
        self.cx.query_row("SELECT valeur FROM reglages WHERE cle=?1", [key], |r| r.get(0)).optional()
    }

    /// Installed WebAssembly modules, in order of name.
    pub fn extensions(&self) -> Res<Vec<(String, Vec<u8>)>> {
        self.cx.prepare("SELECT id,module FROM extensions ORDER BY id")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }

    pub fn put_away_extension(&self, id: &str, module: &[u8]) -> Res<()> {
        self.cx.execute("INSERT INTO extensions VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET module=?2", params![id, module]).map(drop)
    }

    pub fn remove_extension(&self, id: &str) -> Res<()> {
        self.cx.execute("DELETE FROM extensions WHERE id=?1", [id]).map(drop)
    }

    pub fn set_setting(&self, key: &str, v: &str) -> Res<()> {
        self.cx.execute("INSERT INTO reglages VALUES(?1,?2) ON CONFLICT(cle) DO UPDATE SET valeur=?2", [key, v]).map(drop)
    }
}

fn read_message(c: &ConvId, r: &Row<'_>) -> Res<Message> {
    Ok(Message {
        conv: c.clone(),
        id: r.get(0)?,
        author: r.get(1)?,
        mine: r.get(2)?,
        text: r.get(3)?,
        date: r.get(4)?,
        state: State::from(r.get(5)?),
        media: match MediaKind::from(r.get(6)?) {
            Some(kind) => Some(Media {
                kind,
                width: r.get(7)?,
                height: r.get(8)?,
                reference: r.get(9)?,
                file: Some(r.get::<_, String>(10)?).filter(|f| !f.is_empty()),
            }),
            None => None,
        },
    })
}

/// Creates or updates a conversation. Empty title = the former one is kept. The preview given only serves if it is more
/// recent than the messages already known.
pub fn store_conversation(cx: &Connection, c: &Conversation, unread: Option<u32>) -> Res<()> {
    let title = if c.title.is_empty() { &temporary_title(&c.key) } else { &c.title };
    cx.execute(
        "INSERT INTO conversations(reseau,id,titre,groupe,non_lus,dernier,apercu) VALUES(?1,?2,?3,?4,ifnull(?5,0),?6,?7)
         ON CONFLICT(reseau,id) DO UPDATE SET
           titre=CASE WHEN ?8 THEN titre ELSE ?3 END, groupe=?4, non_lus=ifnull(?5,non_lus),
           apercu=CASE WHEN ?6>dernier THEN ?7 ELSE apercu END, dernier=max(dernier,?6)",
        params![c.key.network.key(), c.key.id, title, c.is_group, unread, c.last, c.preview, c.title.is_empty()],
    )
    .map(drop)
}

/// Stores a message; returns `true` if it was unknown. `count_up`: increases the unread counter if so. Takes a
/// `Connection`: the encryption module calls it in its own transaction.
pub fn store_message(cx: &Connection, m: &Message, count_up: bool) -> Res<bool> {
    let r = m.conv.network.key();
    let k = m.media.as_ref();
    let (kind, wide, top) = k.map_or((0, 0, 0), |k| (k.kind as i64, k.width, k.height));
    let (reference, file) = k.map_or(("", ""), |k| (k.reference.as_str(), k.file.as_deref().unwrap_or_default()));
    let is_new = cx.execute(
        "INSERT OR IGNORE INTO messages(reseau,conv,id,auteur,moi,texte,date,etat,m_genre,m_large,m_haut,m_ref,m_fichier)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![r, m.conv.id, m.id, m.author, m.mine, m.text, m.date, m.state as i64, kind, wide, top, reference, file],
    )? > 0;
    // Message already known: we refresh what it takes to download its media, an address ends up expiring.
    if !is_new && k.is_some() {
        cx.execute(
            "UPDATE messages SET texte=?4,m_genre=?5,m_large=?6,m_haut=?7,m_ref=?8
             WHERE reseau=?1 AND conv=?2 AND id=?3 AND m_fichier='' AND ?8<>''",
            params![r, m.conv.id, m.id, m.text, kind, wide, top, reference],
        )?;
        // The other images of this message now come too: the former mention no longer has any point.
        cx.execute(
            "UPDATE messages SET texte=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND texte LIKE '[+ % à voir sur Instagram]' AND ?5<>''",
            params![r, m.conv.id, m.id, m.text, reference],
        )?;
        // Its image is already there, but it was a video: what it takes to load it.
        if k.is_some_and(|k| k.kind == MediaKind::Video) {
            cx.execute(
                "UPDATE messages SET m_genre=?4,m_ref=?5 WHERE reseau=?1 AND conv=?2 AND id=?3 AND m_fichier<>'' AND m_genre<>0 AND ?5<>''",
                params![r, m.conv.id, m.id, kind, reference],
            )?;
        }
    }
    if is_new {
        cx.execute(
            "INSERT OR IGNORE INTO conversations(reseau,id,titre) VALUES(?1,?2,?3)",
            params![r, m.conv.id, temporary_title(&m.conv)],
        )?;
        // For lack of anything better, a one-to-one conversation takes the name the other person gives themselves.
        if !m.mine && !m.author.is_empty() {
            cx.execute(
                "UPDATE conversations SET titre=?3 WHERE reseau=?1 AND id=?2 AND groupe=0 AND titre=?4",
                params![r, m.conv.id, m.author, temporary_title(&m.conv)],
            )?;
        }
        cx.execute(
            "UPDATE conversations SET apercu=CASE WHEN ?3>=dernier THEN ?4 ELSE apercu END, dernier=max(dernier,?3), non_lus=non_lus+?5
             WHERE reseau=?1 AND id=?2",
            params![r, m.conv.id, m.date, message_preview(&m.text, k.map(|k| k.kind)), u32::from(count_up && !m.mine)],
        )?;
    }
    Ok(is_new)
}

/// Title of a conversation whose name is unknown: the number for WhatsApp, otherwise the identifier.
fn temporary_title(c: &ConvId) -> String {
    match c.id.strip_suffix("@s.whatsapp.net") {
        Some(n) if c.network == Network::WhatsApp => format!("+{n}"),
        _ => c.id.clone(),
    }
}

fn refresh(cx: &Connection, c: &ConvId) -> Res<()> {
    let sql = "SELECT texte,date,m_genre FROM messages WHERE reseau=?1 AND conv=?2 ORDER BY date DESC, id DESC LIMIT 1";
    let d: Option<(String, i64, i64)> =
        cx.query_row(sql, params![c.network.key(), c.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let (t, d, g) = d.unwrap_or_default();
    cx.execute(
        "UPDATE conversations SET apercu=?3, dernier=?4 WHERE reseau=?1 AND id=?2",
        params![c.network.key(), c.id, message_preview(&t, MediaKind::from(g)), d],
    )
    .map(drop)
}

pub fn preview(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect()
}

/// “Photo”, or “Photo: caption”.
fn message_preview(t: &str, g: Option<MediaKind>) -> String {
    match (g, preview(t)) {
        (None, t) => t,
        (Some(g), t) if t.is_empty() => g.name().into(),
        // The name of a piece of music: it isn't a voice message.
        (Some(MediaKind::Audio), t) => t,
        (Some(g), t) => format!("{}: {t}", g.name()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photos_of_group_members() {
        let b = Base::in_memory().unwrap();
        let r = Network::Instagram;
        let (g, alix) = (ConvId::new(r, "g"), ConvId::new(r, "u/1"));
        let image = || b.medias.put_away(r, b"image").unwrap();
        let photo = |name: &str| b.members(&g).unwrap().remove(name);
        for _ in 0..2 {
            b.note_member(&g, "Alix", "u/1").unwrap();
        }
        assert_eq!(photo("Alix"), Some(("u/1".into(), None)));
        let (f1, f2) = (image(), image());
        b.change_photo(&alix, Some(&f1)).unwrap();
        assert_eq!(photo("Alix").unwrap().1.as_ref(), Some(&f1));
        b.change_photo(&alix, Some(&f2)).unwrap();
        assert!(b.medias.read(&f1).is_err() && b.medias.read(&f2).is_ok(), "the former one is erased");
        // Nobody at this address: nothing stays on the disk.
        let f3 = image();
        b.change_photo(&ConvId::new(r, "u/9"), Some(&f3)).unwrap();
        assert!(b.medias.read(&f3).is_err());
        // A namesake: we don't show one's photo for the other.
        b.note_member(&g, "Alix", "u/2").unwrap();
        b.note_member(&g, "Alix", "u/1").unwrap();
        assert_eq!(photo("Alix"), None);
        b.forget_network(r).unwrap();
        assert!(b.members(&g).unwrap().is_empty());
    }

    #[test]
    fn participants_of_a_group() {
        let b = Base::in_memory().unwrap();
        let r = Network::Instagram;
        let conv = |id: &str, is_group| {
            let sql = "INSERT INTO conversations(reseau,id,titre,groupe) VALUES('instagram',?1,'x',?2)";
            b.cx.execute(sql, params![id, is_group]).unwrap();
            ConvId::new(r, id)
        };
        let (g, alone) = (conv("g", true), conv("7", false));
        let p = |address: &str, name: &str| Participant { address: address.into(), name: name.into(), handle_name: format!("@{address}") };
        b.note_participants(&g, &[p("u/3", ""), p("u/2", "zoé"), p("u/1", "Élise"), p("u/4", "Parti")]).unwrap();
        b.note_participants(&g, &[p("u/3", ""), p("u/2", "zoé"), p("u/1", "Élise")]).unwrap();
        b.note_participants(&alone, &[p("u/2", "zoé")]).unwrap();
        let seen_ones = |c| b.participants(c).unwrap().into_iter().map(|x| (x.who_is.name, x.conv)).collect::<Vec<_>>();
        assert_eq!(seen_ones(&g), [("Élise".into(), None), ("zoé".into(), Some("7".into())), (String::new(), None)]);
        let f = b.medias.put_away(r, b"image").unwrap();
        b.change_photo(&ConvId::new(r, "u/1"), Some(&f)).unwrap();
        assert_eq!(b.participants(&g).unwrap()[0].photo, Some(f));
        b.cx.execute("DELETE FROM conversations WHERE id='g'", []).unwrap();
        assert!(b.participants(&g).unwrap().is_empty());
    }
}
