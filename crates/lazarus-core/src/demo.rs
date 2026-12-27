//! Connecteur factice : fait vivre l'interface sans aucun compte (`lazarus --demo`).
use crate::connecteur::{Commande, Connecteur, Emetteur, EtatConnexion, Evenement};
use crate::invitation;
use crate::liens::Apercu;
use crate::modele::{Conversation, Etat, Genre, IdConv, Media, Message, Participant, Reseau, id_local, maintenant};
use crate::ticket::Ticket;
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
            Genre::Audio => (include_bytes!("../demo/vocal.ogg"), 6000, 0),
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

impl crate::liens::Web for Demo {
    fn apercu(&self, e: Emetteur, conv: String, id: String, url: String) {
        let reel = url.contains("instagram");
        let image = e.medias().ranger(e.reseau, include_bytes!("../demo/photo.jpg")).ok();
        let (site, titre) = if reel { ("Instagram", "Un reel de démonstration") } else { ("Exemple", "Un article de démonstration") };
        let description = "Ce que le site dit de sa page, en deux lignes au plus pour ne pas noyer la conversation.".into();
        let a = Apercu {
            url,
            site: site.into(),
            titre: titre.into(),
            description,
            image,
            film: None,
            largeur: 480,
            hauteur: 320,
            lisible: reel,
        };
        e.emettre(Evenement::Apercu { conv, id, apercu: Some(a) });
    }

    fn film(&self, e: Emetteur, conv: String, id: String, _: String) {
        let fichier = e.medias().ranger(e.reseau, FILM).ok();
        e.emettre(Evenement::Film { conv, id, fichier });
    }
}

/// Six secondes, verticale, avec le son.
const FILM: &[u8] = include_bytes!("../demo/film.mp4");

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
                    Reseau::Instagram => ("camille.b", "camille.b", false, 60),
                    Reseau::GoogleMessages => ("maman", "Maman", false, 80),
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
                self.image(id, Genre::Audio, t + 190_000);
                self.recu(id, "Camille", "Trop bien 😂🔥 on fête ça ? 🎉👍🏽 ❤️ 🇫🇷 👩‍💻", t + 240_000, true);
                if self.e.reseau == Reseau::Instagram {
                    self.image(id, Genre::Video, t + 200_000);
                }
                if self.e.reseau == Reseau::Telegram {
                    self.recu(id, "Sacha", "Regarde ça https://www.instagram.com/reel/DEMO12345/", t + 200_000, true);
                    self.recu(id, "Sacha", "et aussi https://exemple.fr/article", t + 210_000, true);
                }
                self.emoji_demo(id);
                if self.e.reseau != Reseau::Telegram {
                    self.e.avatar(id.into(), include_bytes!("../demo/profil.png"));
                }
                if groupe {
                    // Des pseudos comme on en voit : lettres décorées, autres écritures.
                    let gens = [
                        ("camille@demo", "Camille", "+33 6 00 00 00 01"),
                        ("33611111111@s.whatsapp.net", "Noé", "+33611111111"),
                        ("3", "𝐌𝐚𝐫𝐢𝐧 ⛓️", ""),
                        ("4", "𝓜𝓲𝓷𝓪 🅰🅻🅸 ⓩ", ""),
                        ("5", "ᴊᴜʟᴇs 𝕯𝖊𝖛 ꜱ", ""),
                        ("6", "Юлия", ""),
                        ("7", "美咲 유나", ""),
                        ("8", "سارة", ""),
                        ("9", "", "+33 6 00 00 00 09"),
                    ];
                    let p = |(a, n, x): (&str, &str, &str)| Participant { adresse: a.into(), nom: n.into(), pseudo: x.into() };
                    self.e.emettre(Evenement::Participants { conv: id.into(), liste: gens.map(p).into() });
                    let adresse = "camille@demo".to_string();
                    self.e.emettre(Evenement::Membre { conv: id.into(), nom: "Camille".into(), adresse: adresse.clone() });
                    self.e.avatar(adresse, include_bytes!("../demo/profil.png"));
                }
                if self.e.reseau == Reseau::Instagram {
                    let p = Participant { adresse: "u/1".into(), nom: titre.into(), pseudo: "@camille.b".into() };
                    self.e.emettre(Evenement::Participants { conv: id.into(), liste: vec![p] });
                }
                if self.e.reseau == Reseau::WhatsApp {
                    self.e.emettre(Evenement::Identite { nom: "Alix".into(), numero: "33600000000".into() });
                    let t = Ticket {
                        relais: "https://relais.example".into(),
                        boite: [1; 16],
                        depot: [2; 32],
                        empreinte: [3; 32],
                        nom: "Noé".into(),
                    };
                    self.recu("33611111111@s.whatsapp.net", "Noé", &invitation::proposer(&t.ecrire()), maintenant(), true);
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
            Commande::ChercherNumero(n) => self.e.emettre(Evenement::Numero(Ok(Some(format!("{n}@s.whatsapp.net"))))),
            Commande::AjouterContact(t, Some(origine)) => {
                let Some(t) = Ticket::lire(&t) else { return };
                let id = t.contact();
                self.recu(&id, &t.nom, "Salut, me voilà sur Lazarus !", maintenant(), false);
                self.e.emettre(Evenement::Relie { conv: id, origine });
            }
            Commande::ChargerFilm { conv, id, .. } => {
                let e = self.e.clone();
                self.rt.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    e.media_pret(conv, id, FILM);
                });
            }
            Commande::Supprimer { conv, id } => self.e.emettre(Evenement::Supprime { conv: Some(conv), id }),
            Commande::Modifier { conv, id, texte } => self.e.emettre(Evenement::Modifie { conv, id, texte }),
            Commande::Deconnecter => self.e.etat(EtatConnexion::Absent),
            _ => {}
        }
    }
}
