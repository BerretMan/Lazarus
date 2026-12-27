//! WhatsApp comme appareil lié (`whatsapp-rust`). Client non officiel : le compte peut être suspendu.
mod contenu;
mod envoi;
mod film;
mod medias;
mod photos;
mod registre;
mod retrouver;

use contenu::{Contenu, Effet, contenu, effet};
use envoi::{Envoi, Quoi};
use lazarus_core::connecteur::{Commande, Emetteur, EtatConnexion, Evenement};
use lazarus_core::dossiers::{ecrire_prive, fichier_prive};
use lazarus_core::invitation::numero;
use lazarus_core::modele::{Conversation, Etat, IdConv, Message, Participant, Reseau};
use lazarus_core::pilote::{Fin, Ordres, Session, demander};
use registre::{Acteur, Fiche, Geste, Partage, Registre};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use whatsapp_rust::pair_code::PairCodeOptions;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::types::events::{Event, EventHandler};
use whatsapp_rust::wacore::types::message::{EditAttribute, MessageSource};
use whatsapp_rust::wacore::types::presence::ReceiptType;
use whatsapp_rust::wacore_binary::JidExt;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::{Client, Jid};

const MAX_HISTORIQUE: usize = 60;
const DELAI: Duration = Duration::from_secs(30);
/// Au-delà, WhatsApp finit par refuser d'en donner d'autres.
const MAX_CODES: u32 = 5;
/// Entre le code recopié et la réponse de WhatsApp.
const GRACE: Duration = Duration::from_secs(60);
const EXPIRE: &str = "Le code a expiré. Recommencez quand le téléphone est prêt.";

pub struct WhatsApp {
    base: PathBuf,
    /// Noms connus ; créé une fois le compte relié, il sert donc aussi de témoin.
    noms: PathBuf,
    /// Auteur de chaque message (`registre.rs`).
    registre: PathBuf,
}

impl WhatsApp {
    pub fn new(dossier: &Path) -> Self {
        Self {
            base: dossier.join("whatsapp.db"),
            noms: dossier.join("whatsapp-noms.json"),
            registre: dossier.join("whatsapp-registre.jsonl"),
        }
    }
}

/// Transmet les événements dans l'ordre : les rappels du `Bot`, eux, peuvent se croiser.
struct Relais(mpsc::UnboundedSender<Arc<Event>>);

impl EventHandler for Relais {
    fn handle_event(&self, e: Arc<Event>) {
        let _ = self.0.send(e);
    }
}

impl Session for WhatsApp {
    fn enregistree(&self) -> bool {
        self.noms.exists() && self.base.exists()
    }

    fn effacer(&self) {
        let base = self.base.display();
        for f in [self.noms.clone(), self.registre.clone(), self.base.clone(), format!("{base}-wal").into(), format!("{base}-shm").into()] {
            let _ = std::fs::remove_file(f);
        }
    }

    async fn vivre(self: Arc<Self>, mut ordres: Ordres, e: Emetteur) -> Result<Fin, String> {
        let mut numero = None;
        if !self.enregistree() {
            self.effacer(); // reste d'un appairage inachevé
            // Sur le téléphone, impossible de scanner son propre écran : on passe par un code.
            if cfg!(target_os = "android") {
                let aide = "Celui de votre compte WhatsApp, avec l'indicatif, par exemple +33 6 12 34 56 78.";
                let mut titre = "Numéro de téléphone";
                while numero.is_none() {
                    let Some(n) = demander(&mut ordres, &e, titre, aide, false).await else { return Ok(Fin::Deconnecte) };
                    numero = international(&n);
                    titre = "Numéro incomplet : ajoutez l'indicatif du pays";
                }
            }
        }
        fichier_prive(&self.base).map_err(|x| x.to_string())?;
        let base = SqliteStore::open(&self.base.to_string_lossy()).await.map_err(|x| format!("base WhatsApp : {x}"))?;
        let (tx, evts) = mpsc::unbounded_channel();
        let mut b = Bot::builder().with_backend(base).with_event_handler(Relais(tx));
        if let Some(n) = &numero {
            b = b.with_pair_code(PairCodeOptions { phone_number: n.clone(), ..Default::default() });
        }
        let bot = b.build().await.map_err(|x| x.to_string())?;
        let client = bot.client();
        let poignee = bot.spawn(); // lâchée, elle arrête le client
        let noms = std::fs::read(&self.noms).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let medias = Arc::new(medias::Medias::new(client.clone(), e.clone()));
        let registre = Partage::new(Registre::ouvrir(&self.registre));
        let (envois, a_envoyer) = mpsc::unbounded_channel();
        let (photos, a_montrer) = mpsc::unbounded_channel();
        let mut taches = JoinSet::new();
        taches.spawn(envoi::expedier(medias.clone(), registre.clone(), a_envoyer));
        taches.spawn(photos::servir(medias.clone(), e.clone(), a_montrer));
        let mut v = Vie {
            client,
            e,
            fichier: self.noms.clone(),
            noms,
            noms_modifies: false,
            a_lire: HashMap::new(),
            appairage: numero.map(|numero| Appairage { numero, codes: 0, expire: None }),
            medias,
            demandes: Arc::default(),
            envois,
            photos,
            registre,
            taches,
        };
        let r = v.boucle(evts, &mut ordres).await;
        lazarus_core::platform::garder_actif(None);
        v.sauver_noms();
        // Avant l'arrêt du client : un envoi interrompu est marqué en échec, plus aucun fichier n'est écrit.
        v.taches.shutdown().await;
        v.registre.prendre().ecrire();
        if tokio::time::timeout(Duration::from_secs(10), poignee.shutdown()).await.is_err() {
            log::warn!("whatsapp : arrêt trop long");
        }
        r
    }
}

