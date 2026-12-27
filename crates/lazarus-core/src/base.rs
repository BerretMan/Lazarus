//! Base locale SQLite. Toutes les écritures sont idempotentes : rejouer un événement ne change rien.
use crate::medias::Medias;
use crate::modele::{Conversation, Etat, Genre, IdConv, Media, Message, Notes, Participant, Repere, Reseau};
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
-- Qui se cache derrière un nom dans un groupe. Adresse vide : deux personnes y portent ce nom.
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

/// Colonnes ajoutées après la première version : une base existante les reçoit à l'ouverture.
const AJOUTS: [(&str, &str, &str); 7] = [
    ("messages", "modifie", "INTEGER NOT NULL DEFAULT 0"),
    ("messages", "m_genre", "INTEGER NOT NULL DEFAULT 0"),
    ("messages", "m_large", "INTEGER NOT NULL DEFAULT 0"),
    ("messages", "m_haut", "INTEGER NOT NULL DEFAULT 0"),
    ("messages", "m_ref", "TEXT NOT NULL DEFAULT ''"),
    ("messages", "m_fichier", "TEXT NOT NULL DEFAULT ''"),
    ("conversations", "avatar", "TEXT NOT NULL DEFAULT ''"),
];

const COLONNES: &str = "id,auteur,moi,texte,date,etat,m_genre,m_large,m_haut,m_ref,m_fichier";

