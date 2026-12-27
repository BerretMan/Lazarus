//! Choix d'un fichier avec le sélecteur du système, fourni par l'hôte (Android). Ailleurs : `rfd`.
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, PoisonError};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Quoi {
    Images,
    ImagesEtVideos,
    /// N'importe quel fichier : Android ne connaît pas le type des modules WebAssembly.
    Fichier,
}

/// Bloque jusqu'à la réponse ; `None` si rien n'est choisi. Le fichier est une copie à effacer.
type Choisir = Box<dyn Fn(Quoi) -> Option<Result<PathBuf, String>> + Send + Sync>;
static HOTE: OnceLock<Choisir> = OnceLock::new();

pub fn set_provider(f: impl Fn(Quoi) -> Option<Result<PathBuf, String>> + Send + Sync + 'static) {
    let _ = HOTE.set(Box::new(f));
}

pub fn choisir(q: Quoi) -> Option<Result<PathBuf, String>> {
    HOTE.get().and_then(|f| f(q))
}

/// Module d'une extension. Bloque, comme `choisir`.
pub fn extension() -> Option<Result<Vec<u8>, String>> {
    #[cfg(target_os = "android")]
    let (p, copie) = match choisir(Quoi::Fichier)? {
        Ok(p) => (p, true),
        Err(e) => return Some(Err(e)),
    };
    #[cfg(not(target_os = "android"))]
    let (p, copie) =
        (rfd::FileDialog::new().set_title("Choisir une extension").add_filter("Extension Lazarus", &["wasm"]).pick_file()?, false);
    let o = lazarus_core::extensions::lire_module(&p);
    if copie {
        let _ = std::fs::remove_file(p);
    }
    Some(o)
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