struct Appairage {
    numero: String,
    codes: u32,
    expire: Option<Instant>,
}

/// Le numéro doit être complet : WhatsApp donnerait sinon un code qui ne mène à aucun compte.
fn international(saisie: &str) -> Option<String> {
    let s = saisie.trim();
    numero(s, "").or_else(|| (!s.starts_with(['0', '+'])).then(|| numero(&format!("+{s}"), ""))?)
}

struct Vie {
    client: Arc<Client>,
    e: Emetteur,
    fichier: PathBuf,
    noms: BTreeMap<String, String>,
    noms_modifies: bool,
    /// Messages reçus dont l'accusé de lecture n'est pas parti : (auteur, identifiant).
    a_lire: HashMap<String, Vec<(Jid, String)>>,
    /// Liaison par code en cours.
    appairage: Option<Appairage>,
    medias: Arc<medias::Medias>,
    demandes: Arc<retrouver::Demandes>,
    envois: mpsc::UnboundedSender<Envoi>,
    photos: mpsc::UnboundedSender<photos::Ordre>,
    registre: Partage,
    /// Arrêtées avec la session.
    taches: JoinSet<()>,
}

fn suivi(j: &Jid) -> bool {
    j.is_group() || j.is_pn() || j.is_lid()
}

async fn cle(client: &Client, j: &Jid, autre: Option<&Jid>) -> String {
    if !j.is_lid() {
        return j.to_non_ad_string();
    }
    if let Some(a) = autre.filter(|a| a.is_pn()) {
        return a.to_non_ad_string();
    }
    match client.get_lid_pn_entry(j).await {
        Ok(Some(x)) => Jid::pn(&*x.phone_number).to_non_ad_string(),
        _ => j.to_non_ad_string(),
    }
}

/// Numéro d'une adresse ; vide si WhatsApp ne donne que le « LID ».
fn numero_de(adresse: &str) -> String {
    adresse.strip_suffix("@s.whatsapp.net").map(|n| format!("+{n}")).unwrap_or_default()
}

async fn participants(client: Arc<Client>, e: Emetteur, conv: String, noms: BTreeMap<String, String>) {
    let Ok(j) = conv.parse::<Jid>() else { return };
    let fiche = |adresse: String, pseudo: Option<String>| {
        let pseudo = Some(numero_de(&adresse)).filter(|n| !n.is_empty()).or(pseudo).unwrap_or_default();
        // Un contact sans nom porte son numéro.
        let nom = noms.get(&adresse).filter(|n| **n != pseudo).cloned().unwrap_or_default();
        Participant { adresse, nom, pseudo }
    };
    let mut liste = vec![];
    if j.is_group() {
        let Ok(Ok(g)) = tokio::time::timeout(DELAI, client.groups().fetch_metadata(&j)).await else {
            log::warn!("whatsapp : participants non reçus");
            return;
        };
        let miens: Vec<String> = [client.pn(), client.lid()].into_iter().flatten().map(|j| j.to_non_ad_string()).collect();
        for p in &g.participants {
            let adresse = cle(&client, &p.jid, p.phone_number.as_ref()).await;
            if !miens.contains(&adresse) && !miens.contains(&p.jid.to_non_ad_string()) {
                liste.push(fiche(adresse, p.username.as_ref().map(|u| format!("@{u}"))));
            }
        }
    } else {
        liste.push(fiche(conv.clone(), None));
    }
    e.emettre(Evenement::Participants { conv, liste });
}

fn distant(r: &whatsapp_rust::SendResult) -> String {
    r.message_id.as_str().to_string()
}

/// Une conversation extraite de l'historique envoyé par le téléphone.
#[derive(Debug, PartialEq)]
struct Archive {
    jid: String,
    numero: Option<String>,
    nom: Option<String>,
    non_lus: u32,
    messages: Vec<Ancien>,
    /// Suppressions et modifications rangées à part des messages : (cible, auteur du geste, de moi, geste).
    gestes: Vec<(String, String, bool, Geste)>,
    /// Messages que le téléphone sait supprimés.
    retires: Vec<String>,
}

#[derive(Debug, PartialEq)]
struct Ancien {
    id: String,
    /// Vide dans une conversation à deux.
    auteur: String,
    moi: bool,
    contenu: Contenu,
    joint: bool,
    /// Le téléphone donne le texte déjà modifié.
    modifie: bool,
    /// (auteur, de moi, emoji) ; auteur vide dans une conversation à deux.
    reactions: Vec<(String, bool, String)>,
    date: i64,
    lu: bool,
}

