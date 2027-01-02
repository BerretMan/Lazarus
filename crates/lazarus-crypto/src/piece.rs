//! Attached file: encrypted with a key used only for it, then cut up for the relay. The key, the fingerprint and the
//! real size only travel in the message encrypted by libsignal.
use crate::vault::bytes;
use crate::{chance, hex};
use aes_gcm::aead::{AeadInOut, Buffer, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use lazarus_core::medias::MAX;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Size of a chunk before base64: 960 KiB afterwards, under the limit of a D1 value (2 MB) and of a relay request (1
/// MiB).
pub const CHUNK: usize = 720 * 1024;
const SEAL_COLOR: usize = 16;
const FLOOR_LEVEL: usize = 16 * 1024;

/// What it takes to find and open a file. No `Debug`: the key must not end up in a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    /// Name of the file on the relay, drawn at random.
    pub id: String,
    #[serde(rename = "cle")]
    key: String,
    /// SHA-256 of the encrypted file: AES-GCM alone doesn't prevent making a file that is valid under two keys.
    sha: String,
    #[serde(rename = "taille")]
    size: usize,
}

/// “Padmé” padding: at most 12% more, and sizes rare enough for many files to look alike.
fn complete(n: usize) -> usize {
    let n = n.max(FLOOR_LEVEL);
    let e = n.ilog2();
    let hidden_one = (1usize << (e - (e.ilog2() + 1))) - 1;
    (n + hidden_one) & !hidden_one
}

/// All-zero nonce: each key only encrypts a single file. `prepare` draws a new one, and resuming a sending checks
/// `sha`, so a different content is never sent under the same key.
fn tool(key: &[u8; 32]) -> (Aes256Gcm, Nonce<aes_gcm::aead::consts::U12>) {
    (Aes256Gcm::new(&Key::<Aes256Gcm>::from(*key)), Nonce::from([0; 12]))
}

fn seal(key: &[u8; 32], plain: &[u8]) -> Option<Vec<u8>> {
    let n = complete(plain.len());
    let mut b = Vec::with_capacity(n + SEAL_COLOR);
    b.extend_from_slice(plain);
    b.resize(n, 0);
    let (c, zero) = tool(key);
    c.encrypt_in_place(&zero, b"", &mut b as &mut dyn Buffer).ok()?;
    Some(b)
}

impl Piece {
    /// `None`: file empty or too big.
    pub fn prepare(plain: &[u8]) -> Option<Self> {
        if plain.is_empty() || plain.len() > MAX {
            return None;
        }
        let key = chance::<32>();
        let b = seal(&key, plain)?;
        Some(Self { id: hex(&chance::<16>()), key: hex(&key), sha: hex(&Sha256::digest(&b)), size: plain.len() })
    }

    /// Encrypts again identically, for the sending or its resumption. `None` if the file is no longer the one given to
    /// `prepare`.
    pub fn encrypt(&self, plain: &[u8]) -> Option<Vec<u8>> {
        let b = seal(&bytes(&self.key)?, plain)?;
        (hex(&Sha256::digest(&b)) == self.sha).then_some(b)
    }

    /// `None` at the slightest byte changed, missing, added or moved.
    pub fn open(&self, mut b: Vec<u8>) -> Option<Vec<u8>> {
        if !self.valid() || b.len() != self.length() || hex(&Sha256::digest(&b)) != self.sha {
            return None;
        }
        let (c, zero) = tool(&bytes(&self.key)?);
        c.decrypt_in_place(&zero, b"", &mut b as &mut dyn Buffer).ok()?;
        b.truncate(self.size);
        Some(b)
    }

    /// To be checked before any use: a piece received was written by someone else.
    pub fn valid(&self) -> bool {
        let ok = bytes::<16>(&self.id).is_some() && bytes::<32>(&self.key).is_some() && bytes::<32>(&self.sha).is_some();
        // The identifier ends up in a web address: `bytes` accepts a “+” sign, this doesn't.
        ok && self.id.bytes().all(|b| b.is_ascii_hexdigit()) && (1..=MAX).contains(&self.size)
    }

    pub fn size(&self) -> usize {
        self.size
    }

    fn length(&self) -> usize {
        complete(self.size) + SEAL_COLOR
    }

    /// Expected size of each chunk, in order.
    pub fn chunks(&self) -> impl Iterator<Item = usize> + use<> {
        let n = self.length();
        (0..n).step_by(CHUNK).map(move |d| CHUNK.min(n - d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_hidden_size() {
        for n in [1, 5, FLOOR_LEVEL, FLOOR_LEVEL + 1, 1_000_000] {
            let plain = vec![7u8; n];
            let p = Piece::prepare(&plain).unwrap();
            let b = p.encrypt(&plain).unwrap();
            assert_eq!(p.chunks().sum::<usize>(), b.len());
            assert!(b.len() <= (n.max(FLOOR_LEVEL) * 112).div_ceil(100) + SEAL_COLOR);
            assert!(p.open(b).unwrap() == plain);
        }
        assert_eq!(complete(1), complete(FLOOR_LEVEL));
        assert_eq!(complete(1_000_001), complete(1_000_100));
        assert!(Piece::prepare(&[]).is_none() && Piece::prepare(&vec![0; MAX + 1]).is_none());
        // The server accepts 36 chunks at most.
        assert!((complete(MAX) + SEAL_COLOR).div_ceil(CHUNK) <= 36);
    }

    #[test]
    fn tampering_refused() {
        let plain: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
        let p = Piece::prepare(&plain).unwrap();
        let b = p.encrypt(&plain).unwrap();
        for i in [0, b.len() / 2, b.len() - 1] {
            let mut x = b.clone();
            x[i] ^= 1;
            assert!(p.open(x).is_none());
        }
        assert!(p.open(b[..b.len() - 1].to_vec()).is_none(), "truncated");
        assert!(p.open([&b[..], b"x"].concat()).is_none(), "lengthened");
        let exchange = [&b[CHUNK..2 * CHUNK], &b[..CHUNK], &b[2 * CHUNK..]].concat();
        assert!(p.open(exchange).is_none(), "reordered");
        // The seal protects even if the announced fingerprint matches.
        let mut x = b.clone();
        x[3] ^= 1;
        assert!(Piece { sha: hex(&Sha256::digest(&x)), ..p.clone() }.open(x).is_none());
        // Another content is never encrypted under the same key.
        assert!(p.encrypt(&plain[1..]).is_none());
        assert!(!Piece { id: "../comptes".into(), ..p.clone() }.valid() && !Piece { size: MAX + 1, ..p.clone() }.valid());
        assert!(!Piece { id: "+a".repeat(16), ..p }.valid());
    }
}
