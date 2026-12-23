//! Fichier joint : chiffré avec une clé qui ne sert qu'à lui, puis découpé pour le relais.
//! La clé, l'empreinte et la vraie taille ne voyagent que dans le message chiffré par libsignal.
use crate::coffre::octets;
use crate::{hasard, hex};
use aes_gcm::aead::{AeadInOut, Buffer, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use lazarus_core::medias::MAX;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Taille d'un morceau avant base64 : 960 Kio ensuite, sous la limite d'une valeur D1 (2 Mo) et d'une requête du relais (1 Mio).
pub const MORCEAU: usize = 720 * 1024;
const SCEAU: usize = 16;
const PLANCHER: usize = 16 * 1024;

/// De quoi retrouver et ouvrir un fichier. Pas de `Debug` : la clé ne doit pas finir dans un journal.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    /// Nom du fichier sur le relais, tiré au hasard.
    pub id: String,
    cle: String,
    /// SHA-256 du fichier chiffré : AES-GCM seul n'empêche pas de fabriquer un fichier valable sous deux clés.
    sha: String,
    taille: usize,
}

/// Bourrage « Padmé » : au plus 12 % de plus, et des tailles assez rares pour que beaucoup de fichiers se ressemblent.
fn complete(n: usize) -> usize {
    let n = n.max(PLANCHER);
    let e = n.ilog2();
    let masque = (1usize << (e - (e.ilog2() + 1))) - 1;
    (n + masque) & !masque
}

/// Nombre aléatoire à usage unique nul : chaque clé ne chiffre qu'un seul fichier. `preparer` en tire une neuve,
/// et une reprise d'envoi vérifie `sha`, donc un contenu différent n'est jamais envoyé sous la même clé.
fn outil(cle: &[u8; 32]) -> (Aes256Gcm, Nonce<aes_gcm::aead::consts::U12>) {
    (Aes256Gcm::new(&Key::<Aes256Gcm>::from(*cle)), Nonce::from([0; 12]))
}

fn sceller(cle: &[u8; 32], clair: &[u8]) -> Option<Vec<u8>> {
    let n = complete(clair.len());
    let mut b = Vec::with_capacity(n + SCEAU);
    b.extend_from_slice(clair);
    b.resize(n, 0);
    let (c, zero) = outil(cle);
    c.encrypt_in_place(&zero, b"", &mut b as &mut dyn Buffer).ok()?;
    Some(b)
}

impl Piece {
    /// `None` : fichier vide ou trop gros.
    pub fn preparer(clair: &[u8]) -> Option<Self> {
        if clair.is_empty() || clair.len() > MAX {
            return None;
        }
        let cle = hasard::<32>();
        let b = sceller(&cle, clair)?;
        Some(Self { id: hex(&hasard::<16>()), cle: hex(&cle), sha: hex(&Sha256::digest(&b)), taille: clair.len() })
    }

    /// Rechiffre à l'identique, pour l'envoi ou sa reprise. `None` si le fichier n'est plus celui de `preparer`.
    pub fn chiffrer(&self, clair: &[u8]) -> Option<Vec<u8>> {
        let b = sceller(&octets(&self.cle)?, clair)?;
        (hex(&Sha256::digest(&b)) == self.sha).then_some(b)
    }

    /// `None` au moindre octet changé, manquant, ajouté ou déplacé.
    pub fn ouvrir(&self, mut b: Vec<u8>) -> Option<Vec<u8>> {
        if !self.valide() || b.len() != self.longueur() || hex(&Sha256::digest(&b)) != self.sha {
            return None;
        }
        let (c, zero) = outil(&octets(&self.cle)?);
        c.decrypt_in_place(&zero, b"", &mut b as &mut dyn Buffer).ok()?;
        b.truncate(self.taille);
        Some(b)
    }

    /// À vérifier avant tout usage : une pièce reçue a été écrite par quelqu'un d'autre.
    pub fn valide(&self) -> bool {
        let ok = octets::<16>(&self.id).is_some() && octets::<32>(&self.cle).is_some() && octets::<32>(&self.sha).is_some();
        // L'identifiant finit dans une adresse web : `octets` accepte un signe « + », pas ceci.
        ok && self.id.bytes().all(|b| b.is_ascii_hexdigit()) && (1..=MAX).contains(&self.taille)
    }

    pub fn taille(&self) -> usize {
        self.taille
    }

    fn longueur(&self) -> usize {
        complete(self.taille) + SCEAU
    }

    /// Taille attendue de chaque morceau, dans l'ordre.
    pub fn morceaux(&self) -> impl Iterator<Item = usize> + use<> {
        let n = self.longueur();
        (0..n).step_by(MORCEAU).map(move |d| MORCEAU.min(n - d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aller_retour_et_taille_cachee() {
        for n in [1, 5, PLANCHER, PLANCHER + 1, 1_000_000] {
            let clair = vec![7u8; n];
            let p = Piece::preparer(&clair).unwrap();
            let b = p.chiffrer(&clair).unwrap();
            assert_eq!(p.morceaux().sum::<usize>(), b.len());
            assert!(b.len() <= (n.max(PLANCHER) * 112).div_ceil(100) + SCEAU);
            assert!(p.ouvrir(b).unwrap() == clair);
        }
        assert_eq!(complete(1), complete(PLANCHER));
        assert_eq!(complete(1_000_001), complete(1_000_100));
        assert!(Piece::preparer(&[]).is_none() && Piece::preparer(&vec![0; MAX + 1]).is_none());
        // Le serveur accepte 36 morceaux au plus.
        assert!((complete(MAX) + SCEAU).div_ceil(MORCEAU) <= 36);
    }

    #[test]
    fn alteration_refusee() {
        let clair: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
        let p = Piece::preparer(&clair).unwrap();
        let b = p.chiffrer(&clair).unwrap();
        for i in [0, b.len() / 2, b.len() - 1] {
            let mut x = b.clone();
            x[i] ^= 1;
            assert!(p.ouvrir(x).is_none());
        }
        assert!(p.ouvrir(b[..b.len() - 1].to_vec()).is_none(), "tronqué");
        assert!(p.ouvrir([&b[..], b"x"].concat()).is_none(), "allongé");
        let echange = [&b[MORCEAU..2 * MORCEAU], &b[..MORCEAU], &b[2 * MORCEAU..]].concat();
        assert!(p.ouvrir(echange).is_none(), "réordonné");
        // Le sceau protège même si l'empreinte annoncée correspond.
        let mut x = b.clone();
        x[3] ^= 1;
        assert!(Piece { sha: hex(&Sha256::digest(&x)), ..p.clone() }.ouvrir(x).is_none());
        // Un autre contenu n'est jamais chiffré sous la même clé.
        assert!(p.chiffrer(&clair[1..]).is_none());
        assert!(!Piece { id: "../comptes".into(), ..p.clone() }.valide() && !Piece { taille: MAX + 1, ..p.clone() }.valide());
        assert!(!Piece { id: "+a".repeat(16), ..p }.valide());
    }
}
