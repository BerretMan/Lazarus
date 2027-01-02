//! Images, GIFs and videos on the disk (0600), next to the database. A name never leaves this module without a check.
use crate::model::Network;
use std::io;
use std::path::{Path, PathBuf};

/// Beyond that, a media isn't downloaded, nor accepted by the Lazarus relay.
pub const MAX: usize = 25 * 1024 * 1024;
/// Beyond that, a file chosen by the user is refused.
pub const MAX_SENDING: usize = 100 * 1024 * 1024;

pub struct Medias {
    folder: PathBuf,
}

impl Medias {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self { folder: folder.into() }
    }

    /// Disposable folder, for tests and in-memory databases.
    pub fn temporary() -> Self {
        Self::new(std::env::temp_dir().join(format!("lazarus-medias-{}", random_name())))
    }

    /// Stores bytes and returns their name (`instagram/3f…`), to keep in the database.
    pub fn put_away(&self, r: Network, bytes: &[u8]) -> io::Result<String> {
        if bytes.is_empty() || bytes.len() > MAX_SENDING {
            return Err(io::Error::other("media empty or too big"));
        }
        let name = format!("{}/{}", r.key(), random_name());
        let p = self.folder.join(&name);
        std::fs::create_dir_all(p.parent().unwrap_or(&self.folder))?;
        crate::folders::write_private(&p, bytes)?;
        Ok(name)
    }

    /// `None` if the name isn't one of those `put_away` makes.
    pub fn path(&self, name: &str) -> Option<PathBuf> {
        let (r, f) = name.split_once('/')?;
        let safe = Network::from_key(r).is_some() && f.len() == 32 && f.bytes().all(|b| b.is_ascii_hexdigit());
        safe.then(|| self.folder.join(r).join(f))
    }

    pub fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        std::fs::read(self.path(name).ok_or_else(|| io::Error::other("invalid media name"))?)
    }

    pub fn delete(&self, name: &str) {
        if let Some(p) = self.path(name) {
            let _ = std::fs::remove_file(p);
        }
    }

    /// Erases all the media of a network (disconnection).
    pub fn forget(&self, r: Network) {
        let _ = std::fs::remove_dir_all(self.folder.join(r.key()));
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

fn random_name() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("system random generator");
    b.iter().map(|o| format!("{o:02x}")).collect()
}
