//! Contrat entre l'appli et un réseau. L'interface ne connaît que ces types.
use crate::modele::{Conversation, Etat, Message, Reseau};
use std::sync::{Arc, mpsc};

/// Ordre donné à un connecteur. Jamais bloquant : la réponse arrive sous forme d'`Evenement`.
#[derive(Clone, PartialEq, Eq)]
pub enum Commande {
    /// Démarre la connexion, ou la reprend avec la session enregistrée.
    Connecter,
    /// Réponse à une `Demande` (numéro, code, mot de passe, cookies…).
    Repondre(String),
    Envoyer {
        conv: String,
        texte: String,
        local: String,
    },
    MarquerLu {
        conv: String,
    },
    ChargerHistorique {
        conv: String,
    },
    /// Ferme la session et efface les identifiants enregistrés.
    Deconnecter,
}

/// Pas de `derive(Debug)` : une réponse peut être un mot de passe, elle ne doit jamais finir dans un journal.
impl std::fmt::Debug for Commande {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Commande::Connecter => "Connecter",
            Commande::Repondre(_) => "Repondre(…)",
            Commande::Envoyer { .. } => "Envoyer(…)",
            Commande::MarquerLu { .. } => "MarquerLu",
            Commande::ChargerHistorique { .. } => "ChargerHistorique",
            Commande::Deconnecter => "Deconnecter",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Demande {
    pub titre: String,
    pub aide: String,
    /// Masquer la saisie.
    pub secret: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum EtatConnexion {
    /// Aucun compte relié.
    #[default]
    Absent,
    EnCours,
    /// L'utilisateur doit scanner ce contenu (QR), avec un texte d'aide.
    Qr {
        contenu: String,
        aide: String,
    },
    Attend(Demande),
    Connecte {
        compte: String,
    },
    /// Coupure passagère : le connecteur réessaie seul.
    HorsLigne(String),
    /// Arrêt : une action de l'utilisateur est nécessaire.
    Erreur(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Evenement {
    Etat(EtatConnexion),
    /// `non_lus` = `None` : le réseau ne le dit pas, garder le compteur local.
    Conversation {
        conv: Conversation,
        non_lus: Option<u32>,
    },
    /// `nouveau` = arrivé en direct (compteur de non-lus, notification) ; faux pour l'historique.
    Message {
        msg: Message,
        nouveau: bool,
    },
    /// Suite d'un envoi : `distant` remplace l'identifiant local.
    Accuse {
        conv: String,
        local: String,
        distant: Option<String>,
        etat: Etat,
    },
    /// Lu ailleurs (téléphone officiel…).
    LuAilleurs {
        conv: String,
    },
    /// Mes messages lus par l'autre jusqu'à cet identifiant inclus (réseaux aux identifiants numériques).
    LusJusqua {
        conv: String,
        id: i64,
    },
    /// Problème ponctuel à montrer sans couper la connexion.
    Avis(String),
}

pub trait Connecteur: Send {
    fn reseau(&self) -> Reseau;
    fn commander(&self, c: Commande);
}

/// Bout d'envoi donné à chaque connecteur ; réveille l'interface à chaque événement.
#[derive(Clone)]
pub struct Emetteur {
    pub reseau: Reseau,
    tx: mpsc::Sender<(Reseau, Evenement)>,
    reveil: Arc<dyn Fn() + Send + Sync>,
}

impl Emetteur {
    pub fn new(reseau: Reseau, tx: mpsc::Sender<(Reseau, Evenement)>, reveil: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { reseau, tx, reveil }
    }

    pub fn emettre(&self, e: Evenement) {
        if self.tx.send((self.reseau, e)).is_ok() {
            (self.reveil)();
        }
    }

    pub fn etat(&self, e: EtatConnexion) {
        self.emettre(Evenement::Etat(e));
    }
}
