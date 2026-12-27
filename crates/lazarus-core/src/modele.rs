//! Types communs à tous les réseaux.
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Reseau {
    Lazarus,
    WhatsApp,
    Telegram,
    Instagram,
    GoogleMessages,
}

impl Reseau {
    pub const TOUS: [Reseau; 5] = [Reseau::Lazarus, Reseau::WhatsApp, Reseau::Telegram, Reseau::Instagram, Reseau::GoogleMessages];

    /// Clé stable en base : ne jamais la changer.
    pub fn cle(self) -> &'static str {
        match self {
            Reseau::Lazarus => "lazarus",
            Reseau::WhatsApp => "whatsapp",
            Reseau::Telegram => "telegram",
            Reseau::Instagram => "instagram",
            Reseau::GoogleMessages => "google-messages",
        }
    }

    pub fn depuis_cle(s: &str) -> Option<Self> {
        Self::TOUS.into_iter().find(|r| r.cle() == s)
    }

    pub fn nom(self) -> &'static str {
        match self {
            Reseau::Lazarus => "Lazarus",
            Reseau::WhatsApp => "WhatsApp",
            Reseau::Telegram => "Telegram",
            Reseau::Instagram => "Instagram",
            Reseau::GoogleMessages => "SMS",
        }
    }

    /// Sinon, le texte joint à une image part dans un second message.
    pub fn legendes(self) -> bool {
        self != Reseau::Instagram
    }

    /// Ne donne d'abord que l'image fixe d'une vidéo, assez légère pour être chargée d'office.
    pub fn image_fixe(self) -> bool {
        matches!(self, Reseau::Instagram | Reseau::Telegram)
    }

    /// Lazarus sait y modifier un message déjà parti.
    pub fn modifie(self) -> bool {
        !matches!(self, Reseau::Instagram | Reseau::GoogleMessages)
    }

    /// Âge maximal, en millisecondes, d'un message encore modifiable. WhatsApp ignore les changements plus tardifs.
    pub fn delai_modifier(self) -> Option<i64> {
        (self == Reseau::WhatsApp).then_some(15 * 60_000)
    }

    /// Un SMS parti ne se retire plus.
    pub fn supprime(self) -> bool {
        self != Reseau::GoogleMessages
    }

    /// Âge maximal, en millisecondes, d'un message encore supprimable chez les autres.
    pub fn delai_supprimer(self) -> Option<i64> {
        (self == Reseau::WhatsApp).then_some(60 * 3_600_000)
    }

    /// Seul Lazarus est présenté comme chiffré par l'appli : aucun cadenas ailleurs.
    pub fn chiffre(self) -> bool {
        self == Reseau::Lazarus
    }
}

/// Une conversation est toujours désignée avec son réseau : impossible d'envoyer au mauvais endroit.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IdConv {
    pub reseau: Reseau,
    pub id: String,
}

impl IdConv {
    pub fn new(reseau: Reseau, id: impl Into<String>) -> Self {
        Self { reseau, id: id.into() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conversation {
    pub cle: IdConv,
    pub titre: String,
    pub groupe: bool,
    pub non_lus: u32,
    /// Date du dernier message (ms depuis 1970), 0 si aucun.
    pub dernier: i64,
    pub apercu: String,
    /// Photo de profil : nom donné par `Medias::ranger`. Rempli par la base ; un connecteur passe par `Evenement::Avatar`.
    pub avatar: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Etat {
    Echec = 0,
    EnCours = 1,
    Envoye = 2,
    Lu = 3,
}

impl Etat {
    pub(crate) fn depuis(n: i64) -> Self {
        match n {
            0 => Etat::Echec,
            1 => Etat::EnCours,
            3 => Etat::Lu,
            _ => Etat::Envoye,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Genre {
    Image = 1,
    /// Animation muette en boucle : vrai GIF, WebP animé, ou petit MP4 (WhatsApp, Telegram).
    Gif = 2,
    /// `fichier` peut n'être que son image fixe (Telegram, Instagram) : `Commande::ChargerFilm` va chercher la vidéo.
    Video = 3,
    /// Message vocal, ou autre son. `Media::largeur` est alors sa durée en millisecondes.
    Audio = 4,
}

impl Genre {
    pub fn depuis(n: i64) -> Option<Self> {
        match n {
            1 => Some(Genre::Image),
            2 => Some(Genre::Gif),
            3 => Some(Genre::Video),
            4 => Some(Genre::Audio),
            _ => None,
        }
    }

    pub fn nom(self) -> &'static str {
        match self {
            Genre::Image => "Photo",
            Genre::Gif => "GIF",
            Genre::Video => "Vidéo",
            Genre::Audio => "Message vocal",
        }
    }
}

/// Média joint à un message. Le texte du message est alors sa légende, vide s'il n'y en a pas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Media {
    pub genre: Genre,
    /// Taille en pixels, 0 si inconnue : elle réserve la place avant le téléchargement. Pour un son, voir `Genre::Audio`.
    pub largeur: u32,
    pub hauteur: u32,
    /// De quoi le retélécharger. Opaque : seul le connecteur qui l'a écrit la relit. Peut contenir une clé.
    pub reference: String,
    /// Nom donné par `Medias::ranger` ; `None` tant qu'il n'est pas sur le disque.
    pub fichier: Option<String>,
}

impl Media {
    /// Message vocal à envoyer, déjà rangé.
    pub fn vocal(fichier: String, millisecondes: u32) -> Self {
        Self { genre: Genre::Audio, largeur: millisecondes, hauteur: 0, reference: String::new(), fichier: Some(fichier) }
    }
}

/// Quelqu'un d'autre que moi dans une conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Participant {
    /// Se donne à `ChargerAvatar` pour avoir sa photo.
    pub adresse: String,
    /// Vide : le réseau ne le donne pas.
    pub nom: String,
    /// « @pseudo » ou numéro, tel qu'on le lit sur le réseau ; vide s'il est inconnu.
    pub pseudo: String,
}

/// Message connu d'où remonter dans l'historique.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repere {
    pub id: String,
    pub moi: bool,
    pub date: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub conv: IdConv,
    /// Identifiant donné par le réseau, ou `local:…` tant que l'envoi n'est pas confirmé.
    pub id: String,
    pub auteur: String,
    pub moi: bool,
    pub texte: String,
    pub date: i64,
    pub etat: Etat,
    pub media: Option<Media>,
}

/// Ce qui s'ajoute à un message après coup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notes {
    pub modifie: bool,
    /// Emoji, nombre de personnes, et si j'en fais partie ; les plus nombreuses d'abord.
    pub reactions: Vec<(String, u32, bool)>,
}

pub fn maintenant() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn id_local() -> String {
    let mut b = [0u8; 12];
    getrandom::fill(&mut b).expect("générateur aléatoire du système");
    b.iter().fold("local:".to_string(), |s, o| s + &format!("{o:02x}"))
}
