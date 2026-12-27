//! Synchro entre les appareils d'une même personne : ce qui circule, et comment chacun l'intègre.
//!
//! La base tient un journal : un numéro croissant par élément changé. Chaque appareil demande à l'autre la suite de son
//! journal, réseau par réseau, et seulement pour les comptes qu'il a lui aussi. Appliquer deux fois la même chose ne
//! change rien, donc rien ne tourne en rond.
//!
//! Le compte Lazarus fait exception : ses clés de chiffrement ne peuvent vivre qu'à un endroit. L'autre appareil est
//! « invité » : il montre tout, et confie ses envois à celui qui a les clés (`Geste`).
use crate::base::{self, Base, Res};
use crate::connecteur::{Commande, EtatConnexion, Evenement};
use crate::hub::{Hub, Releve};
use crate::modele::{Conversation, Etat, Genre, IdConv, Media, Message, Reseau, maintenant};
use base64::Engine;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::mpsc;

/// Durée d'une demande de liaison, en millisecondes.
pub const VALIDITE: i64 = 10 * 60_000;
const PREFIXE: &str = "lazarus-appareil1:";
/// Éléments par envoi.
const LOT: usize = 300;
/// Sujet commun à tous les appareils : regroupements et brouillons.
const COMMUN: &str = "*";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS journal(
  n INTEGER PRIMARY KEY AUTOINCREMENT, genre INTEGER NOT NULL, reseau TEXT NOT NULL, conv TEXT NOT NULL, id TEXT NOT NULL,
  UNIQUE(genre, reseau, conv, id));
CREATE INDEX IF NOT EXISTS journal_suite ON journal(reseau, n);
-- Messages supprimés : un appareil en retard ne doit pas les ramener.
CREATE TABLE IF NOT EXISTS morts(reseau TEXT NOT NULL, conv TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY(reseau, conv, id)) WITHOUT ROWID;
-- Valeurs communes : la plus récente l'emporte.
CREATE TABLE IF NOT EXISTS partages(cle TEXT PRIMARY KEY, valeur TEXT NOT NULL, date INTEGER NOT NULL) WITHOUT ROWID;
-- Appareil invité : ce que l'autre doit faire pour lui, dans l'ordre.
CREATE TABLE IF NOT EXISTS gestes(n INTEGER PRIMARY KEY AUTOINCREMENT, geste TEXT NOT NULL, fichier TEXT NOT NULL DEFAULT '');
-- Effacer puis insérer : un « INSERT OR IGNORE » extérieur imposerait sa règle à un « OR REPLACE » écrit ici.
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
CREATE TRIGGER IF NOT EXISTS journal_conv_change AFTER UPDATE ON conversations
  WHEN OLD.titre<>NEW.titre OR OLD.groupe<>NEW.groupe OR (NEW.reseau='lazarus' AND (OLD.non_lus<>NEW.non_lus OR OLD.avatar<>NEW.avatar))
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

/// Appelée à l'ouverture, dans la transaction de mise à niveau. La première fois, ce qui existe déjà entre au journal.
pub(crate) fn preparer(cx: &Connection) -> Res<()> {
    let connu: bool = cx.query_row("SELECT count(*) FROM sqlite_master WHERE name='journal'", [], |r| r.get(0))?;
    cx.execute_batch(SCHEMA)?;
    if connu {
        return Ok(());
    }
    cx.execute_batch(
        "INSERT INTO journal(genre,reseau,conv,id) SELECT 3,'lazarus',id,'' FROM contacts;
         INSERT INTO journal(genre,reseau,conv,id) SELECT 2,reseau,id,'' FROM conversations;
         INSERT INTO journal(genre,reseau,conv,id) SELECT 1,reseau,conv,id FROM messages WHERE reseau='lazarus' OR id NOT LIKE 'local:%' ORDER BY date;",
    )?;
    noter_personnes(cx)
}

// ------------------------------------------------------------------ mise en relation

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Appareil {
    pub id: String,
    pub nom: String,
    /// Joint en ce moment.
    pub present: bool,
}

/// De quoi joindre l'appareil qui demande une liaison. Secret : ni `Debug`, ni journal.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct TicketAppareil {
    /// Propre au transport.
    pub adresse: serde_json::Value,
    pub secret: String,
    pub nom: String,
    pub date: i64,
}

impl TicketAppareil {
    pub fn ecrire(&self) -> String {
        let j = serde_json::to_vec(self).unwrap_or_default();
        format!("{PREFIXE}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(j))
    }

    /// Trouve un ticket encore valable dans un texte.
    pub fn lire(texte: &str) -> Option<Self> {
        let s = texte.split_once(PREFIXE)?.1.split_whitespace().next()?;
        let j = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).ok()?;
        let t: Self = serde_json::from_slice(&j).ok()?;
        ((maintenant() - t.date).abs() < VALIDITE).then_some(t)
    }
}

pub enum Ordre {
    /// Attendre un autre appareil : répond par `Nouvelle::Ticket`.
    Proposer,
    Annuler,
    /// Répondre à la demande d'un autre appareil, avec le code qu'il affiche.
    Lier(TicketAppareil, String),
    Oublier(String),
    Envoyer {
        pair: String,
        texte: String,
        blob: Vec<u8>,
    },
}

pub enum Nouvelle {
    Appareils(Vec<Appareil>),
    /// Ticket à transmettre, et code à montrer.
    Ticket(TicketAppareil, String),
    Lie(String),
    Echec(String),
    Ouverte(String),
    Fermee(String),
    Recu {
        pair: String,
        texte: String,
        blob: Vec<u8>,
    },
}

/// Transport vers les autres appareils (`lazarus-synchro`).
pub trait Liaison: Send {
    fn ordonner(&self, o: Ordre);
}

/// Vient d'arriver : à signaler, même si l'autre appareil l'a su le premier.
fn recent(m: &Message) -> bool {
    !m.moi && maintenant() - m.date < 120_000
}

/// Sessions enregistrées, que l'appareil peut confier à un autre. Seul Instagram s'y prête.
pub trait Comptes: Send {
    fn possede(&self, r: Reseau) -> bool;
    fn lire(&self, r: Reseau) -> Option<String>;
    fn poser(&self, r: Reseau, donnees: &str) -> bool;
}

// ------------------------------------------------------------------ messages échangés

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Bonjour {
    /// Change si la base est refaite : les numéros du journal repartent alors de zéro.
    base: String,
    /// Réseau et compte relié : deux appareils n'échangent que s'il s'agit du même.
    comptes: Vec<(String, String)>,
    /// A les clés du compte Lazarus.
    lazarus: bool,
    ticket: Option<String>,
}

