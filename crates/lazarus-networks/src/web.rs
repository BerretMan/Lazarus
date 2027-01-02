//! Link previews and public Instagram videos, without any account or cookie. Addresses come from messages: never the
//! local network, never too big, and nothing a site returns is executed.
use lazarus_core::connector::{Emitter, HubEvent};
use lazarus_core::links::{self, Preview};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Url, header, redirect};
use serde_json::Value;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// Many sites only give a title and an image to messaging apps; Signal presents itself in the same way.
const MESSAGING: &str = "WhatsApp/2";
pub const BROWSER: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
pub const INSTAGRAM: &str = "https://www.instagram.com";
const MAX_HEAD: usize = 1024 * 1024;
const MAX_PAGE: usize = 4 * 1024 * 1024;
const MAX_IMAGE: usize = 8 * 1024 * 1024;
const MAX_REDIRECTS: usize = 6;

/// Address of the public Internet, and not of the user's machine or network.
fn public_one(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            let reserved_one =
                a == 0 || a >= 240 || (a == 100 && b & 0xc0 == 64) || (a, b, c) == (192, 0, 0) || (a == 198 && b & 0xfe == 18);
            !(reserved_one || v.is_private() || v.is_loopback() || v.is_link_local() || v.is_multicast() || v.is_documentation())
        }
        // 2000::/3 is the only public range; 2002::/16 and 2001::/32 hide an IPv4 address in it.
        IpAddr::V6(v) => match v.to_ipv4_mapped() {
            Some(v) => public_one(v.into()),
            None => v.segments()[0] & 0xe000 == 0x2000 && v.segments()[0] != 0x2002 && v.segments()[..2] != [0x2001, 0],
        },
    }
}

/// A public name may point to a private address: the sorting happens after resolution.
struct Resolver;

impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let l: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0)).await?.filter(|a| public_one(a.ip())).collect();
            if l.is_empty() {
                return Err("address not public".into());
            }
            Ok(Box::new(l.into_iter()) as Addrs)
        })
    }
}

struct Page {
    url: Url,
    mime: String,
    bytes: Vec<u8>,
}

#[derive(Clone)]
pub struct Canvas {
    http: reqwest::Client,
    /// `links::safe`, except in tests, whose site is local.
    sure: fn(&Url) -> bool,
    instagram: String,
}

