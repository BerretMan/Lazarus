//! Extensions: parts of Lazarus that can be switched off, and modules that can be added.
//!
//! A module is a Rust program compiled to WebAssembly (kit: `lazarus-extension`). It receives no host function: no network,
//! no files, no clock. It turns a text into another one, or an event into a list of actions, with its time and memory
//! counted. Lazarus then carries out the actions it has declared, and only those (`network`).
mod manifest;
pub mod network;
mod sandbox;

pub use manifest::{Manifest, NetworkInfo, ThemeInfo};

use crate::base::Base;
use crate::model::Network;
use lazarus_extension::{Action, Event, Extension};
use rusqlite::Result as Res;
use sandbox::Sandbox;
use std::collections::HashMap;
use std::sync::Arc;

/// Parts of Lazarus one can do without.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Feature {
    Gifs,
    Voice,
    Calls,
    Links,
}

impl Feature {
    pub const ALL: [Feature; 4] = [Feature::Gifs, Feature::Voice, Feature::Calls, Feature::Links];

    /// Stored in the base: never change it.
    fn id(self) -> &'static str {
        match self {
            Feature::Gifs => "lazarus.gifs",
            Feature::Voice => "lazarus.vocaux",
            Feature::Calls => "lazarus.appels",
            Feature::Links => "lazarus.liens",
        }
    }
}

#[derive(Clone, Copy)]
enum Moment {
    Send,
    Display,
}

/// A running extension.
trait Engine: Send {
    /// `None`: text unchanged.
    fn text(&mut self, m: Moment, text: &str) -> Result<Option<String>, String>;
    fn event(&mut self, e: Event) -> Result<Vec<Action>, String>;
}

/// Starts a fresh instance. The network part has its own, so that it never shares memory with the one that reads the
/// texts of the other networks.
type Starter = Arc<dyn Fn() -> Result<Box<dyn Engine>, String> + Send + Sync>;

/// Extension that comes with Lazarus: same Rust code as its module, without the interpreter.
struct Native<E>(E);

impl<E: Extension + Send> Engine for Native<E> {
    fn text(&mut self, m: Moment, text: &str) -> Result<Option<String>, String> {
        Ok(match m {
            Moment::Send => self.0.on_send(text),
            Moment::Display => self.0.on_display(text),
        })
    }

    fn event(&mut self, e: Event) -> Result<Vec<Action>, String> {
        Ok(self.0.on_event(e))
    }
}

const MAX_MODULE: usize = 4 << 20;
const MAX_TEXT: usize = 64 << 10;

/// Reads a chosen file, without loading what would be refused for its size.
pub fn read_module(p: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut o = vec![];
    let r = std::fs::File::open(p).and_then(|f| f.take(MAX_MODULE as u64 + 1).read_to_end(&mut o));
    r.map(|_| o).map_err(|_| "This file can't be read.".into())
}

/// Address of the file itself. A GitHub page showing a file leads to a web page: go straight to its content.
fn address(link: &str) -> Result<reqwest::Url, String> {
    let l = link.trim();
    let l = if l.contains("://") { l.to_string() } else { format!("https://{l}") };
    let mut u = reqwest::Url::parse(&l).map_err(|_| "This link isn't valid.")?;
    if u.scheme() != "https" {
        return Err("The link must start with https://.".into());
    }
    if u.host_str() == Some("github.com") && u.path_segments().is_some_and(|mut s| s.nth(2) == Some("blob")) {
        u.set_path(&u.path().replacen("/blob/", "/raw/", 1));
    }
    Ok(u)
}

