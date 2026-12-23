//! Relie les connecteurs à la base : seul point d'entrée de l'interface.
use crate::base::{self, Base, Res};
use crate::connecteur::{Commande, Connecteur, Emetteur, EtatConnexion, Evenement};
use crate::invitation;
use crate::liens::Web;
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
    /// Mon nom et mon numéro, d'après WhatsApp.
    identite: Option<(String, String)>,
    /// Conversation dont je viens d'accepter l'invitation : montrer le contact dès qu'il est ajouté.
    acceptee: Option<IdConv>,
    /// Numéro cherché, dont la réponse déclenchera une invitation.
    cherche: bool,
    web: Option<Box<dyn Web>>,
    tx: mpsc::Sender<(Reseau, Evenement)>,
    rx: mpsc::Receiver<(Reseau, Evenement)>,
    reveil: Arc<dyn Fn() + Send + Sync>,
}

impl Hub {
    pub fn new(base: Base, reveil: Arc<dyn Fn() + Send + Sync>) -> Res<Self> {
        base.envois_interrompus()?;
        let (tx, rx) = mpsc::channel();
        Ok(Self {
            base,
            connecteurs: BTreeMap::new(),
            etats: BTreeMap::new(),
            ticket: None,
            identite: None,
            acceptee: None,
            cherche: false,
            web: None,
            tx,
            rx,
            reveil,
        })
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

    pub fn naviguer(&mut self, w: Box<dyn Web>) {
        self.web = Some(w);
    }

    /// Va chercher l'aperçu du lien d'un message, ou la vidéo de cet aperçu.
    pub fn demander_lien(&self, c: &IdConv, id: &str, url: &str, film: bool) {
        let Some(w) = &self.web else { return };
        let (e, conv, id, url) = (self.emetteur(c.reseau), c.id.clone(), id.to_string(), url.to_string());
        if film { w.film(e, conv, id, url) } else { w.apercu(e, conv, id, url) }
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
        if !conv.reseau.legendes() && media.is_some() && !texte.is_empty() {
            let date = maintenant();
            self.envoyer_un(conv, "", media, date)?;
            return self.envoyer_un(conv, texte, None, date + 1);
        }
        self.envoyer_un(conv, texte, media, maintenant())
    }

    fn envoyer_un(&self, conv: &IdConv, texte: &str, media: Option<Media>, date: i64) -> Res<()> {
        let m = Message {
            conv: conv.clone(),
            id: id_local(),
            auteur: String::new(),
            moi: true,
            texte: texte.into(),
            date,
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

    /// Mon nom et mon numéro, si WhatsApp est relié.
    pub fn identite(&self) -> Option<(&str, &str)> {
        let i = self.identite.as_ref().filter(|_| matches!(self.etat(Reseau::WhatsApp), EtatConnexion::Connecte { .. }))?;
        Some((&i.0, &i.1))
    }

    /// Invite quelqu'un sur Lazarus par son numéro. L'erreur est à montrer telle quelle.
    pub fn inviter_numero(&mut self, saisie: &str) -> Result<(), &'static str> {
        let Some((_, mien)) = self.identite() else { return Err("Reliez d'abord WhatsApp : c'est par lui que part l'invitation.") };
        let Some(n) = invitation::numero(saisie, mien) else {
            return Err("Numéro incomplet. Ajoutez l'indicatif, par exemple +33 6 12 34 56 78.");
        };
        if n == mien {
            return Err("C'est votre propre numéro.");
        }
        if self.ticket.is_none() {
            return Err("Créez d'abord votre compte Lazarus.");
        }
        if !std::mem::replace(&mut self.cherche, true) {
            self.commander(Reseau::WhatsApp, Commande::ChercherNumero(n));
        }
        Ok(())
    }

    /// Accepte l'invitation reçue dans `conv`, et répond par mon ticket. Faux si je n'ai pas encore de compte Lazarus.
    pub fn accepter_invitation(&mut self, conv: &IdConv, ticket: &str) -> Res<bool> {
        let Some(mien) = self.ticket.clone() else { return Ok(false) };
        // C'est moi qui avais invité : la personne a déjà mon ticket.
        if !self.base.invitation_en_attente(conv)? {
            self.envoyer(conv, &invitation::repondre(&mien))?;
        }
        self.acceptee = Some(conv.clone());
        self.commander(Reseau::Lazarus, Commande::AjouterContact(ticket.into(), Some(conv.clone())));
        Ok(true)
    }

    /// Suite de `inviter_numero`, une fois la personne trouvée.
    fn inviter(&self, conv: IdConv, rel: &mut Releve) -> Res<()> {
        let connu = self.base.personnes()?.into_iter().find(|p| p.a(&conv));
        if let Some(c) = connu.iter().flat_map(|p| &p.comptes).find(|c| c.cle.reseau == Reseau::Lazarus) {
            rel.avis.push((Reseau::Lazarus, "cette personne est déjà dans vos contacts.".into()));
            rel.ouvrir = Some(c.cle.clone());
            return Ok(());
        }
        let Some(mien) = &self.ticket else { return Ok(()) };
        self.envoyer(&conv, &invitation::proposer(mien))?;
        self.base.noter_invitation(&conv)?;
        rel.avis.push((Reseau::Lazarus, "invitation envoyée par WhatsApp. Le contact s'ajoutera dès que la personne aura accepté.".into()));
        rel.ouvrir = Some(conv);
        Ok(())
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
                if r == Reseau::WhatsApp && !matches!(s, EtatConnexion::Connecte { .. }) {
                    self.cherche = false;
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
                // Réponse à mon invitation : ajouter la personne sans rien demander. Un ticket que je n'attends pas, lui,
                // demande un geste.
                if inconnu
                    && !msg.moi
                    && r != Reseau::Lazarus
                    && let Some((t, _)) = invitation::extraire(&msg.texte)
                    && b.invitation_en_attente(&msg.conv)?
                {
                    self.commander(Reseau::Lazarus, Commande::AjouterContact(t.ecrire(), Some(msg.conv.clone())));
                }
                if inconnu && nouveau && !msg.moi {
                    rel.nouveaux.push(msg);
                }
            }
            Evenement::DejaEnregistre(msg) => rel.nouveaux.push(msg),
            Evenement::Ticket(t) => self.ticket = Some(t),
            Evenement::Identite { nom, numero } => self.identite = Some((nom, numero)),
            Evenement::Numero(x) => {
                if std::mem::take(&mut self.cherche) {
                    match x {
                        Ok(Some(conv)) => self.inviter(cle(conv), rel)?,
                        Ok(None) => rel.avis.push((r, "personne n'a ce numéro. Rien n'a été envoyé.".into())),
                        Err(()) => rel.avis.push((r, "recherche du numéro impossible. Rien n'a été envoyé.".into())),
                    }
                }
            }
            Evenement::Relie { conv, origine } => {
                let conv = cle(conv);
                b.regrouper(&origine, &conv)?;
                b.oublier_invitation(&origine)?;
                if self.acceptee.take_if(|a| *a == origine).is_some() {
                    rel.ouvrir = Some(conv);
                } else {
                    rel.avis.push((r, "votre invitation est acceptée. Le contact est ajouté.".into()));
                }
            }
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
            Evenement::Apercu { conv, id, apercu: Some(a) } => b.garder_apercu(&cle(conv), &id, &a)?,
            Evenement::Film { conv, id, fichier: Some(f) } => b.garder_film(&cle(conv), &id, &f)?,
            Evenement::Apercu { conv, id, .. } | Evenement::Film { conv, id, .. } => rel.medias_echec.push((cle(conv), id)),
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
