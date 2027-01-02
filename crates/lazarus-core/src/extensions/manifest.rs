//! What an extension says of itself, checked: it is what the person reads before agreeing.
use serde::Deserialize;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Manifest {
    pub name: String,
    pub description: String,
    pub version: String,
    pub author: String,
    /// Reads and changes the text of messages.
    #[serde(default)]
    pub text: bool,
    #[serde(default)]
    pub network: Option<NetworkInfo>,
    #[serde(default)]
    pub themes: Vec<ThemeInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct NetworkInfo {
    pub name: String,
    pub color: u32,
    pub hosts: Vec<String>,
    pub asks_server: bool,
    pub can_edit: bool,
    pub can_delete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ThemeInfo {
    pub name: String,
    pub surface: u32,
    pub accent: u32,
}

impl Manifest {
    pub(super) fn of(i: &lazarus_extension::Info) -> Result<Self, String> {
        Self::read(&serde_json::to_string(i).map_err(|e| e.to_string())?)
    }

    pub(super) fn read(t: &str) -> Result<Self, String> {
        let mut m: Self = serde_json::from_str(t).map_err(|_| super::sandbox::NOT_ONE)?;
        for t in [&mut m.name, &mut m.version, &mut m.author] {
            *t = clean(t, 60);
        }
        m.description = clean(&m.description, 300);
        if identifier(&m.name).is_empty() {
            return Err(super::sandbox::NOT_ONE.into());
        }
        if let Some(n) = &mut m.network {
            n.name = clean(&n.name, 30);
            n.color &= 0xFF_FFFF;
            if let Some(h) = n.hosts.iter().find(|h| !host_is_valid(h)) {
                return Err(format!("This extension asks for a server that isn't valid: {}.", clean(h, 80)));
            }
            if n.name.is_empty() || (n.hosts.is_empty() && !n.asks_server) || n.hosts.len() > 20 {
                return Err("This extension adds a network without saying which servers it uses.".into());
            }
        }
        m.themes.truncate(20);
        m.themes.iter_mut().for_each(|t| t.name = clean(&t.name, 24));
        m.themes.retain(|t| !t.name.is_empty());
        Ok(m)
    }
}

/// `api.example.org` or `*.example.org`, never an IP address nor a whole top-level domain.
fn host_is_valid(h: &str) -> bool {
    let (wide, d) = h.strip_prefix("*.").map_or((false, h), |d| (true, d));
    let label =
        |l: &str| !l.is_empty() && !l.starts_with('-') && l.bytes().all(|o| o.is_ascii_lowercase() || o.is_ascii_digit() || o == b'-');
    let letters = d.rsplit('.').next().is_some_and(|l| l.bytes().any(|o| o.is_ascii_lowercase()));
    // `localhost`, `printer.local`: what is on the person's own network isn't a social network.
    let home = ["localhost", "local", "internal", "home", "lan", "arpa"].iter().any(|s| d.rsplit('.').next() == Some(s));
    h.len() < 250 && d.split('.').all(label) && d.split('.').count() >= 2 + usize::from(wide && d.len() < 6) && letters && !home
}

/// One line without control characters or writing-direction marks, which could mislead about what is being installed.
pub(super) fn clean(t: &str, max: usize) -> String {
    let hidden =
        |c: char| c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}');
    t.chars().filter(|c| !hidden(*c)).take(max).collect::<String>().trim().to_string()
}

/// The name identifies the extension, whatever its case and punctuation.
pub(super) fn identifier(name: &str) -> String {
    name.to_lowercase().chars().filter(|c| c.is_alphanumeric()).take(40).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        for h in ["matrix.org", "api.x-y.example", "*.example.org"] {
            assert!(host_is_valid(h), "{h}");
        }
        for h in [
            "",
            "*",
            "org",
            "*.org",
            "*.co.uk",
            "localhost",
            "a.local",
            "127.0.0.1",
            "1.1",
            "a.org/x",
            "a.org:80",
            "A.org",
            "é.fr",
            "a@b.org",
            "..",
            "a..b",
        ] {
            assert!(!host_is_valid(h), "{h}");
        }
        assert_eq!(clean("a\u{202E}b\tc ", 9), "abc");
    }
}
