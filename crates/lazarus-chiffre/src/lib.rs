//! Messagerie chiffrée de Lazarus. La cryptographie est celle de libsignal (PQXDH, Double Ratchet, SPQR,
//! « sealed sender ») ; ce module ne fait que la ranger dans SQLite et la relier au relais.
pub mod coffre;
mod magasin;
pub mod piece;
mod relais;
pub use relais::RELAIS_PUBLIC;
pub mod service;
pub mod ticket;

pub(crate) fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter().fold(String::with_capacity(b.len() * 2), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

pub(crate) fn hasard<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    // Sans hasard sûr, mieux vaut s'arrêter que chiffrer avec une clé devinable.
    getrandom::fill(&mut b).expect("générateur aléatoire du système");
    b
}
