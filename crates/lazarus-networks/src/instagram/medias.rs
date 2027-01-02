//! Download of images and videos from the media servers: never the cookie, never another host, never too big.
use crate::web::BROWSER;
use lazarus_core::medias::MAX;
use reqwest::{Url, header, redirect};
use std::time::Duration;

const HOSTS: [&str; 3] = ["cdninstagram.com", "fbcdn.net", "giphy.com"];

/// Production rule. Addresses come from the network: without it, a message could cause any server to be called.
pub fn allowed(u: &Url) -> bool {
    let h = u.host_str().unwrap_or_default();
    let known = HOSTS.iter().any(|d| h.strip_suffix(d).is_some_and(|p| p.is_empty() || p.ends_with('.')));
    known && u.scheme() == "https" && u.port().is_none() && u.username().is_empty() && u.password().is_none()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rate {
    /// A signed address ends up expiring: asking for a new one makes sense.
    Expired,
    Other,
}

#[derive(Clone)]
pub struct Downloader {
    /// Separate client, without cookies nor Instagram headers.
    http: reqwest::Client,
    /// Always `allowed`, except in tests, whose fake site is local.
    allowed: fn(&Url) -> bool,
    max: usize,
}

impl Downloader {
    pub fn new(allowed: fn(&Url) -> bool) -> Result<Self, String> {
        let http = lazarus_core::net::client_builder()
            .user_agent(BROWSER)
            // Followed by hand, and only for videos: they could lead to a forbidden host.
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { http, allowed, max: MAX })
    }

    /// Errors say nothing about the address, so that it doesn't end up in a log.
    pub async fn read(&self, address: &str) -> Result<Vec<u8>, Rate> {
        self.bytes(address, 0).await.and_then(|b| if is_image(&b) { Ok(b) } else { Err(Rate::Other) })
    }

    /// Video or voice message. The servers redirect them to another of theirs.
    pub async fn film(&self, address: &str) -> Result<Vec<u8>, Rate> {
        let fits = |b: &Vec<u8>| b.get(4..8) == Some(b"ftyp") || lazarus_voice::extension(b).is_some();
        self.bytes(address, 3).await.and_then(|b| if fits(&b) { Ok(b) } else { Err(Rate::Other) })
    }

    async fn bytes(&self, address: &str, redirects: u8) -> Result<Vec<u8>, Rate> {
        let mut u = Url::parse(address).ok().filter(self.allowed).ok_or(Rate::Other)?;
        let mut left_over = redirects;
        let mut r = loop {
            let r = self.http.get(u.clone()).send().await.map_err(|_| Rate::Other)?;
            if !r.status().is_redirection() {
                break r;
            }
            left_over = left_over.checked_sub(1).ok_or(Rate::Other)?;
            let at_where = r.headers().get(header::LOCATION).and_then(|l| l.to_str().ok()).ok_or(Rate::Other)?;
            u = u.join(at_where).ok().filter(self.allowed).ok_or(Rate::Other)?;
        };
        match r.status().as_u16() {
            200 => {}
            403 | 404 | 410 => return Err(Rate::Expired),
            _ => return Err(Rate::Other),
        }
        if r.content_length().is_some_and(|n| n > self.max as u64) {
            return Err(Rate::Other);
        }
        let mut b = vec![];
        while let Some(c) = r.chunk().await.map_err(|_| Rate::Other)? {
            // The announced size may be missing or lie.
            if b.len() + c.len() > self.max {
                return Err(Rate::Other);
            }
            b.extend_from_slice(&c);
        }
        Ok(b)
    }
}

/// JPEG, PNG, GIF or WebP: nothing else reaches the disk.
pub fn is_image(b: &[u8]) -> bool {
    b.starts_with(b"\xff\xd8\xff")
        || b.starts_with(b"\x89PNG\r\n")
        || b.starts_with(b"GIF8")
        || b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP")
}

