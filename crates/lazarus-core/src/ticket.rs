//! Ticket de contact, montré en QR ou copié : où déposer un message, et l'empreinte de la clé attendue.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};

pub const PREFIXE: &str = "lazarus1:";
pub const MAX_NOM: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub relais: String,
    pub boite: [u8; 16],
    /// Autorise à déposer dans cette boîte.
    pub depot: [u8; 32],
    /// SHA-256 de la clé d'identité : le relais ne peut donc pas en fournir une autre.
    pub empreinte: [u8; 32],
    pub nom: String,
}

/// Nom affichable : sans caractère de contrôle ni d'inversion de sens, borné.
pub fn nettoyer_nom(s: &str) -> String {
    let interdit =
        |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}');
    let s: String = s.chars().filter(|c| !interdit(*c)).collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_NOM).collect::<String>().trim().to_string()
}

/// HTTPS obligatoire, sauf vers sa propre machine (essais).
pub fn relais_valide(u: &str) -> Option<String> {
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
    /// Identifiant du contact : celui de sa conversation Lazarus.
    pub fn contact(&self) -> String {
        self.empreinte.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn ecrire(&self) -> String {
        let nom = nettoyer_nom(&self.nom);
        let mut b = Vec::with_capacity(81 + nom.len() + self.relais.len());
        b.extend(self.boite);
        b.extend(self.depot);
        b.extend(self.empreinte);
        b.push(nom.len() as u8); // 40 caractères : 160 octets au plus
        b.extend(nom.as_bytes());
        b.extend(self.relais.as_bytes());
        format!("{PREFIXE}{}", B64.encode(b))
    }

    pub fn lire(s: &str) -> Option<Self> {
        // Une messagerie peut couper le ticket en plusieurs lignes.
        let s: String = s.split_whitespace().collect();
        if s.len() > 1000 {
            return None;
        }
        let b = B64.decode(s.strip_prefix(PREFIXE)?).ok()?;
        let (boite, r) = b.split_first_chunk::<16>()?;
        let (depot, r) = r.split_first_chunk::<32>()?;
        let (empreinte, r) = r.split_first_chunk::<32>()?;
        let (n, r) = r.split_first()?;
        let (nom, relais) = r.split_at_checked(*n as usize)?;
        let nom = nettoyer_nom(std::str::from_utf8(nom).ok()?);
        let relais = relais_valide(std::str::from_utf8(relais).ok()?)?;
        (!nom.is_empty()).then_some(Self { relais, boite: *boite, depot: *depot, empreinte: *empreinte, nom })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> Ticket {
        Ticket { relais: "https://relais.example".into(), boite: [1; 16], depot: [2; 32], empreinte: [3; 32], nom: "Zoé".into() }
    }

    #[test]
    fn aller_retour() {
        let s = t().ecrire();
        assert_eq!(Ticket::lire(&s), Some(t()));
        assert_eq!(Ticket::lire(&format!(" {}\n{} ", &s[..50], &s[50..])), Some(t()));
    }

    #[test]
    fn tickets_refuses() {
        let s = t().ecrire();
        for n in 0..90 {
            assert!(Ticket::lire(&s[..n]).is_none(), "tronqué à {n}");
        }
        for r in ["http://relais.example", "https://a:b@relais.example", "https://relais.example/x", "ftp://localhost", "x"] {
            assert!(Ticket::lire(&Ticket { relais: r.into(), ..t() }.ecrire()).is_none(), "{r}");
        }
        assert!(relais_valide("http://127.0.0.1:8788/").is_some());
    }

    #[test]
    fn nom_nettoye() {
        assert_eq!(nettoyer_nom("  A\u{202e}li\n ce "), "Ali ce");
        assert_eq!(nettoyer_nom(&"é".repeat(99)).chars().count(), MAX_NOM);
    }
}
