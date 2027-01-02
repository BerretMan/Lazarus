//! Folders of the application. On desktop they come from `dirs`; on Android the host calls `init` with the app's
//! private folder (`internal_data_path`).
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub struct Dirs {
    pub config: PathBuf,
    pub cache: PathBuf,
    pub data: PathBuf,
    pub home: Option<PathBuf>,
}

impl Dirs {
    /// Everything under a single root (Android: `files/`).
    pub fn under(root: PathBuf) -> Self {
        Self { config: root.join("config"), cache: root.join("cache"), data: root.join("data"), home: None }
    }
}

static DIRS: OnceLock<Dirs> = OnceLock::new();

/// To be called once at start (mandatory on Android, optional on desktop).
pub fn init(d: Dirs) {
    let _ = DIRS.set(d);
}

pub fn config_dir() -> Option<PathBuf> {
    DIRS.get().map(|d| d.config.clone()).or_else(sys_config)
}
pub fn cache_dir() -> Option<PathBuf> {
    DIRS.get().map(|d| d.cache.clone()).or_else(sys_cache)
}
pub fn data_dir() -> Option<PathBuf> {
    DIRS.get().map(|d| d.data.clone()).or_else(sys_data)
}
pub fn home_dir() -> Option<PathBuf> {
    match DIRS.get() {
        Some(d) => d.home.clone(),
        None => sys_home(),
    }
}

type Guard = Box<dyn Fn(Option<&str>) + Send + Sync>;
static GUARD: OnceLock<Guard> = OnceLock::new();

/// Provided by Android, which otherwise cuts the connections of an app that went to the background.
pub fn set_guard(f: impl Fn(Option<&str>) + Send + Sync + 'static) {
    let _ = GUARD.set(Box::new(f));
}

/// Stays active while the user copies this code into another app; `None`: it is over.
pub fn keep_active(code: Option<&str>) {
    if let Some(f) = GUARD.get() {
        f(code);
    }
}

/// Sign-in page of a network, shown on top of the application. Provided by Android; on PC, it is a real browser.
pub trait WebPage: Send + Sync {
    /// Without any cookie from a previous connection.
    fn open(&self, url: &str);
    fn closed(&self) -> bool;
    /// Address of the page once loaded, empty before.
    fn address(&self) -> String;
    /// Cookies sent to this address, in the form `name=value; name=value`.
    fn cookies(&self, url: &str) -> String;
    /// Result in JSON. Blocks.
    fn evaluate(&self, js: &str) -> Option<String>;
    /// Closes and erases its cookies.
    fn close(&self);
}

/// Encryption by a key that the system keeps. Provided by Android; on PC, it is the session's keyring.
pub trait Vault: Send + Sync {
    fn seal(&self, plain: &str) -> Option<String>;
    fn open(&self, sealed: &str) -> Option<String>;
}

static PAGE: OnceLock<Box<dyn WebPage>> = OnceLock::new();
static VAULT: OnceLock<Box<dyn Vault>> = OnceLock::new();

pub fn set_page_web(p: impl WebPage + 'static) {
    let _ = PAGE.set(Box::new(p));
}

pub fn web_page() -> Option<&'static dyn WebPage> {
    PAGE.get().map(|p| &**p)
}

pub fn set_vault(c: impl Vault + 'static) {
    let _ = VAULT.set(Box::new(c));
}

pub fn vault() -> Option<&'static dyn Vault> {
    VAULT.get().map(|c| &**c)
}

type Mic = Box<dyn Fn(bool) + Send + Sync>;
static MIC: OnceLock<Mic> = OnceLock::new();

/// Provided by Android, which otherwise cuts the microphone of an app that went to the background.
pub fn set_mic_guard(f: impl Fn(bool) + Send + Sync + 'static) {
    let _ = MIC.set(Box::new(f));
}

/// A call starts (true) or ends.
pub fn keep_mic(yes: bool) {
    if let Some(f) = MIC.get() {
        f(yes);
    }
}

/// The user's Downloads folder; none on Android.
pub fn downloads() -> Option<PathBuf> {
    #[cfg(not(target_os = "android"))]
    return dirs::download_dir().or_else(dirs::home_dir);
    #[cfg(target_os = "android")]
    None
}

#[cfg(not(target_os = "android"))]
fn sys_config() -> Option<PathBuf> {
    dirs::config_dir()
}
#[cfg(not(target_os = "android"))]
fn sys_cache() -> Option<PathBuf> {
    dirs::cache_dir()
}
#[cfg(not(target_os = "android"))]
fn sys_data() -> Option<PathBuf> {
    dirs::data_dir()
}
#[cfg(not(target_os = "android"))]
fn sys_home() -> Option<PathBuf> {
    dirs::home_dir()
}
#[cfg(target_os = "android")]
fn sys_config() -> Option<PathBuf> {
    None
}
#[cfg(target_os = "android")]
fn sys_cache() -> Option<PathBuf> {
    None
}
#[cfg(target_os = "android")]
fn sys_data() -> Option<PathBuf> {
    None
}
#[cfg(target_os = "android")]
fn sys_home() -> Option<PathBuf> {
    None
}
