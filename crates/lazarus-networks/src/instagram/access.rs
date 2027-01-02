//! Cookies of the account: reading of what the user pastes, form kept on the disk.
use super::{BROWSER, account, chance};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The only useful cookies; the others (preferences, audience measurement) stay in the browser.
const USEFUL: [&str; 6] = ["sessionid", "csrftoken", "mid", "ig_did", "datr", "ds_user_id"];

/// Contains what it takes to get into the account: neither `Debug` nor log.
#[derive(Clone, Serialize, Deserialize)]
pub struct Access {
    cookies: BTreeMap<String, String>,
    /// Browser the session comes from: Instagram is wary of a session that changes browsers.
    pub agent: String,
}

/// The first versions only kept `sessionid`.
#[derive(Deserialize)]
#[serde(untagged)]
enum Guard {
    #[serde(rename = "Complet")]
    Full(Access),
    #[serde(rename = "Seul")]
    Alone(String),
}

impl Access {
    pub fn new(l: impl IntoIterator<Item = (String, String)>, agent: Option<String>) -> Option<Self> {
        let safe = |c: char| c.is_ascii_graphic() && !";,\"\\".contains(c);
        let mut cookies: BTreeMap<String, String> = l
            .into_iter()
            .map(|(n, v)| (n.trim().to_string(), v.trim().trim_matches('"').to_string()))
            .filter(|(n, v)| USEFUL.contains(&n.as_str()) && !v.is_empty() && v.len() < 500 && v.chars().all(safe))
            .collect();
        // The value starts with the account's identifier: “123456%3A…”.
        let session = cookies.get("sessionid").filter(|s| s.len() >= 20)?;
        let id = Some(account(session)).filter(|c| !c.is_empty())?;
        cookies.insert("ds_user_id".into(), id);
        cookies.entry("csrftoken".into()).or_insert_with(|| chance::<16>().iter().map(|b| format!("{b:02x}")).collect());
        Some(Self { cookies, agent: agent.unwrap_or_else(|| BROWSER.into()) })
    }

    /// Accepts the value of `sessionid` alone, a line of cookies (“a=b; c=d”), or the table copied from the browser.
    pub fn read(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.get(..7).filter(|p| p.eq_ignore_ascii_case("cookie:")).map_or(s, |_| &s[7..]);
        let pairs_list = s.split([';', '\n', '\r']).filter_map(|p| {
            let (n, v) = p.trim().split_once(['=', '\t'])?;
            Some((n.to_string(), v.split('\t').next()?.to_string()))
        });
        Self::new(pairs_list, None).or_else(|| Self::new([("sessionid".to_string(), s.to_string())], None))
    }

    pub fn read_again(bytes: &[u8]) -> Option<Self> {
        match serde_json::from_slice(bytes).ok()? {
            Guard::Full(a) => Self::new(a.cookies, Some(a.agent)),
            Guard::Alone(s) => Self::read(&s),
        }
    }

    pub fn token(&self) -> &str {
        &self.cookies["csrftoken"]
    }

    pub fn account(&self) -> &str {
        &self.cookies["ds_user_id"]
    }

    pub fn header(&self) -> String {
        self.cookies.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOKIE: &str = "1000%3AAbCdEfGhIjKlMn%3A12%3AAYxyz";

    #[test]
    fn accepted_shapes() {
        let decode = COOKIE.replace("%3A", ":");
        for (s, expected) in [
            (COOKIE.to_string(), COOKIE),
            (format!("  \"{COOKIE}\"\n"), COOKIE),
            (format!("sessionid={COOKIE}"), COOKIE),
            (format!("Cookie: mid=abc; sessionid={COOKIE}; rur=\"x\\054\""), COOKIE),
            (format!("mid\tabc\t.instagram.com\t/\nsessionid\t{COOKIE}\t.instagram.com\t/"), COOKIE),
            (decode.clone(), decode.as_str()),
        ] {
            let a = Access::read(&s).unwrap_or_else(|| panic!("{s}"));
            assert!(a.cookies["sessionid"] == expected && a.cookies["ds_user_id"] == "1000" && a.token().len() == 32, "{s}");
            assert_eq!(a.cookies.get("mid").map(String::as_str), s.contains("mid").then_some("abc"));
            assert!(!a.header().contains("rur"));
        }
        for x in ["", "bonjour", "motdepasse-assez-long-ici", "1000%3Aabc\r\nX: injecté-dans-l-en-tête", "12345678901234567890123", "é"]
        {
            assert!(Access::read(x).is_none(), "{x}");
        }
    }

    #[test]
    fn kept_and_read_back() {
        let a = Access::read(&format!("sessionid={COOKIE}; csrftoken=jeton")).unwrap();
        let b = Access::read_again(&serde_json::to_vec(&a).unwrap()).unwrap();
        assert!(b.header() == a.header() && b.token() == "jeton");
        // File of the first versions.
        assert!(Access::read_again(format!("\"{COOKIE}\"").as_bytes()).unwrap().header().contains(COOKIE));
    }
}
