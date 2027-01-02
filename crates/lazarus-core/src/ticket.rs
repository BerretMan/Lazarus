//! Contact ticket, shown as a QR code or copied: where to drop a message, and the fingerprint of the expected key.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};

pub const PREFIX: &str = "lazarus1:";
pub const MAX_NAME: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub relay: String,
    pub mailbox: [u8; 16],
    /// Allows dropping in this mailbox.
    pub repository: [u8; 32],
    /// SHA-256 of the identity key: so the relay can't provide another one.
    pub fingerprint: [u8; 32],
    pub name: String,
}

/// Displayable name: without control characters or reversed direction, bounded.
pub fn clean_name(s: &str) -> String {
    let forbidden =
        |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}');
    let s: String = s.chars().filter(|c| !forbidden(*c)).collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_NAME).collect::<String>().trim().to_string()
}

/// HTTPS mandatory, except towards one's own machine (tests).
pub fn valid_relay(u: &str) -> Option<String> {
    let u = u.trim().trim_end_matches('/');
    let url = reqwest::Url::parse(u).ok()?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost"));
    let ok = (url.scheme() == "https" || (url.scheme() == "http" && local))
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && u.len() <= 200;
    ok.then(|| u.to_string())
}

impl Ticket {
    /// Identifier of the contact: that of their Lazarus conversation.
    pub fn contact(&self) -> String {
        self.fingerprint.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn write(&self) -> String {
        let name = clean_name(&self.name);
        let mut b = Vec::with_capacity(81 + name.len() + self.relay.len());
        b.extend(self.mailbox);
        b.extend(self.repository);
        b.extend(self.fingerprint);
        b.push(name.len() as u8); // 40 characters: 160 bytes at most
        b.extend(name.as_bytes());
        b.extend(self.relay.as_bytes());
        format!("{PREFIX}{}", B64.encode(b))
    }

    pub fn read(s: &str) -> Option<Self> {
        // A messaging app may cut the ticket into several lines.
        let s: String = s.split_whitespace().collect();
        if s.len() > 1000 {
            return None;
        }
        let b = B64.decode(s.strip_prefix(PREFIX)?).ok()?;
        let (mailbox, r) = b.split_first_chunk::<16>()?;
        let (repository, r) = r.split_first_chunk::<32>()?;
        let (fingerprint, r) = r.split_first_chunk::<32>()?;
        let (n, r) = r.split_first()?;
        let (name, relay) = r.split_at_checked(*n as usize)?;
        let name = clean_name(std::str::from_utf8(name).ok()?);
        let relay = valid_relay(std::str::from_utf8(relay).ok()?)?;
        (!name.is_empty()).then_some(Self { relay, mailbox: *mailbox, repository: *repository, fingerprint: *fingerprint, name })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> Ticket {
        Ticket { relay: "https://relais.example".into(), mailbox: [1; 16], repository: [2; 32], fingerprint: [3; 32], name: "Zoé".into() }
    }

    #[test]
    fn round_trip() {
        let s = t().write();
        assert_eq!(Ticket::read(&s), Some(t()));
        assert_eq!(Ticket::read(&format!(" {}\n{} ", &s[..50], &s[50..])), Some(t()));
    }

    #[test]
    fn tickets_refused() {
        let s = t().write();
        for n in 0..90 {
            assert!(Ticket::read(&s[..n]).is_none(), "truncated to {n}");
        }
        for r in ["http://relais.example", "https://a:b@relais.example", "https://relais.example/x", "ftp://localhost", "x"] {
            assert!(Ticket::read(&Ticket { relay: r.into(), ..t() }.write()).is_none(), "{r}");
        }
        assert!(valid_relay("http://127.0.0.1:8788/").is_some());
    }

    #[test]
    fn cleaned_name() {
        assert_eq!(clean_name("  A\u{202e}li\n ce "), "Ali ce");
        assert_eq!(clean_name(&"é".repeat(99)).chars().count(), MAX_NAME);
    }
}
