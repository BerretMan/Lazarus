//! GIF search at KLIPY (Tenor closed its access to applications on 30 June 2026). Only the searched words and the
//! application's key leave: no user identifier, no conversation.
use crate::net::client_builder;
use reqwest::{Url, redirect};
use serde_json::Value;
use std::time::Duration;

const SITE: &str = "https://api.klipy.com";
/// Where to create a key, for free.
pub const PARTNER: &str = "https://partner.klipy.com/";
const MAX_ANSWER: usize = 4 * 1024 * 1024;
/// Beyond that, we prefer the small version: some networks and plans cope badly with big files.
const WEIGHT: u64 = 3 * 1024 * 1024;
pub const MAX_GIF: usize = 8 * 1024 * 1024;
pub const MAX_THUMB: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gif {
    pub title: String,
    /// Small animation, for the grid.
    pub thumb: String,
    pub width: u32,
    pub height: u32,
    /// Real GIF, to send.
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Key unknown to KLIPY.
    Key,
    Other(String),
}

/// Key given at start or at compile time.
pub fn provided_key() -> Option<String> {
    std::env::var("KLIPY_CLE").ok().or(option_env!("KLIPY_CLE").map(str::to_string)).and_then(|c| clean_up(&c))
}

/// The key is part of the address asked for: nothing other than letters, digits, `-` and `_`.
pub fn clean_up(c: &str) -> Option<String> {
    let c = c.trim();
    ((8..=128).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).then(|| c.to_string())
}

#[derive(Clone)]
pub struct Klipy {
    http: reqwest::Client,
    site: String,
    key: String,
    allowed: fn(&Url) -> bool,
}

fn at_klipy(u: &Url) -> bool {
    u.scheme() == "https" && u.host_str().is_some_and(|h| h == "klipy.com" || h.ends_with(".klipy.com"))
}

fn unreachable(_: reqwest::Error) -> Error {
    // The original error contains the address, hence the key: it doesn't get out of here.
    Error::Other("KLIPY can't be reached. Check the connection.".into())
}

async fn read(mut r: reqwest::Response, max: usize) -> Result<Vec<u8>, Error> {
    let mut o = vec![];
    while let Some(c) = r.chunk().await.map_err(unreachable)? {
        if o.len() + c.len() > max {
            return Err(Error::Other("This GIF is too big.".into()));
        }
        o.extend_from_slice(&c);
    }
    Ok(o)
}

