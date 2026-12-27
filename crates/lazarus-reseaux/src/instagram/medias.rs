//! Téléchargement d'images et de vidéos depuis les serveurs de médias : jamais le cookie, jamais un autre hôte, jamais trop gros.
use crate::web::NAVIGATEUR;
use lazarus_core::medias::MAX;
use reqwest::{Url, header, redirect};
use std::time::Duration;

const HOTES: [&str; 3] = ["cdninstagram.com", "fbcdn.net", "giphy.com"];

/// Règle de production. Les adresses viennent du réseau : sans elle, un message ferait appeler n'importe quel serveur.
pub fn permis(u: &Url) -> bool {
    let h = u.host_str().unwrap_or_default();
    let connu = HOTES.iter().any(|d| h.strip_suffix(d).is_some_and(|p| p.is_empty() || p.ends_with('.')));
    connu && u.scheme() == "https" && u.port().is_none() && u.username().is_empty() && u.password().is_none()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rate {
    /// Une adresse signée finit par expirer : en demander une neuve a un sens.
    Expiree,
    Autre,
}

#[derive(Clone)]
pub struct Telechargeur {
    /// Client à part, sans cookie ni en-tête d'Instagram.
    http: reqwest::Client,
    /// Toujours `permis`, sauf dans les tests, dont le faux site est local.
    permis: fn(&Url) -> bool,
    max: usize,
}

impl Telechargeur {
    pub fn new(permis: fn(&Url) -> bool) -> Result<Self, String> {
        let http = lazarus_core::net::client_builder()
            .user_agent(NAVIGATEUR)
            // Suivies à la main, et seulement pour les vidéos : elles pourraient mener à un hôte interdit.
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { http, permis, max: MAX })
    }

    /// Les erreurs ne disent rien de l'adresse, pour qu'elle ne finisse pas dans un journal.
    pub async fn lire(&self, adresse: &str) -> Result<Vec<u8>, Rate> {
        self.octets(adresse, 0).await.and_then(|b| if est_image(&b) { Ok(b) } else { Err(Rate::Autre) })
    }

    /// Vidéo ou message vocal. Les serveurs les renvoient vers un autre des leurs.
    pub async fn film(&self, adresse: &str) -> Result<Vec<u8>, Rate> {
        let convient = |b: &Vec<u8>| b.get(4..8) == Some(b"ftyp") || lazarus_vocal::extension(b).is_some();
        self.octets(adresse, 3).await.and_then(|b| if convient(&b) { Ok(b) } else { Err(Rate::Autre) })
    }

    async fn octets(&self, adresse: &str, redirections: u8) -> Result<Vec<u8>, Rate> {
        let mut u = Url::parse(adresse).ok().filter(self.permis).ok_or(Rate::Autre)?;
        let mut restantes = redirections;
        let mut r = loop {
            let r = self.http.get(u.clone()).send().await.map_err(|_| Rate::Autre)?;
            if !r.status().is_redirection() {
                break r;
            }
            restantes = restantes.checked_sub(1).ok_or(Rate::Autre)?;
            let ou = r.headers().get(header::LOCATION).and_then(|l| l.to_str().ok()).ok_or(Rate::Autre)?;
            u = u.join(ou).ok().filter(self.permis).ok_or(Rate::Autre)?;
        };
        match r.status().as_u16() {
            200 => {}
            403 | 404 | 410 => return Err(Rate::Expiree),
            _ => return Err(Rate::Autre),
        }
        if r.content_length().is_some_and(|n| n > self.max as u64) {
            return Err(Rate::Autre);
        }
        let mut b = vec![];
        while let Some(c) = r.chunk().await.map_err(|_| Rate::Autre)? {
            // La taille annoncée peut manquer ou mentir.
            if b.len() + c.len() > self.max {
                return Err(Rate::Autre);
            }
            b.extend_from_slice(&c);
        }
        Ok(b)
    }
}

/// JPEG, PNG, GIF ou WebP : rien d'autre n'atteint le disque.
pub fn est_image(b: &[u8]) -> bool {
    b.starts_with(b"\xff\xd8\xff")
        || b.starts_with(b"\x89PNG\r\n")
        || b.starts_with(b"GIF8")
        || b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP")
}

