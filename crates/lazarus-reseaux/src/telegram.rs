//! Telegram par MTProto (`grammers`), API ouverte aux clients tiers.
use crate::pilote::{Fin, Ordres, Session, demander, echec};
use grammers_client::client::UpdateStream;
use grammers_client::media::Media;
use grammers_client::message::Message as MsgTg;
use grammers_client::peer::Peer;
use grammers_client::update::Update;
use grammers_client::{Client, SignInError, tl};
use grammers_mtsender::{InvocationError, SenderPool, UpdatesConfiguration};
use grammers_session::types::{ChannelState, DcOption, PeerId, PeerInfo, PeerRef, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session as SessionTg, SessionData};
use lazarus_core::connecteur::{Commande, Emetteur, EtatConnexion, Evenement};
use lazarus_core::modele::{Conversation, Etat, IdConv, Message, Reseau};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const MAX_DIALOGUES: usize = 100;
const MAX_HISTORIQUE: usize = 60;

pub struct Telegram {
    fichier: PathBuf,
}

impl Telegram {
    pub fn new(dossier: &Path) -> Self {
        Self { fichier: dossier.join("telegram.json") }
    }
}

/// Clés de l'application, données par my.telegram.org : au lancement, sinon à la compilation (Android).
fn cles() -> Option<(i32, String)> {
    let lire = |v: &str, c: Option<&'static str>| std::env::var(v).ok().or(c.map(str::to_string)).filter(|s| !s.trim().is_empty());
    let id = lire("TELEGRAM_API_ID", option_env!("TELEGRAM_API_ID"))?.trim().parse().ok()?;
    Some((id, lire("TELEGRAM_API_HASH", option_env!("TELEGRAM_API_HASH"))?.trim().to_string()))
}

impl Session for Telegram {
    fn enregistree(&self) -> bool {
        // Le fichier existe dès le premier contact : seul un compte connu vaut une session.
        SessionFichier::ouvrir(&self.fichier).is_ok_and(|s| s.connecte())
    }

    fn effacer(&self) {
        let _ = std::fs::remove_file(&self.fichier);
    }

    async fn vivre(self: Arc<Self>, mut ordres: Ordres, e: Emetteur) -> Result<Fin, String> {
        let Some((id, hash)) = cles() else {
            let raison = "Clés Telegram absentes : renseignez TELEGRAM_API_ID et TELEGRAM_API_HASH (voir .env.example).".into();
            return Ok(Fin::Arret { raison, efface: false });
        };
        let session = Arc::new(SessionFichier::ouvrir(&self.fichier).map_err(|x| format!("session illisible : {x}"))?);
        let SenderPool { runner, updates, handle } = SenderPool::new(session.clone(), id);
        let client = Client::new(handle.clone());
        let mut taches = tokio::task::JoinSet::new(); // arrêtées avec la session
        taches.spawn(async move {
            runner.run().await;
        });
        let s = session.clone();
        taches.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                s.sauver_si_besoin();
            }
        });

        let r = async {
            if !client.is_authorized().await.map_err(lisible)? {
                if let Some(fin) = connecter(&client, &hash, &mut ordres, &e).await? {
                    return Ok(fin);
                }
                session.sauver().map_err(|x| x.to_string())?;
            }
            let moi = client.get_me().await.map_err(lisible)?;
            let flux = client.stream_updates(updates, UpdatesConfiguration { catch_up: true }).await.map_err(|x| x.to_string())?;
            let mut v = Vie { client: client.clone(), e: e.clone(), session: session.clone(), pairs: HashMap::new() };
            v.dialogues().await.map_err(lisible)?;
            e.etat(EtatConnexion::Connecte { compte: moi.full_name() });
            v.boucle(flux, &mut ordres).await
        }
        .await;
        handle.quit();
        session.sauver_si_besoin();
        match r {
            Err(t) if t.contains("AUTH_KEY_UNREGISTERED") || t.contains("SESSION_REVOKED") || t.contains("USER_DEACTIVATED") => {
                Ok(Fin::Arret { raison: "Telegram a fermé cette session. Reliez le compte à nouveau.".into(), efface: true })
            }
            r => r,
        }
    }
}

