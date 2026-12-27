//! Choix d'une photo ou d'une vidéo dans la galerie du système, fourni par l'hôte (Android). Ailleurs : `rfd`.
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, PoisonError};

/// `videos` : les proposer aussi. Bloque jusqu'à la réponse ; `None` si rien n'est choisi. Le fichier est une copie à effacer.
type Choisir = Box<dyn Fn(bool) -> Option<Result<PathBuf, String>> + Send + Sync>;
static HOTE: OnceLock<Choisir> = OnceLock::new();

pub fn set_provider(f: impl Fn(bool) -> Option<Result<PathBuf, String>> + Send + Sync + 'static) {
    let _ = HOTE.set(Box::new(f));
}

pub fn choisir(videos: bool) -> Option<Result<PathBuf, String>> {
    HOTE.get().and_then(|f| f(videos))
}

static DEMANDE: Mutex<Option<String>> = Mutex::new(None);

/// Demande de liaison d'un autre appareil, ouverte depuis l'appareil photo du téléphone.
pub fn recevoir_demande(t: String) {
    *DEMANDE.lock().unwrap_or_else(PoisonError::into_inner) = Some(t);
}

pub fn demande() -> Option<String> {
    DEMANDE.lock().unwrap_or_else(PoisonError::into_inner).take()
}

type Recus = Vec<Result<PathBuf, String>>;
static RECUS: Mutex<Recus> = Mutex::new(vec![]);

/// Image envoyée par le clavier (GIF, autocollant). Le fichier est une copie à effacer.
pub fn recevoir(f: Result<PathBuf, String>) {
    RECUS.lock().unwrap_or_else(PoisonError::into_inner).push(f);
}

pub fn recus() -> Recus {
    std::mem::take(&mut RECUS.lock().unwrap_or_else(PoisonError::into_inner))
}
