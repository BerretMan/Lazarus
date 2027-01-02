//! System keyring (GNOME, KWallet; Android's Keystore): for what would open more than the linked messaging app, such as
//! Google cookies.
use std::path::Path;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// The system may ask the user to unlock their keyring.
const DELAY: Duration = Duration::from_secs(120);

enum Directive {
    Read(oneshot::Sender<Result<Option<String>, String>>),
    Keep(String, Option<oneshot::Sender<Result<(), String>>>),
    Forget,
}

/// A secret. Orders go through one by one: a reading always sees the last writing.
pub struct Keyring(mpsc::UnboundedSender<Directive>);

impl Keyring {
    pub fn new(name: &'static str, folder: &Path, rt: &tokio::runtime::Handle) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let folder = folder.to_path_buf();
        rt.spawn(async move {
            while let Some(o) = rx.recv().await {
                match o {
                    Directive::Read(r) => {
                        let _ = r.send(clamp_to(system::read(name, &folder)).await);
                    }
                    Directive::Keep(v, r) => {
                        let finished = clamp_to(system::keep(name, &folder, &v)).await;
                        if let Err(x) = &finished {
                            log::error!("keyring: writing: {x}");
                        }
                        if let Some(r) = r {
                            let _ = r.send(finished);
                        }
                    }
                    Directive::Forget => {
                        if let Err(x) = clamp_to(system::forget(name, &folder)).await {
                            log::error!("keyring: erasing: {x}");
                        }
                    }
                }
            }
        });
        Self(tx)
    }

    /// `Ok(None)`: the keyring answers, but doesn't have this secret.
    pub async fn read(&self) -> Result<Option<String>, String> {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send(Directive::Read(tx));
        rx.await.map_err(|x| x.to_string())?
    }

    pub async fn keep(&self, v: String) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send(Directive::Keep(v, Some(tx)));
        rx.await.map_err(|x| x.to_string())?
    }

    /// Without waiting: a failure is only logged.
    pub fn replace_with(&self, v: String) {
        let _ = self.0.send(Directive::Keep(v, None));
    }

    pub fn forget(&self) {
        let _ = self.0.send(Directive::Forget);
    }
}

async fn clamp_to<T>(f: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::time::timeout(DELAY, f).await.map_err(|_| "no answer".to_string())?
}

#[cfg(not(target_os = "android"))]
mod system {
    use secret_service::{EncryptionType, Error, SecretService};
    use std::collections::HashMap;
    use std::path::Path;

    type Key<'a> = HashMap<&'a str, &'a str>;

    /// Two instances (`LAZARUS_DOSSIER`) don't share their secrets.
    fn key<'a>(name: &'a str, folder: &'a str) -> Key<'a> {
        HashMap::from([("application", "lazarus"), ("secret", name), ("dossier", folder)])
    }

    pub async fn read(name: &str, folder: &Path) -> Result<Option<String>, String> {
        ask_for(&key(name, &folder.display().to_string())).await.map_err(|x| x.to_string())
    }

    pub async fn keep(name: &str, folder: &Path, v: &str) -> Result<(), String> {
        put_down(&key(name, &folder.display().to_string()), name, v).await.map_err(|x| x.to_string())
    }

    pub async fn forget(name: &str, folder: &Path) -> Result<(), String> {
        erase(&key(name, &folder.display().to_string())).await.map_err(|x| x.to_string())
    }

    async fn ask_for(key: &Key<'_>) -> Result<Option<String>, Error> {
        let s = SecretService::connect(EncryptionType::Dh).await?;
        // Also unlocks, and fails if there is no keyring at all.
        s.get_default_collection().await?.unlock().await?;
        let l = s.search_items(key.clone()).await?;
        let Some(x) = l.unlocked.first().or(l.locked.first()) else { return Ok(None) };
        x.unlock().await?;
        Ok(String::from_utf8(x.get_secret().await?).ok())
    }

    async fn put_down(key: &Key<'_>, name: &str, v: &str) -> Result<(), Error> {
        let s = SecretService::connect(EncryptionType::Dh).await?;
        let c = s.get_default_collection().await?;
        c.unlock().await?;
        c.create_item(&format!("Lazarus: {name}"), key.clone(), v.as_bytes(), true, "text/plain").await?;
        Ok(())
    }

    async fn erase(key: &Key<'_>) -> Result<(), Error> {
        let s = SecretService::connect(EncryptionType::Dh).await?;
        let l = s.search_items(key.clone()).await?;
        for x in l.unlocked.iter().chain(&l.locked) {
            x.unlock().await?;
            x.delete().await?;
        }
        Ok(())
    }
}

/// The Keystore keeps the key, not the secret: the latter stays in a private file, encrypted.
#[cfg(target_os = "android")]
mod system {
    use lazarus_core::platform::{Vault, vault};
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};

    fn file(name: &str, folder: &Path) -> PathBuf {
        folder.join(format!("{name}.scelle"))
    }

    fn keystore() -> Result<&'static dyn Vault, String> {
        vault().ok_or_else(|| "Keystore missing".into())
    }

    pub async fn read(name: &str, folder: &Path) -> Result<Option<String>, String> {
        let k = keystore()?;
        match std::fs::read_to_string(file(name, folder)) {
            // Key lost or file damaged: there is nothing left to get out of it, linking again will be needed.
            Ok(t) => Ok(k.open(&t)),
            Err(x) if x.kind() == ErrorKind::NotFound => Ok(None),
            Err(x) => Err(x.to_string()),
        }
    }

    pub async fn keep(name: &str, folder: &Path, v: &str) -> Result<(), String> {
        let t = keystore()?.seal(v).ok_or("Keystore: encryption refused")?;
        lazarus_core::folders::write_private(&file(name, folder), t.as_bytes()).map_err(|x| x.to_string())
    }

    pub async fn forget(name: &str, folder: &Path) -> Result<(), String> {
        match std::fs::remove_file(file(name, folder)) {
            Err(x) if x.kind() != ErrorKind::NotFound => Err(x.to_string()),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes then erases a test entry in the session's real keyring.
    #[tokio::test]
    #[ignore = "needs an unlocked keyring"]
    async fn round_trip() {
        let d = std::env::temp_dir().join(format!("lazarus-trousseau-{}", std::process::id()));
        let t = Keyring::new("trial", &d, &tokio::runtime::Handle::current());
        assert_eq!(t.read().await, Ok(None));
        t.keep("un".into()).await.unwrap();
        t.replace_with("deux".into());
        assert_eq!(t.read().await, Ok(Some("deux".into())));
        t.forget();
        assert_eq!(t.read().await, Ok(None));
    }
}