fn lisible(x: InvocationError) -> String {
    match &x {
        InvocationError::Io(_) | InvocationError::Transport(_) | InvocationError::Dropped(_) => "Telegram injoignable.".into(),
        InvocationError::Rpc(r) if r.name == "FLOOD_WAIT" => {
            format!("Telegram demande d'attendre {} s.", r.value.unwrap_or_default())
        }
        _ => x.to_string(),
    }
}

/// `Some(fin)` : la connexion s'arrête là.
async fn connecter(client: &Client, hash: &str, o: &mut Ordres, e: &Emetteur) -> Result<Option<Fin>, String> {
    let arret = |raison: &str| Ok(Some(Fin::Arret { raison: raison.into(), efface: true }));
    let mut aide = "Au format international, par exemple +33 6 12 34 56 78.";
    let jeton = loop {
        let Some(n) = demander(o, e, "Numéro de téléphone", aide, false).await else { return Ok(Some(Fin::Deconnecte)) };
        let n: String = n.chars().filter(|c| c.is_ascii_digit() || *c == '+').collect();
        match client.request_login_code(&n, hash).await {
            Ok(j) => break j,
            Err(x) if x.is("PHONE_NUMBER_*") => aide = "Numéro refusé par Telegram. Vérifiez l'indicatif, par exemple +33.",
            Err(x) if x.is("API_ID_*") => return arret("Telegram refuse les clés TELEGRAM_API_ID / TELEGRAM_API_HASH."),
            Err(x) => return Err(lisible(x)),
        }
    };
    let mut aide = "Telegram vient de l'envoyer dans l'appli officielle, ou par SMS.";
    let mut mdp = loop {
        let Some(c) = demander(o, e, "Code de connexion", aide, false).await else { return Ok(Some(Fin::Deconnecte)) };
        match client.sign_in(&jeton, c.trim()).await {
            Ok(_) => return Ok(None),
            Err(SignInError::PasswordRequired(t)) => break t,
            Err(SignInError::InvalidCode) => aide = "Code incorrect ou expiré. Vérifiez-le et recommencez.",
            Err(SignInError::SignUpRequired) => {
                return arret("Aucun compte Telegram pour ce numéro. Créez-le d'abord avec l'appli officielle.");
            }
            Err(SignInError::InvalidPassword(_)) => return arret("Réponse inattendue de Telegram."),
            Err(SignInError::Other(x)) => return Err(lisible(x)),
        }
    };
    let mut refus = "";
    loop {
        let aide = match mdp.hint() {
            Some(h) if !h.is_empty() => format!("{refus}Validation en deux étapes. Indice : {h}"),
            _ => format!("{refus}Validation en deux étapes."),
        };
        let Some(m) = demander(o, e, "Mot de passe Telegram", &aide, true).await else { return Ok(Some(Fin::Deconnecte)) };
        match client.check_password(mdp, m).await {
            Ok(_) => return Ok(None),
            Err(SignInError::InvalidPassword(t)) => (mdp, refus) = (t, "Mot de passe incorrect. "),
            Err(SignInError::Other(x)) => return Err(lisible(x)),
            Err(_) => return arret("Réponse inattendue de Telegram."),
        }
    }
}

struct Vie {
    client: Client,
    e: Emetteur,
    session: Arc<SessionFichier>,
    pairs: HashMap<String, PeerRef>,
}

fn cle(p: PeerId) -> String {
    p.bot_api_dialog_id_unchecked().to_string()
}

/// Personnes et groupes ; les chaînes de diffusion n'acceptent pas de réponse et restent hors du MVP.
fn suivi(p: &Peer) -> bool {
    matches!(p, Peer::User(_) | Peer::Group(_))
}

fn nom(p: &Peer) -> String {
    match p {
        Peer::User(u) if u.is_self() => "Messages enregistrés".into(),
        Peer::User(u) if u.deleted() => "Compte supprimé".into(),
        Peer::User(u) => u.full_name(),
        _ => p.name().unwrap_or("Groupe").into(),
    }
}

