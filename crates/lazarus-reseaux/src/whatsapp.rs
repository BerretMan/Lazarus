//! WhatsApp comme appareil lié (`whatsapp-rust`). Client non officiel : le compte peut être suspendu.
mod contenu;
mod envoi;
mod medias;
mod photos;

use contenu::{Contenu, contenu};
use envoi::Envoi;
use lazarus_core::connecteur::{Commande, Emetteur, EtatConnexion, Evenement};
use lazarus_core::dossiers::{ecrire_prive, fichier_prive};
use lazarus_core::modele::{Conversation, Etat, IdConv, Message, Reseau};
use lazarus_core::pilote::{Fin, Ordres, Session, demander};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use whatsapp_rust::pair_code::PairCodeOptions;
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::types::events::{Event, EventHandler};
use whatsapp_rust::wacore::types::message::MessageSource;
use whatsapp_rust::wacore::types::presence::ReceiptType;
use whatsapp_rust::wacore_binary::JidExt;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::{Client, Jid};

const MAX_HISTORIQUE: usize = 60;
const DELAI: Duration = Duration::from_secs(30);

pub struct WhatsApp {
    base: PathBuf,
    /// Noms connus ; créé une fois le compte relié, il sert donc aussi de témoin.
    noms: PathBuf,
}

impl WhatsApp {
    pub fn new(dossier: &Path) -> Self {
        Self { base: dossier.join("whatsapp.db"), noms: dossier.join("whatsapp-noms.json") }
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
        for f in [self.noms.clone(), self.base.clone(), format!("{base}-wal").into(), format!("{base}-shm").into()] {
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
                let Some(n) = demander(&mut ordres, &e, "Numéro de téléphone", aide, false).await else { return Ok(Fin::Deconnecte) };
                numero = Some(n.chars().filter(char::is_ascii_digit).collect::<String>());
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
        let (envois, a_envoyer) = mpsc::unbounded_channel();
        let (photos, a_montrer) = mpsc::unbounded_channel();
        let mut taches = JoinSet::new();
        taches.spawn(envoi::expedier(medias.clone(), a_envoyer));
        taches.spawn(photos::servir(medias.clone(), e.clone(), a_montrer));
        let mut v = Vie {
            client,
            e,
            fichier: self.noms.clone(),
            noms,
            noms_modifies: false,
            a_lire: HashMap::new(),
            par_code: numero.is_some(),
            medias,
            envois,
            photos,
            taches,
        };
        let r = v.boucle(evts, &mut ordres).await;
        v.sauver_noms();
        // Avant l'arrêt du client : un envoi interrompu est marqué en échec, plus aucun fichier n'est écrit.
        v.taches.shutdown().await;
        if tokio::time::timeout(Duration::from_secs(10), poignee.shutdown()).await.is_err() {
            log::warn!("whatsapp : arrêt trop long");
        }
        r
    }
}

struct Vie {
    client: Arc<Client>,
    e: Emetteur,
    fichier: PathBuf,
    noms: BTreeMap<String, String>,
    noms_modifies: bool,
    /// Messages reçus dont l'accusé de lecture n'est pas parti : (auteur, identifiant).
    a_lire: HashMap<String, Vec<(Jid, String)>>,
    par_code: bool,
    medias: Arc<medias::Medias>,
    envois: mpsc::UnboundedSender<Envoi>,
    photos: mpsc::UnboundedSender<photos::Ordre>,
    /// Arrêtées avec la session.
    taches: JoinSet<()>,
}

fn suivi(j: &Jid) -> bool {
    j.is_group() || j.is_pn() || j.is_lid()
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
}

#[derive(Debug, PartialEq)]
struct Ancien {
    id: String,
    /// Vide dans une conversation à deux.
    auteur: String,
    moi: bool,
    contenu: Contenu,
    date: i64,
    lu: bool,
}

fn archives(h: &wa::HistorySync) -> Vec<Archive> {
    h.conversations
        .iter()
        .map(|c| {
            let mut messages: Vec<_> = c
                .messages
                .iter()
                .filter_map(|m| {
                    let w = m.message.as_option()?;
                    let cle = w.key.as_option()?;
                    let auteur = w.participant.as_ref().or(cle.participant.as_ref()).cloned().unwrap_or_default();
                    let lu = matches!(w.status, Some(wa::web_message_info::Status::READ | wa::web_message_info::Status::PLAYED));
                    let moi = cle.from_me == Some(true);
                    Some(Ancien {
                        id: cle.id.clone()?,
                        contenu: contenu(w.message.as_option()?, moi, &auteur)?,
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
            }
        })
        .collect()
}

impl Vie {
    /// Une personne a deux adresses (numéro et « LID ») : on garde le numéro quand il est connu.
    async fn cle(&self, j: &Jid, autre: Option<&Jid>) -> String {
        if !j.is_lid() {
            return j.to_non_ad_string();
        }
        if let Some(a) = autre.filter(|a| a.is_pn()) {
            return a.to_non_ad_string();
        }
        match self.client.get_lid_pn_entry(j).await {
            Ok(Some(x)) => Jid::pn(&*x.phone_number).to_non_ad_string(),
            _ => j.to_non_ad_string(),
        }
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
                    while self.taches.try_join_next().is_some() {}
                }
                c = ordres.recv() => match c {
                    None => return Err("appli fermée".into()),
                    Some(Commande::Deconnecter) => {
                        // Retire Lazarus des appareils liés ; sans réseau, l'effacement local suffit.
                        let _ = tokio::time::timeout(Duration::from_secs(10), self.client.logout()).await;
                        return Ok(Fin::Deconnecte);
                    }
                    Some(Commande::Envoyer { conv, texte, local, media }) => {
                        let _ = self.envois.send(Envoi::new(self.e.clone(), conv, texte, local, media));
                    }
                    Some(Commande::ChargerMedia { conv, id, media }) => {
                        self.taches.spawn(self.medias.clone().charger(conv, id, media.reference));
                    }
                    Some(Commande::ChargerAvatar { conv }) => {
                        let _ = self.photos.send(photos::Ordre::Voir(conv));
                    }
                    Some(Commande::MarquerLu { conv }) => self.marquer_lu(&conv),
                    // L'historique arrive de lui-même après l'appairage.
                    Some(_) => {}
                }
            }
        }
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
            Event::PairingQrCode(q) if !self.par_code => self.e.etat(EtatConnexion::Qr {
                contenu: q.code.clone(),
                aide: "Sur votre téléphone : WhatsApp, Appareils connectés, Connecter un appareil, puis scannez ce code.".into(),
            }),
            Event::PairingCode(c) => self.e.etat(EtatConnexion::Code {
                code: c.code.clone(),
                aide: "Dans WhatsApp : Appareils connectés, Connecter un appareil, Connecter avec un numéro, puis recopiez ce code.".into(),
            }),
            Event::PairingCodeError(_) => return arret("WhatsApp n'a pas donné de code. Vérifiez le numéro et recommencez.".into(), true),
            Event::PairingQrCodesExhausted(_) => return arret("Le code a expiré. Recommencez quand le téléphone est prêt.".into(), true),
            Event::PairSuccess(_) => self.e.etat(EtatConnexion::EnCours),
            Event::Connected(_) => {
                self.noms_modifies = true; // crée le témoin « compte relié »
                self.sauver_noms();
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
                // Décompression et lecture lourdes : hors du fil des tâches.
                let lu = tokio::task::spawn_blocking(move || match &*y {
                    Event::HistorySync(h) => h.get().map(|h| {
                        let noms = h.pushnames.iter().filter_map(|p| Some((p.id.clone()?, p.pushname.clone()?))).collect::<HashMap<_, _>>();
                        (archives(h), noms)
                    }),
                    _ => None,
                });
                if let Ok(Some((l, pseudos))) = lu.await {
                    for a in l {
                        self.archive(a, &pseudos).await;
                    }
                }
            }
            _ => {}
        }
        None
    }

