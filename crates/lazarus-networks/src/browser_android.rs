//! On Android, the sign-in window is a web page inside the app (`WebPage.java`). Same contract as
//! `browser.rs`: new cookies on opening, erased on closing, password never read.
use lazarus_core::connector::{Command, ConnectionState, Emitter};
use lazarus_core::driver::{Orders, failure};
use lazarus_core::platform::{self, WebPage};
use serde_json::Value;
use std::time::Duration;

/// Name and value.
pub type CookieJarEntry = (String, String);

pub struct Fenetre(&'static dyn WebPage);

fn cookie_jar(t: &str) -> Vec<CookieJarEntry> {
    t.split(';').filter_map(|c| c.trim().split_once('=')).map(|(n, v)| (n.into(), v.into())).collect()
}

impl Fenetre {
    /// Those `host` would receive, parent domain included.
    pub fn cookies(&self, host: &str) -> Vec<CookieJarEntry> {
        cookie_jar(&self.0.cookies(&format!("https://{host}/")))
    }

    async fn evaluate(&self, script: String) -> Option<Value> {
        let p = self.0;
        // The page answers on the interface thread: don't block the network while waiting for it.
        let r = tokio::task::spawn_blocking(move || p.evaluate(&script)).await.ok()??;
        serde_json::from_str(&r).ok()
    }

    /// Runs `script` in the page, once it has reached `host`. Returns its result and the cookies of `host`.
    pub async fn run_it(&mut self, _page: &str, host: &str, script: &str) -> Result<(Value, Vec<CookieJarEntry>), String> {
        let beginning = format!("https://{host}/web/");
        let do_it = async {
            while !self.0.address().starts_with(&beginning)
                || self.evaluate("document.readyState === 'complete' && !!document.body?.innerText".into()).await != Some(Value::Bool(true))
            {
                if self.0.closed() {
                    return Err("The window was closed.".to_string());
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            // An Android page can't wait for a promise: its result is put down, then read back.
            let script = script.trim_end().trim_end_matches(';');
            self.evaluate(format!(
                "window.lazarus = null; ({script}).then(v => window.lazarus = {{v}}, () => window.lazarus = {{}}); true"
            ))
            .await;
            loop {
                match self.evaluate("window.lazarus".into()).await {
                    Some(Value::Object(mut o)) => {
                        let v = o.remove("v").ok_or("The page's script failed.")?;
                        return Ok((v, self.cookies(host)));
                    }
                    _ if self.0.closed() => return Err("The window was closed.".into()),
                    _ => tokio::time::sleep(Duration::from_millis(300)).await,
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(75), do_it).await.unwrap_or_else(|_| Err("The page didn't answer in time.".into()))
    }

    pub async fn finish(self) {}
}

impl Drop for Fenetre {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Opens `page` and waits until `read` finds the session. `None`: the user gives up.
pub async fn await_it<T>(
    page: &str,
    help: &str,
    orders: &mut Orders,
    e: &Emitter,
    read: impl Fn(&Fenetre) -> Option<T>,
) -> Result<Option<(T, Fenetre)>, String> {
    let Some(p) = platform::web_page() else { return Err("The sign-in page won't open.".into()) };
    p.open(page);
    let f = Fenetre(p);
    e.state(ConnectionState::Elsewhere { help: help.into() });
    let mut opened = false;
    let x = loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                if let Some(x) = read(&f) {
                    break x;
                }
                if f.0.closed() {
                    // Closed from the start: Android has nothing to show it with. Otherwise, it is the user who gives
                    // up.
                    return if opened { Ok(None) } else { Err("The sign-in page won't open. Update “Android System WebView”.".into()) };
                }
                opened = true;
            }
            c = orders.recv() => match c {
                None | Some(Command::Disconnect) => return Ok(None),
                Some(Command::Send { conv, local, .. }) => failure(e, conv, local),
                Some(_) => {}
            }
        }
    };
    e.state(ConnectionState::InProgress);
    Ok(Some((x, f)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Dummy page: `lazarus` is null at first, then the result.
    struct Page(Mutex<u32>);
    impl WebPage for Page {
        fn open(&self, _: &str) {}
        fn closed(&self) -> bool {
            false
        }
        fn address(&self) -> String {
            "https://messages.google.com/web/config".into()
        }
        fn cookies(&self, u: &str) -> String {
            assert_eq!(u, "https://messages.google.com/");
            "SID=a=b; OSID=c;vide=".into()
        }
        fn evaluate(&self, js: &str) -> Option<String> {
            if js.starts_with("document.") || js.contains(".then(") {
                return Some("true".into());
            }
            let mut n = self.0.lock().unwrap();
            *n += 1;
            Some(if *n < 3 { "null" } else { r#"{"v":{"botguard_token":"t"}}"# }.into())
        }
        fn close(&self) {}
    }

    #[tokio::test(start_paused = true)]
    async fn script_and_cookies() {
        let mut f = Fenetre(Box::leak(Box::new(Page(Mutex::new(0)))));
        let (v, l) = f.run_it("", "messages.google.com", "(async () => 1)()\n").await.unwrap();
        assert_eq!(v["botguard_token"], "t");
        assert_eq!(l, [("SID", "a=b"), ("OSID", "c"), ("vide", "")].map(|(n, v)| (n.into(), v.into())));
    }
}