fn texte(m: &MsgTg) -> String {
    let etiquette = match m.media() {
        None | Some(Media::WebPage(_)) => None,
        Some(Media::Photo(_)) => Some("[photo]"),
        Some(Media::Sticker(_)) => Some("[autocollant]"),
        Some(Media::Contact(_)) => Some("[contact]"),
        Some(Media::Poll(_)) => Some("[sondage]"),
        Some(Media::Geo(_) | Media::GeoLive(_) | Media::Venue(_)) => Some("[position]"),
        Some(Media::Document(d)) => Some(match d.mime_type().unwrap_or_default() {
            "audio/ogg" => "[vocal]",
            t if t.starts_with("audio/") => "[audio]",
            t if t.starts_with("video/") => "[vidéo]",
            _ => "[fichier]",
        }),
        Some(_) => Some("[pièce jointe]"),
    };
    match (etiquette, m.text()) {
        (None, "") => "[message de service]".into(),
        (None, t) => t.into(),
        (Some(x), "") => x.into(),
        (Some(x), t) => format!("{x} {t}"),
    }
}

fn convertir(m: &MsgTg) -> Message {
    Message {
        conv: IdConv::new(Reseau::Telegram, cle(m.peer_id())),
        id: m.id().to_string(),
        auteur: m.sender().map(nom).unwrap_or_default(),
        moi: m.outgoing(),
        texte: texte(m),
        date: m.date().as_millisecond(),
        etat: Etat::Envoye,
    }
}

impl Vie {
    async fn dialogues(&mut self) -> Result<(), InvocationError> {
        let mut it = self.client.iter_dialogs().limit(MAX_DIALOGUES);
        while let Some(d) = it.next().await? {
            if !suivi(&d.peer) {
                continue;
            }
            let id = cle(d.peer_id());
            self.pairs.insert(id.clone(), d.peer_ref());
            let (non_lus, lus) = match &d.raw {
                tl::enums::Dialog::Dialog(x) => (x.unread_count.max(0) as u32, x.read_outbox_max_id),
                _ => (0, 0),
            };
            self.conversation(&d.peer, Some(non_lus));
            if let Some(m) = &d.last_message {
                self.e.emettre(Evenement::Message { msg: convertir(m), nouveau: false });
            }
            self.e.emettre(Evenement::LusJusqua { conv: id, id: lus.into() });
        }
        Ok(())
    }

    fn conversation(&self, p: &Peer, non_lus: Option<u32>) {
        let conv = Conversation {
            cle: IdConv::new(Reseau::Telegram, cle(p.id())),
            titre: nom(p),
            groupe: matches!(p, Peer::Group(_)),
            non_lus: 0,
            dernier: 0,
            apercu: String::new(),
        };
        self.e.emettre(Evenement::Conversation { conv, non_lus });
    }

    async fn pair(&self, conv: &str) -> Option<PeerRef> {
        if let Some(p) = self.pairs.get(conv) {
            return Some(*p);
        }
        let id = PeerId::from_bot_api_dialog_id(conv.parse().ok()?)?;
        self.session.peer_ref(id).await.ok().flatten()
    }

