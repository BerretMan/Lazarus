//! Aperçus de liens et vidéos publiques d'Instagram, sans aucun compte ni cookie.
//! Les adresses viennent de messages : jamais le réseau local, jamais trop gros, et rien de ce que rend un site n'est exécuté.
use lazarus_core::connecteur::{Emetteur, Evenement};
use lazarus_core::liens::{self, Apercu};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Url, header, redirect};
use serde_json::Value;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// Beaucoup de sites ne donnent titre et image qu'aux messageries ; Signal se présente de la même façon.
const MESSAGERIE: &str = "WhatsApp/2";
pub const NAVIGATEUR: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
pub const INSTAGRAM: &str = "https://www.instagram.com";
const MAX_TETE: usize = 1024 * 1024;
const MAX_PAGE: usize = 4 * 1024 * 1024;
const MAX_IMAGE: usize = 8 * 1024 * 1024;
const MAX_REDIRECTIONS: usize = 6;

/// Adresse de l'internet public, et non de la machine ou du réseau de l'utilisateur.
fn publique(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let [a, b, c, _] = v.octets();
            let reservee = a == 0 || a >= 240 || (a == 100 && b & 0xc0 == 64) || (a, b, c) == (192, 0, 0) || (a == 198 && b & 0xfe == 18);
            !(reservee || v.is_private() || v.is_loopback() || v.is_link_local() || v.is_multicast() || v.is_documentation())
        }
        // 2000::/3 est la seule plage publique ; 2002::/16 et 2001::/32 y cachent une adresse IPv4.
        IpAddr::V6(v) => match v.to_ipv4_mapped() {
            Some(v) => publique(v.into()),
            None => v.segments()[0] & 0xe000 == 0x2000 && v.segments()[0] != 0x2002 && v.segments()[..2] != [0x2001, 0],
        },
    }
}

/// Un nom public peut désigner une adresse privée : le tri se fait après la résolution.
struct Resolveur;

impl Resolve for Resolveur {
    fn resolve(&self, nom: Name) -> Resolving {
        Box::pin(async move {
            let l: Vec<SocketAddr> = tokio::net::lookup_host((nom.as_str(), 0)).await?.filter(|a| publique(a.ip())).collect();
            if l.is_empty() {
                return Err("adresse non publique".into());
            }
            Ok(Box::new(l.into_iter()) as Addrs)
        })
    }
}

struct Page {
    url: Url,
    mime: String,
    octets: Vec<u8>,
}

#[derive(Clone)]
pub struct Toile {
    http: reqwest::Client,
    /// `liens::sure`, sauf dans les tests, dont le site est local.
    sure: fn(&Url) -> bool,
    instagram: String,
}

