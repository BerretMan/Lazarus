//! Download of media, outside the connector's loop.
use super::content::Reference;
use lazarus_core::connector::{Emitter, HubEvent};
use lazarus_core::medias::MAX;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use whatsapp_rust::download::{ClientDownloadError, DownloadLimits, DownloadParams, MediaType};
use whatsapp_rust::wacore::types::message_ref::{MessageId, MessageRef};
use whatsapp_rust::{Client, ErrorChainExt, Jid, MediaRetryResult, MediaReuploadRequest};

const SIMULTANEOUS: usize = 3;
const DELAY: Duration = Duration::from_secs(120);
/// Wait for the connection, at start or after a cutoff.
pub const CONNECTION_DELAY: Duration = Duration::from_secs(60);
/// Silence after a “too many requests”.
const PAUSE: Duration = Duration::from_secs(3600);
/// Encryption adds at most one block and a truncated signature.
const SURPLUS: u64 = 32;

fn limits() -> DownloadLimits {
    DownloadLimits::new(MAX as u64 + SURPLUS, MAX as u64)
}

/// `handed_over`: new address given by the phone. The file is encrypted again there: its encrypted fingerprint no
/// longer holds, the signature and the plain fingerprint are still checked.
fn settings(r: &Reference, handed_over: Option<String>) -> Option<DownloadParams> {
    let kind = match r {
        Reference { audio: true, .. } => MediaType::Audio,
        Reference { video: true, .. } => MediaType::Video,
        _ => MediaType::Image,
    };
    match handed_over {
        None => DownloadParams::encrypted(r.path.clone(), &r.key, &r.plain, &r.encrypted, r.size, kind),
        Some(c) => DownloadParams::reupload(c, &r.key, &r.plain, r.size, kind),
    }
    .ok()
}

pub struct Medias {
    pub client: Arc<Client>,
    e: Emitter,
    places: Semaphore,
    in_progress: Mutex<HashSet<(String, String)>>,
    /// WhatsApp asked to slow down: no more media requests before this date.
    pause: Mutex<Option<Instant>>,
}

/// A lock poisoned by a panic keeps valid data.
pub fn lock_guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Medias {
    pub fn new(client: Arc<Client>, e: Emitter) -> Self {
        Self { client, e, places: Semaphore::new(SIMULTANEOUS), in_progress: Mutex::default(), pause: Mutex::default() }
    }

    pub fn brakes(&self) -> bool {
        lock_guard(&self.pause).is_some_and(|t| t > Instant::now())
    }

    /// Remembers a request to slow down. The log only has the code: the error may contain a signed address.
    pub fn note_down(&self, x: &(impl ErrorChainExt + ?Sized)) {
        let code = x.server_rejection().map(|r| r.code).or(x.http_status());
        if matches!(code, Some(429 | 507)) {
            *lock_guard(&self.pause) = Some(Instant::now() + PAUSE);
        }
        log::warn!("whatsapp: request refused (code {code:?})");
    }

    /// An identical request already on its way is ignored: its answer will do for both.
    pub async fn load(self: Arc<Self>, conv: String, id: String, reference: String) {
        let key = (conv.clone(), id.clone());
        if !lock_guard(&self.in_progress).insert(key.clone()) {
            return;
        }
        let r = self.download_file(&conv, &id, &reference).await;
        lock_guard(&self.in_progress).remove(&key);
        match r {
            // Writing to the disk: outside the task thread.
            Some(o) => {
                let e = self.e.clone();
                let _ = tokio::task::spawn_blocking(move || e.media_ready(conv, id, &o)).await;
            }
            None => self.e.emit(HubEvent::MediaFailed { conv, id }),
        }
    }

    async fn download_file(&self, conv: &str, id: &str, reference: &str) -> Option<Vec<u8>> {
        let r = Reference::read(reference)?;
        let _place = self.places.acquire().await.ok()?;
        if self.brakes() {
            return None;
        }
        self.client.wait_for_session_ready(CONNECTION_DELAY).await.ok()?;
        match self.recover(&settings(&r, None)?).await? {
            Ok(o) => return Some(o),
            Err(ClientDownloadError::ReferenceRejected(_)) => {}
            Err(x) => {
                self.note_down(&x);
                return None;
            }
        }
        // Expired address: only the phone, if it still has the media, can put it back online.
        let path = self.ask_again(conv, id, &r).await?;
        self.recover(&settings(&r, Some(path))?).await?.inspect_err(|x| self.note_down(x)).ok()
    }

    /// The library checks the signature and fingerprints, and cuts as soon as the limit is exceeded.
    async fn recover(&self, p: &DownloadParams) -> Option<Result<Vec<u8>, ClientDownloadError>> {
        tokio::time::timeout(DELAY, self.client.download(p, limits())).await.ok()
    }

    async fn ask_again(&self, conv: &str, id: &str, r: &Reference) -> Option<String> {
        let chat: Jid = conv.parse().ok()?;
        let author: Option<Jid> = r.author.parse().ok();
        let target = MessageRef::new(&chat, MessageId::new(id).ok()?, author.as_ref(), r.mine).ok()?;
        match self.client.media_reupload().request(&MediaReuploadRequest { target, media_key: &r.key }).await {
            Ok(MediaRetryResult::Success { direct_path, .. }) => Some(direct_path),
            Ok(_) => None,
            Err(x) => {
                if matches!(x, whatsapp_rust::MediaReuploadError::Rejected { code: Some(429), .. }) {
                    *lock_guard(&self.pause) = Some(Instant::now() + PAUSE);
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

    /// Fake media server: always returns the same bytes.
    struct Fake(Vec<u8>);

    #[async_trait]
    impl HttpClient for Fake {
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

    async fn pass_on(body: Vec<u8>, p: &DownloadParams) -> Result<Vec<u8>, MediaDownloadError> {
        MediaDownloader::with_default_hosts(Arc::new(Fake(body)), Arc::new(TokioRuntime)).download(p, limits()).await
    }

    fn encrypt(plain: &[u8], kind: MediaType) -> (Vec<u8>, Reference) {
        let c = encrypt_media(plain, kind).unwrap();
        let (video, audio) = (kind == MediaType::Video, kind == MediaType::Audio);
        let (key, light_, encrypted) = (c.media_key, c.file_sha256, c.file_enc_sha256);
        let size = plain.len() as u64;
        (
            c.data_to_upload,
            Reference { path: "/v/a.enc".into(), key, plain: light_, encrypted, size, video, audio, mine: false, author: String::new() },
        )
    }

    #[tokio::test]
    async fn decrypts_and_checks() {
        for kind in [MediaType::Image, MediaType::Video, MediaType::Audio] {
            let (body, r) = encrypt(b"an image", kind);
            assert_eq!(pass_on(body.clone(), &settings(&r, None).unwrap()).await.unwrap(), b"an image");
            assert_eq!(pass_on(body.clone(), &settings(&r, Some("/v/b.enc".into())).unwrap()).await.unwrap(), b"an image");
            let mut damaged = body;
            damaged[3] ^= 1;
            assert!(pass_on(damaged, &settings(&r, None).unwrap()).await.is_err());
        }
    }

    /// The server announces small and sends big: cut on the way.
    #[tokio::test]
    async fn too_big_cut_during_the_download() {
        let (body, mut r) = encrypt(&vec![0; MAX + 1], MediaType::Image);
        r.size = 10;
        let x = pass_on(body, &settings(&r, None).unwrap()).await.unwrap_err();
        assert!(matches!(x, MediaDownloadError::ResourcePolicy(_)));
    }
}