    async fn message(&mut self, m: &whatsapp_rust::wacore::types::events::InboundMessage) {
        let s = &m.info.source;
        // Une correction arrive comme un nouveau message : l'afficher ferait un doublon.
        if m.info.is_status_stanza || m.edit_origin.is_some() || !suivi(&s.chat) {
            return;
        }
        let Some(Contenu { texte, media }) = contenu(&m.message, s.is_from_me, &s.sender.to_non_ad_string()) else { return };
        let conv = self.cle_source(s).await;
        if s.is_group && !self.noms.contains_key(&conv) {
            self.nom_du_groupe(&s.chat).await;
        }
        self.conversation(&conv, s.is_group, None);
        let id = m.info.id.to_string();
        let auteur = if s.is_from_me {
            String::new()
        } else {
            self.a_lire.entry(conv.clone()).or_default().push((s.sender.to_non_ad(), id.clone()));
            let cle = self.cle(&s.sender, s.sender_alt.as_ref()).await;
            self.noms.get(&cle).cloned().unwrap_or_else(|| m.info.push_name.to_string())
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
    }

    async fn archive(&mut self, a: Archive, pseudos: &HashMap<String, String>) {
        let Ok(j) = a.jid.parse::<Jid>() else { return };
        if !suivi(&j) || a.messages.is_empty() {
            return;
        }
        let numero = a.numero.as_deref().and_then(|n| n.parse().ok());
        let conv = self.cle(&j, numero.as_ref()).await;
        if let Some(n) = &a.nom {
            self.apprendre(&conv, n);
        }
        self.conversation(&conv, j.is_group(), Some(a.non_lus));
        for Ancien { id, auteur, moi, contenu: Contenu { texte, media }, date, lu } in a.messages {
            let brut = if auteur.is_empty() { a.jid.clone() } else { auteur };
            let auteur = match brut.parse::<Jid>() {
                Ok(p) if !moi => {
                    let cle = self.cle(&p, None).await;
                    self.noms.get(&cle).or(pseudos.get(&brut)).or(pseudos.get(&cle)).cloned().unwrap_or_default()
                }
                _ => String::new(),
            };
            let etat = if moi && lu { Etat::Lu } else { Etat::Envoye };
            let conv = IdConv::new(Reseau::WhatsApp, conv.clone());
            self.e.emettre(Evenement::Message { msg: Message { conv, id, auteur, moi, texte, date, etat, media }, nouveau: false });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
