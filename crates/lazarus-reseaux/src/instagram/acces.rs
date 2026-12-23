//! Cookies du compte : lecture de ce que l'utilisateur colle, forme gardée sur le disque.
use super::{NAVIGATEUR, compte, hasard};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Les seuls cookies utiles ; les autres (préférences, mesure d'audience) restent dans le navigateur.
const UTILES: [&str; 6] = ["sessionid", "csrftoken", "mid", "ig_did", "datr", "ds_user_id"];

/// Contient de quoi entrer dans le compte : ni `Debug`, ni journal.
#[derive(Clone, Serialize, Deserialize)]
pub struct Acces {
    cookies: BTreeMap<String, String>,
    /// Navigateur d'où vient la session : Instagram se méfie d'une session qui en change.
    pub agent: String,
}

/// Les premières versions ne gardaient que `sessionid`.
#[derive(Deserialize)]
#[serde(untagged)]
enum Garde {
    Complet(Acces),
    Seul(String),
}

impl Acces {
    pub fn new(l: impl IntoIterator<Item = (String, String)>, agent: Option<String>) -> Option<Self> {
        let sur = |c: char| c.is_ascii_graphic() && !";,\"\\".contains(c);
        let mut cookies: BTreeMap<String, String> = l
            .into_iter()
            .map(|(n, v)| (n.trim().to_string(), v.trim().trim_matches('"').to_string()))
            .filter(|(n, v)| UTILES.contains(&n.as_str()) && !v.is_empty() && v.len() < 500 && v.chars().all(sur))
            .collect();
        // La valeur commence par l'identifiant du compte : « 123456%3A… ».
        let session = cookies.get("sessionid").filter(|s| s.len() >= 20)?;
        let id = Some(compte(session)).filter(|c| !c.is_empty())?;
        cookies.insert("ds_user_id".into(), id);
        cookies.entry("csrftoken".into()).or_insert_with(|| hasard::<16>().iter().map(|b| format!("{b:02x}")).collect());
        Some(Self { cookies, agent: agent.unwrap_or_else(|| NAVIGATEUR.into()) })
    }

    /// Accepte la valeur seule de `sessionid`, une ligne de cookies (« a=b; c=d »), ou le tableau copié du navigateur.
    pub fn lire(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.get(..7).filter(|p| p.eq_ignore_ascii_case("cookie:")).map_or(s, |_| &s[7..]);
        let paires = s.split([';', '\n', '\r']).filter_map(|p| {
            let (n, v) = p.trim().split_once(['=', '\t'])?;
            Some((n.to_string(), v.split('\t').next()?.to_string()))
        });
        Self::new(paires, None).or_else(|| Self::new([("sessionid".to_string(), s.to_string())], None))
    }

    pub fn relire(octets: &[u8]) -> Option<Self> {
        match serde_json::from_slice(octets).ok()? {
            Garde::Complet(a) => Self::new(a.cookies, Some(a.agent)),
            Garde::Seul(s) => Self::lire(&s),
        }
    }

    pub fn jeton(&self) -> &str {
        &self.cookies["csrftoken"]
    }

    pub fn compte(&self) -> &str {
        &self.cookies["ds_user_id"]
    }

    pub fn entete(&self) -> String {
        self.cookies.iter().map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOKIE: &str = "1000%3AAbCdEfGhIjKlMn%3A12%3AAYxyz";

    #[test]
    fn formes_acceptees() {
        let decode = COOKIE.replace("%3A", ":");
        for (s, attendu) in [
            (COOKIE.to_string(), COOKIE),
            (format!("  \"{COOKIE}\"\n"), COOKIE),
            (format!("sessionid={COOKIE}"), COOKIE),
            (format!("Cookie: mid=abc; sessionid={COOKIE}; rur=\"x\\054\""), COOKIE),
            (format!("mid\tabc\t.instagram.com\t/\nsessionid\t{COOKIE}\t.instagram.com\t/"), COOKIE),
            (decode.clone(), decode.as_str()),
        ] {
            let a = Acces::lire(&s).unwrap_or_else(|| panic!("{s}"));
            assert!(a.cookies["sessionid"] == attendu && a.cookies["ds_user_id"] == "1000" && a.jeton().len() == 32, "{s}");
            assert_eq!(a.cookies.get("mid").map(String::as_str), s.contains("mid").then_some("abc"));
            assert!(!a.entete().contains("rur"));
        }
        for x in ["", "bonjour", "motdepasse-assez-long-ici", "1000%3Aabc\r\nX: injecté-dans-l-en-tête", "12345678901234567890123", "é"]
        {
            assert!(Acces::lire(x).is_none(), "{x}");
        }
    }

    #[test]
    fn garde_et_relu() {
        let a = Acces::lire(&format!("sessionid={COOKIE}; csrftoken=jeton")).unwrap();
        let b = Acces::relire(&serde_json::to_vec(&a).unwrap()).unwrap();
        assert!(b.entete() == a.entete() && b.jeton() == "jeton");
        // Fichier des premières versions.
        assert!(Acces::relire(format!("\"{COOKIE}\"").as_bytes()).unwrap().entete().contains(COOKIE));
    }
}
