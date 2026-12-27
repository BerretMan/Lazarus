//! Répertoires de l'application. Sur desktop ils viennent de `dirs` ; sur Android
//! l'hôte appelle `init` avec le dossier privé de l'appli (`internal_data_path`).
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
    /// Tout sous une seule racine (Android : `files/`).
    pub fn under(root: PathBuf) -> Self {
        Self { config: root.join("config"), cache: root.join("cache"), data: root.join("data"), home: None }
    }
}

static DIRS: OnceLock<Dirs> = OnceLock::new();

/// À appeler une fois au démarrage (obligatoire sur Android, facultatif sur desktop).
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

type Garde = Box<dyn Fn(Option<&str>) + Send + Sync>;
static GARDE: OnceLock<Garde> = OnceLock::new();

/// Fourni par Android, qui coupe sinon les connexions d'une appli passée à l'arrière-plan.
pub fn set_garde(f: impl Fn(Option<&str>) + Send + Sync + 'static) {
    let _ = GARDE.set(Box::new(f));
}

/// Reste actif pendant que l'utilisateur recopie ce code dans une autre appli ; `None` : c'est fini.
pub fn garder_actif(code: Option<&str>) {
    if let Some(f) = GARDE.get() {
        f(code);
    }
}

type Micro = Box<dyn Fn(bool) + Send + Sync>;
static MICRO: OnceLock<Micro> = OnceLock::new();

/// Fourni par Android, qui coupe sinon le micro d'une appli passée à l'arrière-plan.
pub fn set_garde_micro(f: impl Fn(bool) + Send + Sync + 'static) {
    let _ = MICRO.set(Box::new(f));
}

/// Un appel commence (vrai) ou se termine.
pub fn garder_micro(oui: bool) {
    if let Some(f) = MICRO.get() {
        f(oui);
    }
}

/// Dossier Téléchargements de l'utilisateur ; aucun sur Android.
pub fn telechargements() -> Option<PathBuf> {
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
