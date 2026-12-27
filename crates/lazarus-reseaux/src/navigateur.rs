//! Connexion par une vraie fenêtre de navigateur, sur un profil neuf et jetable : l'utilisateur s'identifie sur le site
//! du réseau, Lazarus ne voit jamais son mot de passe et ne touche pas à son profil habituel.
use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use lazarus_core::connecteur::{Commande, Emetteur, EtatConnexion};
use lazarus_core::pilote::{Ordres, echec};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

/// Tous de la famille Chromium : même rangement des cookies.
const CONNUS: [&str; 7] =
    ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "brave-browser", "microsoft-edge", "vivaldi"];
/// Clé publique, la même partout : avec `--password-store=basic`, Chromium se contente de brouiller ses cookies.
const CLE: [u8; 16] = [0xfd, 0x62, 0x1f, 0xe5, 0xa2, 0xb4, 0x02, 0x53, 0x9d, 0xfa, 0x14, 0x7c, 0xa9, 0x27, 0x27, 0x78];

/// Un navigateur utilisable. Ceux de Snap et Flatpak ne peuvent pas écrire dans notre dossier.
pub fn trouver() -> Option<PathBuf> {
    let chemins = std::env::var_os("PATH")?;
    CONNUS.iter().find_map(|n| {
        std::env::split_paths(&chemins).map(|d| d.join(n)).find(|p| {
            let vrai = p.canonicalize().unwrap_or_default();
            vrai.is_file() && !vrai.starts_with("/snap") && !vrai.ends_with("snap") && !enrobe_snap(&vrai)
        })
    })
}

/// Ubuntu livre un petit script `chromium-browser` qui ne fait que lancer la version Snap.
fn enrobe_snap(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.len() < 8192) && std::fs::read_to_string(p).is_ok_and(|t| t.contains("/snap/bin"))
}

pub struct Fenetre {
    enfant: Child,
    programme: PathBuf,
    profil: PathBuf,
}

impl Fenetre {
    fn lancer(programme: &Path, profil: PathBuf, args: &[&str]) -> Result<Self, String> {
        let _ = std::fs::remove_dir_all(&profil);
        let mut d = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut d, 0o700);
        d.create(&profil).map_err(|e| e.to_string())?;
        let enfant = Self::demarrer(programme, &profil, args)?;
        Ok(Self { enfant, programme: programme.into(), profil })
    }

    fn demarrer(programme: &Path, profil: &Path, args: &[&str]) -> Result<Child, String> {
        Command::new(programme)
            .arg(format!("--user-data-dir={}", profil.display()))
            .args([
                "--password-store=basic",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-sync",
                "--hide-crash-restore-bubble",
            ])
            // Sinon la session peut être liée à ce navigateur, et ses cookies refusés ailleurs.
            .arg("--disable-features=DeviceBoundSessions,EnableBoundSessionCredentials")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Le navigateur ne s'ouvre pas : {e}"))
    }

    /// Rouvre la fenêtre sur `page`, l'utilisateur étant déjà connecté, et y exécute `script` une fois arrivé chez `hote`.
    /// Rend son résultat et les cookies de `hote`. Le navigateur n'est pilotable que pendant ces quelques secondes :
    /// l'utilisateur, lui, s'est connecté dans une fenêtre ordinaire.
    #[cfg(feature = "google")]
    pub async fn executer(&mut self, page: &str, hote: &str, script: &str) -> Result<(serde_json::Value, Vec<Biscuit>), String> {
        let _ = self.enfant.kill().await;
        let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
        let pilotable = format!("--remote-debugging-port={port}");
        self.enfant = Self::demarrer(&self.programme, &self.profil, &[&pilotable, "--window-size=520,420", page])?;
        tokio::select! {
            r = pilotage::executer(port, hote, script) => r,
            _ = self.enfant.wait() => Err("La fenêtre s'est fermée.".into()),
            () = tokio::time::sleep(Duration::from_secs(75)) => Err("Le navigateur n'a pas répondu à temps.".into()),
        }
    }

    pub fn fermee(&mut self) -> bool {
        !matches!(self.enfant.try_wait(), Ok(None))
    }

    pub fn cookies(&self, sites: &[&str]) -> rusqlite::Result<Vec<(String, String)>> {
        // Une copie : le navigateur écrit dans l'original.
        let copie = self.profil.join("lazarus-cookies");
        let source = ["Default/Cookies", "Default/Network/Cookies"].map(|n| self.profil.join(n));
        let Some(source) = source.iter().find(|s| s.exists()) else { return Ok(vec![]) };
        if std::fs::copy(source, &copie).is_err() {
            return Ok(vec![]);
        }
        let cx = Connection::open_with_flags(&copie, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let version: i64 = cx.query_row("SELECT CAST(value AS INTEGER) FROM meta WHERE key='version'", [], |r| r.get(0))?;
        let mut s = cx.prepare("SELECT host_key,name,value,encrypted_value FROM cookies")?;
        let l = s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get::<_, Vec<u8>>(3)?)))?;
        let mut cookies = vec![];
        for x in l {
            let (site, nom, clair, code) = x?;
            if sites.contains(&site.as_str())
                && let Some(v) = if clair.is_empty() { dechiffrer(&code, version) } else { Some(clair) }
            {
                cookies.push((nom, v));
            }
        }
        Ok(cookies)
    }

    /// Le nom sous lequel ce navigateur se présente aux sites : seule sa version principale y figure.
    pub fn agent(&self) -> Option<String> {
        let v = std::fs::read_to_string(self.profil.join("Last Version")).ok()?;
        let v = v.split('.').next().filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))?;
        Some(format!("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{v}.0.0.0 Safari/537.36"))
    }

    /// Ferme la fenêtre et efface son profil, qui contient une copie de la session.
    pub async fn finir(mut self) {
        let _ = self.enfant.kill().await;
        // Ses processus secondaires peuvent encore écrire un instant.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.profil).is_ok() || !self.profil.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        log::warn!("navigateur : profil de connexion non effacé");
    }
}

