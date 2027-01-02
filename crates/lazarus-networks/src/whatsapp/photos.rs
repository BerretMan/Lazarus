//! Profile photos: one at a time, spaced out, so as not to burden the server with a whole list at once.
use super::medias::Medias;
use lazarus_core::connector::{Emitter, HubEvent};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use whatsapp_rust::http::{HttpClient, HttpRequest, UreqHttpClient};
use whatsapp_rust::wacore_binary::JidExt;
use whatsapp_rust::{Jid, ProfilePictureLookup, ProfilePictureRequest, ProfilePictureTarget, ProfilePictureType};

const SPACE: Duration = Duration::from_millis(1500);
/// A photo already asked for isn't asked for again before this delay, unless WhatsApp announces a change.
const VALID: Duration = Duration::from_secs(3600);
/// After a passing failure.
const RESUMPTION: Duration = Duration::from_secs(60);
const DELAY: Duration = Duration::from_secs(30);
const WAIT: Duration = Duration::from_secs(60);
const MAX_SIZE: u64 = 2 * 1024 * 1024;

pub enum Directive {
    /// The conversation is visible.
    See(String),
    /// WhatsApp announces a new photo, or its removal.
    ChangedOne { conv: String, withdrawn_one: bool },
}

#[derive(Debug, PartialEq)]
enum RestPart {
    AskFor(String),
    /// Say “no photo”: it was removed, or is stale and will be asked for again when the conversation is visible.
    NoneOf(String),
    Nothing,
}

/// Next request allowed for each conversation already seen during this session.
#[derive(Default)]
struct Views(HashMap<String, Instant>);

impl Views {
    fn rest_part(&mut self, o: Directive, t: Instant) -> RestPart {
        match o {
            Directive::See(c) if self.0.get(&c).is_some_and(|p| *p > t) => RestPart::Nothing,
            Directive::ChangedOne { conv, withdrawn_one: true } => {
                self.0.insert(conv.clone(), t + VALID);
                RestPart::NoneOf(conv)
            }
            Directive::ChangedOne { conv, .. } if !self.0.contains_key(&conv) => RestPart::NoneOf(conv),
            Directive::See(c) | Directive::ChangedOne { conv: c, .. } => {
                self.0.insert(c.clone(), t + VALID);
                RestPart::AskFor(c)
            }
        }
    }
}

pub async fn serve(m: Arc<Medias>, e: Emitter, mut file: mpsc::UnboundedReceiver<Directive>) {
    let mut views = Views::default();
    let http = UreqHttpClient::new().with_max_body_bytes(MAX_SIZE);
    while let Some(o) = file.recv().await {
        match views.rest_part(o, Instant::now()) {
            RestPart::Nothing => {}
            RestPart::NoneOf(conv) => e.emit(HubEvent::Avatar { conv, file: None }),
            RestPart::AskFor(conv) => {
                // Offline, the queue waits instead of getting lost.
                while m.client.wait_for_session_ready(WAIT).await.is_err() {
                    tokio::time::sleep(SPACE).await;
                }
                match search(&m, &http, &conv).await {
                    Ok(Some(o)) => {
                        let e = e.clone();
                        let _ = tokio::task::spawn_blocking(move || e.avatar(conv, &o)).await;
                    }
                    Ok(None) => e.emit(HubEvent::Avatar { conv, file: None }),
                    Err(()) => {
                        views.0.insert(conv, Instant::now() + RESUMPTION);
                    }
                }
                tokio::time::sleep(SPACE).await;
            }
        }
    }
}

/// `Ok(None)`: no photo, or hidden. `Err`: passing failure, we don't know.
async fn search(m: &Medias, http: &UreqHttpClient, conv: &str) -> Result<Option<Vec<u8>>, ()> {
    let j: Jid = conv.parse().map_err(drop)?;
    if m.brakes() {
        return Err(());
    }
    let target_one = if j.is_group() { ProfilePictureTarget::Group(&j) } else { ProfilePictureTarget::Contact(&j) };
    let prompt = ProfilePictureRequest::new(target_one, ProfilePictureType::Preview).timeout(Some(DELAY));
    let photo = match m.client.pictures().lookup(prompt).await {
        Ok(ProfilePictureLookup::Found(p)) => p,
        Ok(ProfilePictureLookup::NotFound | ProfilePictureLookup::NotAuthorized) => return Ok(None),
        Ok(_) => return Err(()),
        Err(x) => {
            m.note_down(&x);
            return Err(());
        }
    };
    if !address_allowed(&photo.url) {
        return Err(());
    }
    // This client follows no redirect: the checked host really is the one answering.
    let r = tokio::time::timeout(DELAY, http.execute(HttpRequest::get(&photo.url))).await.map_err(drop)?.map_err(drop)?;
    if r.status_code == 200 && image::guess_format(&r.body).is_ok() { Ok(Some(r.body.to_vec())) } else { Err(()) }
}

/// The address comes from the network: we only call WhatsApp's servers, over HTTPS.
fn address_allowed(url: &str) -> bool {
    let Some(remainder) = url.strip_prefix("https://") else { return false };
    let host = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    host.ends_with(".whatsapp.net") && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowed_hosts() {
        for (u, ok) in [
            ("https://pps.whatsapp.net/v/t61/a.jpg?oh=1", true),
            ("http://pps.whatsapp.net/a.jpg", false),
            ("https://pps.whatsapp.net.exemple.org/a.jpg", false),
            ("https://pps.whatsapp.net@exemple.org/a.jpg", false),
            ("https://exemple.org/.whatsapp.net", false),
            ("https://exemple.org\\.whatsapp.net/a", false),
            ("https://127.0.0.1/a.jpg", false),
        ] {
            assert_eq!(address_allowed(u), ok, "{u}");
        }
    }

    #[test]
    fn spaced_requests_and_changes() {
        let (mut v, t) = (Views::default(), Instant::now());
        let c = || "1@s.whatsapp.net".to_string();
        // Never seen: we invalidate without downloading.
        assert_eq!(v.rest_part(Directive::ChangedOne { conv: c(), withdrawn_one: false }, t), RestPart::NoneOf(c()));
        assert_eq!(v.rest_part(Directive::See(c()), t), RestPart::AskFor(c()));
        assert_eq!(v.rest_part(Directive::See(c()), t), RestPart::Nothing);
        assert_eq!(v.rest_part(Directive::ChangedOne { conv: c(), withdrawn_one: false }, t), RestPart::AskFor(c()));
        assert_eq!(v.rest_part(Directive::ChangedOne { conv: c(), withdrawn_one: true }, t), RestPart::NoneOf(c()));
        assert_eq!(v.rest_part(Directive::See(c()), t + VALID + RESUMPTION), RestPart::AskFor(c()));
    }
}
