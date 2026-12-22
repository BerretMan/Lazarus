//! Types communs à tous les réseaux.
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Reseau {
    Lazarus,
    WhatsApp,
    Telegram,
    Instagram,
}

impl Reseau {
    pub const TOUS: [Reseau; 4] = [Reseau::Lazarus, Reseau::WhatsApp, Reseau::Telegram, Reseau::Instagram];

    /// Clé stable en base : ne jamais la changer.
    pub fn cle(self) -> &'static str {
        match self {
            Reseau::Lazarus => "lazarus",
            Reseau::WhatsApp => "whatsapp",
            Reseau::Telegram => "telegram",
            Reseau::Instagram => "instagram",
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
        }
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
}

pub fn maintenant() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn id_local() -> String {
    let mut b = [0u8; 12];
    getrandom::fill(&mut b).expect("générateur aléatoire du système");
    b.iter().fold("local:".to_string(), |s, o| s + &format!("{o:02x}"))
}