fn archives(h: &wa::HistorySync) -> Vec<Archive> {
    h.conversations
        .iter()
        .map(|c| {
            let (mut gestes, mut retires) = (vec![], vec![]);
            let mut messages: Vec<_> = c
                .messages
                .iter()
                .filter_map(|m| {
                    let w = m.message.as_option()?;
                    let cle = w.key.as_option()?;
                    let auteur = w.participant.as_ref().or(cle.participant.as_ref()).cloned().unwrap_or_default();
                    let lu = matches!(w.status, Some(wa::web_message_info::Status::READ | wa::web_message_info::Status::PLAYED));
                    let moi = cle.from_me == Some(true);
                    let id = cle.id.clone()?;
                    if w.message_stub_type == Some(wa::web_message_info::StubType::REVOKE) {
                        retires.push(id);
                        return None;
                    }
                    let mut m = w.message.as_option()?;
                    let mut modifie = false;
                    match effet(m) {
                        // Un message modifié peut remplacer l'original sous le même identifiant.
                        Some((cible, Effet::Geste(Geste::Texte(_)))) if cible == id => (m, modifie) = (contenu::modifie(m)?, true),
                        Some((cible, Effet::Geste(g))) => {
                            gestes.push((cible, auteur, moi, g));
                            return None;
                        }
                        _ => {}
                    }
                    let reactions = w.reactions.iter().filter_map(|r| {
                        let k = r.key.as_option()?;
                        let emoji = contenu::emoji(r.text.as_deref()).filter(|e| !e.is_empty())?;
                        Some((k.participant.clone().unwrap_or_default(), k.from_me == Some(true), emoji))
                    });
                    Some(Ancien {
                        id,
                        contenu: contenu(m, moi, &auteur)?,
                        joint: contenu::joint(m),
                        modifie,
                        reactions: reactions.collect(),
                        auteur,
                        moi,
                        date: w.message_timestamp? as i64 * 1000,
                        lu,
                    })
                })
                .collect();
            messages.sort_by_key(|m| std::cmp::Reverse(m.date));
            messages.truncate(MAX_HISTORIQUE);
            Archive {
                jid: c.id.clone(),
                numero: c.pn_jid.clone(),
                nom: c.name.clone().or(c.display_name.clone()).filter(|n| !n.is_empty()),
                non_lus: c.unread_count.unwrap_or(0),
                messages,
                gestes,
                retires,
            }
        })
        .collect()
}

impl Vie {
    /// Une personne a deux adresses (numéro et « LID ») : on garde le numéro quand il est connu.
    async fn cle(&self, j: &Jid, autre: Option<&Jid>) -> String {
        cle(&self.client, j, autre).await
    }

    async fn cle_source(&self, s: &MessageSource) -> String {
        let autre = if s.is_group {
            None
        } else if s.is_from_me {
            s.recipient_alt.as_ref()
        } else {
            s.sender_alt.as_ref()
        };
        self.cle(&s.chat, autre).await
    }

    fn apprendre(&mut self, cle: &str, nom: &str) {
        if !nom.is_empty() && self.noms.get(cle).is_none_or(|n| n != nom) {
            self.noms.insert(cle.into(), nom.into());
            self.noms_modifies = true;
            self.e.emettre(Evenement::Nom { conv: cle.into(), nom: nom.into() });
        }
    }

    fn sauver_noms(&mut self) {
        if !std::mem::take(&mut self.noms_modifies) {
            return;
        }
        let r = serde_json::to_vec(&self.noms).map_err(Into::into).and_then(|b| ecrire_prive(&self.fichier, &b));
        if let Err(x) = r {
            log::error!("noms WhatsApp : {x}");
        }
    }

    fn conversation(&self, cle: &str, groupe: bool, non_lus: Option<u32>) {
        let conv = Conversation {
            cle: IdConv::new(Reseau::WhatsApp, cle),
            // Vide = la base garde le titre connu, ou en met un provisoire.
            titre: self.noms.get(cle).cloned().unwrap_or_default(),
            groupe,
            non_lus: 0,
            dernier: 0,
            apercu: String::new(),
            avatar: None,
        };
        self.e.emettre(Evenement::Conversation { conv, non_lus });
    }

    async fn nom_du_groupe(&mut self, j: &Jid) {
        if let Ok(Ok(g)) = tokio::time::timeout(Duration::from_secs(10), self.client.groups().fetch_metadata(j)).await {
            self.apprendre(&j.to_non_ad_string(), g.subject.as_deref().unwrap_or_default());
        }
    }