impl Canvas {
    /// `instagram`: address of the site; one other than the real one in tests.
    pub fn new(instagram: &str) -> Result<Self, String> {
        let http = lazarus_core::net::client_builder()
            // Followed by hand: each step is checked.
            .redirect(redirect::Policy::none())
            .dns_resolver(Arc::new(Resolver))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { http, sure: links::sure, instagram: instagram.into() })
    }

    /// `allowed` applies to the address and each redirect. `head_part`: stop at the end of the page's header.
    async fn read(&self, url: &str, agent: &str, allowed: impl Fn(&Url) -> bool, max: usize, head_part: bool) -> Option<Page> {
        let mut u = Url::parse(url).ok()?;
        for _ in 0..MAX_REDIRECTS {
            if !allowed(&u) {
                return None;
            }
            let mut q = self.http.get(u.clone()).header(header::USER_AGENT, agent).header(header::ACCEPT_LANGUAGE, "fr,en;q=0.7");
            if agent == BROWSER {
                q = q
                    .header(header::ACCEPT, "text/html,application/xhtml+xml")
                    .header("sec-fetch-dest", "document")
                    .header("sec-fetch-mode", "navigate")
                    .header("sec-fetch-site", "none");
            }
            let mut r = q.send().await.ok()?;
            let header = |n| r.headers().get(n).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            if r.status().is_redirection() {
                u = u.join(&header(header::LOCATION)).ok()?;
                continue;
            }
            let mime = header(header::CONTENT_TYPE).to_ascii_lowercase();
            if !r.status().is_success() {
                return None;
            }
            let mut bytes = vec![];
            while let Some(c) = r.chunk().await.ok()? {
                if bytes.len() + c.len() > max {
                    // A truncated page keeps its header; a truncated image is worth nothing.
                    if head_part && mime.contains("html") {
                        break;
                    }
                    return None;
                }
                let seen = bytes.len().saturating_sub(6);
                bytes.extend_from_slice(&c);
                if head_part && bytes[seen..].windows(7).any(|w| w.eq_ignore_ascii_case(b"</head>")) {
                    break;
                }
            }
            return Some(Page { url: u, mime, bytes });
        }
        None
    }

    async fn image(&self, url: &str, e: &Emitter) -> Option<String> {
        let p = self.read(url, MESSAGING, self.sure, MAX_IMAGE, false).await?;
        is_image(&p.bytes).then(|| e.medias().put_away(e.network, &p.bytes).ok())?
    }

    async fn preview(&self, url: &str, e: &Emitter) -> Option<Preview> {
        let departure = Url::parse(url).ok()?;
        // A big site must not lead to an unknown server by itself.
        let known = links::known(&departure);
        let sure = self.sure;
        let p = self.read(url, MESSAGING, |u| if known { links::known(u) } else { sure(u) }, MAX_HEAD, true).await?;
        let mut a =
            Preview { url: url.into(), site: p.url.host_str().unwrap_or_default().trim_start_matches("www.").into(), ..Default::default() };
        if is_image(&p.bytes) {
            a.image = e.medias().put_away(e.network, &p.bytes).ok();
            return a.image.is_some().then_some(a);
        }
        if !p.mime.contains("html") {
            return None;
        }
        let m = Metas::read(&text_of(&p));
        let first = |l: &[&str]| l.iter().map(|n| m.value(n)).find(|v| !v.is_empty()).unwrap_or_default();
        a.title = net(&first(&["og:title", "twitter:title", "<title>"]), 200);
        a.description = net(&first(&["og:description", "twitter:description", "description"]), 300);
        if let Some(n) = Some(net(&m.value("og:site_name"), 60)).filter(|n| !n.is_empty()) {
            a.site = n;
        }
        let size = |n: &str| m.value(n).parse().ok().filter(|t| (1..=20_000).contains(t)).unwrap_or(0);
        (a.width, a.height) = (size("og:image:width"), size("og:image:height"));
        let image = first(&["og:image:secure_url", "og:image", "twitter:image"]);
        if let Some(mut i) = p.url.join(&image).ok().filter(|_| !image.is_empty()) {
            if !sure(&i) {
                let _ = i.set_scheme("https");
            }
            a.image = self.image(i.as_str(), e).await;
        }
        if let Some((_, video)) = links::instagram(&p.url) {
            // For a video, Instagram embeds a triangle in the image (“cmp1”).
            a.readable = video || image.contains("stp=cmp1");
        }
        (!a.title.is_empty() || a.image.is_some()).then_some(a)
    }

    /// Address of the video of a public Instagram post, as its page gives it to any visitor.
    pub async fn publication(&self, code: &str) -> Option<String> {
        self.film_of(&format!("{}/reel/{code}/", self.instagram)).await
    }

    async fn film_of(&self, url: &str) -> Option<String> {
        let allowed = |u: &Url| links::known(u) || cfg!(test) && u.as_str().starts_with(&self.instagram);
        let p = self.read(url, BROWSER, allowed, MAX_PAGE, false).await?;
        let code = p.url.path_segments()?.rfind(|s| !s.is_empty())?.to_string();
        video_of_the_page(&String::from_utf8_lossy(&p.bytes), &code)
    }
}

/// First video of the post `code`: the page may also quote others, before it.
fn video_of_the_page(page: &str, code: &str) -> Option<String> {
    const FIELD: &str = "\"video_versions\":";
    let i = page.rfind(&format!("\"code\":\"{code}\""))?;
    let rest_part = &page[i..];
    let l = &rest_part[rest_part.find(FIELD)? + FIELD.len()..];
    let v = serde_json::Deserializer::from_str(l).into_iter::<Value>().next()?.ok()?;
    video(&v)
}

/// Address to read among the versions of a video: the largest that stays reasonable for a screen.
pub fn video(versions: &Value) -> Option<String> {
    let l = versions.as_array()?;
    let side = |v: &Value| v["width"].as_u64().unwrap_or(0).min(v["height"].as_u64().unwrap_or(0));
    let good_one = l.iter().filter(|v| side(v) <= 1080).max_by_key(|v| side(v)).or(l.first())?;
    // `max_by_key` returns the last one on a tie: without a known size, the first one is the best.
    let v = if side(good_one) == 0 { l.first()? } else { good_one };
    v["url"].as_str().filter(|u| u.len() <= 4096).map(str::to_string)
}

