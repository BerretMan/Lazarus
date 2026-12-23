//! Relie les connecteurs à la base : seul point d'entrée de l'interface.
use crate::base::{self, Base, Res};
use crate::connecteur::{Commande, Connecteur, Emetteur, EtatConnexion, Evenement};
use crate::medias::Medias;
use crate::modele::{Conversation, Etat, IdConv, Media, Message, Reseau, id_local, maintenant};
use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};

/// Messages redemandés d'un coup pour retrouver des médias, et nombre de demandes par ouverture.
pub const PAGE: usize = 50;
const PAGES: usize = 4;

/// Ce que l'interface doit savoir après `Hub::relever`.
#[derive(Default)]
pub struct Releve {
    /// Conversation à montrer.
    pub ouvrir: Option<IdConv>,
    /// La base a changé : relire les listes.
    pub change: bool,
    /// Messages arrivés en direct, à notifier.
    pub nouveaux: Vec<Message>,
    pub avis: Vec<(Reseau, String)>,
    /// Médias que le connecteur n'a pas pu télécharger.
    pub medias_echec: Vec<(IdConv, String)>,
    /// Réseaux dont l'état de connexion a changé.
    pub etats: Vec<Reseau>,
}

pub struct Hub {
    base: Base,
    connecteurs: BTreeMap<Reseau, Box<dyn Connecteur>>,
    etats: BTreeMap<Reseau, EtatConnexion>,
    ticket: Option<String>,
    tx: mpsc::Sender<(Reseau, Evenement)>,
    rx: mpsc::Receiver<(Reseau, Evenement)>,
    reveil: Arc<dyn Fn() + Send + Sync>,
}

impl Hub {
    pub fn new(base: Base, reveil: Arc<dyn Fn() + Send + Sync>) -> Res<Self> {
        base.envois_interrompus()?;
        let (tx, rx) = mpsc::channel();
        Ok(Self { base, connecteurs: BTreeMap::new(), etats: BTreeMap::new(), ticket: None, tx, rx, reveil })
    }

    pub fn emetteur(&self, r: Reseau) -> Emetteur {
        Emetteur::avec_medias(r, self.tx.clone(), self.base.medias.clone(), self.reveil.clone())
    }

    pub fn medias(&self) -> &Arc<Medias> {
        &self.base.medias
    }

    pub fn ajouter(&mut self, c: Box<dyn Connecteur>) {
        self.connecteurs.insert(c.reseau(), c);
    }

    pub fn reseaux(&self) -> Vec<Reseau> {
        self.connecteurs.keys().copied().collect()
    }

    pub fn etat(&self, r: Reseau) -> EtatConnexion {
        self.etats.get(&r).cloned().unwrap_or_default()
    }

    pub fn ticket(&self) -> Option<&str> {
        self.ticket.as_deref()
    }

    pub fn base(&self) -> &Base {
        &self.base
    }

    pub fn commander(&self, r: Reseau, c: Commande) {
        if let Some(k) = self.connecteurs.get(&r) {
            k.commander(c);
        }
    }

    /// Enregistre le message avant de l'envoyer : il reste visible même si l'appli s'arrête aussitôt.
    pub fn envoyer(&self, conv: &IdConv, texte: &str) -> Res<()> {
        self.envoyer_media(conv, texte, None)
    }

    /// `media.fichier` doit déjà être rangé (`medias().ranger`).
    pub fn envoyer_media(&self, conv: &IdConv, texte: &str, media: Option<Media>) -> Res<()> {
        let texte = texte.trim();
        let media = media.filter(|m| m.fichier.is_some());
        if (texte.is_empty() && media.is_none()) || !self.connecteurs.contains_key(&conv.reseau) {
            return Ok(());
        }
        let m = Message {
            conv: conv.clone(),
            id: id_local(),
            auteur: String::new(),
            moi: true,
            texte: texte.into(),
            date: maintenant(),
            etat: Etat::EnCours,
            media,
        };
        base::enregistrer_message(&self.base.cx, &m, false)?;
        self.commander(conv.reseau, Commande::Envoyer { conv: m.conv.id, texte: m.texte, local: m.id, media: m.media });
        Ok(())
    }

    /// Renvoi demandé par l'utilisateur après un échec.
    pub fn renvoyer(&self, conv: &IdConv, id: &str) -> Res<()> {
        let Some(m) = self.base.message(conv, id)?.filter(|m| m.moi && m.etat == Etat::Echec) else { return Ok(()) };
        self.base.supprimer_message(conv, id)?;
        self.envoyer_media(conv, &m.texte, m.media)
    }

    /// Réagit tout de suite à l'écran ; le connecteur corrige en cas d'échec.
    pub fn reagir(&self, conv: &IdConv, id: &str, emoji: &str) -> Res<()> {
        self.base.reagir(conv, id, "", emoji)?;
        self.commander(conv.reseau, Commande::Reagir { conv: conv.id.clone(), id: id.into(), emoji: emoji.into() });
        Ok(())
    }