    async fn boucle(&mut self, mut flux: UpdateStream, ordres: &mut Ordres) -> Result<Fin, String> {
        // Les ordres tournent dans leurs tâches : un historique lent ne bloque ni la réception ni un envoi.
        let mut taches = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                u = flux.next() => {
                    self.nouvelle(u.map_err(lisible)?);
                    flux.sync_update_state().await.map_err(|x| x.to_string())?;
                }
                Some(_) = taches.join_next(), if !taches.is_empty() => {}
                c = ordres.recv() => match c {
                    None => return Err("appli fermée".into()),
                    Some(Commande::Deconnecter) => {
                        let _ = tokio::time::timeout(Duration::from_secs(5), self.client.sign_out()).await;
                        return Ok(Fin::Deconnecte);
                    }
                    Some(Commande::Envoyer { conv, texte, local }) => match self.pair(&conv).await {
                        None => echec(&self.e, conv, local),
                        Some(p) => {
                            // Dans la boucle, pas en tâche : l'ordre d'envoi doit être celui de la saisie.
                            let r = tokio::time::timeout(Duration::from_secs(30), self.client.send_message(p, texte)).await;
                            match r {
                                Ok(Ok(m)) => self.e.emettre(Evenement::Accuse {
                                    conv,
                                    local,
                                    distant: Some(m.id().to_string()),
                                    etat: Etat::Envoye,
                                }),
                                Ok(Err(x)) => {
                                    echec(&self.e, conv, local);
                                    self.e.emettre(Evenement::Avis(lisible(x)));
                                }
                                Err(_) => echec(&self.e, conv, local),
                            }
                        }
                    },
                    Some(Commande::MarquerLu { conv }) => if let Some(p) = self.pair(&conv).await {
                        let c = self.client.clone();
                        taches.spawn(async move { drop(c.mark_as_read(p).await) });
                    },
                    Some(Commande::ChargerHistorique { conv }) => if let Some(p) = self.pair(&conv).await {
                        let (c, e) = (self.client.clone(), self.e.clone());
                        taches.spawn(async move {
                            let mut it = c.iter_messages(p).limit(MAX_HISTORIQUE);
                            while let Ok(Some(m)) = it.next().await {
                                e.emettre(Evenement::Message { msg: convertir(&m), nouveau: false });
                            }
                        });
                    },
                    Some(Commande::Connecter | Commande::Repondre(_)) => {}
                }
            }
        }
    }

    fn nouvelle(&mut self, u: Update) {
        match u {
            Update::NewMessage(m) => {
                if let Some(p) = m.peer() {
                    if !suivi(p) {
                        return;
                    }
                    self.conversation(p, None);
                }
                self.e.emettre(Evenement::Message { msg: convertir(&m), nouveau: !m.outgoing() });
            }
            Update::Raw(r) => match r.raw {
                tl::enums::Update::ReadHistoryOutbox(x) => {
                    self.e.emettre(Evenement::LusJusqua { conv: cle(x.peer.into()), id: x.max_id.into() });
                }
                tl::enums::Update::ReadChannelOutbox(x) => {
                    self.e.emettre(Evenement::LusJusqua { conv: cle(PeerId::channel_unchecked(x.channel_id)), id: x.max_id.into() });
                }
                tl::enums::Update::ReadHistoryInbox(x) if x.still_unread_count == 0 => {
                    self.e.emettre(Evenement::LuAilleurs { conv: cle(x.peer.into()) });
                }
                tl::enums::Update::ReadChannelInbox(x) if x.still_unread_count == 0 => {
                    self.e.emettre(Evenement::LuAilleurs { conv: cle(PeerId::channel_unchecked(x.channel_id)) });
                }
                _ => {}
            },
            _ => {}
        }
    }
}

// ---- Session enregistrée dans un fichier 0600 ------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Contenu {
    centre: i32,
    centres: Vec<DcOption>,
    pairs: Vec<PeerInfo>,
    suivi: UpdatesState,
}

pub struct SessionFichier {
    fichier: PathBuf,
    donnees: Mutex<SessionData>,
    modifie: AtomicBool,
}

impl SessionFichier {
    pub fn ouvrir(fichier: &Path) -> io::Result<Self> {
        let mut d = SessionData::default();
        match std::fs::read(fichier) {
            Ok(b) => {
                let c: Contenu = serde_json::from_slice(&b)?;
                d.home_dc = c.centre;
                d.dc_options.extend(c.centres.into_iter().map(|o| (o.id, o)));
                d.peer_infos = c.pairs.into_iter().map(|p| (p.id(), p)).collect();
                d.updates_state = c.suivi;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(Self { fichier: fichier.into(), donnees: Mutex::new(d), modifie: AtomicBool::new(false) })
    }

    fn d(&self) -> MutexGuard<'_, SessionData> {
        self.donnees.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn connecte(&self) -> bool {
        self.d().peer_infos.values().any(|p| matches!(p, PeerInfo::User { is_self: Some(true), .. }))
    }

    pub fn sauver(&self) -> io::Result<()> {
        self.modifie.store(false, Ordering::SeqCst);
        let c = {
            let d = self.d();
            Contenu {
                centre: d.home_dc,
                centres: d.dc_options.values().cloned().collect(),
                pairs: d.peer_infos.values().cloned().collect(),
                suivi: d.updates_state.clone(),
            }
        };
        // Fichier temporaire puis renommage : jamais de session à moitié écrite.
        let tmp = self.fichier.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        lazarus_core::dossiers::fichier_prive(&tmp)?;
        std::fs::write(&tmp, serde_json::to_vec(&c)?)?;
        std::fs::rename(&tmp, &self.fichier)
    }

    fn sauver_si_besoin(&self) {
        if self.modifie.load(Ordering::SeqCst)
            && let Err(e) = self.sauver()
        {
            log::error!("session Telegram : {e}");
        }
    }

    fn changer(&self, f: impl FnOnce(&mut SessionData)) {
        f(&mut self.d());
        self.modifie.store(true, Ordering::SeqCst);
    }
}

impl SessionTg for SessionFichier {
    type Error = io::Error;

    fn home_dc_id(&self) -> io::Result<i32> {
        Ok(self.d().home_dc)
    }

    fn set_home_dc_id(&self, id: i32) -> BoxFuture<'_, io::Result<()>> {
        self.changer(|d| d.home_dc = id);
        Box::pin(async { Ok(()) })
    }

    fn dc_option(&self, id: i32) -> io::Result<Option<DcOption>> {
        Ok(self.d().dc_options.get(&id).cloned())
    }

    fn set_dc_option(&self, o: &DcOption) -> BoxFuture<'_, io::Result<()>> {
        self.changer(|d| drop(d.dc_options.insert(o.id, o.clone())));
        Box::pin(async { Ok(()) })
    }