impl Klipy {
    pub fn new(key: &str) -> Result<Self, String> {
        let http = client_builder()
            .user_agent("Lazarus")
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| "HTTP client unavailable.")?;
        Ok(Self { http, site: SITE.into(), key: key.into(), allowed: at_klipy })
    }

    /// Server other than KLIPY: tests and trials of the interface.
    pub fn attempt(key: &str, site: &str) -> Result<Self, String> {
        Ok(Self { site: site.into(), allowed: |u| u.host_str() == Some("127.0.0.1"), ..Self::new(key)? })
    }

    /// A page of results, and whether there are more. Empty `q`: the most popular of the moment.
    pub async fn search(&self, q: &str, page: u32) -> Result<(Vec<Gif>, bool), Error> {
        let q = q.trim();
        let what_part = if q.is_empty() { "trending" } else { "search" };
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
        let u = Url::parse_with_params(&format!("{}/api/v1/{}/gifs/{what_part}", self.site, self.key), l)
            .map_err(|_| Error::Other("The search isn't possible.".into()))?;
        let r = self.http.get(u).send().await.map_err(unreachable)?;
        match r.status().as_u16() {
            200 => {}
            401 | 403 | 404 => return Err(Error::Key),
            429 => return Err(Error::Other("Too many searches for this key. Try again in an hour.".into())),
            s => return Err(Error::Other(format!("KLIPY answered {s}. Try again later."))),
        }
        let o = read(r, MAX_ANSWER).await?;
        let v: Value = serde_json::from_slice(&o).map_err(|_| Error::Other("KLIPY's answer can't be read.".into()))?;
        let d = &v["data"];
        let l = d["data"].as_array().into_iter().flatten().filter_map(|g| self.gif(g)).collect();
        Ok((l, d["has_next"].as_bool().unwrap_or(false)))
    }

    fn gif(&self, g: &Value) -> Option<Gif> {
        let f = &g["file"];
        let url = |x: &Value| x["url"].as_str().filter(|u| Url::parse(u).is_ok_and(|u| (self.allowed)(&u))).map(str::to_string);
        let means = Some(&f["md"]["gif"]).filter(|x| x["size"].as_u64().is_some_and(|s| s <= WEIGHT));
        let sending = means.and_then(url).or_else(|| ["sm", "xs"].iter().find_map(|t| url(&f[t]["gif"])))?;
        let v = [&f["sm"]["webp"], &f["sm"]["gif"], &f["xs"]["webp"], &f["xs"]["gif"]].into_iter().find(|x| url(x).is_some())?;
        let side = |n: &str| v[n].as_u64().filter(|c| (1..=4096).contains(c)).map(|c| c as u32);
        let title: String = g["title"].as_str().unwrap_or_default().chars().filter(|c| !c.is_control()).take(120).collect();
        Some(Gif { title, thumb: url(v)?, width: side("width")?, height: side("height")?, url: sending })
    }

    pub async fn load(&self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        let lost_one = || Error::Other("This GIF is no longer available.".into());
        let u = Url::parse(url).ok().filter(|u| (self.allowed)(u)).ok_or_else(lost_one)?;
        let r = self.http.get(u).send().await.map_err(unreachable)?;
        if !r.status().is_success() {
            return Err(lost_one());
        }
        read(r, max).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn keys_and_addresses() {
        assert_eq!(clean_up(" abcDEF12_-34 \n").as_deref(), Some("abcDEF12_-34"));
        for c in ["", "court", "avec/barre00", "avec espace00", "é0000000000", "x?y=000000"] {
            assert_eq!(clean_up(c), None, "{c}");
        }
        for (u, ok) in [
            ("https://static.klipy.com/a.gif", true),
            ("http://static.klipy.com/a.gif", false),
            ("https://klipy.com.pirate.fr/a.gif", false),
            ("https://pasklipy.com/a.gif", false),
            ("https://127.0.0.1/a.gif", false),
        ] {
            assert_eq!(at_klipy(&Url::parse(u).unwrap()), ok, "{u}");
        }
    }

    #[tokio::test]
    async fn search_query() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = format!("http://{}", l.local_addr().unwrap());
        let s2 = site.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut t = [0u8; 4096];
                let n = s.read(&mut t).await.unwrap();
                let req = String::from_utf8_lossy(&t[..n]).to_string();
                let path = req.split(' ').nth(1).unwrap();
                let f = |u: &str, s: u64| serde_json::json!({"url": u, "width": 220, "height": 110, "size": s});
                let (code, body) = if path.starts_with("/api/v1/bonne-cle/gifs/search?") && path.contains("q=chat+%26+chien") {
                    let i = |t: &str, md: u64, h: &str| {
                        serde_json::json!({"title": t, "file": {"md": {"gif": f(&format!("{h}/md.gif"), md)},
                            "sm": {"gif": f(&format!("{h}/sm.gif"), 9), "webp": f(&format!("{h}/sm.webp"), 9)}}})
                    };
                    let d =
                        [i("léger", 1000, &s2), i("lourd", 9_000_000, &s2), i("ailleurs", 1, "https://pirate.fr"), serde_json::json!({})];
                    (200, serde_json::json!({"result": true, "data": {"data": d, "has_next": true}}).to_string())
                } else if path.starts_with("/api/v1/bonne-cle/gifs/trending?") {
                    (200, r#"{"data":{"data":[],"has_next":false}}"#.into())
                } else if path.starts_with("/api/v1/limite00/") {
                    (429, String::new())
                } else if path == "/md.gif" {
                    (200, "GIF89a".into())
                } else {
                    (404, String::new())
                };
                let r = format!("HTTP/1.1 {code} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(r.as_bytes()).await;
            }
        });
        let k = Klipy::attempt("bonne-cle", &site).unwrap();
        let (l, rest_part) = k.search(" chat & chien ", 1).await.unwrap();
        assert!(rest_part);
        let seen_ones: Vec<_> = l.iter().map(|g| (g.title.as_str(), g.url.rsplit('/').next().unwrap(), g.width)).collect();
        assert_eq!(seen_ones, [("léger", "md.gif", 220), ("lourd", "sm.gif", 220)]);
        assert!(l[0].thumb.ends_with("/sm.webp"));
        assert_eq!(k.search("", 1).await.unwrap(), (vec![], false));
        assert_eq!(k.load(&l[0].url, 6).await.unwrap(), b"GIF89a");
        assert!(k.load(&l[0].url, 5).await.is_err());
        assert!(k.load("https://pirate.fr/x.gif", 99).await.is_err());
        assert_eq!(Klipy::attempt("mauvaise", &site).unwrap().search("", 1).await, Err(Error::Key));
        assert!(matches!(Klipy::attempt("limite00", &site).unwrap().search("", 1).await, Err(Error::Other(_))));
        // Server switched off: the message must not contain the key.
        let e = Klipy::attempt("secrete00", "http://127.0.0.1:1").unwrap().search("", 1).await;
        assert!(matches!(&e, Err(Error::Other(t)) if !t.contains("secrete00")), "{e:?}");
    }
}
