//! Téléchargement des médias, hors de la boucle du connecteur.
use super::contenu::Reference;
use lazarus_core::connecteur::{Emetteur, Evenement};
use lazarus_core::medias::MAX;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use whatsapp_rust::download::{ClientDownloadError, DownloadLimits, DownloadParams, MediaType};
use whatsapp_rust::wacore::types::message_ref::{MessageId, MessageRef};
use whatsapp_rust::{Client, ErrorChainExt, Jid, MediaRetryResult, MediaReuploadRequest};

const SIMULTANES: usize = 3;
const DELAI: Duration = Duration::from_secs(120);
/// Attente de la connexion, au démarrage ou après une coupure.
pub const DELAI_CONNEXION: Duration = Duration::from_secs(60);
/// Silence après un « trop de demandes ».
const PAUSE: Duration = Duration::from_secs(3600);
/// Le chiffrement ajoute au plus un bloc et une signature tronquée.
const SURPLUS: u64 = 32;

fn limites() -> DownloadLimits {
    DownloadLimits::new(MAX as u64 + SURPLUS, MAX as u64)
}

/// `remis` : nouvelle adresse donnée par le téléphone. Le fichier y est chiffré de nouveau : son empreinte chiffrée ne
/// vaut plus, la signature et l'empreinte en clair restent vérifiées.
fn parametres(r: &Reference, remis: Option<String>) -> Option<DownloadParams> {
    let genre = match r {
        Reference { audio: true, .. } => MediaType::Audio,
        Reference { video: true, .. } => MediaType::Video,
        _ => MediaType::Image,
    };
    match remis {
        None => DownloadParams::encrypted(r.chemin.clone(), &r.cle, &r.clair, &r.chiffre, r.taille, genre),
        Some(c) => DownloadParams::reupload(c, &r.cle, &r.clair, r.taille, genre),
    }
    .ok()
}

pub struct Medias {
    pub client: Arc<Client>,
    e: Emetteur,
    places: Semaphore,
    en_cours: Mutex<HashSet<(String, String)>>,
    /// WhatsApp a demandé de ralentir : plus aucune demande de média avant cette date.
    pause: Mutex<Option<Instant>>,
}