impl Drop for Fenetre {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.profil);
    }
}

/// Nom et valeur.
pub type Biscuit = (String, String);

/// Ouvre `page` et attend que `lire` trouve la session. `None` : l'utilisateur renonce.
pub async fn se_connecter<T>(
    ou: (&Path, PathBuf, &str),
    aide: &str,
    ordres: &mut Ordres,
    e: &Emetteur,
    lire: impl Fn(&Fenetre) -> Option<T>,
) -> Result<Option<T>, String> {
    let Some((x, f)) = attendre(ou, aide, ordres, e, lire).await? else { return Ok(None) };
    f.finir().await;
    Ok(Some(x))
}

/// Comme `se_connecter`, mais rend aussi la fenêtre, à refermer par `finir`.
pub async fn attendre<T>(
    (programme, profil, page): (&Path, PathBuf, &str),
    aide: &str,
    ordres: &mut Ordres,
    e: &Emetteur,
    lire: impl Fn(&Fenetre) -> Option<T>,
) -> Result<Option<(T, Fenetre)>, String> {
    let mut f = Fenetre::lancer(programme, profil, &[page])?;
    e.etat(EtatConnexion::Ailleurs { aide: aide.into() });
    let r = loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                // L'ordre compte : à la fermeture, le navigateur écrit ses derniers cookies puis s'arrête.
                let fermee = f.fermee();
                if let Some(x) = lire(&f) {
                    break Ok(Some(x));
                }
                if fermee {
                    break Err("La fenêtre s'est fermée avant la connexion.".to_string());
                }
            }
            c = ordres.recv() => match c {
                None | Some(Commande::Deconnecter) => break Ok(None),
                Some(Commande::Envoyer { conv, local, .. }) => echec(e, conv, local),
                Some(_) => {}
            }
        }
    };
    e.etat(EtatConnexion::EnCours);
    match r {
        Ok(Some(x)) => Ok(Some((x, f))),
        r => {
            f.finir().await;
            r.map(|_| None)
        }
    }
}

/// Protocole de débogage de Chromium, sur l'ordinateur lui-même.
#[cfg(feature = "google")]
mod pilotage {
    use super::Biscuit;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use std::time::Duration;
    use tokio::net::TcpStream;
    use tokio_websockets::{ClientBuilder, MaybeTlsStream, Message, WebSocketStream};

    struct Page(WebSocketStream<MaybeTlsStream<TcpStream>>, u64);

    impl Page {
        async fn demander(&mut self, methode: &str, params: Value) -> Result<Value, String> {
            self.1 += 1;
            let m = json!({"id": self.1, "method": methode, "params": params}).to_string();
            self.0.send(Message::text(m)).await.map_err(|e| e.to_string())?;
            while let Some(m) = self.0.next().await {
                let m = m.map_err(|e| e.to_string())?;
                let Some(mut v) = m.as_text().and_then(|t| serde_json::from_str::<Value>(t).ok()) else { continue };
                if v["id"] == self.1 {
                    return if v["error"].is_null() {
                        Ok(v["result"].take())
                    } else {
                        Err(format!("navigateur : {}", v["error"]["message"]))
                    };
                }
            }
            Err("La fenêtre s'est fermée.".into())
        }

        async fn evaluer(&mut self, script: &str) -> Result<Value, String> {
            let p = json!({"expression": script, "awaitPromise": true, "returnByValue": true});
            let mut r = self.demander("Runtime.evaluate", p).await?;
            if r["exceptionDetails"].is_null() { Ok(r["result"]["value"].take()) } else { Err("Le script de la page a échoué.".into()) }
        }
    }

