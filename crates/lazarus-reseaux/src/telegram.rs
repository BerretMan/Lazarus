//! Telegram par MTProto (`grammers`), API ouverte aux clients tiers.
use actions::Action;
use grammers_client::client::UpdateStream;
use grammers_client::message::{InputMessage, Message as MsgTg};
use grammers_client::peer::Peer;
use grammers_client::update::Update;
use grammers_client::{Client, SignInError, tl};
use grammers_mtsender::{InvocationError, SenderPool, UpdatesConfiguration};
use grammers_session::types::{ChannelState, DcOption, PeerId, PeerInfo, PeerKind, PeerRef, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session as SessionTg, SessionData};
use lazarus_core::connecteur::{Commande, Emetteur, EtatConnexion, Evenement};
use lazarus_core::modele::{Conversation, Etat, Genre, IdConv, Media, Message, Participant, Reseau};
use lazarus_core::pilote::{Fin, Ordres, Session, demander};
use medias::{Fichier, Jointe};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc};

mod actions;
mod medias;

const MAX_DIALOGUES: usize = 100;
const MAX_HISTORIQUE: usize = 60;
const TELECHARGEMENTS: usize = 3;
/// Une petite photo de profil pèse une dizaine de kilo-octets.
const MAX_AVATAR: usize = 1024 * 1024;
/// Entre deux photos de profil : la liste en demande beaucoup d'un coup.
const PAUSE_AVATAR: Duration = Duration::from_millis(300);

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
            let (avatars, file) = mpsc::unbounded_channel();
            let (reactions, a_relire) = mpsc::unbounded_channel();
            let mut v = Vie {
                client: client.clone(),
                e: e.clone(),
                session: session.clone(),
                pairs: HashMap::new(),
                photos: HashMap::new(),
                avatars,
                reactions,
            };
            v.dialogues().await.map_err(lisible)?;
            e.etat(EtatConnexion::Connecte { compte: moi.full_name() });
            v.boucle(flux, &mut ordres, file, a_relire).await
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
        InvocationError::Rpc(r) if r.name == "MEDIA_CAPTION_TOO_LONG" => "Légende trop longue pour Telegram.".into(),
        InvocationError::Rpc(r) if r.name.starts_with("PHOTO_") || r.name.starts_with("IMAGE_") => "Image refusée par Telegram.".into(),
        InvocationError::Rpc(r) => match r.name.as_str() {
            "MESSAGE_EDIT_TIME_EXPIRED" => "Trop tard : Telegram ne permet plus de modifier ce message.".into(),
            "MESSAGE_AUTHOR_REQUIRED" => "Seul l'auteur peut modifier ce message.".into(),
            "MESSAGE_DELETE_FORBIDDEN" => "Telegram refuse de supprimer ce message.".into(),
            "MESSAGE_ID_INVALID" => "Ce message n'existe plus.".into(),
            "MESSAGE_TOO_LONG" => "Message trop long pour Telegram.".into(),
            "REACTION_INVALID" => "Telegram n'accepte pas cet emoji comme réaction ici.".into(),
            _ => x.to_string(),
        },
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
    /// Photo de profil actuelle de chaque conversation vue ; `None` : elle n'en a pas.
    photos: HashMap<String, Option<Portrait>>,
    avatars: mpsc::UnboundedSender<VoirAvatar>,
    reactions: mpsc::UnboundedSender<VoirReactions>,
}

/// Réactions d'un message, à relire auprès de Telegram.
struct VoirReactions {
    conv: String,
    pair: PeerRef,
    id: i32,
}

/// Identifiant de la photo et centre de données qui la garde.
type Portrait = (i64, i32);

struct VoirAvatar {
    conv: String,
    pair: PeerRef,
    /// `None` : inconnue, à demander.
    photo: Option<Option<Portrait>>,
    /// Photo changée, et non demande de l'interface.
    auto: bool,
}

/// Émet `sinon` s'il disparaît avant `fini` (erreur, panique, coupure) : l'interface n'attend jamais pour rien.
struct Filet {
    e: Emetteur,
    sinon: Option<Evenement>,
}

impl Filet {
    fn new(e: &Emetteur, sinon: Evenement) -> Self {
        Self { e: e.clone(), sinon: Some(sinon) }
    }

    fn fini(mut self) {
        self.sinon = None;
    }
}

impl Drop for Filet {
    fn drop(&mut self) {
        if let Some(x) = self.sinon.take() {
            self.e.emettre(x);
        }
    }
}