#[derive(Serialize, Deserialize)]
enum Envoi {
    Bonjour(Bonjour),
    Demande {
        sujet: String,
        depuis: i64,
    },
    Lot {
        sujet: String,
        articles: Vec<Article>,
        jusqua: i64,
        fini: bool,
    },
    Compte(String),
    Acces {
        reseau: String,
        donnees: String,
    },
    Fichier {
        reseau: String,
        conv: String,
        id: String,
    },
    /// Le contenu suit ; vide si l'appareil ne l'a pas. `id` vide : photo de profil.
    Contenu {
        reseau: String,
        conv: String,
        id: String,
    },
    Geste {
        n: i64,
        geste: Geste,
    },
    Fait {
        n: i64,
    },
}

#[derive(Serialize, Deserialize)]
struct Piece {
    genre: i64,
    largeur: u32,
    hauteur: u32,
    reference: String,
}

#[derive(Serialize, Deserialize)]
enum Article {
    Message {
        conv: String,
        id: String,
        auteur: String,
        moi: bool,
        texte: String,
        date: i64,
        etat: i64,
        modifie: bool,
        media: Option<Piece>,
        reactions: Vec<(String, String, u32)>,
    },
    Conversation {
        conv: String,
        titre: String,
        groupe: bool,
        non_lus: u32,
        dernier: i64,
        apercu: String,
        avatar: String,
    },
    Contact {
        id: String,
        nom: String,
        etat: i64,
        verifie: bool,
        securite: String,
    },
    Mort {
        conv: String,
        id: String,
    },
    Valeur {
        cle: String,
        valeur: String,
        date: i64,
    },
}

/// Ce que l'invité demande à l'appareil qui a les clés.
#[derive(Serialize, Deserialize)]
enum Geste {
    Envoyer { conv: String, id: String, texte: String, date: i64, media: Option<Piece> },
    Retirer { conv: String, id: String },
    Reagir { conv: String, id: String, emoji: String },
    Supprimer { conv: String, id: String },
    Modifier { conv: String, id: String, texte: String },
    Lire { conv: String },
    Ajouter { ticket: String, origine: Option<(String, String)> },
    Accepter { conv: String },
    Bloquer { conv: String },
    Verifier { conv: String, oui: bool },
}

// ------------------------------------------------------------------ base

fn valeur(cx: &Connection, cle: &str, v: &str, date: i64) -> Res<bool> {
    let sql = "INSERT INTO partages VALUES(?1,?2,?3) ON CONFLICT(cle) DO UPDATE SET valeur=?2,date=?3 WHERE ?3>date AND valeur<>?2";
    Ok(cx.execute(sql, params![cle, v, date])? > 0)
}

#[derive(Serialize, Deserialize)]
struct Regroupements {
    /// Réseaux que l'appareil connaît : il ne dit rien des autres.
    reseaux: Vec<String>,
    groupes: Vec<Vec<(String, String)>>,
}

/// À appeler après chaque regroupement voulu par l'utilisateur.
pub(crate) fn noter_personnes(cx: &Connection) -> Res<()> {
    let mut s = cx.prepare("SELECT personne,reseau,conv FROM personnes ORDER BY personne,reseau,conv")?;
    let mut groupes: BTreeMap<i64, Vec<(String, String)>> = BTreeMap::new();
    for x in s.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))? {
        let (p, c) = x?;
        groupes.entry(p).or_default().push(c);
    }
    let reseaux = cx.prepare("SELECT DISTINCT reseau FROM conversations")?.query_map([], |r| r.get(0))?.collect::<Res<_>>()?;
    let v = Regroupements { reseaux, groupes: groupes.into_values().collect() };
    let rien = v.groupes.is_empty() && cx.query_row("SELECT count(*)=0 FROM partages WHERE cle='personnes'", [], |r| r.get(0))?;
    if rien {
        return Ok(());
    }
    valeur(cx, "personnes", &serde_json::to_string(&v).unwrap_or_default(), maintenant()).map(drop)
}

fn poser_personnes(cx: &Connection, v: &str) -> Res<()> {
    let Ok(v) = serde_json::from_str::<Regroupements>(v) else { return Ok(()) };
    let mut s = cx.prepare("SELECT personne,reseau,conv FROM personnes")?;
    let avant: Vec<(i64, (String, String))> = s.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?.collect::<Res<_>>()?;
    for r in &v.reseaux {
        cx.execute("DELETE FROM personnes WHERE reseau=?1", [r])?;
    }
    for g in &v.groupes {
        let p: i64 = cx.query_row("SELECT ifnull(max(personne),0)+1 FROM personnes", [], |r| r.get(0))?;
        for (r, c) in g.iter().filter(|(r, _)| Reseau::depuis_cle(r).is_some()) {
            cx.execute("INSERT OR REPLACE INTO personnes VALUES(?1,?2,?3)", params![r, c, p])?;
        }
        // Un compte que l'autre appareil ne connaît pas garde sa place dans le groupe.
        for (_, (r, c)) in avant.iter().filter(|(n, (r, _))| !v.reseaux.contains(r) && avant.iter().any(|(m, x)| m == n && g.contains(x))) {
            cx.execute("UPDATE personnes SET personne=?3 WHERE reseau=?1 AND conv=?2", params![r, c, p])?;
        }
    }
    Ok(())
}

impl Base {
    pub(crate) fn noter_brouillon(&self, c: &IdConv, t: &str) -> Res<()> {
        valeur(&self.cx, &format!("brouillon/{}/{}", c.reseau.cle(), c.id), t, maintenant()).map(drop)
    }

    fn mort(&self, r: &str, conv: &str, id: &str) -> Res<bool> {
        self.cx.query_row("SELECT EXISTS(SELECT 1 FROM morts WHERE reseau=?1 AND conv=?2 AND id=?3)", [r, conv, id], |r| r.get(0))
    }

    fn dernier_numero(&self) -> Res<i64> {
        self.cx.query_row("SELECT ifnull(max(n),0) FROM journal", [], |r| r.get(0))
    }

