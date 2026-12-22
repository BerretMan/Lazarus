//! Base locale SQLite. Toutes les écritures sont idempotentes : rejouer un événement ne change rien.
use crate::modele::{Conversation, Etat, IdConv, Message, Reseau};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::path::Path;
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
CREATE TABLE IF NOT EXISTS reglages(cle TEXT PRIMARY KEY, valeur TEXT NOT NULL) WITHOUT ROWID;
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EtatContact {
    /// Inconnu qui a écrit : en attente de ma décision.
    Demande = 0,
    Accepte = 1,
    Bloque = 2,
}

impl EtatContact {
    pub fn depuis(n: i64) -> Self {
        match n {
            1 => Self::Accepte,
            2 => Self::Bloque,
            _ => Self::Demande,
        }
    }
}

/// Contact Lazarus, tel que l'interface le voit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contact {
    pub nom: String,
    pub etat: EtatContact,
    pub verifie: bool,
    /// Numéro de sécurité (60 chiffres) ; vide tant que la clé du contact n'est pas connue.
    pub securite: String,
}

pub struct Base {
    pub cx: Connection,
}

/// Ouvre une connexion réglée comme il faut (plusieurs connexions sur le même fichier sont permises).
pub fn ouvrir_connexion(p: &Path) -> Res<Connection> {
    crate::dossiers::fichier_prive(p).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let cx = Connection::open(p)?;
    cx.busy_timeout(Duration::from_secs(5))?;
    cx.pragma_update(None, "journal_mode", "WAL")?;
    // FULL : un état de chiffrement confirmé ne doit pas disparaître après une coupure de courant.
    cx.pragma_update(None, "synchronous", "FULL")?;
    cx.pragma_update(None, "secure_delete", "ON")?;
    cx.execute_batch(SCHEMA)?;
    Ok(cx)
}

impl Base {
    pub fn ouvrir(p: &Path) -> Res<Self> {
        Ok(Self { cx: ouvrir_connexion(p)? })
    }

    pub fn memoire() -> Res<Self> {
        let cx = Connection::open_in_memory()?;
        cx.execute_batch(SCHEMA)?;
        Ok(Self { cx })
    }

    pub fn conversations(&self) -> Res<Vec<Conversation>> {
        let mut s = self
            .cx
            .prepare_cached("SELECT reseau,id,titre,groupe,non_lus,dernier,apercu FROM conversations ORDER BY dernier DESC, titre")?;
        let l = s.query_map([], |r| {
            let Some(reseau) = Reseau::depuis_cle(&r.get::<_, String>(0)?) else { return Ok(None) };
            Ok(Some(Conversation {
                cle: IdConv::new(reseau, r.get::<_, String>(1)?),
                titre: r.get(2)?,
                groupe: r.get(3)?,
                non_lus: r.get(4)?,
                dernier: r.get(5)?,
                apercu: r.get(6)?,
            }))
        })?;
        l.filter_map(Res::transpose).collect()
    }

    /// Les `max` derniers messages, du plus ancien au plus récent.
    pub fn messages(&self, c: &IdConv, max: u32) -> Res<Vec<Message>> {
        let mut s = self.cx.prepare_cached(
            "SELECT id,auteur,moi,texte,date,etat FROM messages WHERE reseau=?1 AND conv=?2 ORDER BY date DESC, id DESC LIMIT ?3",
        )?;
        let mut l = s.query_map(params![c.reseau.cle(), c.id, max], |r| lire_message(c, r))?.collect::<Res<Vec<_>>>()?;
        l.reverse();
        Ok(l)
    }

    pub fn brouillon(&self, c: &IdConv) -> Res<String> {
        let r = self
            .cx
            .query_row("SELECT brouillon FROM conversations WHERE reseau=?1 AND id=?2", params![c.reseau.cle(), c.id], |r| r.get(0))
            .optional()?;
        Ok(r.unwrap_or_default())
    }

    pub fn garder_brouillon(&self, c: &IdConv, t: &str) -> Res<()> {
        self.cx.execute("UPDATE conversations SET brouillon=?3 WHERE reseau=?1 AND id=?2", params![c.reseau.cle(), c.id, t]).map(drop)
    }

    pub fn marquer_lu(&self, c: &IdConv) -> Res<()> {
        self.cx.execute("UPDATE conversations SET non_lus=0 WHERE reseau=?1 AND id=?2", params![c.reseau.cle(), c.id]).map(drop)
    }