impl Toile {
    /// `instagram` : adresse du site ; une autre que la vraie dans les tests.
    pub fn new(instagram: &str) -> Result<Self, String> {
        let http = lazarus_core::net::client_builder()
            // Suivies à la main : chaque étape est vérifiée.
            .redirect(redirect::Policy::none())
            .dns_resolver(Arc::new(Resolveur))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { http, sure: liens::sure, instagram: instagram.into() })
    }

    /// `permis` vaut pour l'adresse et chaque redirection. `tete` : s'arrêter à la fin de l'en-tête de la page.
    async fn lire(&self, url: &str, agent: &str, permis: impl Fn(&Url) -> bool, max: usize, tete: bool) -> Option<Page> {
        let mut u = Url::parse(url).ok()?;
        for _ in 0..MAX_REDIRECTIONS {
            if !permis(&u) {
                return None;
            }
            let mut q = self.http.get(u.clone()).header(header::USER_AGENT, agent).header(header::ACCEPT_LANGUAGE, "fr,en;q=0.7");
            if agent == NAVIGATEUR {
                q = q
                    .header(header::ACCEPT, "text/html,application/xhtml+xml")
                    .header("sec-fetch-dest", "document")
                    .header("sec-fetch-mode", "navigate")
                    .header("sec-fetch-site", "none");
            }
            let mut r = q.send().await.ok()?;
            let entete = |n| r.headers().get(n).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
            if r.status().is_redirection() {
                u = u.join(&entete(header::LOCATION)).ok()?;
                continue;
            }
            let mime = entete(header::CONTENT_TYPE).to_ascii_lowercase();
            if !r.status().is_success() {
                return None;
            }
            let mut octets = vec![];
            while let Some(c) = r.chunk().await.ok()? {
                if octets.len() + c.len() > max {
                    // Une page tronquée garde son en-tête ; une image tronquée ne vaut rien.
                    if tete && mime.contains("html") {
                        break;
                    }
                    return None;
                }
                let vu = octets.len().saturating_sub(6);
                octets.extend_from_slice(&c);
                if tete && octets[vu..].windows(7).any(|w| w.eq_ignore_ascii_case(b"</head>")) {
                    break;
                }
            }
            return Some(Page { url: u, mime, octets });
        }
        None
    }

    async fn image(&self, url: &str, e: &Emetteur) -> Option<String> {
        let p = self.lire(url, MESSAGERIE, self.sure, MAX_IMAGE, false).await?;
        est_image(&p.octets).then(|| e.medias().ranger(e.reseau, &p.octets).ok())?
    }

    async fn apercu(&self, url: &str, e: &Emetteur) -> Option<Apercu> {
        let depart = Url::parse(url).ok()?;
        // Un grand site ne doit pas mener tout seul vers un serveur inconnu.
        let connu = liens::connu(&depart);
        let sure = self.sure;
        let p = self.lire(url, MESSAGERIE, |u| if connu { liens::connu(u) } else { sure(u) }, MAX_TETE, true).await?;
        let mut a =
            Apercu { url: url.into(), site: p.url.host_str().unwrap_or_default().trim_start_matches("www.").into(), ..Default::default() };
        if est_image(&p.octets) {
            a.image = e.medias().ranger(e.reseau, &p.octets).ok();
            return a.image.is_some().then_some(a);
        }
        if !p.mime.contains("html") {
            return None;
        }
        let m = Metas::lire(&texte_de(&p));
        let premier = |l: &[&str]| l.iter().map(|n| m.valeur(n)).find(|v| !v.is_empty()).unwrap_or_default();
        a.titre = net(&premier(&["og:title", "twitter:title", "<title>"]), 200);
        a.description = net(&premier(&["og:description", "twitter:description", "description"]), 300);
        if let Some(n) = Some(net(&m.valeur("og:site_name"), 60)).filter(|n| !n.is_empty()) {
            a.site = n;
        }
        let taille = |n: &str| m.valeur(n).parse().ok().filter(|t| (1..=20_000).contains(t)).unwrap_or(0);
        (a.largeur, a.hauteur) = (taille("og:image:width"), taille("og:image:height"));
        let image = premier(&["og:image:secure_url", "og:image", "twitter:image"]);
        if let Some(mut i) = p.url.join(&image).ok().filter(|_| !image.is_empty()) {
            if !sure(&i) {
                let _ = i.set_scheme("https");
            }
            a.image = self.image(i.as_str(), e).await;
        }
        if let Some((_, video)) = liens::instagram(&p.url) {
            // Pour une vidéo, Instagram incruste un triangle dans l'image (« cmp1 »).
            a.lisible = video || image.contains("stp=cmp1");
        }
        (!a.titre.is_empty() || a.image.is_some()).then_some(a)
    }

    /// Adresse de la vidéo d'une publication Instagram publique, telle que sa page la donne à tout visiteur.
    pub async fn publication(&self, code: &str) -> Option<String> {
        self.film_de(&format!("{}/reel/{code}/", self.instagram)).await
    }

    async fn film_de(&self, url: &str) -> Option<String> {
        let permis = |u: &Url| liens::connu(u) || cfg!(test) && u.as_str().starts_with(&self.instagram);
        let p = self.lire(url, NAVIGATEUR, permis, MAX_PAGE, false).await?;
        let code = p.url.path_segments()?.rfind(|s| !s.is_empty())?.to_string();
        video_de_la_page(&String::from_utf8_lossy(&p.octets), &code)
    }
}

/// Première vidéo de la publication `code` : la page peut aussi en citer d'autres, avant elle.
fn video_de_la_page(page: &str, code: &str) -> Option<String> {
    const CHAMP: &str = "\"video_versions\":";
    let i = page.rfind(&format!("\"code\":\"{code}\""))?;
    let suite = &page[i..];
    let l = &suite[suite.find(CHAMP)? + CHAMP.len()..];
    let v = serde_json::Deserializer::from_str(l).into_iter::<Value>().next()?.ok()?;
    video(&v)
}

/// Adresse à lire parmi les versions d'une vidéo : la plus grande qui reste raisonnable pour un écran.
pub fn video(versions: &Value) -> Option<String> {
    let l = versions.as_array()?;
    let cote = |v: &Value| v["width"].as_u64().unwrap_or(0).min(v["height"].as_u64().unwrap_or(0));
    let bonne = l.iter().filter(|v| cote(v) <= 1080).max_by_key(|v| cote(v)).or(l.first())?;
    // `max_by_key` rend la dernière à égalité : sans taille connue, la première est la meilleure.
    let v = if cote(bonne) == 0 { l.first()? } else { bonne };
    v["url"].as_str().filter(|u| u.len() <= 4096).map(str::to_string)
}

fn est_image(b: &[u8]) -> bool {
    crate::instagram::medias::est_image(b)
}