/// Name of the image file, which is stable, while the signed parameters of the address keep changing.
pub fn identifier(address: &str) -> Option<String> {
    let u = Url::parse(address).ok()?;
    u.path_segments()?.next_back().filter(|s| !s.is_empty()).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn hosts() {
        let ok = |a: &str| allowed(&Url::parse(a).unwrap());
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
        assert_eq!(identifier("https://a.fbcdn.net/v/1_2_n.jpg?oe=1"), identifier("https://b.fbcdn.net/w/1_2_n.jpg?oe=2"));
    }

    /// Answers according to the path and keeps the requests received.
    async fn server(views: Arc<Mutex<Vec<String>>>) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = format!("http://{}", l.local_addr().unwrap());
        let here = site.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut t = [0u8; 4096];
                let n = s.read(&mut t).await.unwrap();
                let req = String::from_utf8_lossy(&t[..n]).to_string();
                let big_one = format!("GIF8{}", "x".repeat(2000));
                let rep = match req.split(' ').nth(1).unwrap() {
                    "/ok" => "HTTP/1.1 200 X\r\ncontent-length: 6\r\n\r\nGIF89a".into(),
                    "/film" => format!("HTTP/1.1 302 X\r\nlocation: {here}/vrai\r\ncontent-length: 0\r\n\r\n"),
                    "/vrai" => "HTTP/1.1 200 X\r\ncontent-length: 8\r\n\r\n\0\0\0\x18ftyp".into(),
                    "/pirate" => "HTTP/1.1 302 X\r\nlocation: http://localhost/x\r\ncontent-length: 0\r\n\r\n".into(),
                    "/html" => "HTTP/1.1 200 X\r\ncontent-length: 6\r\n\r\n<html>".into(),
                    "/annonce" => format!("HTTP/1.1 200 X\r\ncontent-length: 2004\r\n\r\n{big_one}"),
                    // Without an announced size: only reading can notice it.
                    "/muet" => format!("HTTP/1.1 200 X\r\nconnection: close\r\n\r\n{big_one}"),
                    "/ailleurs" => format!("HTTP/1.1 302 X\r\nlocation: {here}/ok\r\ncontent-length: 0\r\n\r\n"),
                    _ => "HTTP/1.1 403 X\r\ncontent-length: 0\r\n\r\n".into(),
                };
                views.lock().unwrap().push(req);
                // One answer per connection: unless told, the client would sometimes reuse one already closed.
                let rep = rep.replacen("\r\n", "\r\nconnection: close\r\n", 1);
                let _ = s.write_all(rep.as_bytes()).await;
            }
        });
        site
    }

    #[tokio::test]
    async fn bounded_download() {
        let views = Arc::new(Mutex::new(vec![]));
        let site = server(views.clone()).await;
        let t = Downloader { max: 1000, ..Downloader::new(|u| u.host_str() == Some("127.0.0.1")).unwrap() };
        assert_eq!(t.read(&format!("{site}/ok")).await.unwrap(), b"GIF89a");
        assert_eq!(t.read(&format!("{site}/vieux")).await, Err(Rate::Expired));
        for p in ["html", "annonce", "muet", "ailleurs"] {
            assert_eq!(t.read(&format!("{site}/{p}")).await, Err(Rate::Other), "{p}");
        }
        let n = views.lock().unwrap().len();
        assert_eq!(n, 6, "redirect followed");
        assert!(t.film(&format!("{site}/film")).await.is_ok());
        for p in ["pirate", "ok"] {
            assert_eq!(t.film(&format!("{site}/{p}")).await, Err(Rate::Other), "{p}");
        }
        let n = views.lock().unwrap().len();
        // With the production rule, the local server isn't even contacted.
        assert_eq!(Downloader::new(allowed).unwrap().read(&format!("{site}/ok")).await, Err(Rate::Other));
        assert_eq!(views.lock().unwrap().len(), n);
    }
}
