//! Lazarus's encrypted messaging. The cryptography is libsignal's (PQXDH, Double Ratchet, SPQR, “sealed sender”); this
//! module only stores it in SQLite and connects it to the relay.
mod key_store;
pub mod piece;
mod relay;
pub mod vault;
pub use relay::PUBLIC_RELAY;
pub mod service;

pub(crate) fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter().fold(String::with_capacity(b.len() * 2), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

pub(crate) fn chance<const N: usize>() -> [u8; N] {
    let mut b = [0; N];
    // Without safe randomness, better to stop than to encrypt with a guessable key.
    getrandom::fill(&mut b).expect("system random generator");
    b
}