fn is_image(b: &[u8]) -> bool {
    crate::instagram::medias::is_image(b)
}

/// Text of the page, in UTF-8 or Latin-1.
fn text_of(p: &Page) -> String {
    let head_part = String::from_utf8_lossy(&p.bytes);
    let beginning: String = head_part.chars().take(2000).collect::<String>().to_ascii_lowercase();
    let latin = |t: &str| t.contains("iso-8859-1") || t.contains("windows-1252");
    if latin(&p.mime) || (!p.mime.contains("utf-8") && latin(&beginning)) {
        return p.bytes.iter().map(|b| char::from(*b)).collect();
    }
    head_part.into_owned()
}

/// One line, without control characters or changes of writing direction.
fn net(t: &str, max: usize) -> String {
    let bidi = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let t: String = t.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !c.is_control() && !bidi(*c)).collect();
    let t = t.split(' ').filter(|m| !m.is_empty()).collect::<Vec<_>>().join(" ");
    if t.chars().count() > max { format!("{}…", t.chars().take(max).collect::<String>().trim_end()) } else { t }
}

/// `<meta>` tags of a page, in order, and its `<title>`.
struct Metas(Vec<(String, String)>);

impl Metas {
    fn read(page: &str) -> Self {
        let mut l = vec![];
        // ASCII lower case keeps the positions.
        let bottom = page.to_ascii_lowercase();
        for (i, _) in bottom.match_indices("<meta") {
            let a = attributes(&page[i + 5..]);
            let v = |n: &str| a.iter().find(|x| x.0 == n).map(|x| x.1.clone());
            if let (Some(name), Some(value)) = (v("property").or_else(|| v("name")), v("content")) {
                l.push((name.to_ascii_lowercase(), value));
            }
        }
        if let Some(i) = bottom.find("<title")
            && let Some(d) = bottom[i..].find('>').map(|d| i + d + 1)
            && let Some(f) = bottom[d..].find("</title")
        {
            l.push(("<title>".into(), entities_of(&page[d..d + f])));
        }
        Self(l)
    }

    fn value(&self, name: &str) -> String {
        self.0.iter().find(|x| x.0 == name && !x.1.trim().is_empty()).map(|x| x.1.trim().to_string()).unwrap_or_default()
    }
}

/// Attributes of a tag, from the end of its name.
fn attributes(t: &str) -> Vec<(String, String)> {
    let (mut l, mut r) = (vec![], t);
    while l.len() < 20 {
        r = r.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        if r.is_empty() || r.starts_with('>') {
            break;
        }
        let f = r.find(|c: char| c.is_whitespace() || "=>/".contains(c)).unwrap_or(r.len());
        if f == 0 {
            break;
        }
        let name = r[..f].to_ascii_lowercase();
        r = r[f..].trim_start();
        let Some(v) = r.strip_prefix('=').map(str::trim_start) else {
            l.push((name, String::new()));
            continue;
        };
        let (value, rest_part) = match v.chars().next() {
            Some(q @ ('"' | '\'')) => match v[1..].split_once(q) {
                Some(x) => x,
                None => break,
            },
            _ => v.split_at(v.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(v.len())),
        };
        l.push((name, entities_of(value)));
        r = rest_part;
    }
    l
}

fn entities_of(t: &str) -> String {
    let (mut o, mut r) = (String::with_capacity(t.len()), t);
    while let Some(i) = r.find('&') {
        o.push_str(&r[..i]);
        r = &r[i..];
        let read_it = r.find(';').filter(|f| *f <= 10).and_then(|f| {
            let c = match &r[1..f] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" | "rsquo" => '\'',
                "nbsp" => ' ',
                "eacute" => 'é',
                "egrave" => 'è',
                "agrave" => 'à',
                "ccedil" => 'ç',
                "hellip" => '…',
                "laquo" => '«',
                "raquo" => '»',
                "ndash" => '–',
                "mdash" => '—',
                n => {
                    let n = n.strip_prefix('#')?;
                    let c = n.strip_prefix(['x', 'X']).map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok());
                    char::from_u32(c?)?
                }
            };
            Some((c, f + 1))
        });
        let (c, n) = read_it.unwrap_or(('&', 1));
        o.push(c);
        r = &r[n..];
    }
    o + r
}

