//! Signing in through a real browser window, on a brand new disposable profile: the user identifies themselves on the
//! network's website, Lazarus never sees their password and doesn't touch their usual profile.
use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use lazarus_core::connector::{Command, ConnectionState, Emitter};
use lazarus_core::driver::{Orders, failure};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Child;

/// All from the Chromium family: cookies are stored in the same way.
const KNOWN_ONES: [&str; 7] =
    ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "brave-browser", "microsoft-edge", "vivaldi"];
/// Public key, the same everywhere: with `--password-store=basic`, Chromium merely scrambles its cookies.
const KEY: [u8; 16] = [0xfd, 0x62, 0x1f, 0xe5, 0xa2, 0xb4, 0x02, 0x53, 0x9d, 0xfa, 0x14, 0x7c, 0xa9, 0x27, 0x27, 0x78];

/// A usable browser. Those from Snap and Flatpak can't write in our folder.
pub fn find_it() -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    KNOWN_ONES.iter().find_map(|n| {
        std::env::split_paths(&paths).map(|d| d.join(n)).find(|p| {
            let real_one = p.canonicalize().unwrap_or_default();
            real_one.is_file() && !real_one.starts_with("/snap") && !real_one.ends_with("snap") && !wrapped_by_snap(&real_one)
        })
    })
}

/// Ubuntu ships a small `chromium-browser` script that only launches the Snap version.
fn wrapped_by_snap(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.len() < 8192) && std::fs::read_to_string(p).is_ok_and(|t| t.contains("/snap/bin"))
}

pub struct Fenetre {
    child: Child,
    program: PathBuf,
    profile_info: PathBuf,
}

impl Fenetre {
    fn launch(program: &Path, profile_info: PathBuf, args: &[&str]) -> Result<Self, String> {
        let _ = std::fs::remove_dir_all(&profile_info);
        let mut d = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut d, 0o700);
        d.create(&profile_info).map_err(|e| e.to_string())?;
        let child = Self::start(program, &profile_info, args)?;
        Ok(Self { child, program: program.into(), profile_info })
    }

    fn start(program: &Path, profile_info: &Path, args: &[&str]) -> Result<Child, String> {
        tokio::process::Command::new(program)
            .arg(format!("--user-data-dir={}", profile_info.display()))
            .args([
                "--password-store=basic",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-sync",
                "--hide-crash-restore-bubble",
            ])
            // Otherwise the session may be bound to this browser, and its cookies refused elsewhere.
            .arg("--disable-features=DeviceBoundSessions,EnableBoundSessionCredentials")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("The browser won't open: {e}"))
    }

    /// Opens the window again on `page`, the user being already signed in, and runs `script` in it once it has reached
    /// `host`. Returns its result and the cookies of `host`. The browser can only be driven during those few seconds:
    /// the user signed in in an ordinary window.
    #[cfg(feature = "google")]
    pub async fn run_it(&mut self, page: &str, host: &str, script: &str) -> Result<(serde_json::Value, Vec<CookieJarEntry>), String> {
        let _ = self.child.kill().await;
        let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
        let drivable = format!("--remote-debugging-port={port}");
        self.child = Self::start(&self.program, &self.profile_info, &[&drivable, "--window-size=520,420", page])?;
        tokio::select! {
            r = steering::run_it(port, host, script) => r,
            _ = self.child.wait() => Err("The window was closed.".into()),
            () = tokio::time::sleep(Duration::from_secs(75)) => Err("The browser didn't answer in time.".into()),
        }
    }

    pub fn closed(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }

    pub fn cookies(&self, sites: &[&str]) -> rusqlite::Result<Vec<(String, String)>> {
        // A copy: the browser writes in the original.
        let copy = self.profile_info.join("lazarus-cookies");
        let source = ["Default/Cookies", "Default/Network/Cookies"].map(|n| self.profile_info.join(n));
        let Some(source) = source.iter().find(|s| s.exists()) else { return Ok(vec![]) };
        if std::fs::copy(source, &copy).is_err() {
            return Ok(vec![]);
        }
        let cx = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let version: i64 = cx.query_row("SELECT CAST(value AS INTEGER) FROM meta WHERE key='version'", [], |r| r.get(0))?;
        let mut s = cx.prepare("SELECT host_key,name,value,encrypted_value FROM cookies")?;
        let l = s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get::<_, Vec<u8>>(3)?)))?;
        let mut cookies = vec![];
        for x in l {
            let (site, name, plain, code) = x?;
            if sites.contains(&site.as_str())
                && let Some(v) = if plain.is_empty() { decrypt(&code, version) } else { Some(plain) }
            {
                cookies.push((name, v));
            }
        }
        Ok(cookies)
    }

    /// The name under which this browser presents itself to sites: only its major version is in it.
    pub fn agent(&self) -> Option<String> {
        let v = std::fs::read_to_string(self.profile_info.join("Last Version")).ok()?;
        let v = v.split('.').next().filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))?;
        Some(format!("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{v}.0.0.0 Safari/537.36"))
    }

    /// Closes the window and erases its profile, which contains a copy of the session.
    pub async fn finish(mut self) {
        let _ = self.child.kill().await;
        // Its secondary processes may still write for a moment.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.profile_info).is_ok() || !self.profile_info.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        log::warn!("browser: sign-in profile not deleted");
    }
}

