//! Links in messages, and their preview (title, image, video). Fetching a preview tells the site which IP address is
//! interested in it: it is automatic for the big well-known sites, and on request for all the others.
use crate::base::{Base, Res};
use crate::connector::Emitter;
use crate::model::ConvId;
use reqwest::Url;
use rusqlite::params;
use std::collections::HashMap;

/// Fetches from the web, without any account. Answers: `HubEvent::Preview` and `HubEvent::Film`.
pub trait Web: Send {
    fn preview(&self, e: Emitter, conv: String, id: String, url: String);
    fn film(&self, e: Emitter, conv: String, id: String, url: String);
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preview {
    pub url: String,
    pub site: String,
    pub title: String,
    pub description: String,
    /// Names given by `Medias::put_away`.
    pub image: Option<String>,
    pub film: Option<String>,
    /// Size of the image, 0 if unknown.
    pub width: u32,
    pub height: u32,
    /// The page shows a video that `Web::film` can fetch.
    pub readable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub url: String,
    pub host: String,
    /// Site with an automatic preview.
    pub known: bool,
    pub readable: bool,
}

const KNOWN_ONES: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "instagram.com",
    "tiktok.com",
    "x.com",
    "twitter.com",
    "facebook.com",
    "fb.watch",
    "threads.net",
    "threads.com",
    "reddit.com",
    "redd.it",
    "bsky.app",
    "twitch.tv",
    "spotify.com",
    "deezer.com",
    "soundcloud.com",
    "music.apple.com",
    "vimeo.com",
    "dailymotion.com",
    "pinterest.com",
    "pinterest.fr",
    "pin.it",
    "linkedin.com",
    "wikipedia.org",
    "github.com",
    "steampowered.com",
    "netflix.com",
    "imdb.com",
    "allocine.fr",
    "leboncoin.fr",
    "amazon.fr",
    "amazon.com",
    "vinted.fr",
    "lemonde.fr",
    "lefigaro.fr",
    "liberation.fr",
    "francetvinfo.fr",
    "20minutes.fr",
    "bfmtv.com",
    "lequipe.fr",
    "leparisien.fr",
    "ouest-france.fr",
    "bbc.com",
    "bbc.co.uk",
    "theguardian.com",
    "nytimes.com",
];

fn of_the_domain(h: &str, d: &str) -> bool {
    h.strip_suffix(d).is_some_and(|p| p.is_empty() || p.ends_with('.'))
}

/// Address without traps: https, a real server name, no credentials nor port.
pub fn sure(u: &Url) -> bool {
    // An IP address has no letter at the end; an IPv6 is between brackets.
    let name = u.host_str().is_some_and(|h| h.contains('.') && h.ends_with(|c: char| c.is_ascii_alphabetic()));
    name && u.scheme() == "https" && u.port().is_none() && u.username().is_empty() && u.password().is_none()
}

pub fn known(u: &Url) -> bool {
    sure(u) && u.host_str().is_some_and(|h| KNOWN_ONES.iter().any(|d| of_the_domain(h, d)))
}

/// Code of an Instagram post, and whether it is definitely a video.
pub fn instagram(u: &Url) -> Option<(String, bool)> {
    if !u.host_str().is_some_and(|h| of_the_domain(h, "instagram.com")) {
        return None;
    }
    let mut s = u.path_segments()?.skip_while(|s| !["p", "reel", "reels", "tv"].contains(s));
    let kind = s.next()?;
    let code = s.next()?;
    let healthy = (5..=64).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    healthy.then(|| (code.to_string(), kind != "p"))
}

/// First link of a message.
pub fn first(text: &str) -> Option<Link> {
    let mut remainder = text;
    loop {
        let i = [remainder.find("https://"), remainder.find("http://")].into_iter().flatten().min()?;
        let rest_part = &remainder[i..];
        let end = rest_part.find(|c: char| c.is_whitespace() || c.is_control() || "<>\"«»“”".contains(c)).unwrap_or(rest_part.len());
        let mut word = rest_part[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '’', '*', '…']);
        // A closing parenthesis only belongs to the link if the link opened it.
        while word.ends_with(')') && word.matches(')').count() > word.matches('(').count() {
            word = word[..word.len() - 1].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        }
        if let Some(u) = Url::parse(word).ok().filter(|_| word.len() <= 2000)
            && let Some(h) = u.host_str().filter(|h| h.contains('.'))
        {
            let host = h.strip_prefix("www.").unwrap_or(h).to_string();
            return Some(Link { host, known: known(&u), readable: sure(&u) && instagram(&u).is_some_and(|x| x.1), url: u.to_string() });
        }
        remainder = &rest_part[rest_part.find("//")? + 2..];
    }
}