    /// Adresse de pilotage de la page, une fois arrivée chez `hote`.
    async fn trouver(port: u16, hote: &str) -> Result<String, String> {
        let c = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().map_err(|e| e.to_string())?;
        let debut = format!("https://{hote}/web/");
        loop {
            // Refuse la connexion tant que le navigateur démarre.
            if let Ok(r) = c.get(format!("http://127.0.0.1:{port}/json")).send().await
                && let Ok(l) = r.json::<Vec<Value>>().await
                && let Some(p) = l.iter().find(|p| p["type"] == "page" && p["url"].as_str().is_some_and(|u| u.starts_with(&debut)))
                && let Some(u) = p["webSocketDebuggerUrl"].as_str()
            {
                return Ok(u.into());
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    pub async fn executer(port: u16, hote: &str, script: &str) -> Result<(Value, Vec<Biscuit>), String> {
        let adresse = trouver(port, hote).await?;
        let b = ClientBuilder::new().uri(&adresse).map_err(|e| e.to_string())?;
        let mut p = Page(b.connect().await.map_err(|e| e.to_string())?.0, 0);
        // Juste après l'ouverture, la page est encore vide, ou en train d'être remplacée : une erreur est alors passagère.
        // Le délai de l'appelant borne l'attente.
        while !matches!(p.evaluer("document.readyState === 'complete' && !!document.body?.innerText").await, Ok(Value::Bool(true))) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let r = p.evaluer(script).await?;
        let c = p.demander("Network.getCookies", json!({"urls": [format!("https://{hote}/")]})).await?;
        let texte = |c: &Value, k: &str| c[k].as_str().unwrap_or_default().to_string();
        Ok((r, c["cookies"].as_array().into_iter().flatten().map(|c| (texte(c, "name"), texte(c, "value"))).collect()))
    }
}

fn dechiffrer(code: &[u8], version: i64) -> Option<String> {
    let mut b = code.strip_prefix(b"v10")?.to_vec();
    let clair = cbc::Decryptor::<aes::Aes128>::new(&CLE.into(), &[b' '; 16].into()).decrypt_padded::<Pkcs7>(&mut b).ok()?;
    // Depuis la version 24, une empreinte du site précède la valeur.
    let clair = if version >= 24 { clair.get(32..)? } else { clair };
    String::from_utf8(clair.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Le code de Google tourne dans la fenêtre rouverte. Sans compte, il s'arrête à la lecture de l'adresse.
    #[cfg(feature = "google")]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "demande un navigateur, un écran et Internet"]
    async fn script_dans_la_page() {
        let p = trouver().expect("navigateur");
        let profil = std::env::temp_dir().join(format!("lazarus-pilote-{}", std::process::id()));
        let page = "https://messages.google.com/web/config";
        let mut f = Fenetre::lancer(&p, profil.clone(), &[page]).unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        let script = include_str!("google/attestation.js");
        let r = f.executer(page, "messages.google.com", script).await;
        // La même page, avec une adresse factice : une preuve qui n'a de valeur pour aucun compte.
        let factice = script.replace("config[4]?.[1]", "\"essai@example.com\"");
        let s = f.executer(page, "messages.google.com", &factice).await;
        f.finir().await;
        let (v, cookies) = r.unwrap();
        assert!(v["botguard_token"].as_str().unwrap().contains("missing email"), "{v}");
        assert!(cookies.iter().any(|c| c.0 == "NID"));
        let v: serde_json::Value = serde_json::from_str(s.unwrap().0["botguard_token"].as_str().unwrap()).unwrap();
        assert!(v["token"].as_str().is_some_and(|t| t.len() > 500), "{}", v["error"]);
        assert!(!profil.exists());
    }

    /// Avec le vrai navigateur de la machine, sur un site local : sans navigateur, rien à vérifier.
    #[tokio::test(flavor = "multi_thread")]
    async fn cookies_du_navigateur() {
        let Some(p) = trouver() else { return eprintln!("aucun navigateur : test sauté") };
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let _ = s.read(&mut [0; 4096]).await;
                let r = "HTTP/1.1 200 OK\r\nset-cookie: sessionid=1000%3AAbCdEfGhIjKlMn%3A12; Max-Age=9999; HttpOnly\r\n\
                         set-cookie: csrftoken=jeton; Max-Age=9999\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok";
                let _ = s.write_all(r.as_bytes()).await;
            }
        });
        let profil = std::env::temp_dir().join(format!("lazarus-nav-{}", std::process::id()));
        let mut f = Fenetre::lancer(&p, profil.clone(), &["--headless=new", &url]).unwrap();
        let mut a = None;
        for _ in 0..90 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            a = f.cookies(&["127.0.0.1"]).ok().filter(|l| l.len() == 2).zip(f.agent());
            if a.is_some() {
                break;
            }
        }
        let etat = format!("{} fermé : {}, cookies : {:?}", p.display(), f.fermee(), f.cookies(&["127.0.0.1"]).map(|l| l.len()));
        f.finir().await;
        let (mut l, agent) = a.unwrap_or_else(|| panic!("cookies non trouvés, {etat}"));
        l.sort();
        assert_eq!(l, [("csrftoken", "jeton"), ("sessionid", "1000%3AAbCdEfGhIjKlMn%3A12")].map(|(n, v)| (n.into(), v.into())));
        assert!(agent.contains("Chrome/"), "{agent}");
        assert!(!profil.exists(), "le profil contient une session : il doit disparaître");
    }
}
