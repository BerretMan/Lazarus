//! Trousseau du système (GNOME, KWallet) : pour ce qui ouvrirait plus que la messagerie reliée, comme les cookies Google.
use secret_service::{EncryptionType, Error, SecretService};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// Le système peut demander à l'utilisateur de déverrouiller son trousseau.
const DELAI: Duration = Duration::from_secs(120);

enum Ordre {
    Lire(oneshot::Sender<Result<Option<String>, String>>),
    Garder(String, Option<oneshot::Sender<Result<(), String>>>),
    Oublier,
}

/// Un secret. Les ordres passent un par un : une lecture voit toujours la dernière écriture.
pub struct Trousseau(mpsc::UnboundedSender<Ordre>);

impl Trousseau {
    pub fn new(nom: &'static str, dossier: &Path, rt: &tokio::runtime::Handle) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel();
        // Deux instances (`LAZARUS_DOSSIER`) ne partagent pas leurs secrets.
        let dossier = dossier.display().to_string();
        rt.spawn(async move {
            let cle = HashMap::from([("application", "lazarus"), ("secret", nom), ("dossier", dossier.as_str())]);
            while let Some(o) = rx.recv().await {
                match o {
                    Ordre::Lire(r) => {
                        let _ = r.send(borner(lire(&cle)).await);
                    }
                    Ordre::Garder(v, r) => {
                        let fini = borner(garder(&cle, nom, &v)).await;
                        if let Err(x) = &fini {
                            log::error!("trousseau : écriture : {x}");
                        }
                        if let Some(r) = r {
                            let _ = r.send(fini);
                        }
                    }
                    Ordre::Oublier => {
                        if let Err(x) = borner(oublier(&cle)).await {
                            log::error!("trousseau : effacement : {x}");
                        }
                    }
                }
            }
        });
        Self(tx)
    }

    /// `Ok(None)` : le trousseau répond, mais n'a pas ce secret.
    pub async fn lire(&self) -> Result<Option<String>, String> {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send(Ordre::Lire(tx));
        rx.await.map_err(|x| x.to_string())?
    }

    pub async fn garder(&self, v: String) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send(Ordre::Garder(v, Some(tx)));
        rx.await.map_err(|x| x.to_string())?
    }

    /// Sans attendre : un échec est seulement journalisé.
    pub fn remplacer(&self, v: String) {
        let _ = self.0.send(Ordre::Garder(v, None));
    }

    pub fn oublier(&self) {
        let _ = self.0.send(Ordre::Oublier);
    }
}

async fn borner<T>(f: impl Future<Output = Result<T, Error>>) -> Result<T, String> {
    tokio::time::timeout(DELAI, f).await.map_err(|_| "pas de réponse".to_string())?.map_err(|x| x.to_string())
}

type Cle<'a> = HashMap<&'a str, &'a str>;

async fn lire(cle: &Cle<'_>) -> Result<Option<String>, Error> {
    let s = SecretService::connect(EncryptionType::Dh).await?;
    // Déverrouille aussi, et échoue s'il n'y a pas de trousseau du tout.
    s.get_default_collection().await?.unlock().await?;
    let l = s.search_items(cle.clone()).await?;
    let Some(x) = l.unlocked.first().or(l.locked.first()) else { return Ok(None) };
    x.unlock().await?;
    Ok(String::from_utf8(x.get_secret().await?).ok())
}

async fn garder(cle: &Cle<'_>, nom: &str, v: &str) -> Result<(), Error> {
    let s = SecretService::connect(EncryptionType::Dh).await?;
    let c = s.get_default_collection().await?;
    c.unlock().await?;
    c.create_item(&format!("Lazarus : {nom}"), cle.clone(), v.as_bytes(), true, "text/plain").await?;
    Ok(())
}

async fn oublier(cle: &Cle<'_>) -> Result<(), Error> {
    let s = SecretService::connect(EncryptionType::Dh).await?;
    let l = s.search_items(cle.clone()).await?;
    for x in l.unlocked.iter().chain(&l.locked) {
        x.unlock().await?;
        x.delete().await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Écrit puis efface une entrée d'essai dans le vrai trousseau de la session.
    #[tokio::test]
    #[ignore = "demande un trousseau déverrouillé"]
    async fn aller_retour() {
        let d = std::env::temp_dir().join(format!("lazarus-trousseau-{}", std::process::id()));
        let t = Trousseau::new("essai", &d, &tokio::runtime::Handle::current());
        assert_eq!(t.lire().await, Ok(None));
        t.garder("un".into()).await.unwrap();
        t.remplacer("deux".into());
        assert_eq!(t.lire().await, Ok(Some("deux".into())));
        t.oublier();
        assert_eq!(t.lire().await, Ok(None));
    }
}