/// Texte de la page, en UTF-8 ou en latin-1.
fn texte_de(p: &Page) -> String {
    let tete = String::from_utf8_lossy(&p.octets);
    let debut: String = tete.chars().take(2000).collect::<String>().to_ascii_lowercase();
    let latin = |t: &str| t.contains("iso-8859-1") || t.contains("windows-1252");
    if latin(&p.mime) || (!p.mime.contains("utf-8") && latin(&debut)) {
        return p.octets.iter().map(|b| char::from(*b)).collect();
    }
    tete.into_owned()
}

/// Une ligne, sans caractère de contrôle ni de changement de sens d'écriture.
fn net(t: &str, max: usize) -> String {
    let bidi = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let t: String = t.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !c.is_control() && !bidi(*c)).collect();
    let t = t.split(' ').filter(|m| !m.is_empty()).collect::<Vec<_>>().join(" ");
    if t.chars().count() > max { format!("{}…", t.chars().take(max).collect::<String>().trim_end()) } else { t }
}

/// Balises `<meta>` d'une page, dans l'ordre, et son `<title>`.
struct Metas(Vec<(String, String)>);

impl Metas {
    fn lire(page: &str) -> Self {
        let mut l = vec![];
        // Les minuscules ASCII gardent les positions.
        let bas = page.to_ascii_lowercase();
        for (i, _) in bas.match_indices("<meta") {
            let a = attributs(&page[i + 5..]);
            let v = |n: &str| a.iter().find(|x| x.0 == n).map(|x| x.1.clone());
            if let (Some(nom), Some(valeur)) = (v("property").or_else(|| v("name")), v("content")) {
                l.push((nom.to_ascii_lowercase(), valeur));
            }
        }
        if let Some(i) = bas.find("<title")
            && let Some(d) = bas[i..].find('>').map(|d| i + d + 1)
            && let Some(f) = bas[d..].find("</title")
        {
            l.push(("<title>".into(), entites(&page[d..d + f])));
        }
        Self(l)
    }

    fn valeur(&self, nom: &str) -> String {
        self.0.iter().find(|x| x.0 == nom && !x.1.trim().is_empty()).map(|x| x.1.trim().to_string()).unwrap_or_default()
    }
}

/// Attributs d'une balise, à partir de la fin de son nom.
fn attributs(t: &str) -> Vec<(String, String)> {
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
        let nom = r[..f].to_ascii_lowercase();
        r = r[f..].trim_start();
        let Some(v) = r.strip_prefix('=').map(str::trim_start) else {
            l.push((nom, String::new()));
            continue;
        };
        let (valeur, suite) = match v.chars().next() {
            Some(q @ ('"' | '\'')) => match v[1..].split_once(q) {
                Some(x) => x,
                None => break,
            },
            _ => v.split_at(v.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(v.len())),
        };
        l.push((nom, entites(valeur)));
        r = suite;
    }
    l
}