impl Drop for Fenetre {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.profile_info);
    }
}

/// Name and value.
pub type CookieJarEntry = (String, String);

/// Opens `page` and waits until `read` finds the session. `None`: the user gives up.
pub async fn sign_in<T>(
    at_where: (&Path, PathBuf, &str),
    help: &str,
    orders: &mut Orders,
    e: &Emitter,
    read: impl Fn(&Fenetre) -> Option<T>,
) -> Result<Option<T>, String> {
    let Some((x, f)) = await_it(at_where, help, orders, e, read).await? else { return Ok(None) };
    f.finish().await;
    Ok(Some(x))
}

/// Like `sign_in`, but also returns the window, to be closed with `finish`.
pub async fn await_it<T>(
    (program, profile_info, page): (&Path, PathBuf, &str),
    help: &str,
    orders: &mut Orders,
    e: &Emitter,
    read: impl Fn(&Fenetre) -> Option<T>,
) -> Result<Option<(T, Fenetre)>, String> {
    let mut f = Fenetre::launch(program, profile_info, &[page])?;
    e.state(ConnectionState::Elsewhere { help: help.into() });
    let r = loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                // The order matters: on closing, the browser writes its last cookies and then stops.
                let closed = f.closed();
                if let Some(x) = read(&f) {
                    break Ok(Some(x));
                }
                if closed {
                    break Err("The window was closed before you signed in.".to_string());
                }
            }
            c = orders.recv() => match c {
                None | Some(Command::Disconnect) => break Ok(None),
                Some(Command::Send { conv, local, .. }) => failure(e, conv, local),
                Some(_) => {}
            }
        }
    };
    e.state(ConnectionState::InProgress);
    match r {
        Ok(Some(x)) => Ok(Some((x, f))),
        r => {
            f.finish().await;
            r.map(|_| None)
        }
    }
}

/// Chromium's debugging protocol, on the computer itself.
#[cfg(feature = "google")]
mod steering {
    use super::CookieJarEntry;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use std::time::Duration;
    use tokio::net::TcpStream;
    use tokio_websockets::{ClientBuilder, MaybeTlsStream, Message, WebSocketStream};

    struct Page(WebSocketStream<MaybeTlsStream<TcpStream>>, u64);

    impl Page {
        async fn ask_for(&mut self, method: &str, params: Value) -> Result<Value, String> {
            self.1 += 1;
            let m = json!({"id": self.1, "method": method, "params": params}).to_string();
            self.0.send(Message::text(m)).await.map_err(|e| e.to_string())?;
            while let Some(m) = self.0.next().await {
                let m = m.map_err(|e| e.to_string())?;
                let Some(mut v) = m.as_text().and_then(|t| serde_json::from_str::<Value>(t).ok()) else { continue };
                if v["id"] == self.1 {
                    return if v["error"].is_null() { Ok(v["result"].take()) } else { Err(format!("browser: {}", v["error"]["message"])) };
                }
            }
            Err("The window was closed.".into())
        }

        async fn evaluate(&mut self, script: &str) -> Result<Value, String> {
            let p = json!({"expression": script, "awaitPromise": true, "returnByValue": true});
            let mut r = self.ask_for("Runtime.evaluate", p).await?;
            if r["exceptionDetails"].is_null() { Ok(r["result"]["value"].take()) } else { Err("The page's script failed.".into()) }
        }
    }