    async fn boucle(&mut self, mut evts: mpsc::UnboundedReceiver<Arc<Event>>, ordres: &mut Ordres) -> Result<Fin, String> {
        let mut horloge = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                x = evts.recv() => match x {
                    None => return Err("client WhatsApp arrêté".into()),
                    Some(x) => if let Some(fin) = self.evenement(x).await {
                        return Ok(fin);
                    },
                },
                _ = horloge.tick() => {
                    self.sauver_noms();
                    self.registre.prendre().ecrire();
                    while self.taches.try_join_next().is_some() {}
                    if self.appairage.as_ref().and_then(|a| a.expire).is_some_and(|t| Instant::now() > t) {
                        return Ok(Fin::Arret { raison: EXPIRE.into(), efface: true });
                    }
                }
                c = ordres.recv() => match c {
                    None => return Err("appli fermée".into()),
                    Some(Commande::Deconnecter) => {
                        // Retire Lazarus des appareils liés ; sans réseau, l'effacement local suffit.
                        let _ = tokio::time::timeout(Duration::from_secs(10), self.client.logout()).await;
                        return Ok(Fin::Deconnecte);
                    }
                    Some(Commande::Envoyer { conv, texte, local, media }) => {
                        self.expedier(conv, Quoi::Message { texte, local, media });
                    }
                    Some(Commande::Reagir { conv, id, emoji }) => self.expedier(conv, Quoi::Reagir { id, emoji }),
                    Some(Commande::Supprimer { conv, id }) => self.expedier(conv, Quoi::Supprimer { id }),
                    Some(Commande::Modifier { conv, id, texte }) => self.expedier(conv, Quoi::Modifier { id, texte }),
                    Some(Commande::ChargerMedia { conv, id, media }) => {
                        self.taches.spawn(self.medias.clone().charger(conv, id, media.reference));
                    }
                    Some(Commande::ChargerAvatar { conv }) => {
                        let _ = self.photos.send(photos::Ordre::Voir(conv));
                    }
                    Some(Commande::MarquerLu { conv }) => self.marquer_lu(&conv),
                    Some(Commande::ChargerParticipants { conv }) => {
                        self.taches.spawn(participants(self.client.clone(), self.e.clone(), conv, self.noms.clone()));
                    }
                    Some(Commande::RetrouverMedias { conv, avant }) => {
                        self.taches.spawn(retrouver::demander(self.medias.clone(), self.demandes.clone(), conv, avant));
                    }
                    Some(Commande::ChercherNumero(n)) => {
                        let (client, e) = (self.client.clone(), self.e.clone());
                        self.taches.spawn(async move {
                            let j = Jid::pn(&*n);
                            let r = tokio::time::timeout(DELAI, client.contacts().is_on_whatsapp(std::slice::from_ref(&j))).await;
                            let r = match r {
                                // WhatsApp peut corriger le numéro (neuvième chiffre au Brésil).
                                Ok(Ok(l)) => Ok(l.iter().find(|x| x.is_registered).map(|x| if x.jid.is_pn() { &x.jid } else { &j }.to_non_ad_string())),
                                _ => Err(()),
                            };
                            e.emettre(Evenement::Numero(r));
                        });
                    }
                    // L'historique arrive de lui-même après l'appairage.
                    Some(_) => {}
                }
            }
        }
    }

    /// Un code ne survit pas à la connexion qui l'a donné : l'ancien laisserait WhatsApp attendre sans fin.
    fn autre_code(&mut self) -> Option<Fin> {
        let a = self.appairage.as_mut().filter(|a| a.codes > 0)?;
        if a.codes >= MAX_CODES {
            return Some(Fin::Arret { raison: "La liaison n'aboutit pas. Réessayez dans quelques minutes.".into(), efface: true });
        }
        a.expire = None;
        self.e.etat(EtatConnexion::EnCours);
        let (client, e) = (self.client.clone(), self.e.clone());
        let o = PairCodeOptions { phone_number: a.numero.clone(), ..Default::default() };
        self.taches.spawn(async move {
            while client.wait_for_socket_ready(DELAI).await.is_err() {
                e.etat(EtatConnexion::HorsLigne("Pas de connexion".into()));
            }
            // Un échec revient par `PairingCodeError`.
            let _ = client.pair_with_code(o).await;
        });
        None
    }

    fn expedier(&self, conv: String, quoi: Quoi) {
        let _ = self.envois.send(Envoi::new(self.e.clone(), conv, quoi));
    }

    fn marquer_lu(&mut self, conv: &str) {
        let (Some(lus), Ok(chat)) = (self.a_lire.remove(conv), conv.parse::<Jid>()) else { return };
        let mut par_auteur: HashMap<Jid, Vec<String>> = HashMap::new();
        for (j, id) in lus {
            par_auteur.entry(j).or_default().push(id);
        }
        let client = self.client.clone();
        tokio::spawn(async move {
            for (j, ids) in par_auteur {
                let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
                let auteur = chat.is_group().then_some(&j);
                let _ = tokio::time::timeout(DELAI, client.mark_as_read(&chat, auteur, &ids)).await;
            }
        });
    }

    async fn evenement(&mut self, x: Arc<Event>) -> Option<Fin> {
        let arret = |raison: String, efface| Some(Fin::Arret { raison, efface });
        match &*x {
            Event::PairingQrCode(q) if self.appairage.is_none() => self.e.etat(EtatConnexion::Qr {
                contenu: q.code.clone(),
                aide: "Sur votre téléphone : WhatsApp, Appareils connectés, Connecter un appareil, puis scannez ce code.".into(),
            }),
            Event::PairingCode(c) => {
                let mut aide =
                    "Dans WhatsApp : Appareils connectés, Connecter un appareil, Connecter avec un numéro, puis recopiez ce code. \
                     Il vaut trois minutes."
                        .to_string();
                if let Some(a) = &mut self.appairage {
                    if a.codes > 0 {
                        aide.insert_str(0, "Nouveau code, l'ancien ne marche plus. ");
                    }
                    a.codes += 1;
                    a.expire = Some(Instant::now() + c.timeout + GRACE);
                }
                lazarus_core::platform::garder_actif(Some(&c.code));
                self.e.etat(EtatConnexion::Code { code: c.code.clone(), aide });
            }
            Event::PairingCodeRefresh(_) => return self.autre_code(),
            Event::PairingCodeError(_) => return arret("WhatsApp n'a pas donné de code. Vérifiez le numéro et recommencez.".into(), true),
            // Les codes QR s'épuisent avant le code à recopier, qui tient sur la même connexion.
            Event::PairingQrCodesExhausted(x) if x.disconnected => return arret(EXPIRE.into(), true),
            Event::PairSuccess(_) => {
                self.appairage = None;
                self.e.etat(EtatConnexion::EnCours);
            }
            Event::Connected(_) => {
                self.appairage = None;
                lazarus_core::platform::garder_actif(None);
                self.noms_modifies = true; // crée le témoin « compte relié »
                self.sauver_noms();
                if let Some(j) = self.client.pn() {
                    self.e.emettre(Evenement::Identite { nom: self.client.push_name(), numero: j.user_base().to_string() });
                }
                let compte = match (self.client.push_name(), self.client.pn()) {
                    (n, _) if !n.is_empty() => n,
                    (_, Some(j)) => format!("+{}", j.user_base()),
                    _ => "WhatsApp".into(),
                };
                self.e.etat(EtatConnexion::Connecte { compte });
                if let Ok(Ok(l)) = tokio::time::timeout(DELAI, self.client.groups().list_participating()).await {
                    for g in l {
                        self.apprendre(&g.id.to_non_ad_string(), g.subject.as_deref().unwrap_or_default());
                    }
                }
            }
            Event::Disconnected(_) if self.fichier.exists() => self.e.etat(EtatConnexion::HorsLigne(String::new())),
            Event::Disconnected(_) => return self.autre_code(),
            Event::LoggedOut(_) => return arret("WhatsApp a délié cet appareil. Reliez le compte à nouveau.".into(), true),
            Event::TemporaryBan(b) => {
                let h = b.expire.as_secs().div_ceil(3600);
                return arret(format!("WhatsApp a suspendu ce compte pour environ {h} h. N'insistez pas avant."), false);
            }
            Event::ClientOutdated(_) => return arret("WhatsApp exige une version plus récente. Mettez Lazarus à jour.".into(), false),
            Event::StreamReplaced(_) => return arret("Cette session est ouverte ailleurs.".into(), false),
            Event::ContactUpdate(c) => {
                let numero = c.action.pn_jid.as_deref().and_then(|j| j.parse().ok());
                let cle = self.cle(&c.jid, numero.as_ref()).await;
                let nom = c.action.full_name.as_deref().or(c.action.first_name.as_deref()).unwrap_or_default();
                self.apprendre(&cle, nom);
            }
            Event::PictureUpdate(p) if suivi(&p.jid) => {
                let conv = self.cle(&p.jid, None).await;
                let _ = self.photos.send(photos::Ordre::Changee { conv, retiree: p.removed });
            }
            Event::GroupUpdate(g)
                if matches!(*g.action, whatsapp_rust::wacore::stanza::groups::GroupNotificationAction::Subject { .. }) =>
            {
                self.nom_du_groupe(&g.group_jid).await;
            }
            Event::Messages(lot) => {
                for m in lot.messages.iter() {
                    self.message(m).await;
                }
            }
            Event::Receipt(r) if suivi(&r.source.chat) => {
                let conv = self.cle_source(&r.source).await;
                match r.r#type {
                    ReceiptType::ReadSelf | ReceiptType::PlayedSelf => {
                        self.a_lire.remove(&conv);
                        self.e.emettre(Evenement::LuAilleurs { conv });
                    }
                    // Dans un groupe, un seul lecteur ne veut pas dire « lu par tous ».
                    ReceiptType::Read | ReceiptType::Played if !r.source.is_group => {
                        for id in &r.message_ids {
                            let (conv, local) = (conv.clone(), id.to_string());
                            self.e.emettre(Evenement::Accuse { conv, local, distant: None, etat: Etat::Lu });
                        }
                    }
                    _ => {}
                }
            }
            Event::HistorySync(_) => {
                let y = x.clone();
                // Quelques vieux messages redemandés : leur nombre de non-lus ne vaut rien.
                let complement = matches!(&*x, Event::HistorySync(h) if h.sync_type() == retrouver::A_LA_DEMANDE);
                // Décompression et lecture lourdes : hors du fil des tâches.
                let lu = tokio::task::spawn_blocking(move || match &*y {
                    Event::HistorySync(h) => h.get().map(|h| {
                        let noms = h.pushnames.iter().filter_map(|p| Some((p.id.clone()?, p.pushname.clone()?))).collect::<HashMap<_, _>>();
                        (archives(h), noms)
                    }),
                    _ => None,
                });
                if let Ok(Some((l, pseudos))) = lu.await {
                    if complement {
                        let recus = l.iter().flat_map(|a| &a.messages);
                        let (n, k) = recus.fold((0, 0), |(n, k), m| (n + 1, k + usize::from(m.contenu.media.is_some())));
                        log::info!("whatsapp : {n} anciens messages rendus par le téléphone, dont {k} avec un média");
                    }
                    for a in l {
                        self.archive(a, &pseudos, complement).await;
                    }
                }
            }
            _ => {}
        }
        None
    }

    async fn message(&mut self, m: &whatsapp_rust::wacore::types::events::InboundMessage) {
        let s = &m.info.source;
        if m.info.is_status_stanza || !suivi(&s.chat) {
            return;
        }
        if let Some((cible, x)) = effet(&m.message) {
            // Sans origine, la bibliothèque n'a pas pu vérifier la modification.
            if !matches!(x, Effet::Geste(Geste::Texte(_))) || m.edit_origin.is_some() {
                self.effet(s, &m.info.edit, &cible, x).await;
            }
            return;
        }
        let Some(Contenu { texte, media }) = contenu(&m.message, s.is_from_me, &s.sender.to_non_ad_string()) else { return };
        let conv = self.cle_source(s).await;
        let id = m.info.id.to_string();
        let mut fiche = Fiche { joint: contenu::joint(&m.message), date: m.info.timestamp.as_millis() / 1000, ..Default::default() };
        if !s.is_from_me {
            fiche.auteur = s.sender.to_non_ad_string();
            fiche.personne = self.cle(&s.sender, s.sender_alt.as_ref()).await;
        }
        {
            let mut r = self.registre.prendre();
            if s.is_from_me && fiche.joint {
                r.garder_media(&id, (*m.message).clone());
            }
            if !r.noter(&conv, &id, fiche) {
                return;
            }
        }
        if s.is_group && !self.noms.contains_key(&conv) {
            self.nom_du_groupe(&s.chat).await;
        }
        self.conversation(&conv, s.is_group, None);
        let vise = (conv.clone(), id.clone());
        let auteur = if s.is_from_me {
            String::new()
        } else {
            self.a_lire.entry(conv.clone()).or_default().push((s.sender.to_non_ad(), id.clone()));
            let cle = self.cle(&s.sender, s.sender_alt.as_ref()).await;
            let nom = self.noms.get(&cle).cloned().unwrap_or_else(|| m.info.push_name.to_string());
            if s.is_group {
                self.e.emettre(Evenement::Membre { conv: conv.clone(), nom: nom.clone(), adresse: cle });
            }
            nom
        };
        self.e.emettre(Evenement::Message {
            msg: Message {
                conv: IdConv::new(Reseau::WhatsApp, conv),
                id,
                auteur,
                moi: s.is_from_me,
                texte,
                date: m.info.timestamp.as_millis(),
                etat: Etat::Envoye,
                media,
            },
            nouveau: !s.is_from_me,
        });
        self.reprendre(&vise.0, &vise.1);
    }

    fn reprendre(&self, conv: &str, id: &str) {
        let l = self.registre.prendre().reprendre(conv, id);
        l.into_iter().for_each(|x| self.e.emettre(x));
    }

    /// Réaction, suppression ou modification reçue en direct.
    async fn effet(&mut self, s: &MessageSource, attribut: &EditAttribute, cible: &str, x: Effet) {
        let conv = self.cle_source(s).await;
        let qui = self.cle(&s.sender, s.sender_alt.as_ref()).await;
        let geste = match x {
            Effet::Reaction(emoji) => {
                let auteur = if s.is_from_me { String::new() } else { qui };
                return self.e.emettre(Evenement::Reaction { conv, id: cible.into(), auteur, emoji });
            }
            Effet::Geste(g) => g,
        };
        let admin = geste == Geste::Retrait && *attribut == EditAttribute::AdminRevoke && s.is_group;
        let acteur = if s.is_from_me || (admin && self.est_admin(s).await) {
            Acteur::Sur
        } else {
            let adresses = [Some(&s.sender), s.sender_alt.as_ref()];
            Acteur::Personne(adresses.into_iter().flatten().map(Jid::to_non_ad_string).chain([qui]).collect())
        };
        let r = self.registre.prendre().agir(&conv, cible, acteur, geste);
        if let Some(x) = r {
            self.e.emettre(x);
        }
    }

    /// Demandé au serveur : l'annonce « suppression par un administrateur » ne suffit pas.
    async fn est_admin(&self, s: &MessageSource) -> bool {
        let g = tokio::time::timeout(Duration::from_secs(10), self.client.groups().fetch_metadata(&s.chat)).await;
        let Ok(Ok(g)) = g else { return false };
        let qui = [Some(s.sender.to_non_ad()), s.sender_alt.as_ref().map(Jid::to_non_ad)];
        g.participants.iter().filter(|p| p.is_admin()).any(|p| {
            let p = [Some(&p.jid), p.phone_number.as_ref(), p.lid.as_ref()];
            p.into_iter().flatten().any(|j| qui.contains(&Some(j.to_non_ad())))
        })
    }

    async fn archive(&mut self, a: Archive, pseudos: &HashMap<String, String>, complement: bool) {
        let Ok(j) = a.jid.parse::<Jid>() else { return };
        if !suivi(&j) {
            return;
        }
        let numero = a.numero.as_deref().and_then(|n| n.parse().ok());
        let conv = self.cle(&j, numero.as_ref()).await;
        for id in a.retires {
            let r = self.registre.prendre().agir(&conv, &id, Acteur::Sur, Geste::Retrait);
            r.into_iter().for_each(|x| self.e.emettre(x));
        }
        if a.messages.is_empty() && a.gestes.is_empty() {
            return;
        }
        if let Some(n) = &a.nom {
            self.apprendre(&conv, n);
        }
        if !a.messages.is_empty() {
            self.conversation(&conv, j.is_group(), (!complement).then_some(a.non_lus));
        }
        for Ancien { id, auteur, moi, contenu: Contenu { texte, media }, joint, modifie, reactions, date, lu } in a.messages {
            let brut = if auteur.is_empty() { a.jid.clone() } else { auteur };
            let personne = self.adresse(&brut).await;
            let de = |x: &str| if moi { String::new() } else { x.to_string() };
            let fiche = Fiche { auteur: de(&brut), personne: de(&personne), joint, date: date / 1000, retire: false };
            if !self.registre.prendre().noter(&conv, &id, fiche) {
                continue;
            }
            let auteur = match brut.parse::<Jid>() {
                Ok(_) if !moi => self.noms.get(&personne).or(pseudos.get(&brut)).or(pseudos.get(&personne)).cloned().unwrap_or_default(),
                _ => String::new(),
            };
            if j.is_group() && !moi {
                self.e.emettre(Evenement::Membre { conv: conv.clone(), nom: auteur.clone(), adresse: personne });
            }
            let etat = if moi && lu { Etat::Lu } else { Etat::Envoye };
            let (cle, vise) = (IdConv::new(Reseau::WhatsApp, conv.clone()), id.clone());
            // La base ne change pas le texte d'un message qu'elle connaît : il faut le lui dire.
            let corrige = modifie.then(|| Evenement::Modifie { conv: conv.clone(), id: id.clone(), texte: texte.clone() });
            let msg = Message { conv: cle, id, auteur, moi, texte, date, etat, media };
            self.e.emettre(Evenement::Message { msg, nouveau: false });
            corrige.into_iter().for_each(|x| self.e.emettre(x));
            self.reprendre(&conv, &vise);
            for (auteur, moi, emoji) in reactions {
                let auteur = match (moi, auteur.is_empty()) {
                    (true, _) => String::new(),
                    (_, true) => conv.clone(),
                    _ => self.adresse(&auteur).await,
                };
                self.e.emettre(Evenement::Reaction { conv: conv.clone(), id: vise.clone(), auteur, emoji });
            }
        }
        for (cible, auteur, moi, geste) in a.gestes {
            let brut = if auteur.is_empty() { a.jid.clone() } else { auteur };
            let acteur = if moi { Acteur::Sur } else { Acteur::Personne(vec![self.adresse(&brut).await, brut]) };
            let r = self.registre.prendre().agir(&conv, &cible, acteur, geste);
            r.into_iter().for_each(|x| self.e.emettre(x));
        }
    }

    /// Adresse préférée d'une personne nommée dans l'historique.
    async fn adresse(&self, brut: &str) -> String {
        match brut.parse::<Jid>() {
            Ok(j) => self.cle(&j, None).await,
            Err(_) => brut.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numero_pour_le_code() {
        for (s, attendu) in [
            ("+33 6 12 34 56 78", Some("33612345678")),
            ("+33 06 12 34 56 78", Some("33612345678")),
            (" 33612345678 ", Some("33612345678")),
            ("0033612345678", Some("33612345678")),
            ("06 12 34 56 78", None),
            ("", None),
        ] {
            assert_eq!(international(s).as_deref(), attendu, "{s}");
        }
    }

    /// Les structures WhatsApp ne se construisent pas champ par champ hors de leur crate.
    pub fn fait<T: Default>(f: impl FnOnce(&mut T)) -> T {
        let mut m = T::default();
        f(&mut m);
        m
    }

    /// Photo complète, telle que WhatsApp l'annonce.
    pub fn photo() -> wa::message::ImageMessage {
        fait(|i: &mut wa::message::ImageMessage| {
            i.direct_path = Some("/v/t62/a.enc?oh=1".into());
            (i.media_key, i.file_sha256, i.file_enc_sha256) = (Some(vec![1; 32]), Some(vec![2; 32]), Some(vec![3; 32]));
            (i.file_length, i.width, i.height) = (Some(1234), Some(1600), Some(1200));
            i.caption = Some("la mer".into());
        })
    }

    fn texte(m: &wa::Message) -> Option<String> {
        contenu(m, false, "").map(|c| c.texte)
    }

    #[test]
    fn texte_affiche() {
        assert_eq!(texte(&fait(|m: &mut wa::Message| m.conversation = Some("salut".into()))).as_deref(), Some("salut"));
        // Photo sans adresse ni clé : impossible à récupérer, on le dit en texte.
        let photo = fait(|i: &mut wa::message::ImageMessage| i.caption = Some("la mer".into()));
        assert_eq!(texte(&fait(|m: &mut wa::Message| m.image_message = photo.into())).as_deref(), Some("[photo] la mer"));
        let vocal = fait(|a: &mut wa::message::AudioMessage| a.ptt = Some(true));
        assert_eq!(texte(&fait(|m: &mut wa::Message| m.audio_message = vocal.into())).as_deref(), Some("[vocal]"));
        assert_eq!(texte(&fait(|m: &mut wa::Message| m.reaction_message = wa::message::ReactionMessage::default().into())), None);
    }

    #[test]
    fn historique_trie_et_borne() {
        let un = |i: u64| {
            let cle = fait(|k: &mut wa::MessageKey| (k.id, k.from_me) = (Some(i.to_string()), Some(i == 1)));
            let info = fait(|w: &mut wa::WebMessageInfo| {
                w.key = cle.into();
                w.message = fait(|m: &mut wa::Message| m.conversation = Some(format!("m{i}"))).into();
                w.message_timestamp = Some(i);
            });
            fait(|h: &mut wa::HistorySyncMsg| h.message = info.into())
        };
        let c = fait(|c: &mut wa::Conversation| {
            c.id = "33600000000@s.whatsapp.net".into();
            c.messages = (1..=80).map(un).collect();
        });
        let l = archives(&fait(|h: &mut wa::HistorySync| h.conversations = vec![c]));
        assert_eq!(l[0].messages.len(), MAX_HISTORIQUE);
        assert_eq!((l[0].messages[0].id.as_str(), l[0].messages[0].date), ("80", 80_000));
    }

    #[test]
    fn historique_avec_media() {
        let cle = fait(|k: &mut wa::MessageKey| (k.id, k.participant) = (Some("A".into()), Some("7@lid".into())));
        let info = fait(|w: &mut wa::WebMessageInfo| {
            w.key = cle.into();
            w.message = fait(|m: &mut wa::Message| m.image_message = photo().into()).into();
            w.message_timestamp = Some(5);
        });
        let c = fait(|c: &mut wa::Conversation| {
            c.id = "1203@g.us".into();
            c.messages = vec![fait(|h: &mut wa::HistorySyncMsg| h.message = info.into())];
        });
        let l = archives(&fait(|h: &mut wa::HistorySync| h.conversations = vec![c]));
        let c = &l[0].messages[0].contenu;
        let r = contenu::Reference::lire(&c.media.as_ref().unwrap().reference).unwrap();
        // L'auteur sert à redemander au téléphone un média de groupe expiré.
        assert_eq!((c.texte.as_str(), r.auteur.as_str(), r.moi), ("la mer", "7@lid", false));
    }

    #[test]
    fn historique_gestes_et_reactions() {
        let dit = |t: &str| fait(|m: &mut wa::Message| m.conversation = Some(t.into()));
        let protocole = |cible: &str, f: &dyn Fn(&mut wa::message::ProtocolMessage)| {
            let p = fait(|p: &mut wa::message::ProtocolMessage| {
                p.key = fait(|k: &mut wa::MessageKey| k.id = Some(cible.into())).into();
                f(p);
            });
            fait(|m: &mut wa::Message| m.protocol_message = p.into())
        };
        use wa::message::protocol_message::Type;
        let corrige = |p: &mut wa::message::ProtocolMessage| {
            (p.r#type, p.edited_message) = (Some(Type::MESSAGE_EDIT), dit("corrigé").into());
        };
        let info = |id: &str, m: Option<wa::Message>| {
            fait(|w: &mut wa::WebMessageInfo| {
                w.key = fait(|k: &mut wa::MessageKey| k.id = Some(id.into())).into();
                w.message_timestamp = Some(5);
                match m {
                    Some(m) => w.message = m.into(),
                    None => w.message_stub_type = Some(wa::web_message_info::StubType::REVOKE),
                }
            })
        };
        let mut aime = info("A", Some(dit("salut")));
        let reaction = |moi, t: &str| {
            fait(|r: &mut wa::Reaction| {
                r.key = fait(|k: &mut wa::MessageKey| k.from_me = Some(moi)).into();
                r.text = Some(t.into());
            })
        };
        aime.reactions = vec![reaction(true, "👍"), reaction(false, "❤"), reaction(false, "")];
        let retrait = protocole("Z", &|p| p.r#type = Some(Type::REVOKE));
        let l = [
            aime,
            info("B", Some(protocole("B", &corrige))),
            info("C", Some(protocole("A", &corrige))),
            info("D", None),
            info("E", Some(retrait)),
        ];
        let c = fait(|c: &mut wa::Conversation| {
            c.id = "33600000000@s.whatsapp.net".into();
            c.messages = l.into_iter().map(|i| fait(|h: &mut wa::HistorySyncMsg| h.message = i.into())).collect();
        });
        let a = archives(&fait(|h: &mut wa::HistorySync| h.conversations = vec![c])).remove(0);
        let vus: Vec<_> = a.messages.iter().map(|m| (m.id.as_str(), m.contenu.texte.as_str(), m.modifie)).collect();
        assert_eq!(vus, [("A", "salut", false), ("B", "corrigé", true)]);
        assert_eq!(a.messages[0].reactions, [(String::new(), true, "👍".into()), (String::new(), false, "❤".into())]);
        assert_eq!(a.retires, ["D"]);
        let geste = |c: &str, g| (c.to_string(), String::new(), false, g);
        assert_eq!(a.gestes, [geste("A", Geste::Texte("corrigé".into())), geste("Z", Geste::Retrait)]);
    }

    #[test]
    fn sources_retenues() {
        for (j, ok) in [
            ("33600000000@s.whatsapp.net", true),
            ("123@lid", true),
            ("1203@g.us", true),
            ("status@broadcast", false),
            ("55@newsletter", false),
        ] {
            assert_eq!(suivi(&j.parse().unwrap()), ok, "{j}");
        }
    }
}
