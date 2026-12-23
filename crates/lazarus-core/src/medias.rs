//! Images, GIF et vidéos sur le disque (0600), à côté de la base. Un nom ne sort jamais de ce module sans contrôle.
use crate::modele::Reseau;
use std::io;
use std::path::{Path, PathBuf};

/// Au-delà, un média n'est pas téléchargé, ni accepté par le relais de Lazarus.
pub const MAX: usize = 25 * 1024 * 1024;
/// Au-delà, un fichier choisi par l'utilisateur est refusé.
pub const MAX_ENVOI: usize = 100 * 1024 * 1024;

pub struct Medias {
    dossier: PathBuf,
}

impl Medias {
    pub fn new(dossier: impl Into<PathBuf>) -> Self {
        Self { dossier: dossier.into() }
    }

    /// Dossier jetable, pour les tests et les bases en mémoire.
    pub fn provisoire() -> Self {
        Self::new(std::env::temp_dir().join(format!("lazarus-medias-{}", alea())))
    }

    /// Enregistre des octets et renvoie leur nom (`instagram/3f…`), à garder en base.
    pub fn ranger(&self, r: Reseau, octets: &[u8]) -> io::Result<String> {
        if octets.is_empty() || octets.len() > MAX_ENVOI {
            return Err(io::Error::other("média vide ou trop gros"));
        }
        let nom = format!("{}/{}", r.cle(), alea());
        let p = self.dossier.join(&nom);
        std::fs::create_dir_all(p.parent().unwrap_or(&self.dossier))?;
        crate::dossiers::ecrire_prive(&p, octets)?;
        Ok(nom)
    }

    /// `None` si le nom n'est pas de ceux que `ranger` fabrique.
    pub fn chemin(&self, nom: &str) -> Option<PathBuf> {
        let (r, f) = nom.split_once('/')?;
        let sur = Reseau::depuis_cle(r).is_some() && f.len() == 32 && f.bytes().all(|b| b.is_ascii_hexdigit());
        sur.then(|| self.dossier.join(r).join(f))
    }

    pub fn lire(&self, nom: &str) -> io::Result<Vec<u8>> {
        std::fs::read(self.chemin(nom).ok_or_else(|| io::Error::other("nom de média invalide"))?)
    }

    pub fn supprimer(&self, nom: &str) {
        if let Some(p) = self.chemin(nom) {
            let _ = std::fs::remove_file(p);
        }
    }

    /// Efface tous les médias d'un réseau (déconnexion).
    pub fn oublier(&self, r: Reseau) {
        let _ = std::fs::remove_dir_all(self.dossier.join(r.cle()));
    }

    pub fn dossier(&self) -> &Path {
        &self.dossier
    }
}

fn alea() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("générateur aléatoire du système");
    b.iter().map(|o| format!("{o:02x}")).collect()
}