fn preparer(cx: &Connection) -> Res<()> {
    cx.execute_batch(SCHEMA)?;
    // Verrou d'écriture : deux connexions peuvent s'ouvrir en même temps.
    cx.execute_batch("BEGIN IMMEDIATE")?;
    let r = AJOUTS.iter().try_for_each(|(table, col, def)| {
        let la: i64 = cx.query_row("SELECT count(*) FROM pragma_table_info(?1) WHERE name=?2", [table, col], |r| r.get(0))?;
        if la == 0 { cx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {def}")) } else { Ok(()) }
    });
    let r = r.and_then(|()| crate::synchro::preparer(cx));
    cx.execute_batch(if r.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
    r
}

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

/// Participant d'une conversation, tel que la fiche le montre.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Present {
    pub qui: Participant,
    pub photo: Option<String>,
    /// Ma conversation à deux avec cette personne.
    pub conv: Option<String>,
}

pub struct Base {
    pub cx: Connection,
    pub medias: Arc<Medias>,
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
    preparer(&cx)?;
    Ok(cx)
}

impl Base {
    pub fn ouvrir(p: &Path) -> Res<Self> {
        Ok(Self { cx: ouvrir_connexion(p)?, medias: Arc::new(Medias::new(p.with_file_name("medias"))) })
    }

    pub fn memoire() -> Res<Self> {
        let cx = Connection::open_in_memory()?;
        preparer(&cx)?;
        Ok(Self { cx, medias: Arc::new(Medias::provisoire()) })
    }

    pub fn conversations(&self) -> Res<Vec<Conversation>> {
        let mut s = self.cx.prepare_cached(
            "SELECT reseau,id,titre,groupe,non_lus,dernier,apercu,avatar FROM conversations ORDER BY dernier DESC, titre",
        )?;
        let l = s.query_map([], |r| {
            let Some(reseau) = Reseau::depuis_cle(&r.get::<_, String>(0)?) else { return Ok(None) };
            Ok(Some(Conversation {
                cle: IdConv::new(reseau, r.get::<_, String>(1)?),
                titre: r.get(2)?,
                groupe: r.get(3)?,
                non_lus: r.get(4)?,
                dernier: r.get(5)?,
                apercu: r.get(6)?,
                avatar: Some(r.get::<_, String>(7)?).filter(|a| !a.is_empty()),
            }))
        })?;
        l.filter_map(Res::transpose).collect()
    }

    /// Les `max` derniers messages, du plus ancien au plus récent.
    pub fn messages(&self, c: &IdConv, max: u32) -> Res<Vec<Message>> {
        let mut s = self
            .cx
            .prepare_cached(&format!("SELECT {COLONNES} FROM messages WHERE reseau=?1 AND conv=?2 ORDER BY date DESC, id DESC LIMIT ?3"))?;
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
        let sql = "UPDATE conversations SET brouillon=?3 WHERE reseau=?1 AND id=?2 AND brouillon<>?3";
        if self.cx.execute(sql, params![c.reseau.cle(), c.id, t])? > 0 { self.noter_brouillon(c, t) } else { Ok(()) }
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
        let sql = format!("SELECT {COLONNES} FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3");
        self.cx.query_row(&sql, params![c.reseau.cle(), c.id, id], |r| lire_message(c, r)).optional()
    }

    /// Messages gardés avec la seule étiquette de leur média, par une version qui ne le téléchargeait pas ou faute de clé.
    /// Un repère couvre les `page` messages qui le précèdent ; du plus récent au plus ancien, `max` au plus.
    pub fn medias_perdus(&self, c: &IdConv, page: usize, max: usize) -> Res<Vec<Repere>> {
        let mut s = self.cx.prepare_cached(
            "SELECT id,moi,date,m_genre=0 AND texte NOT LIKE '%à vue unique%'
               AND (texte LIKE '[photo]%' OR texte LIKE '[vidéo]%' OR texte LIKE '[autocollant]%'
                    OR texte LIKE '[vocal]%' OR texte LIKE '[audio]%')
             FROM messages WHERE reseau=?1 AND conv=?2 AND id NOT LIKE 'local:%' ORDER BY date DESC, id DESC",
        )?;
        let l: Vec<(Repere, bool)> = s
            .query_map(params![c.reseau.cle(), c.id], |r| Ok((Repere { id: r.get(0)?, moi: r.get(1)?, date: r.get(2)? }, r.get(3)?)))?
            .collect::<Res<_>>()?;
        let (mut reperes, mut couvert) = (vec![], 0);
        for (i, (m, _)) in l.iter().enumerate().filter(|(_, x)| x.1) {
            if i < couvert {
                continue;
            }
            if reperes.len() == max {
                break;
            }
            // Strictement plus récent : dans la même seconde, le réseau pourrait ne pas rendre le message. À défaut, le
            // message lui-même : il attendra le suivant, mais ceux d'avant reviennent.
            let r = l[..i].iter().rposition(|x| x.0.date > m.date).unwrap_or(i);
            couvert = r + 1 + page;
            reperes.push(l[r].0.clone());
            // Repère trop loin (beaucoup de messages dans la même seconde) : ne pas redemander la même page.
            couvert = couvert.max(i + 1);
        }
        Ok(reperes)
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
                    // Le fichier que je viens d'envoyer évite de le retélécharger.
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
        // Un « Lu » reçu avant un « Envoyé » en retard ne doit pas reculer ; un échec n'écrase qu'un envoi en cours.
        tx.execute(
            "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND moi=1 AND (etat<?4 OR (?4=0 AND etat=1))",
            params![r, c.id, id, etat as i64],
        )
        .map(drop)
    }

    /// Message retiré par son auteur : la ligne, ses réactions et son fichier.
    pub fn retirer(&self, reseau: Reseau, conv: Option<&str>, id: &str) -> Res<()> {
        let r = reseau.cle();
        // Sans conversation : Telegram numérote à part ses canaux et supergroupes (clés sous -1000000000000), dont
        // les suppressions, elles, disent toujours où.
        let sql = "SELECT conv,m_fichier FROM messages WHERE reseau=?1 AND id=?2 AND (conv=?3 OR (?3 IS NULL AND CAST(conv AS INTEGER) > -1000000000000))";
        let l: Vec<(String, String)> =
            self.cx.prepare_cached(sql)?.query_map(params![r, id, conv], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Res<_>>()?;
        for (conv, fichier) in l {
            self.cx.execute("DELETE FROM reactions WHERE reseau=?1 AND conv=?2 AND message=?3", params![r, conv, id])?;
            self.cx.execute("INSERT OR IGNORE INTO morts VALUES(?1,?2,?3)", params![r, conv, id])?;
            let c = IdConv::new(reseau, conv);
            self.oublier_apercu(&c, id)?;
            self.supprimer_message(&c, id)?;
            self.medias.supprimer(&fichier);
        }
        Ok(())
    }

    pub fn modifier(&self, c: &IdConv, id: &str, texte: &str) -> Res<()> {
        let sql = "UPDATE messages SET texte=?4,modifie=1 WHERE reseau=?1 AND conv=?2 AND id=?3 AND texte<>?4";
        match self.cx.execute(sql, params![c.reseau.cle(), c.id, id, texte])? {
            0 => Ok(()),
            _ => rafraichir(&self.cx, c),
        }
    }

    /// `auteur` vide : moi. `emoji` vide : retire sa réaction.
    pub fn reagir(&self, c: &IdConv, id: &str, auteur: &str, emoji: &str) -> Res<()> {
        let r = c.reseau.cle();
        self.cx.execute("DELETE FROM reactions WHERE reseau=?1 AND conv=?2 AND message=?3 AND auteur=?4", params![r, c.id, id, auteur])?;
        if !emoji.is_empty() {
            self.cx.execute("INSERT INTO reactions VALUES(?1,?2,?3,?4,?5,1)", params![r, c.id, id, auteur, emoji])?;
        }
        Ok(())
    }

    /// Totaux donnés par le réseau : les autres personnes sont comptées ensemble, sous l'auteur « * ».
    pub fn reactions(&self, c: &IdConv, id: &str, liste: &[(String, u32, bool)]) -> Res<()> {
        let r = c.reseau.cle();
        // Relu à chaque passage : ne rien écrire si rien n'a changé.
        let mut voulu = vec![];
        for (emoji, n, moi) in liste.iter().filter(|l| !l.0.is_empty()) {
            let n = [("", u32::from(*moi)), ("*", n.saturating_sub(u32::from(*moi)))];
            voulu.extend(n.into_iter().filter(|x| x.1 > 0).map(|(a, n)| (a.to_string(), emoji.clone(), n)));
        }
        voulu.sort();
        if crate::synchro::reactions(&self.cx, r, &c.id, id)? == voulu {
            return Ok(());
        }
        self.cx.execute("DELETE FROM reactions WHERE reseau=?1 AND conv=?2 AND message=?3", params![r, c.id, id])?;
        for (auteur, emoji, n) in voulu {
            self.cx.execute("INSERT OR REPLACE INTO reactions VALUES(?1,?2,?3,?4,?5,?6)", params![r, c.id, id, auteur, emoji, n])?;
        }
        Ok(())
    }

    /// Réactions et mention « modifié » des messages d'une conversation.
    pub fn notes(&self, c: &IdConv) -> Res<HashMap<String, Notes>> {
        let mut l: HashMap<String, Notes> = HashMap::new();
        let cle = params![c.reseau.cle(), c.id];
        let mut s = self.cx.prepare_cached("SELECT id FROM messages WHERE reseau=?1 AND conv=?2 AND modifie=1")?;
        for id in s.query_map(cle, |r| r.get::<_, String>(0))? {
            l.entry(id?).or_default().modifie = true;
        }
        let mut s = self.cx.prepare_cached(
            "SELECT message,emoji,sum(nombre),max(auteur='') FROM reactions WHERE reseau=?1 AND conv=?2
             GROUP BY message,emoji ORDER BY message,sum(nombre) DESC,emoji",
        )?;
        for x in s.query_map(cle, |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))? {
            let (id, r) = x?;
            l.entry(id).or_default().reactions.push(r);
        }
        Ok(l)
    }

    pub fn media_pret(&self, c: &IdConv, id: &str, fichier: &str) -> Res<()> {
        let cle = params![c.reseau.cle(), c.id, id];
        // La vidéo prend la place de son image fixe.
        let sql = "SELECT m_fichier FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3 AND m_fichier<>''";
        let ancien: Option<String> = self.cx.query_row(sql, cle, |r| r.get(0)).optional()?;
        let sql = "UPDATE messages SET m_fichier=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND m_genre<>0";
        self.cx.execute(sql, params![c.reseau.cle(), c.id, id, fichier])?;
        if let Some(a) = ancien.filter(|a| a != fichier) {
            let sql = "SELECT EXISTS(SELECT 1 FROM messages WHERE m_fichier=?1)";
            if !self.cx.query_row(sql, [&a], |r| r.get::<_, bool>(0))? {
                self.medias.supprimer(&a);
            }
        }
        Ok(())
    }

    /// Remplace la photo de profil ; renvoie l'ancien fichier, devenu inutile.
    pub fn changer_avatar(&self, c: &IdConv, fichier: Option<&str>) -> Res<Option<String>> {
        let cle = params![c.reseau.cle(), c.id];
        let avant: Option<String> =
            self.cx.query_row("SELECT avatar FROM conversations WHERE reseau=?1 AND id=?2", cle, |r| r.get(0)).optional()?;
        let f = fichier.unwrap_or_default();
        self.cx.execute("UPDATE conversations SET avatar=?3 WHERE reseau=?1 AND id=?2", params![c.reseau.cle(), c.id, f])?;
        Ok(avant.filter(|a| !a.is_empty() && a != f))
    }

    /// Deux personnes du même nom dans un groupe : on ne sait plus laquelle écrit, donc plus de photo.
    pub fn noter_membre(&self, c: &IdConv, nom: &str, adresse: &str) -> Res<()> {
        if nom.is_empty() || adresse.is_empty() {
            return Ok(());
        }
        let sql = "INSERT INTO membres VALUES(?1,?2,?3,?4) ON CONFLICT DO UPDATE SET adresse='' WHERE adresse<>excluded.adresse";
        self.cx.prepare_cached(sql)?.execute(params![c.reseau.cle(), c.id, nom, adresse])?;
        let sql = "INSERT OR IGNORE INTO visages(reseau,adresse) VALUES(?1,?2)";
        self.cx.prepare_cached(sql)?.execute([c.reseau.cle(), adresse]).map(drop)
    }

    /// Nom → (adresse, photo) pour les membres reconnus d'un groupe.
    pub fn membres(&self, c: &IdConv) -> Res<HashMap<String, (String, Option<String>)>> {
        // Une conversation à deux avec la même personne a peut-être déjà sa photo.
        let sql = "SELECT m.nom, m.adresse, coalesce(nullif(v.fichier,''), c.avatar, '') FROM membres m
            LEFT JOIN visages v ON v.reseau=m.reseau AND v.adresse=m.adresse
            LEFT JOIN conversations c ON c.reseau=m.reseau AND c.id=m.adresse AND c.groupe=0
            WHERE m.reseau=?1 AND m.conv=?2 AND m.adresse<>''";
        let ligne = |r: &rusqlite::Row| Ok((r.get(0)?, (r.get(1)?, Some(r.get::<_, String>(2)?).filter(|f| !f.is_empty()))));
        self.cx.prepare_cached(sql)?.query_map([c.reseau.cle(), &c.id], ligne)?.collect()
    }

    /// Remplace la liste des participants : ceux qui sont partis n'y restent pas.
    pub fn noter_participants(&self, c: &IdConv, l: &[Participant]) -> Res<()> {
        let r = c.reseau.cle();
        self.cx.execute("DELETE FROM participants WHERE reseau=?1 AND conv=?2", [r, &c.id])?;
        let mut s = self.cx.prepare_cached("INSERT OR IGNORE INTO participants VALUES(?1,?2,?3,?4,?5)")?;
        let mut v = self.cx.prepare_cached("INSERT OR IGNORE INTO visages(reseau,adresse) VALUES(?1,?2)")?;
        for p in l.iter().filter(|p| !p.adresse.is_empty()) {
            s.execute([r, &c.id, &p.adresse, &p.nom, &p.pseudo])?;
            v.execute([r, &p.adresse])?;
        }
        Ok(())
    }

    /// Par ordre alphabétique, ceux dont on ignore le nom à la fin.
    pub fn participants(&self, c: &IdConv) -> Res<Vec<Present>> {
        // L'adresse est celle de notre conversation à deux, ou bien cette conversation a la même personne pour participant.
        let sql = "SELECT p.adresse, p.nom, p.pseudo, coalesce(nullif(v.fichier,''), k.avatar, ''), coalesce(k.id,'') FROM participants p
            LEFT JOIN visages v ON v.reseau=p.reseau AND v.adresse=p.adresse
            LEFT JOIN conversations k ON k.reseau=p.reseau AND k.groupe=0 AND k.id=coalesce(
                (SELECT id FROM conversations WHERE reseau=p.reseau AND id=p.adresse AND groupe=0),
                (SELECT q.conv FROM participants q JOIN conversations d ON d.reseau=q.reseau AND d.id=q.conv AND d.groupe=0
                 WHERE q.reseau=p.reseau AND q.adresse=p.adresse LIMIT 1))
            WHERE p.reseau=?1 AND p.conv=?2";
        let plein = |t: String| Some(t).filter(|t| !t.is_empty());
        let ligne = |r: &Row| {
            let qui = Participant { adresse: r.get(0)?, nom: r.get(1)?, pseudo: r.get(2)? };
            Ok(Present { qui, photo: plein(r.get(3)?), conv: plein(r.get(4)?) })
        };
        let mut l: Vec<Present> = self.cx.prepare_cached(sql)?.query_map([c.reseau.cle(), &c.id], ligne)?.collect::<Res<_>>()?;
        l.sort_by_cached_key(|p| (p.qui.nom.is_empty(), crate::personnes::simple(&p.qui.nom), p.qui.pseudo.clone()));
        Ok(l)
    }

    /// Photo d'une conversation ou d'une personne. Efface les fichiers qui ne servent plus.
    pub fn changer_photo(&self, c: &IdConv, fichier: Option<&str>) -> Res<()> {
        let f = fichier.unwrap_or_default();
        let cle = [c.reseau.cle(), &c.id];
        let sql =
            "SELECT avatar FROM conversations WHERE reseau=?1 AND id=?2 UNION SELECT fichier FROM visages WHERE reseau=?1 AND adresse=?2";
        let anciens: Vec<String> = self.cx.prepare_cached(sql)?.query_map(cle, |r| r.get(0))?.collect::<Res<_>>()?;
        self.changer_avatar(c, fichier)?;
        self.cx.execute("UPDATE visages SET fichier=?3 WHERE reseau=?1 AND adresse=?2", [cle[0], cle[1], f])?;
        // Ni conversation ni personne à cette adresse : le nouveau fichier ne sert à rien non plus.
        let inutile = if anciens.is_empty() { fichier.map(str::to_string) } else { None };
        anciens.into_iter().filter(|a| !a.is_empty() && a != f).chain(inutile).for_each(|a| self.medias.supprimer(&a));
        Ok(())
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
        for sql in [
            "DELETE FROM reactions WHERE reseau=?1",
            "DELETE FROM messages WHERE reseau=?1",
            "DELETE FROM conversations WHERE reseau=?1",
            "DELETE FROM morts WHERE reseau=?1",
            "DELETE FROM membres WHERE reseau=?1",
            "DELETE FROM participants WHERE reseau=?1",
            "DELETE FROM visages WHERE reseau=?1",
            "DELETE FROM journal WHERE reseau=?1",
            "DELETE FROM partages WHERE cle LIKE 'brouillon/'||?1||'/%'",
        ] {
            self.cx.execute(sql, [r.cle()])?;
        }
        if r == Reseau::Lazarus {
            self.cx.execute("DELETE FROM contacts", [])?;
        }
        self.medias.oublier(r);
        self.cx.execute_batch("RELEASE oubli")
    }

    pub fn reglage(&self, cle: &str) -> Res<Option<String>> {
        self.cx.query_row("SELECT valeur FROM reglages WHERE cle=?1", [cle], |r| r.get(0)).optional()
    }

    /// Modules WebAssembly installés, par ordre de nom.
    pub fn extensions(&self) -> Res<Vec<(String, Vec<u8>)>> {
        self.cx.prepare("SELECT id,module FROM extensions ORDER BY id")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }

    pub fn ranger_extension(&self, id: &str, module: &[u8]) -> Res<()> {
        self.cx.execute("INSERT INTO extensions VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET module=?2", params![id, module]).map(drop)
    }

    pub fn retirer_extension(&self, id: &str) -> Res<()> {
        self.cx.execute("DELETE FROM extensions WHERE id=?1", [id]).map(drop)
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
        media: match Genre::depuis(r.get(6)?) {
            Some(genre) => Some(Media {
                genre,
                largeur: r.get(7)?,
                hauteur: r.get(8)?,
                reference: r.get(9)?,
                fichier: Some(r.get::<_, String>(10)?).filter(|f| !f.is_empty()),
            }),
            None => None,
        },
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
    let k = m.media.as_ref();
    let (genre, large, haut) = k.map_or((0, 0, 0), |k| (k.genre as i64, k.largeur, k.hauteur));
    let (reference, fichier) = k.map_or(("", ""), |k| (k.reference.as_str(), k.fichier.as_deref().unwrap_or_default()));
    let nouveau = cx.execute(
        "INSERT OR IGNORE INTO messages(reseau,conv,id,auteur,moi,texte,date,etat,m_genre,m_large,m_haut,m_ref,m_fichier)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![r, m.conv.id, m.id, m.auteur, m.moi, m.texte, m.date, m.etat as i64, genre, large, haut, reference, fichier],
    )? > 0;
    // Message déjà connu : on rafraîchit de quoi télécharger son média, une adresse finit par expirer.
    if !nouveau && k.is_some() {
        cx.execute(
            "UPDATE messages SET texte=?4,m_genre=?5,m_large=?6,m_haut=?7,m_ref=?8
             WHERE reseau=?1 AND conv=?2 AND id=?3 AND m_fichier='' AND ?8<>''",
            params![r, m.conv.id, m.id, m.texte, genre, large, haut, reference],
        )?;
        // Les autres images de ce message arrivent désormais aussi : l'ancienne mention n'a plus lieu d'être.
        cx.execute(
            "UPDATE messages SET texte=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND texte LIKE '[+ % à voir sur Instagram]' AND ?5<>''",
            params![r, m.conv.id, m.id, m.texte, reference],
        )?;
        // Son image est déjà là, mais c'était une vidéo : de quoi la charger.
        if k.is_some_and(|k| k.genre == Genre::Video) {
            cx.execute(
                "UPDATE messages SET m_genre=?4,m_ref=?5 WHERE reseau=?1 AND conv=?2 AND id=?3 AND m_fichier<>'' AND m_genre<>0 AND ?5<>''",
                params![r, m.conv.id, m.id, genre, reference],
            )?;
        }
    }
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
            params![r, m.conv.id, m.date, apercu_message(&m.texte, k.map(|k| k.genre)), u32::from(compter && !m.moi)],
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
    let sql = "SELECT texte,date,m_genre FROM messages WHERE reseau=?1 AND conv=?2 ORDER BY date DESC, id DESC LIMIT 1";
    let d: Option<(String, i64, i64)> =
        cx.query_row(sql, params![c.reseau.cle(), c.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let (t, d, g) = d.unwrap_or_default();
    cx.execute(
        "UPDATE conversations SET apercu=?3, dernier=?4 WHERE reseau=?1 AND id=?2",
        params![c.reseau.cle(), c.id, apercu_message(&t, Genre::depuis(g)), d],
    )
    .map(drop)
}

pub fn apercu(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect()
}

/// « Photo », ou « Photo : légende ».
fn apercu_message(t: &str, g: Option<Genre>) -> String {
    match (g, apercu(t)) {
        (None, t) => t,
        (Some(g), t) if t.is_empty() => g.nom().into(),
        // Le nom d'une musique : ce n'est pas un message vocal.
        (Some(Genre::Audio), t) => t,
        (Some(g), t) => format!("{} : {t}", g.nom()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photos_des_membres_d_un_groupe() {
        let b = Base::memoire().unwrap();
        let r = Reseau::Instagram;
        let (g, alix) = (IdConv::new(r, "g"), IdConv::new(r, "u/1"));
        let image = || b.medias.ranger(r, b"image").unwrap();
        let photo = |nom: &str| b.membres(&g).unwrap().remove(nom);
        for _ in 0..2 {
            b.noter_membre(&g, "Alix", "u/1").unwrap();
        }
        assert_eq!(photo("Alix"), Some(("u/1".into(), None)));
        let (f1, f2) = (image(), image());
        b.changer_photo(&alix, Some(&f1)).unwrap();
        assert_eq!(photo("Alix").unwrap().1.as_ref(), Some(&f1));
        b.changer_photo(&alix, Some(&f2)).unwrap();
        assert!(b.medias.lire(&f1).is_err() && b.medias.lire(&f2).is_ok(), "l'ancienne est effacée");
        // Personne à cette adresse : rien ne reste sur le disque.
        let f3 = image();
        b.changer_photo(&IdConv::new(r, "u/9"), Some(&f3)).unwrap();
        assert!(b.medias.lire(&f3).is_err());
        // Un homonyme : on ne montre pas la photo de l'un pour l'autre.
        b.noter_membre(&g, "Alix", "u/2").unwrap();
        b.noter_membre(&g, "Alix", "u/1").unwrap();
        assert_eq!(photo("Alix"), None);
        b.oublier_reseau(r).unwrap();
        assert!(b.membres(&g).unwrap().is_empty());
    }

    #[test]
    fn participants_d_un_groupe() {
        let b = Base::memoire().unwrap();
        let r = Reseau::Instagram;
        let conv = |id: &str, groupe| {
            let sql = "INSERT INTO conversations(reseau,id,titre,groupe) VALUES('instagram',?1,'x',?2)";
            b.cx.execute(sql, params![id, groupe]).unwrap();
            IdConv::new(r, id)
        };
        let (g, seul) = (conv("g", true), conv("7", false));
        let p = |adresse: &str, nom: &str| Participant { adresse: adresse.into(), nom: nom.into(), pseudo: format!("@{adresse}") };
        b.noter_participants(&g, &[p("u/3", ""), p("u/2", "zoé"), p("u/1", "Élise"), p("u/4", "Parti")]).unwrap();
        b.noter_participants(&g, &[p("u/3", ""), p("u/2", "zoé"), p("u/1", "Élise")]).unwrap();
        b.noter_participants(&seul, &[p("u/2", "zoé")]).unwrap();
        let vus = |c| b.participants(c).unwrap().into_iter().map(|x| (x.qui.nom, x.conv)).collect::<Vec<_>>();
        assert_eq!(vus(&g), [("Élise".into(), None), ("zoé".into(), Some("7".into())), (String::new(), None)]);
        let f = b.medias.ranger(r, b"image").unwrap();
        b.changer_photo(&IdConv::new(r, "u/1"), Some(&f)).unwrap();
        assert_eq!(b.participants(&g).unwrap()[0].photo, Some(f));
        b.cx.execute("DELETE FROM conversations WHERE id='g'", []).unwrap();
        assert!(b.participants(&g).unwrap().is_empty());
    }
}
