//! Data folder (`~/.local/share/lazarus` on PC), kept to the user (0700 / 0600).
use std::io;
use std::path::{Path, PathBuf};

/// `LAZARUS_DOSSIER` lets two independent instances run (tests).
pub fn data() -> io::Result<PathBuf> {
    let d = match std::env::var_os("LAZARUS_DOSSIER").filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => crate::platform::data_dir().ok_or_else(|| io::Error::other("data folder not found"))?.join("lazarus"),
    };
    std::fs::create_dir_all(&d)?;
    private(&d, 0o700)?;
    Ok(d)
}

/// Creates `path` if it is missing, readable and writable by the user alone. To be called before SQLite: its `-wal` and
/// `-shm` files inherit the rights of the database.
pub fn private_file(path: &Path) -> io::Result<()> {
    std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    private(path, 0o600)
}

/// Replaces `path` in one go, in 0600: never a half-written file.
pub fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    private_file(&tmp)?;
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)
}

#[cfg(unix)]
fn private(p: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn private(_: &Path, _: u32) -> io::Result<()> {
    Ok(())
}