    /// Au démarrage : on ignore si un envoi interrompu est parti. On le dit, sans le renvoyer tout seul (doublon).
    /// Lazarus est à part : son connecteur garde une file d'envoi durable.
    pub fn envois_interrompus(&self) -> Res<usize> {
        self.cx.execute(
            "UPDATE messages SET etat=?1 WHERE etat=?2 AND reseau<>?3",
            params![Etat::Echec as i64, Etat::EnCours as i64, Reseau::Lazarus.cle()],
        )
    }

    pub fn message(&self, c: &IdConv, id: &str) -> Res<Option<Message>> {
        let sql = "SELECT id,auteur,moi,texte,date,etat FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3";
        self.cx.query_row(sql, params![c.reseau.cle(), c.id, id], |r| lire_message(c, r)).optional()
    }

    pub fn supprimer_message(&self, c: &IdConv, id: &str) -> Res<()> {
        self.cx.execute("DELETE FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3", params![c.reseau.cle(), c.id, id])?;
        rafraichir(&self.cx, c)
    }

    /// `distant` remplace l'identifiant local. L'écho du réseau a pu arriver avant : on ne garde alors qu'un message.
    pub fn accuser(&self, c: &IdConv, local: &str, distant: Option<&str>, etat: Etat) -> Res<()> {
        let r = c.reseau.cle();
        let tx = &self.cx;
        let id = match distant {
            Some(d) if d != local => {
                let n =
                    tx.execute("UPDATE OR IGNORE messages SET id=?4 WHERE reseau=?1 AND conv=?2 AND id=?3", params![r, c.id, local, d])?;
                if n == 0 {
                    tx.execute("DELETE FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3", params![r, c.id, local])?;
                }
                d
            }
            _ => local,
        };
        // Un « Lu » reçu avant un « Envoyé » en retard ne doit pas reculer ; un échec n'écrase qu'un envoi en cours.
        tx.execute(
            "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND moi=1 AND (etat<?4 OR (?4=0 AND etat=1))",
            params![r, c.id, id, etat as i64],
        )
        .map(drop)
    }

    pub fn nommer(&self, c: &IdConv, nom: &str) -> Res<()> {
        self.cx.execute("UPDATE conversations SET titre=?3 WHERE reseau=?1 AND id=?2", params![c.reseau.cle(), c.id, nom]).map(drop)
    }

    pub fn lus_jusqua(&self, c: &IdConv, id: i64) -> Res<()> {
        self.cx
            .execute(
                "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND moi=1 AND etat=?5 AND id NOT LIKE 'local:%' AND CAST(id AS INTEGER)<=?3",
                params![c.reseau.cle(), c.id, id, Etat::Lu as i64, Etat::Envoye as i64],
            )
            .map(drop)
    }

    pub fn contact(&self, id: &str) -> Res<Option<Contact>> {
        self.cx
            .query_row("SELECT nom,etat,verifie,securite FROM contacts WHERE id=?1", [id], |r| {
                Ok(Contact { nom: r.get(0)?, etat: EtatContact::depuis(r.get(1)?), verifie: r.get(2)?, securite: r.get(3)? })
            })
            .optional()
    }

    pub fn verifier_contact(&self, id: &str, oui: bool) -> Res<()> {
        self.cx.execute("UPDATE contacts SET verifie=?2 WHERE id=?1 AND securite<>''", params![id, oui]).map(drop)
    }

    pub fn oublier_reseau(&self, r: Reseau) -> Res<()> {
        // SAVEPOINT et non BEGIN : appelée aussi au milieu du lot d'événements.
        self.cx.execute_batch("SAVEPOINT oubli")?;
        for sql in ["DELETE FROM messages WHERE reseau=?1", "DELETE FROM conversations WHERE reseau=?1"] {
            self.cx.execute(sql, [r.cle()])?;
        }
        if r == Reseau::Lazarus {
            self.cx.execute("DELETE FROM contacts", [])?;
        }
        self.cx.execute_batch("RELEASE oubli")
    }

    pub fn reglage(&self, cle: &str) -> Res<Option<String>> {
        self.cx.query_row("SELECT valeur FROM reglages WHERE cle=?1", [cle], |r| r.get(0)).optional()
    }

