//! Dossier de données (`~/.local/share/lazarus` sur PC), réservé à l'utilisateur (0700 / 0600).
use std::io;
use std::path::{Path, PathBuf};

/// `LAZARUS_DOSSIER` permet de lancer deux instances indépendantes (tests).
pub fn donnees() -> io::Result<PathBuf> {
    let d = match std::env::var_os("LAZARUS_DOSSIER").filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => crate::platform::data_dir().ok_or_else(|| io::Error::other("dossier de données introuvable"))?.join("lazarus"),
    };
    std::fs::create_dir_all(&d)?;
    prive(&d, 0o700)?;
    Ok(d)
}

/// Crée `chemin` s'il manque, en lecture/écriture pour l'utilisateur seul.
/// À appeler avant SQLite : ses fichiers `-wal` et `-shm` héritent des droits de la base.
pub fn fichier_prive(chemin: &Path) -> io::Result<()> {
    std::fs::OpenOptions::new().create(true).append(true).open(chemin)?;
    prive(chemin, 0o600)
}

#[cfg(unix)]
fn prive(p: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn prive(_: &Path, _: u32) -> io::Result<()> {
    Ok(())
}