    /// Suite du journal pour un sujet, et le numéro où elle s'arrête.
    fn suite(&self, sujet: &str, depuis: i64) -> Res<(Vec<Article>, i64, bool)> {
        let mut s = self.cx.prepare_cached("SELECT n,genre,conv,id FROM journal WHERE reseau=?1 AND n>?2 ORDER BY n LIMIT ?3")?;
        let l: Vec<(i64, i64, String, String)> =
            s.query_map(params![sujet, depuis, LOT as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Res<_>>()?;
        let (jusqua, fini) = (l.last().map_or(depuis, |x| x.0), l.len() < LOT);
        let mut articles = vec![];
        for (_, genre, conv, id) in l {
            articles.extend(self.article(sujet, genre, conv, id)?);
        }
        Ok((articles, jusqua, fini))
    }

    /// `None` : l'élément n'existe plus.
    fn article(&self, sujet: &str, genre: i64, conv: String, id: String) -> Res<Option<Article>> {
        let cx = &self.cx;
        match genre {
            1 => {
                let Some(r) = Reseau::depuis_cle(sujet) else { return Ok(None) };
                let Some(m) = self.message(&IdConv::new(r, conv.clone()), &id)? else { return Ok(None) };
                let cle = params![sujet, conv, id];
                let modifie = cx.query_row("SELECT modifie FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3", cle, |r| r.get(0))?;
                let reactions = reactions(cx, sujet, &conv, &id)?;
                let media =
                    m.media.map(|k| Piece { genre: k.genre as i64, largeur: k.largeur, hauteur: k.hauteur, reference: k.reference });
                let (auteur, moi, texte, date, etat) = (m.auteur, m.moi, m.texte, m.date, m.etat as i64);
                Ok(Some(Article::Message { conv, id, auteur, moi, texte, date, etat, modifie, media, reactions }))
            }
            2 => cx
                .query_row(
                    "SELECT titre,groupe,non_lus,dernier,apercu,avatar FROM conversations WHERE reseau=?1 AND id=?2",
                    [sujet, &conv],
                    |r| {
                        Ok(Article::Conversation {
                            conv: conv.clone(),
                            titre: r.get(0)?,
                            groupe: r.get(1)?,
                            non_lus: r.get(2)?,
                            dernier: r.get(3)?,
                            apercu: r.get(4)?,
                            avatar: r.get(5)?,
                        })
                    },
                )
                .optional(),
            3 => {
                let c = self.contact(&conv)?;
                Ok(c.map(|c| Article::Contact { id: conv, nom: c.nom, etat: c.etat as i64, verifie: c.verifie, securite: c.securite }))
            }
            4 => Ok(Some(Article::Mort { conv, id })),
            _ => cx
                .query_row("SELECT valeur,date FROM partages WHERE cle=?1", [&conv], |r| {
                    Ok(Article::Valeur { cle: conv.clone(), valeur: r.get(0)?, date: r.get(1)? })
                })
                .optional(),
        }
    }

    /// `maitre` : l'autre appareil fait foi (compte Lazarus dont il a les clés). Sinon, le réseau fait foi et on ne fait
    /// que compléter. Renvoie le message s'il était inconnu.
    fn integrer(&self, sujet: &str, a: Article, maitre: bool) -> Res<Option<Message>> {
        let cx = &self.cx;
        if let Article::Valeur { cle, valeur: v, date } = a {
            if sujet == COMMUN && valeur(cx, &cle, &v, date.min(maintenant() + 60_000))? {
                if cle == "personnes" {
                    poser_personnes(cx, &v)?;
                } else if let Some((r, c)) = cle.strip_prefix("brouillon/").and_then(|x| x.split_once('/')) {
                    cx.execute("UPDATE conversations SET brouillon=?3 WHERE reseau=?1 AND id=?2", [r, c, &v])?;
                }
            }
            return Ok(None);
        }
        let Some(reseau) = Reseau::depuis_cle(sujet) else { return Ok(None) };
        match a {
            Article::Message { conv, id, auteur, moi, texte, date, etat, modifie, media, reactions: reac } => {
                if self.mort(sujet, &conv, &id)? {
                    return Ok(None);
                }
                let c = IdConv::new(reseau, conv);
                let media = media.and_then(|p| {
                    Some(Media {
                        genre: Genre::depuis(p.genre)?,
                        largeur: p.largeur,
                        hauteur: p.hauteur,
                        reference: p.reference,
                        fichier: None,
                    })
                });
                let connu = self.message(&c, &id)?;
                if let Some(m) = &connu {
                    if !maitre {
                        return Ok(None);
                    }
                    let sql = "UPDATE messages SET etat=?4,modifie=?5 WHERE reseau=?1 AND conv=?2 AND id=?3 AND (etat<>?4 OR modifie<>?5)";
                    cx.execute(sql, params![sujet, c.id, id, etat, modifie])?;
                    if m.texte != texte {
                        self.modifier(&c, &id, &texte)?;
                    }
                }
                let m = Message { conv: c.clone(), id, auteur, moi, texte, date, etat: Etat::depuis(etat), media };
                if connu.is_none() {
                    // Lazarus : le compteur vient avec la conversation.
                    base::enregistrer_message(cx, &m, !maitre && recent(&m))?;
                    if modifie {
                        cx.execute("UPDATE messages SET modifie=1 WHERE reseau=?1 AND conv=?2 AND id=?3", [sujet, &c.id, &m.id])?;
                    }
                }
                if reactions(cx, sujet, &c.id, &m.id)? != reac {
                    cx.execute("DELETE FROM reactions WHERE reseau=?1 AND conv=?2 AND message=?3", [sujet, &c.id, &m.id])?;
                    for (auteur, emoji, n) in &reac {
                        let sql = "INSERT OR REPLACE INTO reactions VALUES(?1,?2,?3,?4,?5,?6)";
                        cx.execute(sql, params![sujet, c.id, m.id, auteur, emoji, n])?;
                    }
                }
                return Ok(connu.is_none().then_some(m));
            }
            Article::Conversation { conv, titre, groupe, non_lus, dernier, apercu, .. } => {
                let cle = IdConv::new(reseau, conv);
                let sql = "SELECT EXISTS(SELECT 1 FROM conversations WHERE reseau=?1 AND id=?2)";
                let connue: bool = cx.query_row(sql, [sujet, &cle.id], |r| r.get(0))?;
                if maitre || !connue {
                    let c = Conversation { cle, titre, groupe, non_lus, dernier, apercu, avatar: None };
                    base::enregistrer_conversation(cx, &c, Some(non_lus))?;
                }
            }
            Article::Contact { id, nom, etat, verifie, securite } if maitre => {
                cx.execute(
                    "INSERT INTO contacts(id,nom,etat,verifie,securite) VALUES(?1,?2,?3,?4,?5)
                     ON CONFLICT(id) DO UPDATE SET nom=?2,etat=?3,verifie=?4,securite=?5",
                    params![id, nom, etat, verifie, securite],
                )?;
            }
            Article::Mort { conv, id } => {
                self.retirer(reseau, Some(&conv), &id)?;
                cx.execute("INSERT OR IGNORE INTO morts VALUES(?1,?2,?3)", [sujet, &conv, &id])?;
            }
            _ => {}
        }
        Ok(None)
    }

    fn a_les_cles(&self) -> bool {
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
    /// Jusqu'où il a tout reçu, par sujet qu'il suit.
    positions: BTreeMap<String, i64>,
    /// Ce qu'on lui a demandé.
    suivis: HashSet<String>,
    dit: Option<Bonjour>,
    recu: Option<Bonjour>,
    compte_demande: bool,
}

#[derive(Default)]
pub struct Synchro {
    liaison: Option<Box<dyn Liaison>>,
    comptes: Option<Box<dyn Comptes>>,
    rx: Option<mpsc::Receiver<Nouvelle>>,
    pairs: HashMap<String, Pair>,
    appareils: Vec<Appareil>,
    /// Demande d'un autre appareil, reçue par WhatsApp ou collée.
    demande: Option<TicketAppareil>,
    /// Ma demande : ticket à transmettre et code à montrer.
    ticket: Option<(TicketAppareil, String)>,
    par_whatsapp: bool,
    /// Le transport prépare ma demande, ou répond à celle d'un autre.
    en_cours: bool,
    /// Message WhatsApp qui porte ma demande : (identifiant local, celui du réseau).
    annonce: Option<(String, Option<String>)>,
    /// Appareil qui a les clés du compte Lazarus, si ce n'est pas celui-ci.
    principal: Option<String>,
    /// État annoncé à l'interface pour un appareil invité.
    etat_vu: Option<EtatConnexion>,
    fichiers: HashSet<(IdConv, String)>,
    geste_en_route: Option<i64>,
    numero: i64,
    /// Pendant une transaction : rien ne part avant qu'elle soit écrite.
    retenus: RefCell<Option<Vec<Ordre>>>,
}

fn reglage(pair: &str, sujet: &str) -> String {
    format!("synchro/{pair}/{sujet}")
}

/// Réglage : compte relié à ce réseau, le numéro de téléphone pour WhatsApp.
fn compte_de(r: Reseau) -> String {
    format!("synchro:compte:{}", r.cle())
}

const PRINCIPAL: &str = "synchro:principal";

impl Hub {
    /// Branche la synchro. `rx` : ce que dit le transport.
    pub fn synchroniser(&mut self, l: Box<dyn Liaison>, c: Box<dyn Comptes>, rx: mpsc::Receiver<Nouvelle>) -> Res<()> {
        let principal = self.base().reglage(PRINCIPAL)?.filter(|p| !p.is_empty());
        self.synchro = Synchro { liaison: Some(l), comptes: Some(c), rx: Some(rx), principal, ..Default::default() };
        Ok(())
    }

    pub fn appareils(&self) -> &[Appareil] {
        &self.synchro.appareils
    }

    /// Un autre appareil veut se relier : son nom.
    pub fn demande_de_liaison(&self) -> Option<&str> {
        self.synchro.demande.as_ref().map(|t| t.nom.as_str())
    }

    /// Ma propre demande en cours : texte à transmettre et code à montrer.
    pub fn ma_demande(&self) -> Option<(String, &str, bool)> {
        self.synchro.ticket.as_ref().map(|(t, c)| (t.ecrire(), c.as_str(), self.synchro.par_whatsapp))
    }

    /// `par_whatsapp` : la demande part dans ma discussion avec moi-même, que seuls mes appareils lisent.
    pub fn chercher_appareils(&mut self, par_whatsapp: bool) {
        self.synchro.par_whatsapp = par_whatsapp && self.identite().is_some();
        self.synchro.en_cours = true;
        self.vers_liaison(Ordre::Proposer);
    }

    pub fn liaison_en_cours(&self) -> bool {
        self.synchro.en_cours
    }

    pub fn annuler_recherche(&mut self) {
        self.synchro.ticket = None;
        self.effacer_annonce();
        self.vers_liaison(Ordre::Annuler);
    }

    /// Demande collée à la main.
    pub fn lire_demande(&mut self, t: &str) -> bool {
        self.synchro.demande = TicketAppareil::lire(t);
        self.synchro.demande.is_some()
    }

    pub fn repondre_demande(&mut self, code: Option<&str>) {
        match code {
            None => self.synchro.demande = None,
            Some(c) => {
                let c = c.chars().filter(char::is_ascii_digit).collect();
                if let Some(t) = self.synchro.demande.clone() {
                    self.synchro.en_cours = true;
                    self.vers_liaison(Ordre::Lier(t, c));
                }
            }
        }
    }

    pub fn oublier_appareil(&mut self, id: &str) -> Res<()> {
        self.vers_liaison(Ordre::Oublier(id.into()));
        self.base().cx.execute("DELETE FROM reglages WHERE cle LIKE ?1", [format!("synchro/{id}/%")])?;
        self.synchro.pairs.remove(id);
        if self.synchro.principal.as_deref() == Some(id) {
            self.quitter_principal()?;
        }
        Ok(())
    }

    /// Cet appareil passe par un autre pour Lazarus.
    pub fn invite(&self) -> bool {
        self.synchro.principal.is_some()
    }

    pub(crate) fn etat_invite(&self) -> Option<EtatConnexion> {
        let p = self.synchro.principal.as_ref()?;
        let nom = self.synchro.appareils.iter().find(|a| a.id == *p).map_or("l'autre appareil", |a| &a.nom);
        Some(if self.synchro.pairs.contains_key(p) {
            EtatConnexion::Connecte { compte: format!("par {nom}") }
        } else {
            EtatConnexion::HorsLigne(format!("Ouvrez Lazarus sur {nom} : vos messages partiront à ce moment-là."))
        })
    }

    /// Retient quel compte est relié. S'il a changé, la suite du journal de l'autre appareil n'a plus de sens.
    pub(crate) fn noter_compte(&mut self, r: Reseau, compte: &str) -> Res<()> {
        let avant = self.base().reglage(&compte_de(r))?.unwrap_or_default();
        if avant != compte {
            self.base().regler(&compte_de(r), compte)?;
            self.oublier_position(r)?;
        }
        Ok(())
    }

    pub(crate) fn quitter_principal(&mut self) -> Res<()> {
        self.synchro.principal = None;
        self.base().regler(PRINCIPAL, "")?;
        self.base().cx.execute("DELETE FROM gestes", [])?;
        self.oublier_position(Reseau::Lazarus)?;
        self.base().oublier_reseau(Reseau::Lazarus)
    }

    /// Le réseau repart de zéro ici : tout redemander le jour où il revient.
    pub(crate) fn oublier_position(&mut self, r: Reseau) -> Res<()> {
        self.synchro.pairs.values_mut().for_each(|p| {
            p.suivis.remove(r.cle());
        });
        self.base().cx.execute("DELETE FROM reglages WHERE cle LIKE ?1", [format!("synchro/%/{}", r.cle())]).map(drop)
    }

    /// Déconnexion voulue : ne pas reprendre la session de l'autre appareil. Levé à la prochaine connexion.
    pub(crate) fn refuser_compte(&self, r: Reseau, oui: bool) -> Res<()> {
        self.base().regler(&format!("synchro:refus:{}", r.cle()), if oui { "1" } else { "" })
    }

    fn vers_liaison(&self, o: Ordre) {
        if let Some(l) = self.synchro.retenus.borrow_mut().as_mut() {
            l.push(o);
            return;
        }
        if let Some(l) = &self.synchro.liaison {
            l.ordonner(o);
        }
    }

    fn dire(&self, pair: &str, e: &Envoi, blob: Vec<u8>) {
        if let Ok(texte) = serde_json::to_string(e) {
            self.vers_liaison(Ordre::Envoyer { pair: pair.into(), texte, blob });
        }
    }

    /// Message WhatsApp envoyé par moi : est-ce la demande d'un de mes appareils ? Il n'est alors pas gardé.
    pub(crate) fn demande_recue(&mut self, m: &Message) -> bool {
        if !m.moi || m.conv.reseau != Reseau::WhatsApp || !m.texte.contains(PREFIXE) {
            return false;
        }
        if let Some(t) = TicketAppareil::lire(&m.texte) {
            let mienne = self.synchro.ticket.as_ref().is_some_and(|(x, _)| x.secret == t.secret);
            if !mienne && self.synchro.liaison.is_some() {
                self.synchro.demande = Some(t);
            }
        }
        true
    }

    /// L'envoi de ma demande est confirmé : retenir son identifiant, pour pouvoir l'effacer.
    pub(crate) fn annonce_partie(&mut self, local: &str, distant: Option<&str>, etat: Etat, rel: &mut Releve) -> bool {
        let Some((l, d)) = self.synchro.annonce.as_mut().filter(|a| a.0 == local) else { return false };
        if etat == Etat::Echec {
            log::warn!("synchro : demande non envoyée ({l})");
            self.synchro.annonce = None;
            self.synchro.par_whatsapp = false;
            rel.avis.push((Reseau::WhatsApp, "la demande n'est pas partie. Copiez-la à la main sur l'autre appareil.".into()));
        } else if let Some(x) = distant {
            *d = Some(x.into());
        }
        true
    }

    fn moi_meme(&self) -> Option<String> {
        self.identite().map(|(_, n)| format!("{n}@s.whatsapp.net"))
    }

    fn effacer_annonce(&mut self) {
        if let (Some((_, Some(id))), Some(conv)) = (self.synchro.annonce.take(), self.moi_meme()) {
            self.commander(Reseau::WhatsApp, Commande::Supprimer { conv, id });
        }
    }

    /// Commande vers le compte Lazarus depuis un appareil invité.
    pub(crate) fn confier(&self, c: Commande) -> Res<()> {
        let fichier = |m: &Option<Media>| m.as_ref().and_then(|m| m.fichier.clone()).unwrap_or_default();
        let (geste, f) = match c {
            Commande::Envoyer { conv, texte, local, media } => {
                let date = self.base().message(&IdConv::new(Reseau::Lazarus, conv.clone()), &local)?.map_or_else(maintenant, |m| m.date);
                let f = fichier(&media);
                let media =
                    media.map(|m| Piece { genre: m.genre as i64, largeur: m.largeur, hauteur: m.hauteur, reference: String::new() });
                (Geste::Envoyer { conv, id: local, texte, date, media }, f)
            }
            Commande::Reagir { conv, id, emoji } => (Geste::Reagir { conv, id, emoji }, String::new()),
            Commande::Supprimer { conv, id } => (Geste::Supprimer { conv, id }, String::new()),
            Commande::Modifier { conv, id, texte } => (Geste::Modifier { conv, id, texte }, String::new()),
            Commande::MarquerLu { conv } => (Geste::Lire { conv }, String::new()),
            Commande::AccepterContact { conv } => (Geste::Accepter { conv }, String::new()),
            Commande::BloquerContact { conv } => (Geste::Bloquer { conv }, String::new()),
            Commande::AjouterContact(ticket, o) => {
                (Geste::Ajouter { ticket, origine: o.map(|o| (o.reseau.cle().into(), o.id)) }, String::new())
            }
            Commande::ChargerMedia { conv, id, .. } => {
                // Suite dans `Hub::appliquer` : le fichier est chez l'autre appareil.
                self.emetteur(Reseau::Lazarus).emettre(Evenement::MediaEchec { conv, id });
                return Ok(());
            }
            _ => return Ok(()),
        };
        self.mettre_en_file(&geste, &f)
    }

    pub fn verifier_contact(&self, id: &str, oui: bool) -> Res<()> {
        self.base().verifier_contact(id, oui)?;
        if self.invite() { self.mettre_en_file(&Geste::Verifier { conv: id.into(), oui }, "") } else { Ok(()) }
    }

    fn mettre_en_file(&self, g: &Geste, fichier: &str) -> Res<()> {
        let g = serde_json::to_string(g).unwrap_or_default();
        self.base().cx.execute("INSERT INTO gestes(geste,fichier) VALUES(?1,?2)", [g.as_str(), fichier])?;
        (self.reveil)();
        Ok(())
    }

    /// Un message en échec est effacé avant d'être renvoyé : l'autre appareil doit l'oublier aussi.
    pub(crate) fn retirer_chez_principal(&self, c: &IdConv, id: &str) -> Res<()> {
        if c.reseau == Reseau::Lazarus && self.invite() {
            self.mettre_en_file(&Geste::Retirer { conv: c.id.clone(), id: id.into() }, "")?;
        }
        Ok(())
    }

    /// Demande un fichier à un autre appareil. Faux si aucun n'est joignable ou si c'est déjà en cours.
    pub(crate) fn demander_fichier(&mut self, c: &IdConv, id: &str) -> bool {
        let pair = match (c.reseau, &self.synchro.principal) {
            (Reseau::Lazarus, p) => p.clone().filter(|p| self.synchro.pairs.contains_key(p)),
            _ => self.synchro.pairs.iter().find(|(_, p)| p.suivis.contains(c.reseau.cle()) && p.recu.is_some()).map(|x| x.0.clone()),
        };
        let Some(pair) = pair else { return false };
        if self.synchro.fichiers.insert((c.clone(), id.into())) {
            self.dire(&pair, &Envoi::Fichier { reseau: c.reseau.cle().into(), conv: c.id.clone(), id: id.into() }, vec![]);
        }
        true
    }

    /// Appelée à chaque passage de l'interface.
    pub(crate) fn relever_synchro(&mut self, rel: &mut Releve) -> Res<()> {
        let Some(rx) = &self.synchro.rx else { return Ok(()) };
        // Peu à la fois : une première synchro ne doit pas figer l'interface.
        let l: Vec<_> = rx.try_iter().take(8).collect();
        if l.len() == 8 {
            (self.reveil)();
        }
        if !l.is_empty() {
            rel.change = true;
            let groupe = self.base().cx.execute_batch("BEGIN IMMEDIATE").is_ok();
            *self.synchro.retenus.borrow_mut() = Some(vec![]);
            for n in l {
                if let Err(e) = self.nouvelle(n, rel) {
                    log::error!("synchro : {e}");
                }
            }
            let ordres = self.synchro.retenus.take();
            if groupe {
                self.base().cx.execute_batch("COMMIT")?;
            }
            ordres.into_iter().flatten().for_each(|o| self.vers_liaison(o));
        }
        if self.synchro.ticket.as_ref().is_some_and(|(t, _)| maintenant() - t.date > VALIDITE) {
            self.annuler_recherche();
        }
        // Le compte d'ici vient d'être fermé (`adopter_compte`) : celui de l'autre appareil prend sa place. On attend
        // qu'il le soit vraiment, sinon sa fermeture effacerait ce que l'autre envoie déjà.
        if !self.invite()
            && self.etat(Reseau::Lazarus) == EtatConnexion::Absent
            && !self.synchro.pairs.is_empty()
            && !self.base().a_les_cles()
        {
            let pair = self.synchro.pairs.iter().find(|(_, p)| p.recu.as_ref().is_some_and(|b| b.lazarus)).map(|x| x.0.clone());
            if let Some(pair) = pair {
                self.devenir_invite(&pair)?;
            }
        }
        let etat = self.etat_invite();
        if etat != self.synchro.etat_vu {
            // L'interface ne demande les images manquantes que d'un compte relié.
            self.synchro.etat_vu = etat;
            rel.etats.push(Reseau::Lazarus);
        }
        if self.synchro.pairs.is_empty() {
            return Ok(());
        }
        if self.invite() && self.base().a_les_cles() {
            // Un compte vient d'être créé ici : il n'est plus invité.
            self.synchro.principal = None;
            self.base().regler(PRINCIPAL, "")?;
        }
        if rel.change {
            self.se_presenter()?;
            self.suivre()?;
        }
        self.pousser()?;
        self.confier_suivant()
    }

    fn bonjour(&self) -> Res<Bonjour> {
        let base = match self.base().reglage("synchro:base")? {
            Some(b) => b,
            None => {
                let b = crate::modele::id_local();
                self.base().regler("synchro:base", &b)?;
                b
            }
        };
        let mut comptes = vec![];
        for r in Reseau::TOUS.into_iter().filter(|r| *r != Reseau::Lazarus) {
            if let Some(c) = self.base().reglage(&compte_de(r))?.filter(|c| !c.is_empty()) {
                comptes.push((r.cle().to_string(), c));
            }
        }
        let lazarus = self.base().a_les_cles();
        Ok(Bonjour { base, comptes, lazarus, ticket: self.ticket().filter(|_| lazarus).map(str::to_string) })
    }

    fn se_presenter(&mut self) -> Res<()> {
        let b = self.bonjour()?;
        let a_dire: Vec<String> = self.synchro.pairs.iter().filter(|(_, p)| p.dit.as_ref() != Some(&b)).map(|x| x.0.clone()).collect();
        for pair in a_dire {
            self.dire(&pair, &Envoi::Bonjour(b.clone()), vec![]);
            if let Some(p) = self.synchro.pairs.get_mut(&pair) {
                p.dit = Some(b.clone());
            }
        }
        Ok(())
    }

    /// Demande la suite des sujets que cet appareil peut montrer.
    fn suivre(&mut self) -> Res<()> {
        let Some(moi) = self.synchro.pairs.values().find_map(|p| p.dit.clone()) else { return Ok(()) };
        let mut demandes = vec![];
        for (id, p) in &self.synchro.pairs {
            let Some(lui) = &p.recu else { continue };
            let mut l: Vec<&str> = lui.comptes.iter().filter(|r| moi.comptes.contains(r)).map(|r| r.0.as_str()).collect();
            l.push(COMMUN);
            if self.synchro.principal.as_ref() == Some(id) {
                l.push(Reseau::Lazarus.cle());
            }
            demandes.extend(l.into_iter().filter(|s| !p.suivis.contains(*s)).map(|s| (id.clone(), s.to_string())));
        }
        for (id, sujet) in demandes {
            let depuis = self.base().reglage(&reglage(&id, &sujet))?.and_then(|n| n.parse().ok()).unwrap_or(0);
            self.dire(&id, &Envoi::Demande { sujet: sujet.clone(), depuis }, vec![]);
            if let Some(p) = self.synchro.pairs.get_mut(&id) {
                p.suivis.insert(sujet);
            }
        }
        Ok(())
    }

    /// Envoie ce qui a changé aux appareils déjà à jour.
    fn pousser(&mut self) -> Res<()> {
        let n = self.base().dernier_numero()?;
        if n == self.synchro.numero {
            return Ok(());
        }
        self.synchro.numero = n;
        let l: Vec<(String, String, i64)> =
            self.synchro.pairs.iter().flat_map(|(id, p)| p.positions.iter().map(move |(s, n)| (id.clone(), s.clone(), *n))).collect();
        for (id, sujet, depuis) in l {
            self.envoyer_suite(&id, sujet, depuis, false)?;
        }
        Ok(())
    }

    fn envoyer_suite(&mut self, id: &str, sujet: String, depuis: i64, meme_vide: bool) -> Res<()> {
        let (articles, jusqua, fini) = self.base().suite(&sujet, depuis)?;
        if jusqua == depuis && !meme_vide {
            return Ok(());
        }
        if let Some(p) = self.synchro.pairs.get_mut(id) {
            // Pas fini : il demandera lui-même la suite, une fois ceci rangé.
            if fini {
                p.positions.insert(sujet.clone(), jusqua)
            } else {
                p.positions.remove(&sujet)
            };
        }
        self.dire(id, &Envoi::Lot { sujet, articles, jusqua, fini }, vec![]);
        Ok(())
    }

    /// Un geste à la fois : le suivant part quand le précédent est fait.
    fn confier_suivant(&mut self) -> Res<()> {
        let Some(p) = self.synchro.principal.clone().filter(|p| self.synchro.pairs.contains_key(p)) else { return Ok(()) };
        if self.synchro.geste_en_route.is_some() {
            return Ok(());
        }
        let sql = "SELECT n,geste,fichier FROM gestes ORDER BY n LIMIT 1";
        let g: Option<(i64, String, String)> = self.base().cx.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        let Some((n, g, fichier)) = g else { return Ok(()) };
        match serde_json::from_str(&g) {
            Ok(geste) => {
                let blob = if fichier.is_empty() { vec![] } else { self.medias().lire(&fichier).unwrap_or_default() };
                self.dire(&p, &Envoi::Geste { n, geste }, blob);
                self.synchro.geste_en_route = Some(n);
            }
            Err(_) => drop(self.base().cx.execute("DELETE FROM gestes WHERE n=?1", [n])?),
        }
        Ok(())
    }

    fn nouvelle(&mut self, n: Nouvelle, rel: &mut Releve) -> Res<()> {
        match n {
            Nouvelle::Appareils(l) => self.synchro.appareils = l,
            Nouvelle::Ticket(t, code) => {
                self.synchro.en_cours = false;
                if let Some(conv) = self.moi_meme().filter(|_| self.synchro.par_whatsapp) {
                    let local = crate::modele::id_local();
                    let texte = format!("Lazarus relie un de vos appareils. Ce message s'efface tout seul.\n\n{}", t.ecrire());
                    self.synchro.annonce = Some((local.clone(), None));
                    self.commander(Reseau::WhatsApp, Commande::Envoyer { conv, texte, local, media: None });
                }
                self.synchro.ticket = Some((t, code));
            }
            Nouvelle::Lie(nom) => {
                self.synchro.en_cours = false;
                (self.synchro.ticket, self.synchro.demande) = (None, None);
                // Relier un appareil, c'est vouloir tout y retrouver.
                self.base().cx.execute("DELETE FROM reglages WHERE cle LIKE 'synchro:refus:%'", [])?;
                self.effacer_annonce();
                rel.synchro.push(format!("Relié à « {nom} ». La synchronisation commence."));
            }
            Nouvelle::Echec(t) => {
                self.synchro.en_cours = false;
                rel.synchro.push(t);
            }
            Nouvelle::Ouverte(id) => {
                self.synchro.pairs.insert(id, Pair::default());
                (self.synchro.geste_en_route, self.synchro.numero) = (None, -1);
            }
            Nouvelle::Fermee(id) => {
                self.synchro.pairs.remove(&id);
                self.synchro.geste_en_route = None;
                // Les images attendues ne viendront plus.
                rel.medias_echec.extend(self.synchro.fichiers.drain());
            }
            Nouvelle::Recu { pair, texte, blob } => {
                if !self.synchro.pairs.contains_key(&pair) {
                    return Ok(());
                }
                match serde_json::from_str(&texte) {
                    Ok(e) => self.recevoir(&pair, e, blob, rel)?,
                    // Une version plus récente peut dire des choses inconnues ici.
                    Err(_) => log::warn!("synchro : message non compris"),
                }
            }
        }
        Ok(())
    }

    fn recevoir(&mut self, pair: &str, e: Envoi, blob: Vec<u8>, rel: &mut Releve) -> Res<()> {
        match e {
            Envoi::Bonjour(b) => self.connaitre(pair, b)?,
            Envoi::Demande { sujet, depuis } => {
                // Lazarus : seul l'appareil qui a les clés répond.
                if sujet != Reseau::Lazarus.cle() || self.base().a_les_cles() {
                    self.envoyer_suite(pair, sujet, depuis, true)?;
                }
            }
            Envoi::Lot { sujet, articles, jusqua, fini } => {
                let maitre = sujet == Reseau::Lazarus.cle();
                let suivi = self.synchro.pairs.get(pair).is_some_and(|p| p.suivis.contains(&sujet));
                if !suivi || (maitre && self.synchro.principal.as_deref() != Some(pair)) {
                    return Ok(());
                }
                let mut photos = vec![];
                for a in articles {
                    if let Article::Conversation { conv, avatar, .. } = &a
                        && maitre
                    {
                        photos.push((conv.clone(), avatar.clone()));
                    }
                    match self.base().integrer(&sujet, a, maitre) {
                        Ok(Some(m)) if recent(&m) => self.arrive(m, true, rel)?,
                        Ok(_) => {}
                        // Un élément refusé par la base ne doit pas bloquer tous les suivants.
                        Err(x) => log::error!("synchro : {x}"),
                    }
                }
                for (conv, avatar) in photos {
                    self.photo_du_principal(pair, conv, &avatar)?;
                }
                self.base().regler(&reglage(pair, &sujet), &jusqua.to_string())?;
                if !fini {
                    self.dire(pair, &Envoi::Demande { sujet, depuis: jusqua }, vec![]);
                }
            }
            Envoi::Compte(r) => {
                let r = Reseau::depuis_cle(&r);
                if let Some((r, donnees)) = r.and_then(|r| Some((r, self.synchro.comptes.as_ref()?.lire(r)?))) {
                    self.dire(pair, &Envoi::Acces { reseau: r.cle().into(), donnees }, vec![]);
                }
            }
            Envoi::Acces { reseau, donnees } => {
                let attendu = self.synchro.pairs.get(pair).is_some_and(|p| p.compte_demande);
                if let (Some(r), Some(c), true) = (Reseau::depuis_cle(&reseau), &self.synchro.comptes, attendu)
                    && !c.possede(r)
                    && c.poser(r, &donnees)
                {
                    self.commander(r, Commande::Connecter);
                }
            }
            Envoi::Fichier { reseau, conv, id } => {
                let f = Reseau::depuis_cle(&reseau).map(|r| IdConv::new(r, conv.clone()));
                let f = match f {
                    Some(c) if id.is_empty() => self.base().conversations()?.into_iter().find(|x| x.cle == c).and_then(|x| x.avatar),
                    Some(c) => self.base().message(&c, &id)?.and_then(|m| m.media?.fichier),
                    None => None,
                };
                let blob = f.and_then(|f| self.medias().lire(&f).ok()).unwrap_or_default();
                self.dire(pair, &Envoi::Contenu { reseau, conv, id }, blob);
            }
            Envoi::Contenu { reseau, conv, id } => {
                let Some(c) = Reseau::depuis_cle(&reseau).map(|r| IdConv::new(r, conv)) else { return Ok(()) };
                if !self.synchro.fichiers.remove(&(c.clone(), id.clone())) {
                    return Ok(());
                }
                match self.medias().ranger(c.reseau, &blob) {
                    Ok(f) if id.is_empty() => {
                        if let Some(ancien) = self.base().changer_avatar(&c, Some(&f))? {
                            self.medias().supprimer(&ancien);
                        }
                    }
                    Ok(f) => self.base().media_pret(&c, &id, &f)?,
                    Err(_) if id.is_empty() => {}
                    Err(_) => rel.medias_echec.push((c, id)),
                }
            }
            Envoi::Geste { n, geste } => {
                if self.base().a_les_cles() {
                    self.faire(geste, blob)?;
                    self.dire(pair, &Envoi::Fait { n }, vec![]);
                }
            }
            Envoi::Fait { n } => {
                self.base().cx.execute("DELETE FROM gestes WHERE n=?1", [n])?;
                self.synchro.geste_en_route = None;
            }
        }
        Ok(())
    }

    fn connaitre(&mut self, pair: &str, b: Bonjour) -> Res<()> {
        let cle = reglage(pair, "base");
        if self.base().reglage(&cle)?.is_some_and(|x| x != b.base) {
            self.base().cx.execute("DELETE FROM reglages WHERE cle LIKE ?1", [format!("synchro/{pair}/%")])?;
        }
        self.base().regler(&cle, &b.base)?;
        if b.lazarus && !self.base().a_les_cles() && !self.invite() {
            self.devenir_invite(pair)?;
        } else if !b.lazarus && self.synchro.principal.as_deref() == Some(pair) {
            // Le compte a été fermé là-bas.
            self.quitter_principal()?;
        }
        if self.synchro.principal.as_deref() == Some(pair) {
            self.ticket.clone_from(&b.ticket);
        }
        let ig = Reseau::Instagram;
        let demander =
            b.comptes.iter().any(|r| r.0 == ig.cle()) && !self.refuse(ig) && self.synchro.comptes.as_ref().is_some_and(|c| !c.possede(ig));
        let mut a_demander = false;
        if let Some(p) = self.synchro.pairs.get_mut(pair) {
            a_demander = demander && !p.compte_demande;
            p.compte_demande |= demander;
            p.recu = Some(b);
        }
        if a_demander {
            self.dire(pair, &Envoi::Compte(ig.cle().into()), vec![]);
        }
        Ok(())
    }

    fn refuse(&self, r: Reseau) -> bool {
        self.base().reglage(&format!("synchro:refus:{}", r.cle())).ok().flatten().is_some_and(|v| v == "1")
    }

    /// Passe par `pair` pour Lazarus, sauf si l'utilisateur a voulu s'en déconnecter ici.
    fn devenir_invite(&mut self, pair: &str) -> Res<()> {
        if self.refuse(Reseau::Lazarus) {
            return Ok(());
        }
        self.base().regler(PRINCIPAL, pair)?;
        self.synchro.principal = Some(pair.into());
        self.ticket = self.synchro.pairs.get(pair).and_then(|p| p.recu.as_ref()).and_then(|b| b.ticket.clone());
        Ok(())
    }

    /// Un autre de mes appareils a son propre compte Lazarus : son nom. Mes contacts me voient alors en double.
    pub fn double_compte(&self) -> Option<&str> {
        let a = self
            .synchro
            .appareils
            .iter()
            .find(|a| self.synchro.pairs.get(&a.id).and_then(|p| p.recu.as_ref()).is_some_and(|b| b.lazarus))?;
        self.base().a_les_cles().then_some(a.nom.as_str())
    }

    /// Ferme le compte Lazarus d'ici, conversations comprises, pour utiliser celui de l'autre appareil.
    pub fn adopter_compte(&mut self) -> Res<()> {
        if self.double_compte().is_none() {
            return Ok(());
        }
        self.deconnecter(Reseau::Lazarus)?;
        self.refuser_compte(Reseau::Lazarus, false)
    }

    /// Photo d'un contact Lazarus : redemandée quand son fichier a changé là-bas.
    fn photo_du_principal(&mut self, pair: &str, conv: String, avatar: &str) -> Res<()> {
        let (cle, c) = (reglage(pair, &format!("photo/{conv}")), IdConv::new(Reseau::Lazarus, conv));
        if self.base().reglage(&cle)?.unwrap_or_default() == avatar {
            return Ok(());
        }
        self.base().regler(&cle, avatar)?;
        if avatar.is_empty() {
            if let Some(f) = self.base().changer_avatar(&c, None)? {
                self.medias().supprimer(&f);
            }
        } else {
            self.demander_fichier(&c, "");
        }
        Ok(())
    }

    /// Exécute ici ce que l'invité a demandé. Refaire deux fois le même envoi est sans effet.
    fn faire(&mut self, g: Geste, blob: Vec<u8>) -> Res<()> {
        let l = Reseau::Lazarus;
        let cle = |c: &str| IdConv::new(l, c);
        match g {
            Geste::Envoyer { conv, id, texte, date, media } => {
                let c = cle(&conv);
                if self.base().message(&c, &id)?.is_some() || self.base().mort(l.cle(), &conv, &id)? {
                    return Ok(());
                }
                let attendu = media.is_some();
                let media = media.and_then(|p| {
                    let fichier = self.medias().ranger(l, &blob).ok()?;
                    let (largeur, hauteur) = (p.largeur, p.hauteur);
                    Some(Media { genre: Genre::depuis(p.genre)?, largeur, hauteur, reference: String::new(), fichier: Some(fichier) })
                });
                let m = Message { conv: c, id, auteur: String::new(), moi: true, texte, date, etat: Etat::EnCours, media };
                base::enregistrer_message(&self.base().cx, &m, false)?;
                // Sa pièce jointe s'est perdue : mieux vaut un échec visible qu'un message tronqué.
                if attendu && m.media.is_none() {
                    return self.base().accuser(&m.conv, &m.id, None, Etat::Echec);
                }
                self.commander(l, Commande::Envoyer { conv, texte: m.texte, local: m.id, media: m.media });
            }
            Geste::Retirer { conv, id } => self.base().retirer(l, Some(&conv), &id)?,
            Geste::Reagir { conv, id, emoji } => self.reagir(&cle(&conv), &id, &emoji)?,
            Geste::Supprimer { conv, id } => self.commander(l, Commande::Supprimer { conv, id }),
            Geste::Modifier { conv, id, texte } => self.commander(l, Commande::Modifier { conv, id, texte }),
            Geste::Lire { conv } => self.lire(&cle(&conv))?,
            Geste::Ajouter { ticket, origine } => {
                let origine = origine.and_then(|(r, c)| Some(IdConv::new(Reseau::depuis_cle(&r)?, c)));
                self.commander(l, Commande::AjouterContact(ticket, origine));
            }
            Geste::Accepter { conv } => self.commander(l, Commande::AccepterContact { conv }),
            Geste::Bloquer { conv } => self.commander(l, Commande::BloquerContact { conv }),
            Geste::Verifier { conv, oui } => self.base().verifier_contact(&conv, oui)?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