struct Envoi {
    conv: String,
    local: String,
    pair: PeerRef,
    texte: String,
    media: Option<Media>,
    filet: Filet,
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

/// Au-delà, la liste d'un très grand groupe demanderait trop de requêtes.
const MAX_PARTICIPANTS: usize = 400;

async fn participants(c: &Client, p: PeerRef) -> Result<Vec<Participant>, InvocationError> {
    let fiche = |x: &Peer| {
        let numero = match x {
            Peer::User(u) => u.phone().map(|n| format!("+{n}")),
            _ => None,
        };
        let pseudo = x.username().map(|u| format!("@{u}")).or(numero).unwrap_or_default();
        Participant { adresse: cle(x.id()), nom: nom(x), pseudo }
    };
    let moi = |x: &Peer| matches!(x, Peer::User(u) if u.is_self());
    if p.id.kind() == PeerKind::User {
        let x = c.resolve_peer(p).await?;
        return Ok(if moi(&x) { vec![] } else { vec![fiche(&x)] });
    }
    let (mut l, mut it) = (vec![], c.iter_participants(p));
    while let Some(x) = it.next().await? {
        let x = Peer::User(x.user);
        if !moi(&x) {
            l.push(fiche(&x));
        }
        if l.len() >= MAX_PARTICIPANTS {
            break;
        }
    }
    Ok(l)
}

/// `None` : la réponse ne dit rien de sûr (compte vu de loin, « min »).
fn portrait(p: &Peer) -> Option<Option<Portrait>> {
    let groupe = |x: &tl::types::ChatPhoto| (x.photo_id, x.dc_id);
    Some(match p {
        Peer::User(u) => match &u.raw {
            tl::enums::User::User(x) if x.min && !x.apply_min_photo => return None,
            _ => u.photo().map(|x| (x.photo_id, x.dc_id)),
        },
        Peer::Group(g) => g.photo().map(groupe),
        Peer::Channel(c) => c.photo().map(groupe),
        Peer::Community(c) => c.photo().map(groupe),
    })
}

fn service(a: &tl::enums::MessageAction) -> String {
    use tl::enums::{MessageAction as A, PhoneCallDiscardReason as Fin};
    match a {
        A::PhoneCall(x) => match (&x.reason, x.duration) {
            (Some(Fin::Missed | Fin::Busy), _) => "[appel manqué]".into(),
            (_, Some(d)) => format!("[appel, {} min {:02} s]", d.max(0) / 60, d.max(0) % 60),
            _ => "[appel]".into(),
        },
        A::ChatCreate(_) | A::ChannelCreate(_) => "[groupe créé]".into(),
        A::ChatEditTitle(x) => format!("[nouveau nom du groupe : {}]", x.title),
        A::ChatEditPhoto(_) => "[nouvelle photo du groupe]".into(),
        A::ChatAddUser(_) | A::ChatJoinedByLink(_) | A::ChatJoinedByRequest => "[nouveau membre]".into(),
        A::ChatDeleteUser(_) => "[départ d'un membre]".into(),
        A::PinMessage => "[message épinglé]".into(),
        A::ContactSignUp => "[a rejoint Telegram]".into(),
        _ => "[message de service]".into(),
    }
}

/// Texte et média à montrer. Avec un média, le texte n'est que sa légende.
fn contenu(j: Jointe, action: Option<&tl::enums::MessageAction>, texte: &str) -> (String, Option<Media>) {
    match (j, texte) {
        (Jointe::Media(m), t) => (t.into(), Some(m)),
        (Jointe::Etiquette(x), "") => (x, None),
        (Jointe::Etiquette(x), t) => (format!("{x} {t}"), None),
        (Jointe::Rien, "") => (action.map_or_else(|| "[contenu non pris en charge]".into(), service), None),
        (Jointe::Rien, t) => (t.into(), None),
    }
}

fn convertir(m: &MsgTg) -> Message {
    let (texte, media) = contenu(medias::jointe(m.media().as_ref()), m.action(), m.text());
    Message {
        conv: IdConv::new(Reseau::Telegram, cle(m.peer_id())),
        id: m.id().to_string(),
        auteur: m.sender().map(nom).unwrap_or_default(),
        moi: m.outgoing(),
        texte,
        date: m.date().as_millisecond(),
        etat: Etat::Envoye,
        media,
    }
}

/// Dans un groupe : à qui appartient le nom affiché.
fn membre(m: &MsgTg) -> Option<Evenement> {
    let p = m.sender().filter(|p| p.id() != m.peer_id() && !m.outgoing())?;
    Some(Evenement::Membre { conv: cle(m.peer_id()), nom: nom(p), adresse: cle(p.id()) })
}

/// Message d'historique, peut-être déjà connu : tout ce qui a pu lui arriver pendant notre absence.
fn deja_ecrit(e: &Emetteur, m: &MsgTg) {
    let msg = convertir(m);
    let (conv, id, texte) = (msg.conv.id.clone(), msg.id.clone(), msg.texte.clone());
    membre(m).into_iter().for_each(|x| e.emettre(x));
    e.emettre(Evenement::Message { msg, nouveau: false });
    if actions::retouche(&m.raw) {
        e.emettre(Evenement::Modifie { conv: conv.clone(), id: id.clone(), texte });
    }
    if let Some(liste) = actions::totaux(actions::reactions(m)) {
        e.emettre(Evenement::Reactions { conv, id, liste });
    }
}

/// `conv` = `None` : Telegram ne dit pas où, sauf pour un canal ou un supergroupe.
fn retires(canal: Option<i64>, ids: &[i32]) -> Vec<Evenement> {
    let conv = canal.map(|c| cle(PeerId::channel_unchecked(c)));
    ids.iter().map(|id| Evenement::Supprime { conv: conv.clone(), id: id.to_string() }).collect()
}

/// Envoie dans l'ordre de la saisie, hors de la boucle : une grosse image ne retarde pas la réception.
async fn envois(c: Client, e: Emetteur, mut file: mpsc::UnboundedReceiver<Envoi>) {
    while let Some(Envoi { conv, local, pair, texte, media, filet }) = file.recv().await {
        match expedier(&c, &e, pair, texte, media).await {
            Ok(id) => {
                filet.fini();
                // 0 : parti, mais Telegram n'a pas redonné le message.
                let distant = (id != 0).then(|| id.to_string());
                e.emettre(Evenement::Accuse { conv, local, distant, etat: Etat::Envoye });
            }
            Err(t) => e.emettre(Evenement::Avis(t)),
        }
    }
}

async fn expedier(c: &Client, e: &Emetteur, pair: PeerRef, texte: String, media: Option<Media>) -> Result<i32, String> {
    let muet = |_| "Telegram ne répond pas.".to_string();
    let mut m = InputMessage::new().text(texte);
    if let Some(k) = media {
        let perdue = "Image introuvable, message non envoyé.";
        let octets = e.medias().lire(k.fichier.as_deref().ok_or(perdue)?).map_err(|_| perdue)?;
        let format = medias::format(&octets, k.genre)?;
        // Laisse sa chance à une connexion lente (32 Kio/s), sans bloquer la file pour toujours.
        let delai = Duration::from_secs(60 + octets.len() as u64 / (32 * 1024));
        let mut flux = octets.as_slice();
        let depose = tokio::time::timeout(delai, c.upload_stream(&mut flux, octets.len(), format.0.into())).await.map_err(muet)?;
        let depose = depose.map_err(|_| "L'envoi du fichier a échoué.")?;
        let taille = octets.len();
        let onde = match k.genre {
            Genre::Audio => tokio::task::spawn_blocking(move || medias::onde(&octets)).await.ok().flatten(),
            _ => None,
        };
        m = m.media(medias::piece(depose.raw, format, &k, taille, onde));
    }
    let r = tokio::time::timeout(Duration::from_secs(30), c.send_message(pair, m)).await.map_err(muet)?;
    r.map(|m| m.id()).map_err(lisible)
}

/// Une photo de profil à la fois, avec une pause.
async fn avatars(c: Client, e: Emetteur, s: Arc<SessionFichier>, mut file: mpsc::UnboundedReceiver<VoirAvatar>) {
    while let Some(VoirAvatar { conv, pair, photo, auto }) = file.recv().await {
        let photo = match photo {
            Some(p) => p,
            None => match c.resolve_peer(pair).await {
                Ok(p) => portrait(&p).flatten(),
                Err(_) => continue,
            },
        };
        let id = photo.map_or(0, |p| p.0);
        // Plusieurs messages d'affilée signalent le même changement.
        if auto && s.photo(&conv) == Some(id) {
            continue;
        }
        match photo {
            None => {
                s.noter_photo(&conv, 0);
                e.emettre(Evenement::Avatar { conv, fichier: None });
                continue; // aucune requête : pas de pause
            }
            Some((id, dc)) => match medias::simple(&c, &Fichier::portrait(pair, id, dc), MAX_AVATAR).await {
                Ok(o) => {
                    s.noter_photo(&conv, id);
                    e.avatar(conv, &o);
                }
                Err(t) => log::warn!("telegram : photo de profil : {t}"),
            },
        }
        tokio::time::sleep(PAUSE_AVATAR).await;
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
                deja_ecrit(&self.e, m);
            }
            self.e.emettre(Evenement::LusJusqua { conv: id, id: lus.into() });
        }
        Ok(())
    }

    fn conversation(&mut self, p: &Peer, non_lus: Option<u32>) {
        let conv = Conversation {
            cle: IdConv::new(Reseau::Telegram, cle(p.id())),
            titre: nom(p),
            groupe: matches!(p, Peer::Group(_)),
            non_lus: 0,
            dernier: 0,
            apercu: String::new(),
            avatar: None,
        };
        let id = conv.cle.id.clone();
        self.e.emettre(Evenement::Conversation { conv, non_lus });
        let Some(photo) = portrait(p) else { return };
        self.photos.insert(id.clone(), photo);
        // Déjà montrée, mais changée depuis : l'interface ne la redemandera pas.
        if self.session.photo(&id).is_some_and(|vue| vue != photo.map_or(0, |p| p.0))
            && let Some(&pair) = self.pairs.get(&id)
        {
            let _ = self.avatars.send(VoirAvatar { conv: id, pair, photo: Some(photo), auto: true });
        }
    }

    async fn pair(&self, conv: &str) -> Option<PeerRef> {
        if let Some(p) = self.pairs.get(conv) {
            return Some(*p);
        }
        let id = PeerId::from_bot_api_dialog_id(conv.parse().ok()?)?;
        self.session.peer_ref(id).await.ok().flatten()
    }

    async fn boucle(
        &mut self,
        mut flux: UpdateStream,
        ordres: &mut Ordres,
        file_avatars: mpsc::UnboundedReceiver<VoirAvatar>,
        file_reactions: mpsc::UnboundedReceiver<VoirReactions>,
    ) -> Result<Fin, String> {
        // Les ordres tournent dans leurs tâches : un historique lent ne bloque ni la réception ni un envoi.
        let mut taches = tokio::task::JoinSet::new();
        let (envoyer, file) = mpsc::unbounded_channel();
        taches.spawn(envois(self.client.clone(), self.e.clone(), file));
        taches.spawn(avatars(self.client.clone(), self.e.clone(), self.session.clone(), file_avatars));
        let (agir, file) = mpsc::unbounded_channel();
        taches.spawn(actions::actions(self.client.clone(), self.e.clone(), file));
        taches.spawn(actions::relire(self.client.clone(), self.e.clone(), file_reactions));
        let places = Arc::new(Semaphore::new(TELECHARGEMENTS));
        loop {
            tokio::select! {
                u = flux.next() => {
                    self.nouvelle(u.map_err(lisible)?).await;
                    flux.sync_update_state().await.map_err(|x| x.to_string())?;
                }
                Some(_) = taches.join_next(), if !taches.is_empty() => {
                    // Une panique a emporté une file : sans elle, plus rien ne partirait. Le pilote relance tout.
                    if envoyer.is_closed() || agir.is_closed() || self.avatars.is_closed() || self.reactions.is_closed() {
                        return Err("erreur interne du connecteur".into());
                    }
                }
                c = ordres.recv() => match c {
                    None => return Err("appli fermée".into()),
                    Some(Commande::Deconnecter) => {
                        let _ = tokio::time::timeout(Duration::from_secs(5), self.client.sign_out()).await;
                        return Ok(Fin::Deconnecte);
                    }
                    Some(Commande::Envoyer { conv, texte, local, media }) => {
                        let sinon = Evenement::Accuse { conv: conv.clone(), local: local.clone(), distant: None, etat: Etat::Echec };
                        let filet = Filet::new(&self.e, sinon);
                        if let Some(pair) = self.pair(&conv).await {
                            let _ = envoyer.send(Envoi { conv, local, pair, texte, media, filet });
                        }
                    }
                    Some(c @ (Commande::ChargerMedia { .. } | Commande::ChargerFilm { .. })) => {
                        let film = matches!(c, Commande::ChargerFilm { .. });
                        let (Commande::ChargerMedia { conv, id, media } | Commande::ChargerFilm { conv, id, media }) = c else { continue };
                        let filet = Filet::new(&self.e, Evenement::MediaEchec { conv: conv.clone(), id: id.clone() });
                        let pair = self.pair(&conv).await;
                        let (c, e, places) = (self.client.clone(), self.e.clone(), places.clone());
                        taches.spawn(async move {
                            let Ok(_place) = places.acquire().await else { return };
                            match medias::telecharger(&c, pair, &id, &media.reference, film).await {
                                Ok(o) => {
                                    filet.fini();
                                    e.media_pret(conv, id, &o);
                                }
                                Err(t) => log::warn!("telegram : média : {t}"),
                            }
                        });
                    }
                    Some(Commande::ChargerAvatar { conv }) => if let Some(pair) = self.pair(&conv).await {
                        let photo = self.photos.get(&conv).copied();
                        let _ = self.avatars.send(VoirAvatar { conv, pair, photo, auto: false });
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
                                deja_ecrit(&e, &m);
                            }
                        });
                    },
                    Some(Commande::ChargerParticipants { conv }) => if let Some(p) = self.pair(&conv).await {
                        let (c, e) = (self.client.clone(), self.e.clone());
                        taches.spawn(async move {
                            match participants(&c, p).await {
                                Ok(liste) => e.emettre(Evenement::Participants { conv, liste }),
                                // Un groupe peut cacher ses membres.
                                Err(x) => log::warn!("telegram : participants : {}", x.to_string().chars().take(80).collect::<String>()),
                            }
                        });
                    },
                    Some(o @ (Commande::Reagir { .. } | Commande::Supprimer { .. } | Commande::Modifier { .. })) => {
                        let pair = match &o {
                            Commande::Reagir { conv, .. } | Commande::Supprimer { conv, .. } | Commande::Modifier { conv, .. } => {
                                self.pair(conv).await
                            }
                            _ => None,
                        };
                        let _ = agir.send(Action::new(&self.e, o, pair));
                    }
                    Some(_) => {}
                }
            }
        }
    }

    /// Réactions annoncées en direct.
    async fn reagi(&self, p: PeerId, id: i32, r: Option<&tl::enums::MessageReactions>) {
        let conv = cle(p);
        // Une chaîne de diffusion n'est pas suivie : `photos` connaît toutes les conversations montrées.
        if p.kind() == PeerKind::Channel && !self.photos.contains_key(&conv) {
            return;
        }
        if let Some(liste) = actions::totaux(r) {
            self.e.emettre(Evenement::Reactions { conv, id: id.to_string(), liste });
        } else if let Some(pair) = self.pair(&conv).await {
            let _ = self.reactions.send(VoirReactions { conv, pair, id });
        }
    }

    async fn nouvelle(&mut self, u: Update) {
        match u {
            Update::NewMessage(m) => {
                if let Some(p) = m.peer() {
                    if !suivi(p) {
                        return;
                    }
                    self.conversation(p, None);
                }
                membre(&m).into_iter().for_each(|x| self.e.emettre(x));
                self.e.emettre(Evenement::Message { msg: convertir(&m), nouveau: !m.outgoing() });
            }
            // Arrive aussi pour un simple changement de réactions ou d'aperçu : le texte est alors le même, sans effet.
            Update::MessageEdited(m) => {
                let Message { conv, id, texte, .. } = convertir(&m);
                self.e.emettre(Evenement::Modifie { conv: conv.id, id, texte });
                self.reagi(m.peer_id(), m.id(), actions::reactions(&m)).await;
            }
            Update::MessageDeleted(d) => {
                retires(d.channel_id(), d.messages()).into_iter().for_each(|x| self.e.emettre(x));
            }
            Update::Raw(r) => match r.raw {
                tl::enums::Update::MessageReactions(x) => self.reagi(x.peer.into(), x.msg_id, Some(&x.reactions)).await,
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
    /// Photo de profil déjà téléchargée par conversation (0 : aucune), pour remarquer un changement.
    #[serde(default)]
    photos: HashMap<String, i64>,
}

pub struct SessionFichier {
    fichier: PathBuf,
    donnees: Mutex<SessionData>,
    photos: Mutex<HashMap<String, i64>>,
    modifie: AtomicBool,
}

impl SessionFichier {
    pub fn ouvrir(fichier: &Path) -> io::Result<Self> {
        let mut d = SessionData::default();
        let mut photos = HashMap::new();
        match std::fs::read(fichier) {
            Ok(b) => {
                let c: Contenu = serde_json::from_slice(&b)?;
                d.home_dc = c.centre;
                d.dc_options.extend(c.centres.into_iter().map(|o| (o.id, o)));
                d.peer_infos = c.pairs.into_iter().map(|p| (p.id(), p)).collect();
                d.updates_state = c.suivi;
                photos = c.photos;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        Ok(Self { fichier: fichier.into(), donnees: Mutex::new(d), photos: Mutex::new(photos), modifie: AtomicBool::new(false) })
    }

    fn d(&self) -> MutexGuard<'_, SessionData> {
        self.donnees.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn vues(&self) -> MutexGuard<'_, HashMap<String, i64>> {
        self.photos.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn photo(&self, conv: &str) -> Option<i64> {
        self.vues().get(conv).copied()
    }

    fn noter_photo(&self, conv: &str, id: i64) {
        self.vues().insert(conv.into(), id);
        self.modifie.store(true, Ordering::SeqCst);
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
                photos: self.vues().clone(),
            }
        };
        lazarus_core::dossiers::ecrire_prive(&self.fichier, &serde_json::to_vec(&c)?)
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
        self.changer(|d| {
            d.dc_options.insert(o.id, o.clone());
        });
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
    use lazarus_core::modele::Genre;

    #[test]
    fn legende_seule_avec_un_media() {
        let m = || Media { genre: Genre::Image, largeur: 1, hauteur: 1, reference: "{}".into(), fichier: None };
        assert_eq!(contenu(Jointe::Media(m()), None, "vacances"), ("vacances".into(), Some(m())));
        assert_eq!(contenu(Jointe::Media(m()), None, ""), (String::new(), Some(m())));
        assert_eq!(contenu(Jointe::Etiquette("[vocal]".into()), None, "t"), ("[vocal] t".into(), None));
        assert_eq!(contenu(Jointe::Rien, None, "t"), ("t".into(), None));
        assert_eq!(contenu(Jointe::Rien, None, "").0, "[contenu non pris en charge]");
        assert_eq!(contenu(Jointe::Rien, Some(&tl::enums::MessageAction::PinMessage), "").0, "[message épinglé]");
    }

    #[test]
    fn suppressions_et_identifiants() {
        let s = |conv: Option<&str>, id: &str| Evenement::Supprime { conv: conv.map(Into::into), id: id.into() };
        assert_eq!(retires(None, &[3, 4]), [s(None, "3"), s(None, "4")]);
        assert_eq!(retires(Some(1234567890), &[3]), [s(Some("-1001234567890"), "3")]);
        // Le préfixe « -100 » ne suffit pas à reconnaître un canal : seule la valeur (au-delà de -10^12) tranche.
        assert_eq!(cle(PeerId::channel_unchecked(10_000_000_001)), "-1010000000001");
        assert_eq!(cle(PeerId::chat_unchecked(1_001_234_567)), "-1001234567");
    }

    #[test]
    fn filet_repond_sauf_si_fini() {
        let (tx, rx) = std::sync::mpsc::channel();
        let e = Emetteur::new(Reseau::Telegram, tx, Arc::new(|| {}));
        let echec = || Evenement::MediaEchec { conv: "a".into(), id: "1".into() };
        drop(Filet::new(&e, echec()));
        Filet::new(&e, echec()).fini();
        assert_eq!(rx.try_iter().map(|(_, x)| x).collect::<Vec<_>>(), [echec()]);
    }

    /// Le client n'a pas de réseau : une erreur ici prouve que rien n'a été demandé à Telegram.
    #[tokio::test]
    async fn image_perdue_rien_n_est_envoye() {
        let s = SessionFichier::ouvrir(Path::new("/inexistant/lazarus-tg.json")).unwrap();
        let c = Client::new(SenderPool::new(Arc::new(s), 1).handle);
        let (tx, _rx) = std::sync::mpsc::channel();
        let e = Emetteur::new(Reseau::Telegram, tx, Arc::new(|| {}));
        let pair = PeerRef { id: PeerId::user_unchecked(5), auth: Default::default() };
        for fichier in [None, Some("telegram/00000000000000000000000000000000".into())] {
            let m = Media { genre: Genre::Image, largeur: 1, hauteur: 1, reference: String::new(), fichier };
            let r = expedier(&c, &e, pair, "légende".into(), Some(m)).await;
            assert_eq!(r, Err("Image introuvable, message non envoyé.".into()));
        }
    }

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
        s.noter_photo("42", 7);
        s.sauver_si_besoin();
        let r = SessionFichier::ouvrir(&f).unwrap();
        assert!(r.connecte());
        assert_eq!(r.home_dc_id().unwrap(), 4);
        assert_eq!((r.photo("42"), r.photo("43")), (Some(7), None));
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
