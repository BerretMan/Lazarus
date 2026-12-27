//! Clés, sessions, contacts et file d'envoi. Chaque opération est une transaction unique : l'état de chiffrement
//! et le message sont écrits ensemble, avant tout envoi réseau et avant tout accusé au relais.
use crate::magasin::{self, DERNIER, EC, KYBER, Magasin, SIGNEE, adresse, empreinte};
use crate::piece::Piece;
use crate::{hasard, hex};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use lazarus_core::appel::Signal;
use lazarus_core::base::{self, Base, EtatContact};
use lazarus_core::modele::{Conversation, Etat, Genre, IdConv, Media, Message, Reseau, maintenant};
use lazarus_core::ticket::{Ticket, nettoyer_nom};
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

const JOUR: i64 = 86_400_000;
const ROTATION: i64 = 7 * JOUR;
/// Une ancienne clé reste acceptée tant que le relais peut encore livrer un message qui l'utilise.
const ANCIENNES: i64 = 45 * JOUR;
const RESERVE: u32 = 60;
const SEUIL: u32 = 20;
const MAX_CLAIR: usize = 65_536;
/// Une photo de profil part vers chaque contact : elle doit rester légère.
pub const MAX_PHOTO: usize = 5 * 1024 * 1024;
/// Messages accusés dans une seule enveloppe.
const MAX_LUS: usize = 500;
/// Genres d'enveloppes en file (`lz_envois.genre`).
const MESSAGE: i64 = 0;
const PHOTO: i64 = 1;
const ACCUSE: i64 = 2;
const GESTE: i64 = 3;
const APPEL: i64 = 4;
/// Genres de gestes (`lz_gestes_*.genre`).
const REAGIR: i64 = 1;
const MODIFIER: i64 = 2;
const SUPPRIMER: i64 = 3;
/// Gestes gardés par contact, en attente de leur message ou déjà appliqués.
const MAX_GESTES: usize = 100;
/// Le plus long emoji d'Unicode tient en 35 octets.
const MAX_EMOJI: usize = 64;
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

#[derive(Clone)]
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
    /// Photo de profil ou accusé : un refus du relais n'a pas à déranger l'utilisateur.
    pub discret: bool,
    /// Réaction, modification ou suppression.
    pub geste: bool,
    /// Ouverture ou fermeture d'un appel.
    pub appel: bool,
}

/// Fichier à déposer sur le relais avant son enveloppe.
pub struct Depot {
    pub n: i64,
    pub contact: String,
    pub local: Option<String>,
    pub piece: Piece,
    pub fichier: String,
    pub faits: usize,
    pub adresse: Adresse,
}

/// Ce qu'on envoie à un contact.
#[derive(Clone, Copy)]
pub enum Quoi<'a> {
    /// Simple prise de contact.
    Bonjour,
    Texte(&'a str),
    Fichier {
        legende: &'a str,
        media: &'a Media,
        piece: &'a Piece,
    },
    /// Ma photo de profil (nom local et pièce), ou son retrait.
    Photo {
        version: &'a str,
        photo: Option<(&'a str, &'a Piece)>,
    },
    /// Réaction, modification ou suppression ; `message` est l'identifiant local.
    Geste {
        message: &'a str,
        action: Action<'a>,
    },
    /// Accusé de lecture de tout ce qui a été lu et pas encore accusé.
    Lus,
    /// Ouvre ou ferme un appel.
    Appel(&'a Signal),
}

#[derive(Clone, Copy)]
pub enum Action<'a> {
    /// Vide : retire ma réaction.
    Reagir(&'a str),
    Modifier(&'a str),
    Supprimer,
}

impl Action<'_> {
    fn ligne(&self) -> (i64, &str) {
        match self {
            Action::Reagir(e) => (REAGIR, e),
            Action::Modifier(t) => (MODIFIER, t),
            Action::Supprimer => (SUPPRIMER, ""),
        }
    }
}

/// Message resté sans suite après un arrêt.
pub struct Orphelin {
    pub contact: String,
    pub local: String,
    pub texte: String,
    pub media: Option<Media>,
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
    /// Un contact a retiré sa photo ; nom du fichier devenu inutile.
    SansPhoto(Option<String>),
    /// D'un contact accepté ; le nombre est l'âge en millisecondes.
    Appel(String, Signal, i64),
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
    // Champs ajoutés après la première version, qui les ignore : ne jamais les rendre obligatoires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fichier: Option<Joint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    photo: Option<Photo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lus: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    geste: Option<Geste>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    appel: Option<Signal>,
}

/// `id` est le `Contenu::id` du message visé : les deux côtés le connaissent depuis la première version.
#[derive(Serialize, Deserialize)]
struct Geste {
    id: String,
    /// Le message visé est de celui qui fait le geste.
    mien: bool,
    n: i64,
    genre: i64,
    valeur: String,
}

impl Geste {
    fn valide(&self) -> bool {
        id_valide(&self.id)
            && match self.genre {
                REAGIR => emoji_valide(&self.valeur),
                // Seul l'auteur d'un message y touche. Le préfixe local en découle (`cible`) : prétendre être
                // l'auteur d'un des miens ne désigne qu'un message reçu de lui.
                MODIFIER | SUPPRIMER => self.mien,
                _ => false,
            }
    }

    fn cible(&self) -> String {
        format!("{}{}", if self.mien { "r:" } else { "local:" }, self.id)
    }
}

fn id_valide(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|x| x.is_ascii_alphanumeric())
}