/// Un verrou empoisonné par une panique garde des données valables.
pub fn verrou<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Medias {
    pub fn new(client: Arc<Client>, e: Emetteur) -> Self {
        Self { client, e, places: Semaphore::new(SIMULTANES), en_cours: Mutex::default(), pause: Mutex::default() }
    }

    pub fn freine(&self) -> bool {
        verrou(&self.pause).is_some_and(|t| t > Instant::now())
    }

    /// Retient une demande de ralentir. Le journal n'a que le code : l'erreur peut contenir une adresse signée.
    pub fn noter(&self, x: &(impl ErrorChainExt + ?Sized)) {
        let code = x.server_rejection().map(|r| r.code).or(x.http_status());
        if matches!(code, Some(429 | 507)) {
            *verrou(&self.pause) = Some(Instant::now() + PAUSE);
        }
        log::warn!("whatsapp : demande refusée (code {code:?})");
    }

    /// Une même demande déjà en route est ignorée : sa réponse vaudra pour les deux.
    pub async fn charger(self: Arc<Self>, conv: String, id: String, reference: String) {
        let cle = (conv.clone(), id.clone());
        if !verrou(&self.en_cours).insert(cle.clone()) {
            return;
        }
        let r = self.telecharger(&conv, &id, &reference).await;
        verrou(&self.en_cours).remove(&cle);
        match r {
            // Écriture sur le disque : hors du fil des tâches.
            Some(o) => {
                let e = self.e.clone();
                let _ = tokio::task::spawn_blocking(move || e.media_pret(conv, id, &o)).await;
            }
            None => self.e.emettre(Evenement::MediaEchec { conv, id }),
        }
    }

    async fn telecharger(&self, conv: &str, id: &str, reference: &str) -> Option<Vec<u8>> {
        let r = Reference::lire(reference)?;
        let _place = self.places.acquire().await.ok()?;
        if self.freine() {
            return None;
        }
        self.client.wait_for_session_ready(DELAI_CONNEXION).await.ok()?;
        match self.recuperer(&parametres(&r, None)?).await? {
            Ok(o) => return Some(o),
            Err(ClientDownloadError::ReferenceRejected(_)) => {}
            Err(x) => {
                self.noter(&x);
                return None;
            }
        }
        // Adresse expirée : seul le téléphone, s'il a encore le média, peut le remettre en ligne.
        let chemin = self.redemander(conv, id, &r).await?;
        self.recuperer(&parametres(&r, Some(chemin))?).await?.inspect_err(|x| self.noter(x)).ok()
    }

    /// La bibliothèque vérifie signature et empreintes, et coupe dès que la limite est dépassée.
    async fn recuperer(&self, p: &DownloadParams) -> Option<Result<Vec<u8>, ClientDownloadError>> {
        tokio::time::timeout(DELAI, self.client.download(p, limites())).await.ok()
    }

    async fn redemander(&self, conv: &str, id: &str, r: &Reference) -> Option<String> {
        let chat: Jid = conv.parse().ok()?;
        let auteur: Option<Jid> = r.auteur.parse().ok();
        let target = MessageRef::new(&chat, MessageId::new(id).ok()?, auteur.as_ref(), r.moi).ok()?;
        match self.client.media_reupload().request(&MediaReuploadRequest { target, media_key: &r.cle }).await {
            Ok(MediaRetryResult::Success { direct_path, .. }) => Some(direct_path),
            Ok(_) => None,
            Err(x) => {
                if matches!(x, whatsapp_rust::MediaReuploadError::Rejected { code: Some(429), .. }) {
                    *verrou(&self.pause) = Some(Instant::now() + PAUSE);
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsapp_rust::TokioRuntime;
    use whatsapp_rust::async_trait;
    use whatsapp_rust::download::{MediaDownloadError, MediaDownloader};
    use whatsapp_rust::http::{HttpClient, HttpError, HttpRequest, HttpResponse};
    use whatsapp_rust::wacore::net::StreamingHttpResponse;
    use whatsapp_rust::wacore::upload::encrypt_media;

    /// Serveur de médias factice : rend toujours les mêmes octets.
    struct Faux(Vec<u8>);

    #[async_trait]
    impl HttpClient for Faux {
        async fn execute(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
            Ok(HttpResponse::new(200, self.0.clone()))
        }
        fn supports_streaming(&self) -> bool {
            true
        }
        fn execute_streaming(&self, _: HttpRequest) -> Result<StreamingHttpResponse, HttpError> {
            Ok(StreamingHttpResponse::new(200, Box::new(std::io::Cursor::new(self.0.clone()))))
        }
    }

    async fn passer(corps: Vec<u8>, p: &DownloadParams) -> Result<Vec<u8>, MediaDownloadError> {
        MediaDownloader::with_default_hosts(Arc::new(Faux(corps)), Arc::new(TokioRuntime)).download(p, limites()).await
    }

    fn chiffrer(clair: &[u8], genre: MediaType) -> (Vec<u8>, Reference) {
        let c = encrypt_media(clair, genre).unwrap();
        let (video, audio) = (genre == MediaType::Video, genre == MediaType::Audio);
        let (cle, clair_, chiffre) = (c.media_key, c.file_sha256, c.file_enc_sha256);
        let taille = clair.len() as u64;
        (
            c.data_to_upload,
            Reference { chemin: "/v/a.enc".into(), cle, clair: clair_, chiffre, taille, video, audio, moi: false, auteur: String::new() },
        )
    }

    #[tokio::test]
    async fn dechiffre_et_verifie() {
        for genre in [MediaType::Image, MediaType::Video, MediaType::Audio] {
            let (corps, r) = chiffrer(b"une image", genre);
            assert_eq!(passer(corps.clone(), &parametres(&r, None).unwrap()).await.unwrap(), b"une image");
            assert_eq!(passer(corps.clone(), &parametres(&r, Some("/v/b.enc".into())).unwrap()).await.unwrap(), b"une image");
            let mut abime = corps;
            abime[3] ^= 1;
            assert!(passer(abime, &parametres(&r, None).unwrap()).await.is_err());
        }
    }

    /// Le serveur annonce petit et envoie gros : coupé en route.
    #[tokio::test]
    async fn trop_gros_coupe_pendant_le_telechargement() {
        let (corps, mut r) = chiffrer(&vec![0; MAX + 1], MediaType::Image);
        r.taille = 10;
        let x = passer(corps, &parametres(&r, None).unwrap()).await.unwrap_err();
        assert!(matches!(x, MediaDownloadError::ResourcePolicy(_)));
    }
}
