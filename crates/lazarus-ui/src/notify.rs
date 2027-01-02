//! System notifications provided by the host (PC: `notify-send`; Android: `NotificationManager` through JNI). Without a
//! provider, `notifier` does nothing: the app shows the message in its screens anyway.
//!
//! Each one carries the face of the person writing, and leads back to their conversation when tapped.
mod face;

use lazarus_core::model::{ConvId, Network};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};

/// What the host shows.
pub struct Shown {
    pub title: String,
    pub text: String,
    /// Round image, with a transparent background.
    pub image: Option<PathBuf>,
    /// Conversation, to give back through `touch`. A single notification per conversation: the next one replaces it.
    pub conv: String,
    /// Call that is ringing: Android doesn't show it when the app is on screen.
    pub rings: bool,
}

/// What the app asks for.
pub struct Notif {
    pub title: String,
    pub text: String,
    /// Who is writing: their initials replace a missing photo.
    pub name: String,
    /// File of their profile photo.
    pub photo: Option<Vec<u8>>,
    pub conv: ConvId,
    pub rings: bool,
}

type Notifier = Box<dyn Fn(Shown) + Send + Sync>;
static NOTIFIER: OnceLock<Notifier> = OnceLock::new();
static FILE: OnceLock<mpsc::Sender<Notif>> = OnceLock::new();
static TOUCHED: Mutex<Option<ConvId>> = Mutex::new(None);
static WAKE: OnceLock<Arc<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Installs the provider.
pub fn set_notifier(f: impl Fn(Shown) + Send + Sync + 'static) {
    let _ = NOTIFIER.set(Box::new(f));
}

/// Wakes the interface when a notification is tapped.
pub fn set_wake(f: Arc<dyn Fn() + Send + Sync>) {
    let _ = WAKE.set(f);
}

/// Text of a call that is ringing.
pub const CALL: &str = "Incoming voice call";

/// A single thread prepares them, outside the interface: they keep their order.
pub fn notifier(n: Notif) {
    if NOTIFIER.get().is_none() {
        return;
    }
    let file = FILE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Notif>();
        let _ = std::thread::Builder::new().name("notifications".into()).spawn(move || {
            face::clean_up();
            for n in rx {
                let image = face::prepare(&n.name, n.photo.as_deref());
                if let Some(f) = NOTIFIER.get() {
                    f(Shown { title: n.title, text: n.text, image, conv: write(&n.conv), rings: n.rings });
                }
            }
        });
        tx
    });
    let _ = file.send(n);
}

fn write(c: &ConvId) -> String {
    format!("{}/{}", c.network.key(), c.id)
}

fn read(t: &str) -> Option<ConvId> {
    let (r, id) = t.split_once('/')?;
    Some(ConvId::new(Network::from_key(r)?, id))
}

/// The user tapped the notification of this conversation.
pub fn touch(conv: &str) {
    if let Some(c) = read(conv) {
        *TOUCHED.lock().unwrap_or_else(PoisonError::into_inner) = Some(c);
        if let Some(f) = WAKE.get() {
            f();
        }
    }
}

pub fn touched() -> Option<ConvId> {
    TOUCHED.lock().unwrap_or_else(PoisonError::into_inner).take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_there_and_back() {
        // An identifier may contain the slash that separates it from the network.
        for id in ["33612345678@s.whatsapp.net", "u/1", ""] {
            let c = ConvId::new(Network::WhatsApp, id);
            assert_eq!(read(&write(&c)), Some(c));
        }
        assert!(read("inconnu/1").is_none() && read("whatsapp").is_none());
    }
}