/// The service given to the hub.
pub struct Service {
    canvas: Canvas,
    films: crate::instagram::medias::Downloader,
    rt: tokio::runtime::Handle,
    places: Arc<Semaphore>,
}

impl Service {
    pub fn new(rt: &tokio::runtime::Handle) -> Result<Self, String> {
        use crate::instagram::medias;
        let places = Arc::new(Semaphore::new(4));
        Ok(Self { canvas: Canvas::new(INSTAGRAM)?, films: medias::Downloader::new(medias::allowed)?, rt: rt.clone(), places })
    }
}

impl links::Web for Service {
    fn preview(&self, e: Emitter, conv: String, id: String, url: String) {
        let (t, places) = (self.canvas.clone(), self.places.clone());
        self.rt.spawn(async move {
            let _place = places.acquire_owned().await;
            let preview = t.preview(&url, &e).await;
            e.emit(HubEvent::Preview { conv, id, preview });
        });
    }

    fn film(&self, e: Emitter, conv: String, id: String, url: String) {
        let (t, films) = (self.canvas.clone(), self.films.clone());
        self.rt.spawn(async move {
            let bytes = match t.film_of(&url).await {
                Some(u) => films.film(&u).await.ok(),
                None => None,
            };
            let file = bytes.and_then(|o| e.medias().put_away(e.network, &o).ok());
            e.emit(HubEvent::Film { conv, id, file });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lazarus_core::base::Base;
    use lazarus_core::hub::Hub;
    use lazarus_core::model::Network;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn metas_and_entities() {
        let m = Metas::read(
            "<HEAD><meta property=\"og:title\" content=\"L&#039;été &amp; l&#x2019;eau\"/><META content='a > b' name=description>\
             <meta property=og:image content=/i.jpg><title lang=fr>Titre &lt;x&gt;</title><meta property=\"og:title\" content=\"autre\">",
        );
        assert_eq!(m.value("og:title"), "L'été & l’eau");
        assert_eq!(
            (m.value("description"), m.value("og:image"), m.value("<title>")),
            ("a > b".into(), "/i.jpg".into(), "Titre <x>".into())
        );
        for t in
            ["<meta", "<meta content=\"", "<meta =", "<meta property", "<title>é", "&", "&#xd800;", "&é;é&#9999999999;", "<meta é=é é>"]
        {
            Metas::read(t);
            entities_of(t);
        }
        assert_eq!(net("a\n\n b\u{202e}c", 9), "a bc");
        assert_eq!(net("éééé", 2), "éé…");
    }

    #[test]
    fn public_addresses() {
        for (a, ok) in [
            ("93.184.216.34", true),
            ("2606:4700::1", true),
            ("127.0.0.1", false),
            ("10.1.2.3", false),
            ("192.168.0.1", false),
            ("172.20.0.1", false),
            ("169.254.169.254", false),
            ("100.64.0.1", false),
            ("0.0.0.0", false),
            ("::1", false),
            ("fe80::1", false),
            ("fd00::1", false),
            ("::ffff:127.0.0.1", false),
            ("2002:7f00:1::", false),
        ] {
            assert_eq!(public_one(a.parse().unwrap()), ok, "{a}");
        }
    }

    #[test]
    fn video_of_the_right_post() {
        let p = r#"{"code":"VOISINE1","x":1},{"code":"BONNE123","video_versions":[{"type":101,"url":"https:\/\/a.fbcdn.net\/v.mp4?x=1\u0026y=2"},{"url":"b"}],"z":2"#;
        assert_eq!(video_of_the_page(p, "BONNE123").unwrap(), "https://a.fbcdn.net/v.mp4?x=1&y=2");
        assert_eq!(video_of_the_page(p, "ABSENTE1"), None);
        assert_eq!(video_of_the_page(r#""code":"BONNE123","video_versions":null"#, "BONNE123"), None);
        let v = serde_json::json!([{"url": "g", "width": 2160, "height": 3840}, {"url": "p", "width": 480, "height": 854}, {"url": "m", "width": 720, "height": 1280}]);
        assert_eq!(video(&v).unwrap(), "m");
    }

    async fn site() -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let site = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut t = [0u8; 4096];
                let n = s.read(&mut t).await.unwrap();
                let req = String::from_utf8_lossy(&t[..n]).to_string();
                let html = |c: &str| format!("HTTP/1.1 200 X\r\ncontent-type: text/html; charset=utf-8\r\nconnection: close\r\n\r\n{c}");
                let rep = match req.split(' ').nth(1).unwrap() {
                    "/page" => html(&format!(
                        "<meta property=og:title content=Titre><meta property=og:image content=/i.gif><meta property=og:image:width content=640></head>{}",
                        "x".repeat(3 * MAX_HEAD)
                    )),
                    "/i.gif" => "HTTP/1.1 200 X\r\ncontent-length: 6\r\n\r\nGIF89a".into(),
                    "/court" => "HTTP/1.1 302 X\r\nlocation: /page\r\ncontent-length: 0\r\n\r\n".into(),
                    "/boucle" => "HTTP/1.1 302 X\r\nlocation: /boucle\r\ncontent-length: 0\r\n\r\n".into(),
                    "/vide" => html("<p>rien"),
                    "/reel/BONNE123/" => html(r#""code":"BONNE123","video_versions":[{"url":"https:\/\/a.fbcdn.net\/v.mp4"}]"#),
                    _ => "HTTP/1.1 404 X\r\ncontent-length: 0\r\n\r\n".into(),
                };
                let _ = s.write_all(rep.as_bytes()).await;
            }
        });
        site
    }

    #[tokio::test]
    async fn preview_of_a_page() {
        let s = site().await;
        let hub = Hub::new(Base::in_memory().unwrap(), Arc::new(|| {})).unwrap();
        let e = hub.emitter(Network::WhatsApp);
        let t = Canvas { sure: |u| u.host_str() == Some("127.0.0.1"), ..Canvas::new(&s).unwrap() };
        for p in ["page", "court"] {
            let a = t.preview(&format!("{s}/{p}"), &e).await.unwrap();
            assert_eq!((a.title.as_str(), a.width, a.site.as_str()), ("Titre", 640, "127.0.0.1"));
            assert_eq!(e.medias().read(&a.image.unwrap()).unwrap(), b"GIF89a");
        }
        assert!(t.preview(&format!("{s}/i.gif"), &e).await.unwrap().image.is_some());
        for p in ["vide", "boucle", "absent"] {
            assert_eq!(t.preview(&format!("{s}/{p}"), &e).await, None, "{p}");
        }
        assert_eq!(t.publication("BONNE123").await.unwrap(), "https://a.fbcdn.net/v.mp4");
        assert_eq!(t.publication("ABSENTE1").await, None);
        // In production, the local network isn't even contacted.
        assert_eq!(Canvas::new(&s).unwrap().preview(&format!("{s}/page"), &e).await, None);
        // A public name that points to the machine itself is refused after resolution.
        let local = Canvas { sure: |_| true, ..Canvas::new(&s).unwrap() };
        assert_eq!(local.preview(&s.replace("127.0.0.1", "localhost"), &e).await, None);
    }

    /// Real sites. On request: `cargo test -p lazarus-networks --lib real_sites -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "network"]
    async fn real_sites() {
        let hub = Hub::new(Base::in_memory().unwrap(), Arc::new(|| {})).unwrap();
        let e = hub.emitter(Network::WhatsApp);
        let t = Canvas::new(INSTAGRAM).unwrap();
        for u in [
            "https://www.instagram.com/reel/CDUMkliABpa/",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://www.tiktok.com/@scout2015/video/6718335390845095173",
            "https://x.com/jack/status/20",
            "https://fr.wikipedia.org/wiki/Lyon",
        ] {
            let a = t.preview(u, &e).await.unwrap_or_else(|| panic!("no preview: {u}"));
            println!("{} | {} | image {} | video {}", a.site, a.title, a.image.is_some(), a.readable);
            assert!(a.image.is_some() && a.readable == u.contains("instagram"), "{u}");
        }
        let films = crate::instagram::medias::Downloader::new(crate::instagram::medias::allowed).unwrap();
        let o = films.film(&t.publication("CDUMkliABpa").await.unwrap()).await.unwrap();
        println!("video: {} bytes", o.len());
    }
}