    /// Chez tout le monde ; un message jamais parti n'est effacé qu'ici.
    pub fn supprimer(&self, m: &Message) -> Res<()> {
        let (conv, id) = (m.conv.id.clone(), m.id.clone());
        if m.etat == Etat::Echec {
            return self.base.retirer(m.conv.reseau, Some(&conv), &id);
        }
        self.commander(m.conv.reseau, Commande::Supprimer { conv, id });
        Ok(())
    }

    pub fn ouvrir(&self, conv: &IdConv) -> Res<()> {
        self.lire(conv)?;
        self.commander(conv.reseau, Commande::ChargerHistorique { conv: conv.id.clone() });
        // Les autres réseaux rendent les médias avec leur historique ; WhatsApp n'en a pas, il faut demander au téléphone.
        if conv.reseau == Reseau::WhatsApp {
            let avant = self.base.medias_perdus(conv, PAGE, PAGES)?;
            if !avant.is_empty() {
                self.commander(conv.reseau, Commande::RetrouverMedias { conv: conv.id.clone(), avant });
            }
        }
        Ok(())
    }

    pub fn lire(&self, conv: &IdConv) -> Res<()> {
        self.base.marquer_lu(conv)?;
        self.commander(conv.reseau, Commande::MarquerLu { conv: conv.id.clone() });
        Ok(())
    }

    /// Déconnecte et efface les conversations locales de ce réseau.
    pub fn deconnecter(&mut self, r: Reseau) -> Res<()> {
        self.commander(r, Commande::Deconnecter);
        self.base.oublier_reseau(r)
    }

    /// Applique les événements en attente.
    pub fn relever(&mut self) -> Releve {
        let mut rel = Releve::default();
        let lot: Vec<_> = self.rx.try_iter().take(2000).collect();
        if lot.is_empty() {
            return rel;
        }
        rel.change = true;
        // Une seule transaction par lot : un gros historique ne gèle pas l'interface.
        let groupe = self.base.cx.execute_batch("BEGIN IMMEDIATE").is_ok();
        for (r, e) in lot {
            if let Err(err) = self.appliquer(r, e, &mut rel) {
                log::error!("base locale ({}) : {err}", r.cle());
                rel.avis.push((r, "Écriture impossible dans la base locale".into()));
            }
        }
        if groupe && let Err(err) = self.base.cx.execute_batch("COMMIT") {
            log::error!("base locale : {err}");
        }
        rel
    }

    fn appliquer(&mut self, r: Reseau, e: Evenement, rel: &mut Releve) -> Res<()> {
        let b = &self.base;
        // Un connecteur n'écrit que dans son propre réseau.
        let cle = |id: String| IdConv::new(r, id);
        match e {
            Evenement::Etat(s) => {
                if s == EtatConnexion::Absent {
                    if r == Reseau::Lazarus {
                        self.ticket = None;
                    }
                    // Un message a pu arriver entre la demande de déconnexion et son exécution.
                    b.oublier_reseau(r)?;
                }
                self.etats.insert(r, s);
                rel.etats.push(r);
            }
            Evenement::Conversation { mut conv, non_lus } => {
                conv.cle.reseau = r;
                base::enregistrer_conversation(&b.cx, &conv, non_lus)?;
            }
            Evenement::Message { mut msg, nouveau } => {
                msg.conv.reseau = r;
                let inconnu = base::enregistrer_message(&b.cx, &msg, nouveau)?;
                if inconnu && nouveau && !msg.moi {
                    rel.nouveaux.push(msg);
                }
            }
            Evenement::DejaEnregistre(msg) => rel.nouveaux.push(msg),
            Evenement::Ticket(t) => self.ticket = Some(t),
            Evenement::Rafraichir => {}
            Evenement::Ouvrir { conv } => rel.ouvrir = Some(cle(conv)),
            Evenement::Accuse { conv, local, distant, etat } => {
                b.accuser(&cle(conv), &local, distant.as_deref(), etat)?;
            }
            Evenement::Supprime { conv, id } => b.retirer(r, conv.as_deref(), &id)?,
            Evenement::Modifie { conv, id, texte } => b.modifier(&cle(conv), &id, &texte)?,
            Evenement::Reaction { conv, id, auteur, emoji } => b.reagir(&cle(conv), &id, &auteur, &emoji)?,
            Evenement::Reactions { conv, id, liste } => b.reactions(&cle(conv), &id, &liste)?,
            Evenement::MediaPret { conv, id, fichier } => b.media_pret(&cle(conv), &id, &fichier)?,
            Evenement::MediaEchec { conv, id } => rel.medias_echec.push((cle(conv), id)),
            Evenement::Avatar { conv, fichier } => {
                if let Some(ancien) = b.changer_avatar(&cle(conv), fichier.as_deref())? {
                    b.medias.supprimer(&ancien);
                }
            }
            Evenement::Nom { conv, nom } => b.nommer(&cle(conv), &nom)?,
            Evenement::LuAilleurs { conv } => b.marquer_lu(&cle(conv))?,
            Evenement::LusJusqua { conv, id } => b.lus_jusqua(&cle(conv), id)?,
            Evenement::Avis(t) => rel.avis.push((r, t)),
        }
        Ok(())
    }

    pub fn conversations(&self) -> Res<Vec<Conversation>> {
        self.base.conversations()
    }
}
