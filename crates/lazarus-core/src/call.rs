//! Calls between Lazarus contacts: what travels in encrypted messages to open or close a call. The voice itself goes
//! through a direct connection (`lazarus-call`).
use serde::{Deserialize, Serialize};

/// A call left unanswered stops by itself (milliseconds). An older offer doesn't ring.
pub const RINGTONE: i64 = 45_000;
/// Prefix of call lines in a conversation: they only exist on my devices.
pub const LINE: &str = "appel:";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signal {
    /// Number of the call, drawn at random by the caller.
    pub id: String,
    /// Present: it rings. Absent: this call is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(rename = "offre")]
    pub offer: Option<Offer>,
    /// Over because the person is already on a call.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[serde(rename = "occupe")]
    pub busy: bool,
}

/// What it takes to reach the caller, only once: the key and the secret are only used for this call.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// Public key and addresses of the connection (iroh's `EndpointAddr`, in JSON).
    #[serde(rename = "adresse")]
    pub address: String,
    pub secret: String,
}

impl Signal {
    pub fn end(id: &str) -> Self {
        Self { id: id.into(), offer: None, busy: false }
    }

    /// An oversized number or address comes from a faulty peer.
    pub fn valid(&self) -> bool {
        let hexa = |s: &str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
        hexa(&self.id) && self.offer.as_ref().is_none_or(|o| hexa(&o.secret) && (1..=8192).contains(&o.address.len()))
    }
}

/// No `derive(Debug)`: the address and the secret don't go in a log.
impl std::fmt::Debug for Signal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.offer.is_some() { "Signal(offer)" } else { "Signal(end)" })
    }
}

/// What the connector says about calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// `age`: milliseconds since it was sent, by the other side's clock.
    Got { conv: String, signal: Signal, age: i64 },
    /// The offer of this call couldn't leave. The reason is given separately (`HubEvent::Notice`).
    NotGone { id: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals() {
        let h = "0123456789abcdef0123456789abcdef".to_string();
        let mut s = Signal { id: h.clone(), offer: Some(Offer { address: "{}".into(), secret: h.clone() }), busy: false };
        assert!(s.valid());
        assert!(!format!("{s:?}").contains(&h));
        assert!(Signal::end(&h).valid());
        assert!(!Signal::end("../../x").valid());
        s.offer.as_mut().unwrap().address = "a".repeat(9000);
        assert!(!s.valid());
        // A field added later must not cause the end of a call to be lost.
        let f: Signal = serde_json::from_str(&format!(r#"{{"id":"{h}","video":true}}"#)).unwrap();
        assert_eq!(f, Signal::end(&h));
    }
}