fn entites(t: &str) -> String {
    let (mut o, mut r) = (String::with_capacity(t.len()), t);
    while let Some(i) = r.find('&') {
        o.push_str(&r[..i]);
        r = &r[i..];
        let lu = r.find(';').filter(|f| *f <= 10).and_then(|f| {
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
        let (c, n) = lu.unwrap_or(('&', 1));
        o.push(c);
        r = &r[n..];
    }
    o + r
}

/// Le service donné au hub.
pub struct Service {
    toile: Toile,
    films: crate::instagram::medias::Telechargeur,
    rt: tokio::runtime::Handle,
    places: Arc<Semaphore>,
}

impl Service {
    pub fn new(rt: &tokio::runtime::Handle) -> Result<Self, String> {
        use crate::instagram::medias;
        let places = Arc::new(Semaphore::new(4));
        Ok(Self { toile: Toile::new(INSTAGRAM)?, films: medias::Telechargeur::new(medias::permis)?, rt: rt.clone(), places })
    }
}

impl liens::Web for Service {
    fn apercu(&self, e: Emetteur, conv: String, id: String, url: String) {
        let (t, places) = (self.toile.clone(), self.places.clone());
        self.rt.spawn(async move {
            let _place = places.acquire_owned().await;
            let apercu = t.apercu(&url, &e).await;
            e.emettre(Evenement::Apercu { conv, id, apercu });
        });
    }

    fn film(&self, e: Emetteur, conv: String, id: String, url: String) {
        let (t, films) = (self.toile.clone(), self.films.clone());
        self.rt.spawn(async move {
            let octets = match t.film_de(&url).await {
                Some(u) => films.film(&u).await.ok(),
                None => None,
            };
            let fichier = octets.and_then(|o| e.medias().ranger(e.reseau, &o).ok());
            e.emettre(Evenement::Film { conv, id, fichier });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lazarus_core::base::Base;
    use lazarus_core::hub::Hub;
    use lazarus_core::modele::Reseau;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn metas_et_entites() {
        let m = Metas::lire(
            "<HEAD><meta property=\"og:title\" content=\"L&#039;été &amp; l&#x2019;eau\"/><META content='a > b' name=description>\
             <meta property=og:image content=/i.jpg><title lang=fr>Titre &lt;x&gt;</title><meta property=\"og:title\" content=\"autre\">",
        );
        assert_eq!(m.valeur("og:title"), "L'été & l’eau");
        assert_eq!(
            (m.valeur("description"), m.valeur("og:image"), m.valeur("<title>")),
            ("a > b".into(), "/i.jpg".into(), "Titre <x>".into())
        );
        for t in
            ["<meta", "<meta content=\"", "<meta =", "<meta property", "<title>é", "&", "&#xd800;", "&é;é&#9999999999;", "<meta é=é é>"]
        {
            Metas::lire(t);
            entites(t);
        }
        assert_eq!(net("a\n\n b\u{202e}c", 9), "a bc");
        assert_eq!(net("éééé", 2), "éé…");
    }

    #[test]
    fn adresses_publiques() {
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
            assert_eq!(publique(a.parse().unwrap()), ok, "{a}");
        }
    }

    #[test]
    fn video_de_la_bonne_publication() {
        let p = r#"{"code":"VOISINE1","x":1},{"code":"BONNE123","video_versions":[{"type":101,"url":"https:\/\/a.fbcdn.net\/v.mp4?x=1\u0026y=2"},{"url":"b"}],"z":2"#;
        assert_eq!(video_de_la_page(p, "BONNE123").unwrap(), "https://a.fbcdn.net/v.mp4?x=1&y=2");
        assert_eq!(video_de_la_page(p, "ABSENTE1"), None);
        assert_eq!(video_de_la_page(r#""code":"BONNE123","video_versions":null"#, "BONNE123"), None);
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
                        "x".repeat(3 * MAX_TETE)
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
    async fn apercu_d_une_page() {
        let s = site().await;
        let hub = Hub::new(Base::memoire().unwrap(), Arc::new(|| {})).unwrap();
        let e = hub.emetteur(Reseau::WhatsApp);
        let t = Toile { sure: |u| u.host_str() == Some("127.0.0.1"), ..Toile::new(&s).unwrap() };
        for p in ["page", "court"] {
            let a = t.apercu(&format!("{s}/{p}"), &e).await.unwrap();
            assert_eq!((a.titre.as_str(), a.largeur, a.site.as_str()), ("Titre", 640, "127.0.0.1"));
            assert_eq!(e.medias().lire(&a.image.unwrap()).unwrap(), b"GIF89a");
        }
        assert!(t.apercu(&format!("{s}/i.gif"), &e).await.unwrap().image.is_some());
        for p in ["vide", "boucle", "absent"] {
            assert_eq!(t.apercu(&format!("{s}/{p}"), &e).await, None, "{p}");
        }
        assert_eq!(t.publication("BONNE123").await.unwrap(), "https://a.fbcdn.net/v.mp4");
        assert_eq!(t.publication("ABSENTE1").await, None);
        // En production, le réseau local n'est même pas contacté.
        assert_eq!(Toile::new(&s).unwrap().apercu(&format!("{s}/page"), &e).await, None);
        // Un nom public qui désigne la machine elle-même est refusé après résolution.
        let local = Toile { sure: |_| true, ..Toile::new(&s).unwrap() };
        assert_eq!(local.apercu(&s.replace("127.0.0.1", "localhost"), &e).await, None);
    }

    /// Vrais sites. À la demande : `cargo test -p lazarus-reseaux --lib vrais_sites -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "réseau"]
    async fn vrais_sites() {
        let hub = Hub::new(Base::memoire().unwrap(), Arc::new(|| {})).unwrap();
        let e = hub.emetteur(Reseau::WhatsApp);
        let t = Toile::new(INSTAGRAM).unwrap();
        for u in [
            "https://www.instagram.com/reel/CDUMkliABpa/",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://www.tiktok.com/@scout2015/video/6718335390845095173",
            "https://x.com/jack/status/20",
            "https://fr.wikipedia.org/wiki/Lyon",
        ] {
            let a = t.apercu(u, &e).await.unwrap_or_else(|| panic!("pas d'aperçu : {u}"));
            println!("{} | {} | image {} | vidéo {}", a.site, a.titre, a.image.is_some(), a.lisible);
            assert!(a.image.is_some() && a.lisible == u.contains("instagram"), "{u}");
        }
        let films = crate::instagram::medias::Telechargeur::new(crate::instagram::medias::permis).unwrap();
        let o = films.film(&t.publication("CDUMkliABpa").await.unwrap()).await.unwrap();
        println!("vidéo : {} octets", o.len());
    }
}