    pub fn regler(&self, cle: &str, v: &str) -> Res<()> {
        self.cx.execute("INSERT INTO reglages VALUES(?1,?2) ON CONFLICT(cle) DO UPDATE SET valeur=?2", [cle, v]).map(drop)
    }
}

fn lire_message(c: &IdConv, r: &Row<'_>) -> Res<Message> {
    Ok(Message {
        conv: c.clone(),
        id: r.get(0)?,
        auteur: r.get(1)?,
        moi: r.get(2)?,
        texte: r.get(3)?,
        date: r.get(4)?,
        etat: Etat::depuis(r.get(5)?),
    })
}

/// Crée ou met à jour une conversation. Titre vide = on garde l'ancien. L'aperçu fourni ne sert que
/// s'il est plus récent que les messages déjà connus.
pub fn enregistrer_conversation(cx: &Connection, c: &Conversation, non_lus: Option<u32>) -> Res<()> {
    let titre = if c.titre.is_empty() { &titre_provisoire(&c.cle) } else { &c.titre };
    cx.execute(
        "INSERT INTO conversations(reseau,id,titre,groupe,non_lus,dernier,apercu) VALUES(?1,?2,?3,?4,ifnull(?5,0),?6,?7)
         ON CONFLICT(reseau,id) DO UPDATE SET
           titre=CASE WHEN ?8 THEN titre ELSE ?3 END, groupe=?4, non_lus=ifnull(?5,non_lus),
           apercu=CASE WHEN ?6>dernier THEN ?7 ELSE apercu END, dernier=max(dernier,?6)",
        params![c.cle.reseau.cle(), c.cle.id, titre, c.groupe, non_lus, c.dernier, c.apercu, c.titre.is_empty()],
    )
    .map(drop)
}

/// Enregistre un message ; renvoie `true` s'il était inconnu. `compter` : augmente les non-lus si c'est le cas.
/// Prend une `Connection` : le module de chiffrement l'appelle dans sa propre transaction.
pub fn enregistrer_message(cx: &Connection, m: &Message, compter: bool) -> Res<bool> {
    let r = m.conv.reseau.cle();
    let nouveau = cx.execute(
        "INSERT OR IGNORE INTO messages(reseau,conv,id,auteur,moi,texte,date,etat) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![r, m.conv.id, m.id, m.auteur, m.moi, m.texte, m.date, m.etat as i64],
    )? > 0;
    if nouveau {
        cx.execute(
            "INSERT OR IGNORE INTO conversations(reseau,id,titre) VALUES(?1,?2,?3)",
            params![r, m.conv.id, titre_provisoire(&m.conv)],
        )?;
        // Faute de mieux, une conversation à deux prend le nom que l'autre se donne.
        if !m.moi && !m.auteur.is_empty() {
            cx.execute(
                "UPDATE conversations SET titre=?3 WHERE reseau=?1 AND id=?2 AND groupe=0 AND titre=?4",
                params![r, m.conv.id, m.auteur, titre_provisoire(&m.conv)],
            )?;
        }
        cx.execute(
            "UPDATE conversations SET apercu=CASE WHEN ?3>=dernier THEN ?4 ELSE apercu END, dernier=max(dernier,?3), non_lus=non_lus+?5
             WHERE reseau=?1 AND id=?2",
            params![r, m.conv.id, m.date, apercu(&m.texte), u32::from(compter && !m.moi)],
        )?;
    }
    Ok(nouveau)
}

/// Titre d'une conversation dont on ignore le nom : le numéro pour WhatsApp, sinon l'identifiant.
fn titre_provisoire(c: &IdConv) -> String {
    match c.id.strip_suffix("@s.whatsapp.net") {
        Some(n) if c.reseau == Reseau::WhatsApp => format!("+{n}"),
        _ => c.id.clone(),
    }
}

fn rafraichir(cx: &Connection, c: &IdConv) -> Res<()> {
    let sql = "SELECT texte,date FROM messages WHERE reseau=?1 AND conv=?2 ORDER BY date DESC, id DESC LIMIT 1";
    let d: Option<(String, i64)> = cx.query_row(sql, params![c.reseau.cle(), c.id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let (t, d) = d.unwrap_or_default();
    cx.execute("UPDATE conversations SET apercu=?3, dernier=?4 WHERE reseau=?1 AND id=?2", params![c.reseau.cle(), c.id, apercu(&t), d])
        .map(drop)
}

pub fn apercu(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect()
}