/// Nom du fichier image, stable, alors que les paramètres signés de l'adresse changent sans cesse.
pub fn identifiant(adresse: &str) -> Option<String> {
    let u = Url::parse(adresse).ok()?;
    u.path_segments()?.next_back().filter(|s| !s.is_empty()).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn hotes() {
        let ok = |a: &str| permis(&Url::parse(a).unwrap());
        for a in [
            "https://scontent-cdg4-1.cdninstagram.com/v/a.jpg?x=1",
            "https://instagram.fcdg1-1.fna.fbcdn.net/a",
            "https://media2.giphy.com/a.webp",
        ] {
            assert!(ok(a), "{a}");
        }
        for a in [
            "http://a.fbcdn.net/a",
            "https://fauxfbcdn.net/a",
            "https://fbcdn.net.pirate.com/a",
            "https://pirate.com/fbcdn.net",
            "https://fbcdn.net@pirate.com/",
            "https://moi@a.fbcdn.net/",
            "https://a.fbcdn.net:8443/a",
            "https://www.instagram.com/a",
            "https://127.0.0.1/a",
            "file:///etc/passwd",
        ] {
            assert!(!ok(a), "{a}");
        }
        assert_eq!(identifiant("https://a.fbcdn.net/v/1_2_n.jpg?oe=1"), identifiant("https://b.fbcdn.net/w/1_2_n.jpg?oe=2"));
    }

    /// Répond selon le chemin et garde les requêtes reçues.
    async fn serveur(vues: Arc<Mutex<Vec<String>>>) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = format!("http://{}", l.local_addr().unwrap());
        let ici = site.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut t = [0u8; 4096];
                let n = s.read(&mut t).await.unwrap();
                let req = String::from_utf8_lossy(&t[..n]).to_string();
                let gros = format!("GIF8{}", "x".repeat(2000));
                let rep = match req.split(' ').nth(1).unwrap() {
                    "/ok" => "HTTP/1.1 200 X\r\ncontent-length: 6\r\n\r\nGIF89a".into(),
                    "/film" => format!("HTTP/1.1 302 X\r\nlocation: {ici}/vrai\r\ncontent-length: 0\r\n\r\n"),
                    "/vrai" => "HTTP/1.1 200 X\r\ncontent-length: 8\r\n\r\n\0\0\0\x18ftyp".into(),
                    "/pirate" => "HTTP/1.1 302 X\r\nlocation: http://localhost/x\r\ncontent-length: 0\r\n\r\n".into(),
                    "/html" => "HTTP/1.1 200 X\r\ncontent-length: 6\r\n\r\n<html>".into(),
                    "/annonce" => format!("HTTP/1.1 200 X\r\ncontent-length: 2004\r\n\r\n{gros}"),
                    // Sans taille annoncée : seule la lecture peut s'en apercevoir.
                    "/muet" => format!("HTTP/1.1 200 X\r\nconnection: close\r\n\r\n{gros}"),
                    "/ailleurs" => format!("HTTP/1.1 302 X\r\nlocation: {ici}/ok\r\ncontent-length: 0\r\n\r\n"),
                    _ => "HTTP/1.1 403 X\r\ncontent-length: 0\r\n\r\n".into(),
                };
                vues.lock().unwrap().push(req);
                // Une réponse par connexion : sans l'annoncer, le client en réutiliserait parfois une déjà fermée.
                let rep = rep.replacen("\r\n", "\r\nconnection: close\r\n", 1);
                let _ = s.write_all(rep.as_bytes()).await;
            }
        });
        site
    }

    #[tokio::test]
    async fn telechargement_borne() {
        let vues = Arc::new(Mutex::new(vec![]));
        let site = serveur(vues.clone()).await;
        let t = Telechargeur { max: 1000, ..Telechargeur::new(|u| u.host_str() == Some("127.0.0.1")).unwrap() };
        assert_eq!(t.lire(&format!("{site}/ok")).await.unwrap(), b"GIF89a");
        assert_eq!(t.lire(&format!("{site}/vieux")).await, Err(Rate::Expiree));
        for p in ["html", "annonce", "muet", "ailleurs"] {
            assert_eq!(t.lire(&format!("{site}/{p}")).await, Err(Rate::Autre), "{p}");
        }
        let n = vues.lock().unwrap().len();
        assert_eq!(n, 6, "redirection suivie");
        assert!(t.film(&format!("{site}/film")).await.is_ok());
        for p in ["pirate", "ok"] {
            assert_eq!(t.film(&format!("{site}/{p}")).await, Err(Rate::Autre), "{p}");
        }
        let n = vues.lock().unwrap().len();
        // Avec la règle de production, le serveur local n'est même pas contacté.
        assert_eq!(Telechargeur::new(permis).unwrap().lire(&format!("{site}/ok")).await, Err(Rate::Autre));
        assert_eq!(vues.lock().unwrap().len(), n);
    }
}