    /// Address to drive the page, once it has reached `host`.
    async fn find_it(port: u16, host: &str) -> Result<String, String> {
        let c = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().map_err(|e| e.to_string())?;
        let beginning = format!("https://{host}/web/");
        loop {
            // Refuses the connection while the browser is starting.
            if let Ok(r) = c.get(format!("http://127.0.0.1:{port}/json")).send().await
                && let Ok(l) = r.json::<Vec<Value>>().await
                && let Some(p) = l.iter().find(|p| p["type"] == "page" && p["url"].as_str().is_some_and(|u| u.starts_with(&beginning)))
                && let Some(u) = p["webSocketDebuggerUrl"].as_str()
            {
                return Ok(u.into());
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    pub async fn run_it(port: u16, host: &str, script: &str) -> Result<(Value, Vec<CookieJarEntry>), String> {
        let address = find_it(port, host).await?;
        let b = ClientBuilder::new().uri(&address).map_err(|e| e.to_string())?;
        let mut p = Page(b.connect().await.map_err(|e| e.to_string())?.0, 0);
        // Right after opening, the page is still empty, or being replaced: an error is then a passing one. The caller's
        // timeout bounds the wait.
        while !matches!(p.evaluate("document.readyState === 'complete' && !!document.body?.innerText").await, Ok(Value::Bool(true))) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let r = p.evaluate(script).await?;
        let c = p.ask_for("Network.getCookies", json!({"urls": [format!("https://{host}/")]})).await?;
        let text = |c: &Value, k: &str| c[k].as_str().unwrap_or_default().to_string();
        Ok((r, c["cookies"].as_array().into_iter().flatten().map(|c| (text(c, "name"), text(c, "value"))).collect()))
    }
}

fn decrypt(code: &[u8], version: i64) -> Option<String> {
    let mut b = code.strip_prefix(b"v10")?.to_vec();
    let plain = cbc::Decryptor::<aes::Aes128>::new(&KEY.into(), &[b' '; 16].into()).decrypt_padded::<Pkcs7>(&mut b).ok()?;
    // Since version 24, a fingerprint of the site comes before the value.
    let plain = if version >= 24 { plain.get(32..)? } else { plain };
    String::from_utf8(plain.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Google's code runs in the reopened window. Without an account, it stops at reading the address.
    #[cfg(feature = "google")]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a browser, a screen and the Internet"]
    async fn script_in_the_page() {
        let p = find_it().expect("browser");
        let profile_info = std::env::temp_dir().join(format!("lazarus-pilote-{}", std::process::id()));
        let page = "https://messages.google.com/web/config";
        let mut f = Fenetre::launch(&p, profile_info.clone(), &[page]).unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        let script = include_str!("google/attestation.js");
        let r = f.run_it(page, "messages.google.com", script).await;
        // The same page, with a dummy address: a proof that is of no value for any account.
        let dummy = script.replace("config[4]?.[1]", "\"essai@example.com\"");
        let s = f.run_it(page, "messages.google.com", &dummy).await;
        f.finish().await;
        let (v, cookies) = r.unwrap();
        assert!(v["botguard_token"].as_str().unwrap().contains("missing email"), "{v}");
        assert!(cookies.iter().any(|c| c.0 == "NID"));
        let v: serde_json::Value = serde_json::from_str(s.unwrap().0["botguard_token"].as_str().unwrap()).unwrap();
        assert!(v["token"].as_str().is_some_and(|t| t.len() > 500), "{}", v["error"]);
        assert!(!profile_info.exists());
    }

    /// With the real browser of the machine, on a local site: without a browser, nothing to check.
    #[tokio::test(flavor = "multi_thread")]
    async fn browser_cookies() {
        let Some(p) = find_it() else { return eprintln!("no browser: test skipped") };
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
        let profile_info = std::env::temp_dir().join(format!("lazarus-nav-{}", std::process::id()));
        let mut f = Fenetre::launch(&p, profile_info.clone(), &["--headless=new", &url]).unwrap();
        let mut a = None;
        for _ in 0..90 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            a = f.cookies(&["127.0.0.1"]).ok().filter(|l| l.len() == 2).zip(f.agent());
            if a.is_some() {
                break;
            }
        }
        let state = format!("{} closed: {}, cookies: {:?}", p.display(), f.closed(), f.cookies(&["127.0.0.1"]).map(|l| l.len()));
        f.finish().await;
        let (mut l, agent) = a.unwrap_or_else(|| panic!("cookies not found, {state}"));
        l.sort();
        assert_eq!(l, [("csrftoken", "jeton"), ("sessionid", "1000%3AAbCdEfGhIjKlMn%3A12")].map(|(n, v)| (n.into(), v.into())));
        assert!(agent.contains("Chrome/"), "{agent}");
        assert!(!profile_info.exists(), "the profile contains a session: it must disappear");
    }
}
