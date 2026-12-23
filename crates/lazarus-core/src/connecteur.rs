//! Contrat entre l'appli et un réseau. L'interface ne connaît que ces types.
use crate::liens::Apercu;
use crate::medias::Medias;
use crate::modele::{Conversation, Etat, IdConv, Media, Message, Repere, Reseau};
use std::sync::{Arc, mpsc};

/// Ordre donné à un connecteur. Jamais bloquant : la réponse arrive sous forme d'`Evenement`.
#[derive(Clone, PartialEq, Eq)]
pub enum Commande {
    /// Démarre la connexion, ou la reprend avec la session enregistrée.
    Connecter,
    /// Réponse à une `Demande` : se connecter dans une fenêtre de navigateur plutôt que de saisir.
    ParNavigateur,
    /// Réponse à une `Demande` (numéro, code, mot de passe, cookies…).
    Repondre(String),
    Envoyer {
        conv: String,
        /// Légende si `media` est présent ; peut alors être vide.
        texte: String,
        local: String,
        /// Déjà sur le disque : `fichier` est toujours rempli.
        media: Option<Media>,
    },
    /// Télécharge le média d'un message ; réponse : `MediaPret` ou `MediaEchec`.
    ChargerMedia {
        conv: String,
        id: String,
        media: Media,
    },
    /// Le réseau n'a donné que l'image fixe d'une vidéo : télécharge la vidéo elle-même. Mêmes réponses que `ChargerMedia`.
    ChargerFilm {
        conv: String,
        id: String,
        media: Media,
    },
    /// La conversation est visible et sa photo de profil inconnue ; réponse : `Avatar`.
    ChargerAvatar {
        conv: String,
    },
    /// Lazarus : change ma photo de profil (nom donné par `Medias::ranger`), `None` la retire.
    MaPhoto(Option<String>),
    MarquerLu {
        conv: String,
    },
    /// Ma réaction à un message ; `emoji` vide la retire. Le connecteur ne répond qu'en cas d'échec (`Avis`, puis `Reaction`).
    Reagir {
        conv: String,
        id: String,
        emoji: String,
    },
    /// Supprime un de mes messages chez tout le monde ; réponse : `Supprime`, ou `Avis` si c'est refusé.
    Supprimer {
        conv: String,
        id: String,
    },
    /// Change le texte (ou la légende) d'un de mes messages ; réponse : `Modifie`, ou `Avis` si c'est refusé.
    Modifier {
        conv: String,
        id: String,
        texte: String,
    },
    ChargerHistorique {
        conv: String,
    },
    /// Des messages connus n'ont que l'étiquette de leur média (« [photo] ») : redemander ceux qui précèdent chaque
    /// repère ; réponse : les mêmes `Message`, cette fois avec leur média.
    RetrouverMedias {
        conv: String,
        avant: Vec<Repere>,
    },
    /// Lazarus : ajoute un contact à partir de son ticket. Avec la conversation d'où il vient, réponse : `Relie` ;
    /// sinon : `Ouvrir`.
    AjouterContact(String, Option<IdConv>),
    /// WhatsApp : qui a ce numéro (chiffres, indicatif compris) ? Réponse : `Numero`.
    ChercherNumero(String),
    AccepterContact {
        conv: String,
    },
    BloquerContact {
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
            Commande::ChargerMedia { .. } => "ChargerMedia(…)",
            Commande::ChargerFilm { .. } => "ChargerFilm(…)",
            Commande::ChargerAvatar { .. } => "ChargerAvatar",
            Commande::MaPhoto(_) => "MaPhoto",
            Commande::Reagir { .. } => "Reagir(…)",
            Commande::Supprimer { .. } => "Supprimer",
            Commande::Modifier { .. } => "Modifier(…)",
            Commande::MarquerLu { .. } => "MarquerLu",
            Commande::ChargerHistorique { .. } => "ChargerHistorique",
            Commande::RetrouverMedias { .. } => "RetrouverMedias",
            Commande::AjouterContact(..) => "AjouterContact(…)",
            Commande::ChercherNumero(_) => "ChercherNumero(…)",
            Commande::AccepterContact { .. } => "AccepterContact",
            Commande::BloquerContact { .. } => "BloquerContact",
            Commande::ParNavigateur => "ParNavigateur",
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
    /// Proposer aussi `Commande::ParNavigateur`.
    pub navigateur: bool,
    /// Pourquoi l'essai précédent a échoué ; vide au premier.
    pub souci: String,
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
    /// Code à recopier dans l'appli officielle.
    Code {
        code: String,
        aide: String,
    },
    Attend(Demande),
    /// La suite se passe dans une autre fenêtre.
    Ailleurs {
        aide: String,
    },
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
    /// Nom appris après coup ; sans effet si la conversation n'existe pas encore.
    Nom {
        conv: String,
        nom: String,
    },
    /// `nouveau` = arrivé en direct (compteur de non-lus, notification) ; faux pour l'historique.
    Message {
        msg: Message,
        nouveau: bool,
    },
    /// Message reçu que le connecteur a déjà écrit dans la base (même transaction que l'état de chiffrement).
    DejaEnregistre(Message),
    /// Mon ticket de contact Lazarus, à montrer ou à copier.
    Ticket(String),
    /// Mon nom et mon numéro (chiffres, indicatif compris) sur ce réseau.
    Identite {
        nom: String,
        numero: String,
    },
    /// Réponse à `ChercherNumero` ; `Ok(None)` : personne n'a ce numéro.
    Numero(Result<Option<String>, ()>),
    /// Contact Lazarus ajouté depuis une conversation d'un autre réseau : c'est la même personne.
    Relie {
        conv: String,
        origine: IdConv,
    },
    /// La base a changé sans autre détail.
    Rafraichir,
    /// Montrer cette conversation (contact ajouté).
    Ouvrir {
        conv: String,
    },
    /// Suite d'un envoi : `distant` remplace l'identifiant local.
    Accuse {
        conv: String,
        local: String,
        distant: Option<String>,
        etat: Etat,
    },
    /// Message retiré par son auteur : il disparaît d'ici aussi, avec son média.
    /// `conv` = `None` : le réseau ne dit pas où (Telegram, hors canaux et supergroupes).
    Supprime {
        conv: Option<String>,
        id: String,
    },
    /// Nouveau texte d'un message connu ; sans effet s'il ne l'est pas ou si le texte est le même.
    Modifie {
        conv: String,
        id: String,
        texte: String,
    },
    /// Réaction d'une personne, une seule à la fois ; `emoji` vide la retire. `auteur` vide : c'est la mienne.
    Reaction {
        conv: String,
        id: String,
        auteur: String,
        emoji: String,
    },
    /// Remplace toutes les réactions d'un message (réseaux qui donnent des totaux) : emoji, nombre, la mienne en est.
    Reactions {
        conv: String,
        id: String,
        liste: Vec<(String, u32, bool)>,
    },
    /// Média téléchargé et rangé.
    MediaPret {
        conv: String,
        id: String,
        fichier: String,
    },
    MediaEchec {
        conv: String,
        id: String,
    },
    /// Aperçu du lien d'un message ; `None` : le site n'en donne pas.
    Apercu {
        conv: String,
        id: String,
        apercu: Option<Apercu>,
    },
    /// Vidéo d'un aperçu, rangée ; `None` : introuvable.
    Film {
        conv: String,
        id: String,
        fichier: Option<String>,
    },
    /// Photo de profil rangée ; `None` : la personne n'en a pas.
    Avatar {
        conv: String,
        fichier: Option<String>,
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
    medias: Arc<Medias>,
    reveil: Arc<dyn Fn() + Send + Sync>,
}

impl Emetteur {
    /// Médias dans un dossier jetable : pour les tests. L'appli passe par `Hub::emetteur`.
    pub fn new(reseau: Reseau, tx: mpsc::Sender<(Reseau, Evenement)>, reveil: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::avec_medias(reseau, tx, Arc::new(Medias::provisoire()), reveil)
    }

    pub fn avec_medias(
        reseau: Reseau,
        tx: mpsc::Sender<(Reseau, Evenement)>,
        medias: Arc<Medias>,
        reveil: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self { reseau, tx, medias, reveil }
    }

    pub fn medias(&self) -> &Arc<Medias> {
        &self.medias
    }

    /// Range un média téléchargé et l'annonce.
    pub fn media_pret(&self, conv: String, id: String, octets: &[u8]) {
        self.emettre(match self.medias.ranger(self.reseau, octets) {
            Ok(fichier) => Evenement::MediaPret { conv, id, fichier },
            Err(e) => {
                log::warn!("{} : média : {e}", self.reseau.cle());
                Evenement::MediaEchec { conv, id }
            }
        });
    }

    /// Range une photo de profil et l'annonce.
    pub fn avatar(&self, conv: String, octets: &[u8]) {
        if let Ok(f) = self.medias.ranger(self.reseau, octets) {
            self.emettre(Evenement::Avatar { conv, fichier: Some(f) });
        }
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