/// Module of an extension at this address. Nothing is installed: next comes `Extensions::read`, then the person decides.
pub async fn download(link: &str) -> Result<Vec<u8>, String> {
    use reqwest::redirect::Policy;
    let unreachable = |_| "Download failed. Check the link and your connection.".to_string();
    let follow = Policy::custom(|a| if a.url().scheme() == "https" && a.previous().len() < 6 { a.follow() } else { a.stop() });
    let wait = std::time::Duration::from_secs(40);
    let http = crate::net::client_builder().user_agent("Lazarus").redirect(follow).timeout(wait).build().map_err(unreachable)?;
    let mut r = http.get(address(link)?).send().await.map_err(unreachable)?;
    if !r.status().is_success() {
        return Err(format!("There is no file at this address (answer {}).", r.status().as_u16()));
    }
    let mut o = vec![];
    while let Some(c) = r.chunk().await.map_err(unreachable)? {
        o.extend_from_slice(&c);
        if o.len() > MAX_MODULE {
            return Err(sandbox::TOO_BIG.into());
        }
        // A module always starts like this: no need to load a whole web page.
        if o.len() >= 4 && !o.starts_with(b"\0asm") {
            return Err("This link leads to a page, not to a .wasm file.".into());
        }
    }
    Ok(o)
}

pub struct Installed {
    pub id: String,
    pub info: Manifest,
    pub active: bool,
    /// Comes with Lazarus: it can be switched off, but not removed.
    pub bundled: bool,
    engine: Box<dyn Engine>,
    starter: Starter,
}

/// Extension that has been read, waiting for the person to agree.
pub struct Candidate {
    pub info: Manifest,
    /// Version already installed, which it will replace.
    pub replaces: Option<String>,
    module: Vec<u8>,
    sandbox: Sandbox,
}

impl Candidate {
    /// The one it will have once installed.
    pub fn id(&self) -> String {
        manifest::identifier(&self.info.name)
    }
}

#[derive(Default)]
pub struct Extensions {
    off: Vec<Feature>,
    all: Vec<Installed>,
    /// Texts already prepared for display. A thread is read again at each message received.
    shown: HashMap<String, Option<String>>,
    failures: Vec<String>,
}

/// Name of the setting, and its values, as older versions wrote them.
fn setting(id: &str) -> String {
    format!("extension:{id}")
}
const ON: &str = "oui";
const OFF: &str = "non";

fn bundled<E: Extension + Send>() -> Installed {
    let info = Manifest::of(&E::INFO).expect("manifest of a bundled extension");
    let id = format!("lazarus.{}", manifest::identifier(&info.name));
    let starter: Starter = Arc::new(|| Ok(Box::new(Native(E::default()))));
    Installed { id, info, active: false, bundled: true, engine: Box::new(Native(E::default())), starter }
}

fn from_module(id: String, info: Manifest, sandbox: Sandbox, module: Vec<u8>) -> Installed {
    let module: Arc<[u8]> = module.into();
    let starter: Starter = Arc::new(move || Ok(Box::new(Sandbox::open(&module)?.1)));
    Installed { id, info, active: false, bundled: false, engine: Box::new(sandbox), starter }
}

impl Extensions {
    pub fn load(b: &Base) -> Res<Self> {
        let mut off = vec![];
        for f in Feature::ALL {
            if b.setting(&setting(f.id()))?.as_deref() == Some(OFF) {
                off.push(f);
            }
        }
        let mut all = vec![bundled::<extension_latex::Latex>(), bundled::<extension_matrix::Matrix>()];
        for (id, module) in b.extensions()? {
            match Sandbox::open(&module) {
                Ok((info, s)) => all.push(from_module(id, info, s, module)),
                // Contract changed since: it stays visible, so that it can be removed.
                Err(e) => {
                    let info = Manifest { name: id.clone(), description: e.clone(), ..Default::default() };
                    let starter: Starter = Arc::new(move || Err(e.clone()));
                    all.push(Installed { id, info, active: false, bundled: false, engine: Box::new(Lost), starter });
                }
            }
        }
        for u in &mut all {
            u.active = b.setting(&setting(&u.id))?.as_deref() == Some(ON);
        }
        Ok(Self { off, all, shown: HashMap::new(), failures: vec![] })
    }

    pub fn has(&self, f: Feature) -> bool {
        !self.off.contains(&f)
    }

    pub fn all(&self) -> &[Installed] {
        &self.all
    }

    /// Themes of the active extensions.
    pub fn themes(&self) -> impl Iterator<Item = &ThemeInfo> {
        self.all.iter().filter(|u| u.active).flat_map(|u| &u.info.themes)
    }

