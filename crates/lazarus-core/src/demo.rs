//! Connecteur factice : fait vivre l'interface sans aucun compte (`lazarus --demo`).
use crate::connecteur::{Commande, Connecteur, Emetteur, EtatConnexion, Evenement};
use crate::modele::{Conversation, Etat, Genre, IdConv, Media, Message, Reseau, id_local, maintenant};
use std::time::Duration;

pub struct Demo {
    e: Emetteur,
    rt: tokio::runtime::Handle,
}

impl Demo {
    pub fn new(e: Emetteur, rt: tokio::runtime::Handle) -> Self {
        Self { e, rt }
    }

    fn image(&self, conv: &str, genre: Genre, date: i64) {
        let (o, l, h): (&[u8], _, _) = match genre {
            Genre::Gif => (include_bytes!("../demo/anim.gif"), 160, 120),
            _ => (include_bytes!("../demo/photo.jpg"), 480, 320),
        };
        let fichier = self.e.medias().ranger(self.e.reseau, o).ok();
        self.message(conv, "Camille", "", date, false, Some(Media { genre, largeur: l, hauteur: h, reference: String::new(), fichier }));
    }

    fn recu(&self, conv: &str, auteur: &str, texte: &str, date: i64, nouveau: bool) {
        self.message(conv, auteur, texte, date, nouveau, None);
    }

    /// Un message à moi, modifié, et des réactions.
    fn emoji_demo(&self, conv: &str) {
        let id = format!("demo:moi-{conv}");
        let msg = Message {
            conv: IdConv::new(self.e.reseau, conv),
            id: id.clone(),
            auteur: String::new(),
            moi: true,
            texte: "J'apporte le gateu".into(),
            date: maintenant() - 120_000,
            etat: Etat::Lu,
            media: None,
        };
        let conv = conv.to_string();
        self.e.emettre(Evenement::Message { msg, nouveau: false });
        self.e.emettre(Evenement::Modifie { conv: conv.clone(), id: id.clone(), texte: "J'apporte le gâteau".into() });
        let liste = vec![("❤️".to_string(), 3, true), ("🔥".to_string(), 1, false)];
        self.e.emettre(Evenement::Reactions { conv, id, liste });
    }

    fn message(&self, conv: &str, auteur: &str, texte: &str, date: i64, nouveau: bool, media: Option<Media>) {
        let msg = Message {
            conv: IdConv::new(self.e.reseau, conv),
            id: id_local().replace("local:", "demo:"),
            auteur: auteur.into(),
            moi: false,
            texte: texte.into(),
            date,
            etat: Etat::Envoye,
            media,
        };
        self.e.emettre(Evenement::Message { msg, nouveau });
    }
}

impl Connecteur for Demo {
    fn reseau(&self) -> Reseau {
        self.e.reseau
    }

    fn commander(&self, c: Commande) {
        match c {
            Commande::Connecter => {
                let t = maintenant();
                let (id, titre, groupe, age) = match self.e.reseau {
                    Reseau::Lazarus => ("camille", "Camille", false, 1),
                    Reseau::WhatsApp => ("projet", "Projet S2, groupe du mardi après-midi", true, 3),
                    Reseau::Telegram => ("sacha", "Sacha", false, 26),
                    Reseau::Instagram => ("noor", "Noor", false, 60),
                };
                let conv = Conversation {
                    cle: IdConv::new(self.e.reseau, id),
                    titre: titre.into(),
                    groupe,
                    non_lus: 0,
                    dernier: 0,
                    apercu: String::new(),
                    avatar: None,
                };
                self.e.emettre(Evenement::Conversation { conv, non_lus: None });
                let t = t - 3_600_000 * age;
                self.recu(id, "Camille", "Salut ! Tu as avancé sur le rapport ?", t, false);
                self.recu(id, "Sacha", "Je relis la partie 2 ce soir, avec les schémas et la bibliographie au complet.", t + 60_000, true);
                self.image(id, Genre::Image, t + 120_000);
                self.image(id, Genre::Gif, t + 180_000);
                self.recu(id, "Camille", "Trop bien 😂🔥 on fête ça ? 🎉👍🏽 ❤️ 🇫🇷 👩‍💻", t + 240_000, true);
                self.emoji_demo(id);
                if self.e.reseau != Reseau::Telegram {
                    self.e.avatar(id.into(), include_bytes!("../demo/profil.png"));
                }
                if self.e.reseau == Reseau::Lazarus {
                    self.e.emettre(Evenement::Ticket(format!("lazarus1:{}", "demonstration".repeat(12))));
                }
                self.e.etat(EtatConnexion::Connecte { compte: "démonstration".into() });
            }
            Commande::Envoyer { conv, texte, local, .. } => {
                let d = Demo { e: self.e.clone(), rt: self.rt.clone() };
                self.rt.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let echec = texte == "échec";
                    let etat = if echec { Etat::Echec } else { Etat::Envoye };
                    d.e.emettre(Evenement::Accuse { conv: conv.clone(), local, distant: None, etat });
                    if !echec {
                        tokio::time::sleep(Duration::from_millis(700)).await;
                        d.recu(&conv, "Camille", &format!("Reçu : {texte}"), maintenant(), true);
                    }
                });
            }
            Commande::Supprimer { conv, id } => self.e.emettre(Evenement::Supprime { conv: Some(conv), id }),
            Commande::Modifier { conv, id, texte } => self.e.emettre(Evenement::Modifie { conv, id, texte }),
            Commande::Deconnecter => self.e.etat(EtatConnexion::Absent),
            _ => {}
        }
    }
}
