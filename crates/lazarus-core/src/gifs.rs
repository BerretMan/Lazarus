//! Recherche de GIF chez KLIPY (Tenor a fermé son accès aux applications le 30 juin 2026).
//! Seuls partent les mots cherchés et la clé de l'application : ni identifiant d'utilisateur, ni conversation.
use crate::net::client_builder;
use reqwest::{Url, redirect};
use serde_json::Value;
use std::time::Duration;

const SITE: &str = "https://api.klipy.com";
/// Où créer une clé, gratuitement.
pub const PARTENAIRE: &str = "https://partner.klipy.com/";
const MAX_REPONSE: usize = 4 * 1024 * 1024;
/// Au-delà, on préfère la petite version : certains réseaux et forfaits supportent mal les gros fichiers.
const POIDS: u64 = 3 * 1024 * 1024;
pub const MAX_GIF: usize = 8 * 1024 * 1024;
pub const MAX_VIGNETTE: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gif {
    pub titre: String,
    /// Petite animation, pour la grille.
    pub vignette: String,
    pub largeur: u32,
    pub hauteur: u32,
    /// Vrai GIF, à envoyer.
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Erreur {
    /// Clé inconnue de KLIPY.
    Cle,
    Autre(String),
}

/// Clé fournie au lancement ou à la compilation.
pub fn cle_fournie() -> Option<String> {
    std::env::var("KLIPY_CLE").ok().or(option_env!("KLIPY_CLE").map(str::to_string)).and_then(|c| nettoyer(&c))
}

/// La clé fait partie de l'adresse demandée : rien d'autre que des lettres, des chiffres, `-` et `_`.
pub fn nettoyer(c: &str) -> Option<String> {
    let c = c.trim();
    ((8..=128).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).then(|| c.to_string())
}

#[derive(Clone)]
pub struct Klipy {
    http: reqwest::Client,
    site: String,
    cle: String,
    permis: fn(&Url) -> bool,
}

fn chez_klipy(u: &Url) -> bool {
    u.scheme() == "https" && u.host_str().is_some_and(|h| h == "klipy.com" || h.ends_with(".klipy.com"))
}

fn injoignable(_: reqwest::Error) -> Erreur {
    // L'erreur d'origine contient l'adresse, donc la clé : elle ne sort pas d'ici.
    Erreur::Autre("KLIPY est injoignable. Vérifiez la connexion.".into())
}

async fn lire(mut r: reqwest::Response, max: usize) -> Result<Vec<u8>, Erreur> {
    let mut o = vec![];
    while let Some(c) = r.chunk().await.map_err(injoignable)? {
        if o.len() + c.len() > max {
            return Err(Erreur::Autre("Ce GIF est trop lourd.".into()));
        }
        o.extend_from_slice(&c);
    }
    Ok(o)
}

impl Klipy {
    pub fn new(cle: &str) -> Result<Self, String> {
        let http = client_builder()
            .user_agent("Lazarus")
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| "Client HTTP indisponible.")?;
        Ok(Self { http, site: SITE.into(), cle: cle.into(), permis: chez_klipy })
    }

    /// Autre serveur que KLIPY : tests et essais de l'interface.
    pub fn essai(cle: &str, site: &str) -> Result<Self, String> {
        Ok(Self { site: site.into(), permis: |u| u.host_str() == Some("127.0.0.1"), ..Self::new(cle)? })
    }

    /// Une page de résultats, et s'il y en a d'autres. `q` vide : les plus populaires du moment.
    pub async fn chercher(&self, q: &str, page: u32) -> Result<(Vec<Gif>, bool), Erreur> {
        let q = q.trim();
        let quoi = if q.is_empty() { "trending" } else { "search" };
        let p = page.to_string();
        let mut l = vec![
            ("page", p.as_str()),
            ("per_page", "24"),
            ("locale", "fr_FR"),
            ("content_filter", "medium"),
            ("format_filter", "gif,webp"),
        ];
        if !q.is_empty() {
            l.push(("q", q));
        }
        let u = Url::parse_with_params(&format!("{}/api/v1/{}/gifs/{quoi}", self.site, self.cle), l)
            .map_err(|_| Erreur::Autre("Recherche impossible.".into()))?;
        let r = self.http.get(u).send().await.map_err(injoignable)?;
        match r.status().as_u16() {
            200 => {}
            401 | 403 | 404 => return Err(Erreur::Cle),
            429 => return Err(Erreur::Autre("Trop de recherches pour cette clé. Réessayez dans une heure.".into())),
            s => return Err(Erreur::Autre(format!("KLIPY a répondu {s}. Réessayez plus tard."))),
        }
        let o = lire(r, MAX_REPONSE).await?;
        let v: Value = serde_json::from_slice(&o).map_err(|_| Erreur::Autre("Réponse de KLIPY illisible.".into()))?;
        let d = &v["data"];
        let l = d["data"].as_array().into_iter().flatten().filter_map(|g| self.gif(g)).collect();
        Ok((l, d["has_next"].as_bool().unwrap_or(false)))
    }

    fn gif(&self, g: &Value) -> Option<Gif> {
        let f = &g["file"];
        let url = |x: &Value| x["url"].as_str().filter(|u| Url::parse(u).is_ok_and(|u| (self.permis)(&u))).map(str::to_string);
        let moyen = Some(&f["md"]["gif"]).filter(|x| x["size"].as_u64().is_some_and(|s| s <= POIDS));
        let envoi = moyen.and_then(url).or_else(|| ["sm", "xs"].iter().find_map(|t| url(&f[t]["gif"])))?;
        let v = [&f["sm"]["webp"], &f["sm"]["gif"], &f["xs"]["webp"], &f["xs"]["gif"]].into_iter().find(|x| url(x).is_some())?;
        let cote = |n: &str| v[n].as_u64().filter(|c| (1..=4096).contains(c)).map(|c| c as u32);
        let titre: String = g["title"].as_str().unwrap_or_default().chars().filter(|c| !c.is_control()).take(120).collect();
        Some(Gif { titre, vignette: url(v)?, largeur: cote("width")?, hauteur: cote("height")?, url: envoi })
    }

    pub async fn charger(&self, url: &str, max: usize) -> Result<Vec<u8>, Erreur> {
        let perdu = || Erreur::Autre("Ce GIF n'est plus disponible.".into());
        let u = Url::parse(url).ok().filter(|u| (self.permis)(u)).ok_or_else(perdu)?;
        let r = self.http.get(u).send().await.map_err(injoignable)?;
        if !r.status().is_success() {
            return Err(perdu());
        }
        lire(r, max).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn cles_et_adresses() {
        assert_eq!(nettoyer(" abcDEF12_-34 \n").as_deref(), Some("abcDEF12_-34"));
        for c in ["", "court", "avec/barre00", "avec espace00", "é0000000000", "x?y=000000"] {
            assert_eq!(nettoyer(c), None, "{c}");
        }
        for (u, ok) in [
            ("https://static.klipy.com/a.gif", true),
            ("http://static.klipy.com/a.gif", false),
            ("https://klipy.com.pirate.fr/a.gif", false),
            ("https://pasklipy.com/a.gif", false),
            ("https://127.0.0.1/a.gif", false),
        ] {
            assert_eq!(chez_klipy(&Url::parse(u).unwrap()), ok, "{u}");
        }
    }

    #[tokio::test]
    async fn recherche() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = format!("http://{}", l.local_addr().unwrap());
        let s2 = site.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut t = [0u8; 4096];
                let n = s.read(&mut t).await.unwrap();
                let req = String::from_utf8_lossy(&t[..n]).to_string();
                let chemin = req.split(' ').nth(1).unwrap();
                let f = |u: &str, s: u64| serde_json::json!({"url": u, "width": 220, "height": 110, "size": s});
                let (code, corps) = if chemin.starts_with("/api/v1/bonne-cle/gifs/search?") && chemin.contains("q=chat+%26+chien") {
                    let i = |t: &str, md: u64, h: &str| {
                        serde_json::json!({"title": t, "file": {"md": {"gif": f(&format!("{h}/md.gif"), md)},
                            "sm": {"gif": f(&format!("{h}/sm.gif"), 9), "webp": f(&format!("{h}/sm.webp"), 9)}}})
                    };
                    let d =
                        [i("léger", 1000, &s2), i("lourd", 9_000_000, &s2), i("ailleurs", 1, "https://pirate.fr"), serde_json::json!({})];
                    (200, serde_json::json!({"result": true, "data": {"data": d, "has_next": true}}).to_string())
                } else if chemin.starts_with("/api/v1/bonne-cle/gifs/trending?") {
                    (200, r#"{"data":{"data":[],"has_next":false}}"#.into())
                } else if chemin.starts_with("/api/v1/limite00/") {
                    (429, String::new())
                } else if chemin == "/md.gif" {
                    (200, "GIF89a".into())
                } else {
                    (404, String::new())
                };
                let r = format!("HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{corps}", corps.len());
                let _ = s.write_all(r.as_bytes()).await;
            }
        });
        let k = Klipy::essai("bonne-cle", &site).unwrap();
        let (l, suite) = k.chercher(" chat & chien ", 1).await.unwrap();
        assert!(suite);
        let vus: Vec<_> = l.iter().map(|g| (g.titre.as_str(), g.url.rsplit('/').next().unwrap(), g.largeur)).collect();
        assert_eq!(vus, [("léger", "md.gif", 220), ("lourd", "sm.gif", 220)]);
        assert!(l[0].vignette.ends_with("/sm.webp"));
        assert_eq!(k.chercher("", 1).await.unwrap(), (vec![], false));
        assert_eq!(k.charger(&l[0].url, 6).await.unwrap(), b"GIF89a");
        assert!(k.charger(&l[0].url, 5).await.is_err());
        assert!(k.charger("https://pirate.fr/x.gif", 99).await.is_err());
        assert_eq!(Klipy::essai("mauvaise", &site).unwrap().chercher("", 1).await, Err(Erreur::Cle));
        assert!(matches!(Klipy::essai("limite00", &site).unwrap().chercher("", 1).await, Err(Erreur::Autre(_))));
        // Serveur éteint : le message ne doit pas contenir la clé.
        let e = Klipy::essai("secrete00", "http://127.0.0.1:1").unwrap().chercher("", 1).await;
        assert!(matches!(&e, Err(Erreur::Autre(t)) if !t.contains("secrete00")), "{e:?}");
    }
}