    pub fn set_feature(&mut self, b: &Base, f: Feature, on: bool) -> Res<()> {
        self.off.retain(|c| *c != f);
        if !on {
            self.off.push(f);
        }
        b.set_setting(&setting(f.id()), if on { ON } else { OFF })
    }

    pub fn set_active(&mut self, b: &Base, id: &str, on: bool) -> Res<()> {
        self.shown.clear();
        if let Some(u) = self.all.iter_mut().find(|u| u.id == id) {
            u.active = on;
        }
        b.set_setting(&setting(id), if on { ON } else { OFF })
    }

    pub fn read(&self, module: Vec<u8>) -> Result<Candidate, String> {
        let (info, sandbox) = Sandbox::open(&module)?;
        let id = manifest::identifier(&info.name);
        let replaces = self.all.iter().find(|u| u.id == id).map(|u| u.info.version.clone());
        Ok(Candidate { info, replaces, module, sandbox })
    }

    /// Installs, or replaces the one with the same name, and switches it on.
    pub fn install(&mut self, b: &Base, c: Candidate) -> Res<()> {
        let id = manifest::identifier(&c.info.name);
        b.put_away_extension(&id, &c.module)?;
        let u = from_module(id.clone(), c.info, c.sandbox, c.module);
        match self.all.iter_mut().find(|u| u.id == id) {
            Some(x) => *x = u,
            None => self.all.push(u),
        }
        self.set_active(b, &id, true)
    }

    /// `network::apply` then closes its network; `network::forget` erases it.
    pub fn remove(&mut self, b: &Base, id: &str) -> Res<()> {
        self.shown.clear();
        self.all.retain(|u| u.bundled || u.id != id);
        b.remove_extension(id)?;
        b.set_setting(&setting(id), "")
    }

    /// Text as it will be sent; `None` if it is sent as written.
    pub fn on_send(&mut self, text: &str) -> Option<String> {
        self.pass(Moment::Send, text)
    }

    /// Text as it is shown; `None` if it is shown as written.
    pub fn on_display(&mut self, text: &str) -> Option<String> {
        if !self.all.iter().any(|u| u.active && u.info.text) {
            return None;
        }
        if let Some(r) = self.shown.get(text) {
            return r.clone();
        }
        if self.shown.len() > 4000 {
            self.shown.clear();
        }
        let r = self.pass(Moment::Display, text);
        self.shown.insert(text.into(), r.clone());
        r
    }

    /// One after the other. The one that fails stops there: it would fail at every letter typed.
    fn pass(&mut self, m: Moment, text: &str) -> Option<String> {
        if text.trim().is_empty() || text.len() > MAX_TEXT {
            return None;
        }
        let mut t: Option<String> = None;
        for u in self.all.iter_mut().filter(|u| u.active && u.info.text) {
            match u.engine.text(m, t.as_deref().unwrap_or(text)) {
                // A message doesn't disappear because an extension emptied it.
                Ok(Some(n)) if !n.trim().is_empty() => t = Some(n),
                Ok(_) => {}
                Err(e) => {
                    log::warn!("extension {}: {e}", u.id);
                    u.active = false;
                    self.failures.push(u.id.clone());
                }
            }
        }
        t.filter(|t| t != text)
    }

    /// Names of those that have just failed, now switched off.
    pub fn failures(&mut self, b: &Base) -> Res<Vec<String>> {
        let ids = std::mem::take(&mut self.failures);
        for id in &ids {
            self.set_active(b, id, false)?;
        }
        Ok(self.all.iter().filter(|u| ids.contains(&u.id)).map(|u| u.info.name.clone()).collect())
    }
}

impl Installed {
    /// The network it adds, whether it is active or not.
    pub fn network(&self) -> Option<Network> {
        self.info.network.as_ref().map(|_| Network::Extension(crate::model::permanent(&network::key(&self.id))))
    }
}

/// Made for another version of Lazarus.
struct Lost;

impl Engine for Lost {
    fn text(&mut self, _: Moment, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn event(&mut self, _: Event) -> Result<Vec<Action>, String> {
        Ok(vec![])
    }
}

#[cfg(test)]
mod tests;