impl Base {
    /// Previews of a conversation, by message.
    pub fn previews(&self, c: &ConvId) -> Res<HashMap<String, Preview>> {
        let sql = "SELECT message,url,site,titre,description,image,film,large,haut,lisible FROM apercus WHERE reseau=?1 AND conv=?2";
        let file = |f: String| Some(f).filter(|f| !f.is_empty());
        let mut s = self.cx.prepare_cached(sql)?;
        s.query_map(params![c.network.key(), c.id], |r| {
            let a = Preview {
                url: r.get(1)?,
                site: r.get(2)?,
                title: r.get(3)?,
                description: r.get(4)?,
                image: file(r.get(5)?),
                film: file(r.get(6)?),
                width: r.get(7)?,
                height: r.get(8)?,
                readable: r.get(9)?,
            };
            Ok((r.get(0)?, a))
        })?
        .collect()
    }

    /// Stores the preview of a message, in place of the previous one. The message may have disappeared in the meantime.
    pub fn keep_preview(&self, c: &ConvId, id: &str, a: &Preview) -> Res<()> {
        self.forget_preview(c, id)?;
        let n = self.cx.execute(
            "INSERT INTO apercus SELECT reseau,conv,id,?4,?5,?6,?7,?8,?9,?10,?11,?12 FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3",
            params![
                c.network.key(),
                c.id,
                id,
                a.url,
                a.site,
                a.title,
                a.description,
                a.image.as_deref().unwrap_or_default(),
                a.film.as_deref().unwrap_or_default(),
                a.width,
                a.height,
                a.readable
            ],
        )?;
        if n == 0 {
            [&a.image, &a.film].into_iter().flatten().for_each(|f| self.medias.delete(f));
        }
        Ok(())
    }

    pub fn keep_film(&self, c: &ConvId, id: &str, file: &str) -> Res<()> {
        let n = self.cx.execute(
            "UPDATE apercus SET film=?4 WHERE reseau=?1 AND conv=?2 AND message=?3 AND film=''",
            params![c.network.key(), c.id, id, file],
        )?;
        if n == 0 {
            self.medias.delete(file);
        }
        Ok(())
    }

    /// Erases the preview of a message and its files.
    pub fn forget_preview(&self, c: &ConvId, id: &str) -> Res<()> {
        let sql = "DELETE FROM apercus WHERE reseau=?1 AND conv=?2 AND message=?3 RETURNING image,film";
        let l: Vec<[String; 2]> = self
            .cx
            .prepare_cached(sql)?
            .query_map(params![c.network.key(), c.id, id], |r| Ok([r.get(0)?, r.get(1)?]))?
            .collect::<Res<_>>()?;
        l.iter().flatten().filter(|f| !f.is_empty()).for_each(|f| self.medias.delete(f));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_found() {
        for (t, url) in [
            ("regarde https://www.youtube.com/watch?v=abc.", "https://www.youtube.com/watch?v=abc"),
            ("(https://fr.wikipedia.org/wiki/Lyon_(homonymie))", "https://fr.wikipedia.org/wiki/Lyon_(homonymie)"),
            ("« https://exemple.fr/a », tu vois ?", "https://exemple.fr/a"),
            ("https:// puis https://b.fr", "https://b.fr/"),
            ("http://vieux.fr/x!", "http://vieux.fr/x"),
        ] {
            assert_eq!(first(t).unwrap().url, url, "{t}");
        }
        for t in ["rien", "https://", "https://localhost/x", "exemple.fr", "ftp://a.fr"] {
            assert_eq!(first(t), None, "{t}");
        }
    }

    #[test]
    fn automatic_only_for_known_sites() {
        let l = |t: &str| first(t).unwrap();
        assert!(l("https://youtu.be/x").known && l("https://vm.tiktok.com/x").known);
        for t in [
            "https://exemple.fr/",
            "https://fauxyoutube.com/",
            "https://youtube.com.pirate.fr/",
            "http://youtube.com/",
            "https://youtube.com:8443/",
            "https://youtube.com@pirate.fr/",
            "https://192.168.1.1/",
        ] {
            assert!(!l(t).known, "{t}");
        }
    }

    #[test]
    fn instagram_codes() {
        let c = |u: &str| instagram(&Url::parse(u).unwrap());
        assert_eq!(c("https://www.instagram.com/reel/CDUMkliABpa/?igsh=1"), Some(("CDUMkliABpa".into(), true)));
        assert_eq!(c("https://www.instagram.com/zoe/reel/CDUMkliABpa/"), Some(("CDUMkliABpa".into(), true)));
        assert_eq!(c("https://instagram.com/p/CDUMkliABpa"), Some(("CDUMkliABpa".into(), false)));
        for u in ["https://www.instagram.com/zoe/", "https://www.instagram.com/reel/a%22b%22c%22/", "https://pirate.fr/reel/CDUMkliABpa/"] {
            assert_eq!(c(u), None, "{u}");
        }
    }
}