/// Sans liste d'emojis à tenir à jour : court, sans lettre latine, espace, ni caractère invisible qui retourne le texte.
fn emoji_valide(e: &str) -> bool {
    let interdit = |c: char| {
        c.is_control() || c.is_whitespace() || c.is_ascii_alphabetic() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    e.len() <= MAX_EMOJI && !e.chars().any(interdit)
}

#[derive(Serialize, Deserialize)]
struct Joint {
    piece: Piece,
    genre: i64,
    largeur: u32,
    hauteur: u32,
    legende: String,
}

/// `piece` absente : photo retirée.
#[derive(Serialize, Deserialize)]
struct Photo {
    piece: Option<Piece>,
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
    /// Ses méthodes, appelées pendant une transaction du coffre, en font partie : c'est la même connexion.
    b: Base,
}

impl Coffre {
    /// Même fichier que l'historique : une seule transaction couvre la session et le message.
    pub fn ouvrir(fichier: &Path) -> rusqlite::Result<Self> {
        let b = Base::ouvrir(fichier)?;
        magasin::preparer(&b.cx)?;
        Ok(Self { b })
    }

    fn tx(&self) -> rusqlite::Result<Transaction<'_>> {
        Transaction::new_unchecked(&self.b.cx, TransactionBehavior::Immediate)
    }

    /// Compte déclaré auprès du relais.
    pub fn compte(&self) -> rusqlite::Result<Option<Compte>> {
        self.b
            .cx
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
        // Ma photo reste : elle a pu être choisie avant de créer le compte.
        for t in magasin::TABLES.iter().filter(|t| **t != "lz_photo") {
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
        self.b.cx.execute("UPDATE lz_compte SET boite=?1", [boite])?;
        Ok(())
    }

    /// Clés à publier s'il en manque ou si les clés signées ont vieilli.
    pub fn renouveler(&mut self, ec: u32, kyber: u32) -> Res<Option<Value>> {
        let t = maintenant();
        let rotation: i64 = self.b.cx.query_row("SELECT rotation FROM lz_compte", [], |r| r.get(0))?;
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
        self.b.cx.execute("UPDATE lz_compte SET rotation=?1", [maintenant()])?;
        Ok(())
    }

    pub fn ticket(&self) -> Res<Ticket> {
        ticket(&self.b.cx)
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
        let n = self.b.cx.execute("UPDATE contacts SET etat=?2 WHERE id=?1 AND boite<>''", params![id, EtatContact::Accepte as i64])?;
        if n == 0 { refus("Ce contact n'a pas donné son adresse.") } else { Ok(()) }
    }

    /// Efface tout ce qui vient du contact ; rend les fichiers locaux à supprimer.
    pub fn bloquer(&mut self, id: &str) -> Res<Vec<String>> {
        let tx = self.tx()?;
        let lz = Reseau::Lazarus.cle();
        tx.execute("UPDATE contacts SET etat=?2 WHERE id=?1", params![id, EtatContact::Bloque as i64])?;
        // Ce qui n'a pas été téléchargé attend encore sur le relais.
        let mut references = textes(&tx, "SELECT m_ref FROM messages WHERE reseau=?1 AND conv=?2 AND moi=0 AND m_ref<>''", [lz, id])?;
        references.extend(textes(&tx, "SELECT piece FROM lz_photos_recues WHERE contact=?1", [id])?);
        for p in references.iter().filter_map(|r| lire_piece(r)) {
            a_effacer(&tx, &p.id)?;
        }
        let mut fichiers = textes(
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
        // La même image a pu être envoyée aussi à quelqu'un d'autre.
        let encore: HashSet<String> = textes(&tx, "SELECT DISTINCT m_fichier FROM messages WHERE m_fichier<>''", [])?.into_iter().collect();
        fichiers.retain(|f| !f.is_empty() && !encore.contains(f));
        tx.commit()?;
        Ok(fichiers)
    }

    pub fn adresse(&self, id: &str) -> Res<Adresse> {
        let sql = "SELECT relais,boite,depot FROM contacts WHERE id=?1 AND etat=?2 AND boite<>''";
        let lire = |r: &rusqlite::Row<'_>| Ok(Adresse { relais: r.get(0)?, boite: r.get(1)?, depot: r.get(2)? });
        match self.b.cx.query_row(sql, params![id, EtatContact::Accepte as i64], lire).optional()? {
            Some(a) => Ok(a),
            None => refus("Ce contact n'est pas accepté."),
        }
    }

    /// Chiffre et met en file ; rend faux s'il n'y avait rien à faire. Rappelée avec le même `local`, ne fait rien de plus.
    pub fn chiffrer(&mut self, contact: &str, quoi: Quoi<'_>, local: Option<&str>, paquet: Option<&Paquet>) -> Res<bool> {
        self.adresse(contact)?;
        let tx = self.tx()?;
        let lz = Reseau::Lazarus.cle();
        if let Some(l) = local {
            let deja = "SELECT EXISTS(SELECT 1 FROM lz_envois WHERE local=?1)
                OR EXISTS(SELECT 1 FROM messages WHERE reseau=?2 AND conv=?3 AND id=?1 AND etat>=?4)";
            if tx.query_row(deja, params![l, lz, contact, Etat::Envoye as i64], |r| r.get(0))? {
                return Ok(false);
            }
        }
        let mut lus = vec![];
        if let Quoi::Lus = quoi {
            // Un message reçu passe à « Lu » une fois accusé. Un non-lu : il est arrivé après que l'utilisateur a regardé.
            lus = textes(
                &tx,
                &format!(
                    "SELECT m.id FROM messages m JOIN conversations c ON c.reseau=m.reseau AND c.id=m.conv
                     WHERE m.reseau=?1 AND m.conv=?2 AND c.non_lus=0 AND m.moi=0 AND m.etat={} AND m.id LIKE 'r:%'
                     ORDER BY m.date DESC LIMIT {MAX_LUS}",
                    Etat::Envoye as i64
                ),
                [lz, contact],
            )?;
            if lus.is_empty() {
                return Ok(false);
            }
        }
        let geste = match quoi {
            Quoi::Geste { message, action } => match preparer_geste(&tx, contact, message, action)? {
                Some(g) => Some((message, g)),
                None => return Ok(false),
            },
            _ => None,
        };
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
            texte: match quoi {
                Quoi::Texte(t) => Some(t.to_string()),
                // Lu seulement par une version qui ne connaît pas `fichier`.
                Quoi::Fichier { legende, media, .. } => {
                    Some(format!("{legende}\n[{} : mettez Lazarus à jour pour l'ouvrir]", media.genre.nom()).trim().into())
                }
                // Lu, lui aussi, par une version qui ne connaît pas les appels.
                Quoi::Appel(s) if s.offre.is_some() => Some("[appel vocal : mettez Lazarus à jour pour répondre]".into()),
                _ => None,
            },
            ticket: if connu { None } else { Some(ticket(&tx)?.ecrire()) },
            fichier: match quoi {
                Quoi::Fichier { legende, media: m, piece } => Some(Joint {
                    piece: piece.clone(),
                    genre: m.genre as i64,
                    largeur: m.largeur,
                    hauteur: m.hauteur,
                    legende: legende.into(),
                }),
                _ => None,
            },
            photo: match quoi {
                Quoi::Photo { photo, .. } => Some(Photo { piece: photo.map(|(_, p)| p.clone()) }),
                _ => None,
            },
            lus: lus.iter().filter_map(|l| l.strip_prefix("r:")).map(str::to_string).collect(),
            geste: geste.as_ref().map(|(_, g)| Geste { id: g.id.clone(), valeur: g.valeur.clone(), ..*g }),
            appel: if let Quoi::Appel(s) = quoi { Some(s.clone()) } else { None },
        };
        let clair = serde_json::to_vec(&c).map_err(|e| Erreur::Refus(e.to_string()))?;
        let Some(clair) = completer(clair) else { return refus("Message trop long. Coupez-le en plusieurs parties.") };
        let srv = ServerCertificate::new(1, *cles.public_key(), cles.private_key(), &mut rng)?;
        let cert = SenderCertificate::new(moi, None, *cles.public_key(), a.device_id(), FIN_CERTIFICAT, srv, cles.private_key(), &mut rng)?;
        let env = prete(sealed_sender_encrypt(&b, &cert, &clair, &mut s, &mut i, now, &mut rng))?;
        let genre = match quoi {
            Quoi::Photo { .. } => PHOTO,
            Quoi::Lus => ACCUSE,
            Quoi::Geste { .. } => GESTE,
            Quoi::Appel(_) => APPEL,
            _ => MESSAGE,
        };
        tx.execute(
            "INSERT INTO lz_envois(contact,local,enveloppe,corps,genre) VALUES(?1,?2,?3,?4,?5)",
            params![contact, local, hex(&hasard::<16>()), B64.encode(env), genre],
        )?;
        let n = tx.last_insert_rowid();
        let a_deposer = match quoi {
            Quoi::Fichier { media, piece, .. } => Some((media.fichier.as_deref().unwrap_or_default(), piece)),
            Quoi::Photo { photo, .. } => photo,
            _ => None,
        };
        if let Some((fichier, piece)) = a_deposer {
            tx.execute("INSERT INTO lz_pieces(envoi,piece,fichier) VALUES(?1,?2,?3)", params![n, ecrire_piece(piece), fichier])?;
            // Retenu pour pouvoir l'effacer du relais si je supprime le message.
            let sql = "UPDATE messages SET m_ref=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND moi=1";
            tx.execute(sql, params![lz, contact, local, piece.id])?;
        }
        if let Some((message, g)) = &geste {
            tx.execute("INSERT INTO lz_gestes_envoyes VALUES(?1,?2,?3,?4)", params![n, message, g.genre, g.valeur])?;
        }
        if let Quoi::Photo { version, .. } = quoi {
            tx.execute("INSERT OR REPLACE INTO lz_photos_envoyees VALUES(?1,?2)", [contact, version])?;
        }
        for l in &lus {
            let sql = "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND id=?3";
            tx.execute(sql, params![lz, contact, l, Etat::Lu as i64])?;
        }
        securiser(&tx, contact)?;
        tx.commit()?;
        Ok(true)
    }

    /// Enveloppes prêtes : celles dont le fichier n'est pas encore déposé attendent.
    pub fn envois(&self) -> Res<Vec<Envoi>> {
        let mut s = self.b.cx.prepare_cached(
            "SELECT e.n,e.contact,e.local,e.enveloppe,e.corps,c.relais,c.boite,c.depot,e.genre
             FROM lz_envois e JOIN contacts c ON c.id=e.contact
             WHERE NOT EXISTS(SELECT 1 FROM lz_pieces p WHERE p.envoi=e.n) ORDER BY e.n LIMIT 1000",
        )?;
        let l = s.query_map([], |r| {
            Ok(Envoi {
                n: r.get(0)?,
                contact: r.get(1)?,
                local: r.get(2)?,
                enveloppe: r.get(3)?,
                corps: r.get(4)?,
                adresse: Adresse { relais: r.get(5)?, boite: r.get(6)?, depot: r.get(7)? },
                discret: matches!(r.get(8)?, PHOTO | ACCUSE),
                geste: r.get::<_, i64>(8)? == GESTE,
                appel: r.get::<_, i64>(8)? == APPEL,
            })
        })?;
        Ok(l.collect::<rusqlite::Result<_>>()?)
    }

    /// Fin d'un envoi. L'état du message change avec la file : un arrêt juste après ne le fait pas repartir.
    pub fn retirer(&mut self, n: i64, etat: Etat) -> Res<()> {
        let tx = self.tx()?;
        let lu = tx
            .query_row("SELECT contact,local,genre FROM lz_envois WHERE n=?1", [n], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?))
            })
            .optional()?;
        let Some((contact, local, genre)) = lu else { return Ok(()) };
        tx.execute("DELETE FROM lz_envois WHERE n=?1", [n])?;
        tx.execute("DELETE FROM lz_pieces WHERE envoi=?1", [n])?;
        if let Some(l) = local {
            let sql = "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND etat=?5";
            tx.execute(sql, params![Reseau::Lazarus.cle(), contact, l, etat as i64, Etat::EnCours as i64])?;
        }
        if genre == GESTE {
            self.finir_geste(&tx, &contact, n, etat)?;
        }
        if genre == PHOTO && etat == Etat::Echec {
            // Nouvel essai à la prochaine connexion.
            tx.execute("DELETE FROM lz_photos_envoyees WHERE contact=?1", [contact])?;
        }
        Ok(tx.commit()?)
    }

    /// Une modification ou une suppression n'apparaît ici qu'une fois confiée au relais : ce qu'on voit est ce que
    /// l'autre recevra. Une réaction est déjà affichée ; on la retire si elle n'est pas partie.
    fn finir_geste(&self, tx: &Connection, contact: &str, envoi: i64, etat: Etat) -> Res<()> {
        let sql = "DELETE FROM lz_gestes_envoyes WHERE envoi=?1 RETURNING message,genre,valeur";
        let lu = tx.query_row(sql, [envoi], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))).optional()?;
        let Some((message, genre, valeur)) = lu else { return Ok(()) };
        let conv = IdConv::new(Reseau::Lazarus, contact);
        match (genre, etat) {
            (REAGIR, Etat::Echec) if dernier_geste(tx, contact, &message, REAGIR)?.is_none() => self.b.reagir(&conv, &message, "", "")?,
            (MODIFIER, Etat::Envoye) => self.b.modifier(&conv, &message, &valeur)?,
            (SUPPRIMER, Etat::Envoye) => {
                // Le message attend peut-être encore son fichier : il n'a plus à partir.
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
                if let Some(id) = m_ref.filter(|r| octets::<16>(r).is_some()) {
                    a_retirer(tx, contact, &id)?;
                }
                self.b.retirer(Reseau::Lazarus, Some(contact), &message)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Fichier déposé chez un contact et devenu sans objet.
    pub fn prevoir_retrait(&mut self, contact: &str, id: &str) -> Res<()> {
        a_retirer(&self.b.cx, contact, id)
    }

    pub fn retraits(&self) -> Res<Vec<(String, String, Adresse)>> {
        let mut s = self.b.cx.prepare_cached(
            "SELECT r.contact,r.id,c.relais,c.boite,c.depot FROM lz_retraits r JOIN contacts c ON c.id=r.contact WHERE c.etat=?1 LIMIT 100",
        )?;
        let l = s.query_map([EtatContact::Accepte as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, Adresse { relais: r.get(2)?, boite: r.get(3)?, depot: r.get(4)? }))
        })?;
        Ok(l.collect::<rusqlite::Result<_>>()?)
    }

    pub fn retrait_fait(&mut self, contact: &str, id: &str) -> Res<()> {
        self.b.cx.execute("DELETE FROM lz_retraits WHERE contact=?1 AND id=?2", [contact, id])?;
        Ok(())
    }

    /// Applique un geste reçu d'un contact accepté, ou le garde s'il devance son message.
    fn recevoir_geste(&self, tx: &Connection, de: &str, g: &Geste) -> Res<()> {
        let cible = g.cible();
        let sql = "SELECT EXISTS(SELECT 1 FROM lz_gestes_recus WHERE contact=?1 AND message=?2 AND (genre=?3 OR (genre=?4 AND n>?5)))";
        if tx.query_row(sql, params![de, cible, SUPPRIMER, g.genre, g.n], |r| r.get(0))? {
            return Ok(());
        }
        let conv = IdConv::new(Reseau::Lazarus, de);
        let m = self.b.message(&conv, &cible)?;
        match &m {
            Some(m) => self.appliquer_geste(tx, m, g.genre, &g.valeur)?,
            // Un message à moi que je n'ai plus : rien à attendre.
            None if !g.mien => return Ok(()),
            None => {}
        }
        if g.genre == SUPPRIMER {
            tx.execute("DELETE FROM lz_gestes_recus WHERE contact=?1 AND message=?2", [de, &cible])?;
        }
        let valeur = if m.is_some() { "" } else { &g.valeur };
        tx.execute("INSERT OR REPLACE INTO lz_gestes_recus VALUES(?1,?2,?3,?4,?5)", params![de, cible, g.genre, g.n, valeur])?;
        let sql = "DELETE FROM lz_gestes_recus WHERE contact=?1 AND rowid NOT IN
                   (SELECT rowid FROM lz_gestes_recus WHERE contact=?1 ORDER BY rowid DESC LIMIT ?2)";
        tx.execute(sql, params![de, MAX_GESTES as i64])?;
        Ok(())
    }

    fn appliquer_geste(&self, tx: &Connection, m: &Message, genre: i64, valeur: &str) -> Res<()> {
        match genre {
            REAGIR => self.b.reagir(&m.conv, &m.id, &m.conv.id, valeur)?,
            // Seule une légende peut devenir vide.
            MODIFIER if !valeur.is_empty() || m.media.is_some() => self.b.modifier(&m.conv, &m.id, valeur)?,
            SUPPRIMER => {
                if let Some(p) = m.media.as_ref().and_then(|k| lire_piece(&k.reference)) {
                    a_effacer(tx, &p.id)?;
                }
                // Pas encore vu : il ne compte plus parmi les non-lus.
                tx.execute(
                    "UPDATE conversations SET non_lus=non_lus-1 WHERE reseau=?1 AND id=?2 AND non_lus>
                     (SELECT count(*) FROM messages WHERE reseau=?1 AND conv=?2 AND moi=0 AND (date>?3 OR (date=?3 AND id>?4)))",
                    params![Reseau::Lazarus.cle(), m.conv.id, m.date, m.id],
                )?;
                self.b.retirer(Reseau::Lazarus, Some(&m.conv.id), &m.id)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Messages enregistrés par l'appli mais jamais mis en file (arrêt entre les deux). Les reprendre est sans risque :
    /// leur identifiant ne change pas, le destinataire écarte un doublon.
    pub fn orphelins(&self) -> Res<Vec<Orphelin>> {
        let mut s = self.b.cx.prepare_cached(
            "SELECT m.conv,m.id,m.texte,m.m_genre,m.m_large,m.m_haut,m.m_fichier FROM messages m JOIN contacts c ON c.id=m.conv AND c.etat=?3
             WHERE m.reseau=?1 AND m.moi=1 AND m.etat=?2 AND NOT EXISTS(SELECT 1 FROM lz_envois e WHERE e.local=m.id) ORDER BY m.date",
        )?;
        let l = s.query_map(params![Reseau::Lazarus.cle(), Etat::EnCours as i64, EtatContact::Accepte as i64], |r| {
            let media = match Genre::depuis(r.get(3)?) {
                Some(genre) => {
                    Some(Media { genre, largeur: r.get(4)?, hauteur: r.get(5)?, reference: String::new(), fichier: Some(r.get(6)?) })
                }
                None => None,
            };
            Ok(Orphelin { contact: r.get(0)?, local: r.get(1)?, texte: r.get(2)?, media })
        })?;
        Ok(l.collect::<rusqlite::Result<_>>()?)
    }

    /// Prochain fichier à déposer, messages d'abord. `morts` : relais à laisser de côté pour l'instant.
    pub fn prochain_depot(&self, morts: &HashSet<String>) -> Res<Option<Depot>> {
        let mut s = self.b.cx.prepare_cached(
            "SELECT e.n,e.contact,e.local,p.piece,p.fichier,p.faits,c.relais,c.boite,c.depot
             FROM lz_pieces p JOIN lz_envois e ON e.n=p.envoi JOIN contacts c ON c.id=e.contact ORDER BY e.genre, e.n",
        )?;
        let mut l = s.query([])?;
        while let Some(r) = l.next()? {
            let adresse = Adresse { relais: r.get(6)?, boite: r.get(7)?, depot: r.get(8)? };
            if morts.contains(&adresse.relais) {
                continue;
            }
            let Some(piece) = lire_piece(&r.get::<_, String>(3)?) else { return Err(Erreur::Base("fichier en file illisible".into())) };
            return Ok(Some(Depot {
                n: r.get(0)?,
                contact: r.get(1)?,
                local: r.get(2)?,
                piece,
                fichier: r.get(4)?,
                faits: r.get::<_, u32>(5)? as usize,
                adresse,
            }));
        }
        Ok(None)
    }

    /// Note l'avancement ; faux si l'envoi a été abandonné entre-temps (contact bloqué, photo remplacée).
    pub fn morceau_depose(&mut self, n: i64, faits: usize) -> Res<bool> {
        Ok(self.b.cx.execute("UPDATE lz_pieces SET faits=?2 WHERE envoi=?1", params![n, faits as u32])? > 0)
    }

    /// Le fichier est entier sur le relais : son enveloppe peut partir.
    pub fn fichier_depose(&mut self, n: i64) -> Res<()> {
        self.b.cx.execute("DELETE FROM lz_pieces WHERE envoi=?1", [n])?;
        Ok(())
    }

    /// Pièce d'un message reçu, lue dans la base et non dans la demande. `None` : rien à télécharger, ou contact non accepté.
    pub fn media_a_charger(&self, contact: &str, id: &str) -> Res<Option<Piece>> {
        let sql = "SELECT m.m_ref FROM messages m JOIN contacts c ON c.id=m.conv
                   WHERE m.reseau=?1 AND m.conv=?2 AND m.id=?3 AND m.moi=0 AND m.m_fichier='' AND c.etat=?4";
        let r: Option<String> =
            self.b.cx.query_row(sql, params![Reseau::Lazarus.cle(), contact, id, EtatContact::Accepte as i64], |r| r.get(0)).optional()?;
        Ok(r.as_deref().and_then(lire_piece))
    }

    /// Fichier local d'un message, s'il est déjà là.
    pub fn media_present(&self, contact: &str, id: &str) -> Res<Option<String>> {
        let sql = "SELECT m_fichier FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3 AND m_fichier<>''";
        Ok(self.b.cx.query_row(sql, params![Reseau::Lazarus.cle(), contact, id], |r| r.get(0)).optional()?)
    }

    /// Range le fichier téléchargé, oublie sa clé et prévoit son effacement du relais. Faux si le message n'existe plus.
    pub fn media_charge(&mut self, contact: &str, id: &str, piece: &Piece, fichier: &str) -> Res<bool> {
        let tx = self.tx()?;
        let sql = "UPDATE messages SET m_fichier=?4,m_ref='' WHERE reseau=?1 AND conv=?2 AND id=?3 AND moi=0 AND m_fichier=''";
        if tx.execute(sql, params![Reseau::Lazarus.cle(), contact, id, fichier])? == 0 {
            return Ok(false);
        }
        a_effacer(&tx, &piece.id)?;
        tx.commit()?;
        Ok(true)
    }

    /// Ma photo : nom local et empreinte. `None` si je n'en ai pas.
    pub fn ma_photo(&self) -> Res<Option<(String, String)>> {
        Ok(self.b.cx.query_row("SELECT fichier,version FROM lz_photo", [], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    pub fn changer_photo(&mut self, photo: Option<(&str, &str)>) -> Res<()> {
        let avant = self.ma_photo()?.map(|p| p.1);
        let tx = self.tx()?;
        if avant.as_deref() != photo.map(|p| p.1) {
            // L'ancienne photo n'a plus à partir.
            tx.execute("DELETE FROM lz_envois WHERE genre=?1 AND n IN (SELECT envoi FROM lz_pieces)", [PHOTO])?;
            tx.execute("DELETE FROM lz_pieces WHERE envoi NOT IN (SELECT n FROM lz_envois)", [])?;
        }
        match photo {
            Some((f, v)) => tx.execute("INSERT OR REPLACE INTO lz_photo VALUES(1,?1,?2)", [f, v])?,
            None => tx.execute("DELETE FROM lz_photo", [])?,
        };
        Ok(tx.commit()?)
    }

    /// Contacts acceptés qui n'ont pas ma photo actuelle.
    pub fn contacts_sans_ma_photo(&self) -> Res<Vec<String>> {
        textes(
            &self.b.cx,
            &format!(
                "SELECT c.id FROM contacts c LEFT JOIN lz_photos_envoyees p ON p.contact=c.id
                 WHERE c.etat={} AND c.boite<>'' AND ifnull(p.version,'')<>ifnull((SELECT version FROM lz_photo),'')",
                EtatContact::Accepte as i64
            ),
            [],
        )
    }

    /// Photos annoncées par des contacts acceptés, pas encore téléchargées.
    pub fn photos_a_charger(&self) -> Res<Vec<(String, Piece)>> {
        let mut s = self.b.cx.prepare_cached(
            "SELECT p.contact,p.piece FROM lz_photos_recues p JOIN contacts c ON c.id=p.contact WHERE c.etat=?1 AND p.piece<>''",
        )?;
        let l = s.query_map([EtatContact::Accepte as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let l: Vec<_> = l.collect::<rusqlite::Result<_>>()?;
        Ok(l.into_iter().filter_map(|(c, p)| Some((c, lire_piece(&p)?))).collect())
    }

    /// Fin du téléchargement d'une photo ; `fichier` absent : introuvable ou refusée, on n'essaie plus.
    /// Rend le fichier local devenu inutile : l'ancien, ou le nouveau si une autre photo l'a remplacé entre-temps.
    pub fn photo_chargee(&mut self, contact: &str, piece: &Piece, fichier: Option<&str>) -> Res<Option<String>> {
        let tx = self.tx()?;
        let n = tx.execute("UPDATE lz_photos_recues SET piece='' WHERE contact=?1 AND piece=?2", [contact, &ecrire_piece(piece)])?;
        let (Some(f), true) = (fichier, n > 0) else {
            tx.commit()?;
            return Ok(fichier.map(str::to_string));
        };
        a_effacer(&tx, &piece.id)?;
        let ancien = changer_avatar(&tx, contact, f)?;
        tx.commit()?;
        Ok(ancien)
    }

    /// Conversations déjà lues dont l'autre n'a pas reçu l'accusé (lues hors ligne).
    pub fn lus_a_accuser(&self) -> Res<Vec<String>> {
        textes(
            &self.b.cx,
            &format!(
                "SELECT v.id FROM conversations v JOIN contacts c ON c.id=v.id AND c.etat={}
                 WHERE v.reseau=?1 AND v.non_lus=0
                   AND EXISTS(SELECT 1 FROM messages m WHERE m.reseau=?1 AND m.conv=v.id AND m.moi=0 AND m.etat={} AND m.id LIKE 'r:%')",
                EtatContact::Accepte as i64,
                Etat::Envoye as i64
            ),
            [Reseau::Lazarus.cle()],
        )
    }

    /// Fichiers à effacer du relais.
    pub fn effacements(&self) -> Res<Vec<String>> {
        textes(&self.b.cx, "SELECT id FROM lz_effacements LIMIT 100", [])
    }

    pub fn efface(&mut self, id: &str) -> Res<()> {
        self.b.cx.execute("DELETE FROM lz_effacements WHERE id=?1", [id])?;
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
        if c.v != 1 || !id_valide(&c.id) {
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
        let date = c.date.clamp(0, maintenant()); // une horloge en avance ne doit pas rester en bas du fil
        if avant == Some(EtatContact::Accepte) {
            for l in &c.lus {
                let sql = "UPDATE messages SET etat=?4 WHERE reseau=?1 AND conv=?2 AND id=?3 AND moi=1";
                tx.execute(sql, params![Reseau::Lazarus.cle(), de, format!("local:{l}"), Etat::Lu as i64])?;
            }
        }
        if let Some(g) = c.geste.filter(|g| avant == Some(EtatContact::Accepte) && g.valide()) {
            self.recevoir_geste(&tx, &de, &g)?;
        }
        // Retenue même d'un inconnu, mais téléchargée seulement une fois accepté.
        if let Some(p) = c.photo.filter(|p| p.piece.as_ref().is_none_or(|p| p.valide() && p.taille() <= MAX_PHOTO)) {
            let sql = "SELECT date,piece FROM lz_photos_recues WHERE contact=?1";
            let vue: Option<(i64, String)> = tx.query_row(sql, [&de], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            if vue.as_ref().is_none_or(|v| v.0 <= date) {
                if let Some(p) = vue.and_then(|v| lire_piece(&v.1)) {
                    a_effacer(&tx, &p.id)?;
                }
                let piece = p.piece.as_ref().map(ecrire_piece).unwrap_or_default();
                tx.execute("INSERT OR REPLACE INTO lz_photos_recues VALUES(?1,?2,?3)", params![de, date, piece])?;
                if p.piece.is_none() && avant.is_some() {
                    recu = Recu::SansPhoto(changer_avatar(&tx, &de, "")?);
                }
            }
        }
        // Un inconnu ne fait pas sonner. Le texte d'un appel ne s'adresse qu'aux anciennes versions.
        if let Some(s) = c.appel {
            tx.commit()?;
            let sonne = avant == Some(EtatContact::Accepte) && s.valide();
            return Ok(if sonne { Recu::Appel(de, s, maintenant() - c.date) } else { recu });
        }
        // Un genre inconnu vient d'une version plus récente : `texte` dit alors quoi faire.
        let joint = c.fichier.and_then(|j| Some((Genre::depuis(j.genre)?, j))).filter(|(_, j)| j.piece.valide());
        let (texte, media) = match joint {
            Some((genre, j)) => {
                let reference = ecrire_piece(&j.piece);
                (Some(j.legende), Some(Media { genre, largeur: j.largeur, hauteur: j.hauteur, reference, fichier: None }))
            }
            None => (c.texte, None),
        };
        if let Some(texte) = texte {
            let mut msg = Message {
                conv: IdConv::new(Reseau::Lazarus, &*de),
                id: format!("r:{}", c.id),
                auteur: nom,
                moi: false,
                texte,
                date,
                etat: Etat::Envoye,
                media,
            };
            let gestes: Vec<(i64, String)> = tx
                .prepare_cached("SELECT genre,valeur FROM lz_gestes_recus WHERE contact=?1 AND message=?2")?
                .query_map([&de, &msg.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            if gestes.iter().any(|g| g.0 == SUPPRIMER) {
                // Supprimé avant d'arriver : il n'aura jamais existé ici.
                if let Some(p) = msg.media.as_ref().and_then(|k| lire_piece(&k.reference)) {
                    a_effacer(&tx, &p.id)?;
                }
            } else if base::enregistrer_message(&tx, &msg, true)? {
                for (genre, valeur) in &gestes {
                    self.appliquer_geste(&tx, &msg, *genre, valeur)?;
                }
                tx.execute("UPDATE lz_gestes_recus SET valeur='' WHERE contact=?1 AND message=?2", [&de, &msg.id])?;
                if let Some(m) = self.b.message(&msg.conv, &msg.id)? {
                    msg = m;
                }
                if avant.is_some() {
                    recu = Recu::Message(msg);
                }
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

/// Vérifie le droit de faire ce geste et lui donne son rang. `None` : déjà en route, ou sans effet.
fn preparer_geste(cx: &Connection, contact: &str, message: &str, action: Action<'_>) -> Res<Option<Geste>> {
    let (genre, valeur) = action.ligne();
    let sql = "SELECT moi,etat,texte,m_genre FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3";
    let lu = cx
        .query_row(sql, params![Reseau::Lazarus.cle(), contact, message], |r| {
            Ok((r.get::<_, bool>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?))
        })
        .optional()?;
    let Some((mien, etat, texte, media)) = lu else { return refus("Ce message n'existe plus.") };
    let id = message.strip_prefix(if mien { "local:" } else { "r:" }).filter(|id| id_valide(id));
    let Some(id) = id else { return refus("Ce message ne peut pas être changé.") };
    if etat == Etat::Echec as i64 {
        return refus("Ce message n'est pas parti.");
    }
    if genre != REAGIR && !mien {
        return refus("Seul l'auteur d'un message peut le changer.");
    }
    if genre == REAGIR && !emoji_valide(valeur) {
        return refus("Cette réaction n'est pas un emoji.");
    }
    let valeur = if genre == MODIFIER { valeur.trim() } else { valeur };
    if genre == MODIFIER && valeur.is_empty() && media == 0 {
        return refus("Un message ne peut pas devenir vide. Supprimez-le plutôt.");
    }
    if dernier_geste(cx, contact, message, SUPPRIMER)?.is_some() {
        return Ok(None);
    }
    match dernier_geste(cx, contact, message, genre)? {
        Some(v) if v == valeur => return Ok(None),
        None if genre == MODIFIER && valeur == texte => return Ok(None),
        _ => {}
    }
    let sql = "INSERT INTO lz_rangs VALUES(?1,1) ON CONFLICT(contact) DO UPDATE SET n=n+1 RETURNING n";
    let n = cx.query_row(sql, [contact], |r| r.get(0))?;
    Ok(Some(Geste { id: id.into(), mien, n, genre, valeur: valeur.into() }))
}

/// Valeur du dernier geste de ce genre encore en file.
fn dernier_geste(cx: &Connection, contact: &str, message: &str, genre: i64) -> Res<Option<String>> {
    let sql = "SELECT g.valeur FROM lz_gestes_envoyes g JOIN lz_envois e ON e.n=g.envoi
               WHERE e.contact=?1 AND g.message=?2 AND g.genre=?3 ORDER BY g.envoi DESC LIMIT 1";
    Ok(cx.query_row(sql, params![contact, message, genre], |r| r.get(0)).optional()?)
}

fn a_retirer(cx: &Connection, contact: &str, id: &str) -> Res<()> {
    cx.execute("INSERT OR IGNORE INTO lz_retraits VALUES(?1,?2)", [contact, id])?;
    Ok(())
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

fn textes(cx: &Connection, sql: &str, p: impl rusqlite::Params) -> Res<Vec<String>> {
    Ok(cx.prepare_cached(sql)?.query_map(p, |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

fn ecrire_piece(p: &Piece) -> String {
    serde_json::to_string(p).expect("une pièce s'écrit toujours en JSON")
}

fn lire_piece(s: &str) -> Option<Piece> {
    serde_json::from_str(s).ok().filter(Piece::valide)
}

fn a_effacer(cx: &Connection, id: &str) -> Res<()> {
    cx.execute("INSERT OR IGNORE INTO lz_effacements VALUES(?1)", [id])?;
    Ok(())
}

/// Change la photo d'un contact (vide : aucune) ; rend l'ancien fichier. Écrit ici plutôt que par `Evenement::Avatar` :
/// la photo doit être en base avant que le relais n'efface sa copie.
fn changer_avatar(cx: &Connection, contact: &str, fichier: &str) -> Res<Option<String>> {
    let lz = Reseau::Lazarus.cle();
    let sql = "SELECT avatar FROM conversations WHERE reseau=?1 AND id=?2";
    let Some(avant) = cx.query_row(sql, [lz, contact], |r| r.get::<_, String>(0)).optional()? else {
        return Ok(Some(fichier.to_string()).filter(|f| !f.is_empty()));
    };
    cx.execute("UPDATE conversations SET avatar=?3 WHERE reseau=?1 AND id=?2", [lz, contact, fichier])?;
    Ok(Some(avant).filter(|a| !a.is_empty()))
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

    /// Les deux sens de la compatibilité avec la première version, qui ignore les champs qu'elle ne connaît pas.
    #[test]
    fn contenus_d_une_autre_version() {
        let c: Contenu = serde_json::from_str(r#"{"v":1,"id":"ab","date":5,"texte":"salut"}"#).unwrap();
        assert!(c.texte.as_deref() == Some("salut") && c.fichier.is_none() && c.photo.is_none() && c.lus.is_empty());
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v, json!({"v": 1, "id": "ab", "date": 5, "texte": "salut"}));
    }

    /// Ce que la première version lit d'un geste, d'une photo ou d'un accusé : une prise de contact, sans rien à montrer.
    #[test]
    fn ancien_client_ne_montre_rien() {
        #[derive(Deserialize)]
        struct Ancien {
            v: u8,
            id: String,
            date: i64,
            #[serde(default)]
            texte: Option<String>,
            #[serde(default)]
            ticket: Option<String>,
        }
        let mut c: Contenu = serde_json::from_str(r#"{"v":1,"id":"ab","date":5}"#).unwrap();
        c.geste = Some(geste("cd", true, 1, MODIFIER, "neuf"));
        let a: Ancien = serde_json::from_slice(&serde_json::to_vec(&c).unwrap()).unwrap();
        assert_eq!((a.v, a.id.as_str(), a.date, a.texte, a.ticket), (1, "ab", 5, None, None));
    }

    fn geste(id: &str, mien: bool, n: i64, genre: i64, valeur: &str) -> Geste {
        Geste { id: id.into(), mien, n, genre, valeur: valeur.into() }
    }

    #[test]
    fn gestes_invalides() {
        for e in ["👍", "", "1️⃣", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "👩🏽‍❤️‍💋‍👨🏿", "🅰️", "🇫🇷"] {
            assert!(geste("ab", false, 1, REAGIR, e).valide(), "{e}");
        }
        for e in ["ok", "👍 👍", "\n", "\u{202e}👍", &"👍".repeat(17)] {
            assert!(!geste("ab", false, 1, REAGIR, e).valide(), "{e:?}");
        }
        // Personne ne touche à un message de l'autre.
        for g in [MODIFIER, SUPPRIMER] {
            assert!(geste("ab", true, 1, g, "x").valide() && !geste("ab", false, 1, g, "x").valide());
        }
        assert!(!geste("ab", true, 1, 9, "x").valide() && !geste("a:b", true, 1, SUPPRIMER, "").valide());
    }

    /// Un contact peut mentir sur tout, sauf sur qui il est.
    #[test]
    fn gestes_dans_le_desordre_et_bornes() {
        let f = std::env::temp_dir().join(format!("lazarus-gestes-{}.db", hex(&hasard::<8>())));
        let c = Coffre::ouvrir(&f).unwrap();
        let conv = IdConv::new(Reseau::Lazarus, "de");
        let noter = |id: &str, moi: bool| {
            let m = Message {
                conv: conv.clone(),
                id: id.into(),
                auteur: String::new(),
                moi,
                texte: "origine".into(),
                date: 1,
                etat: Etat::Envoye,
                media: None,
            };
            base::enregistrer_message(&c.b.cx, &m, true).unwrap();
        };
        let texte = |id: &str| c.b.message(&conv, id).unwrap().map(|m| m.texte);
        let agir = |g: Geste| {
            assert!(g.valide());
            c.recevoir_geste(&c.b.cx, "de", &g).unwrap();
        };
        noter("r:ab", false);
        noter("local:ab", true);
        agir(geste("ab", true, 7, MODIFIER, "deux"));
        agir(geste("ab", true, 6, MODIFIER, "un"));
        assert_eq!(texte("r:ab").as_deref(), Some("deux"), "le plus récent l'emporte, quel que soit l'ordre d'arrivée");
        agir(geste("ab", true, 8, MODIFIER, ""));
        assert_eq!(texte("r:ab").as_deref(), Some("deux"));
        assert_eq!(c.b.conversations().unwrap()[0].non_lus, 1);
        agir(geste("ab", true, 9, SUPPRIMER, ""));
        assert_eq!((texte("r:ab"), texte("local:ab").as_deref()), (None, Some("origine")), "le mien reste");
        assert_eq!(c.b.conversations().unwrap()[0].non_lus, 0);
        agir(geste("ab", true, 10, MODIFIER, "revenant"));
        assert_eq!(texte("r:ab"), None);

        let compter = || c.b.cx.query_row("SELECT count(*) FROM lz_gestes_recus", [], |r| r.get::<_, i64>(0)).unwrap();
        agir(geste("inconnu", false, 11, REAGIR, "👍"));
        assert_eq!(compter(), 1, "réaction à un message que je n'ai jamais eu : rien à garder");
        for i in 0..300 {
            agir(geste(&format!("x{i}"), true, 12 + i, MODIFIER, "z"));
        }
        assert_eq!(compter(), MAX_GESTES as i64);
        drop(c);
        for s in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{s}", f.display()));
        }
    }
}