    fn peer(&self, id: PeerId) -> BoxFuture<'_, io::Result<Option<PeerInfo>>> {
        let d = self.d();
        // `self_user` est un identifiant générique : il désigne le compte connecté.
        let p = if id == PeerId::self_user() {
            d.peer_infos.values().find(|p| matches!(p, PeerInfo::User { is_self: Some(true), .. })).cloned()
        } else {
            d.peer_infos.get(&id).cloned()
        };
        Box::pin(async { Ok(p) })
    }

    fn cache_peer(&self, p: PeerInfo) -> BoxFuture<'_, io::Result<()>> {
        self.changer(|d| {
            d.peer_infos.entry(p.id()).or_insert_with(|| p.clone()).extend_info(&p);
        });
        Box::pin(async { Ok(()) })
    }

    fn updates_state(&self) -> BoxFuture<'_, io::Result<UpdatesState>> {
        let u = self.d().updates_state.clone();
        Box::pin(async { Ok(u) })
    }

    fn set_update_state(&self, u: UpdateState) -> BoxFuture<'_, io::Result<()>> {
        self.changer(|d| {
            let s = &mut d.updates_state;
            match u {
                UpdateState::All(x) => *s = x,
                UpdateState::Primary { pts, date, seq } => (s.pts, s.date, s.seq) = (pts, date, seq),
                UpdateState::Secondary { qts } => s.qts = qts,
                UpdateState::Channel { id, pts } => {
                    s.channels.retain(|c| c.id != id);
                    s.channels.push(ChannelState { id, pts });
                }
            }
        });
        Box::pin(async { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn session_relue_a_l_identique() {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).unwrap();
        let f = std::env::temp_dir().join(format!("lazarus-tg-{:x}.json", u64::from_ne_bytes(b)));
        let s = SessionFichier::ouvrir(&f).unwrap();
        assert!(!s.connecte());
        s.set_home_dc_id(4).await.unwrap();
        let mut dc = s.dc_option(4).unwrap().unwrap();
        dc.auth_key = Some([7; 256]);
        s.set_dc_option(&dc).await.unwrap();
        let moi = PeerInfo::User { id: 42, auth: None, bot: Some(false), is_self: Some(true) };
        s.cache_peer(moi.clone()).await.unwrap();
        s.set_update_state(UpdateState::Channel { id: 5, pts: 9 }).await.unwrap();
        s.sauver_si_besoin();
        let r = SessionFichier::ouvrir(&f).unwrap();
        assert!(r.connecte());
        assert_eq!(r.home_dc_id().unwrap(), 4);
        assert_eq!(r.dc_option(4).unwrap().unwrap(), dc);
        assert_eq!(r.peer(PeerId::self_user()).await.unwrap(), Some(moi));
        assert_eq!(r.updates_state().await.unwrap().channels, [ChannelState { id: 5, pts: 9 }]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_file(f).unwrap();
    }
}
