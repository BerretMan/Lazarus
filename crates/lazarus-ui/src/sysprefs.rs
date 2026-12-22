//! Préférences d'affichage du système : apparence claire/sombre, contraste élevé, taille du texte.
//! HIG `dark-mode.md` (pas de réglage d'apparence propre à l'appli), `accessibility.md › Vision`
//! (agrandir le texte d'au moins 200 %, contraste renforcé).
//!
//! Android fournit les valeurs par JNI (`set_provider`) ; sur PC, on interroge GNOME (`gsettings`)
//! dans un fil d'arrière-plan. `LAZARUS_THEME=dark|light` force l'apparence (tests, captures).
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prefs {
    /// Échelle de police du système (1,0 = normale).
    pub font_scale: f32,
    /// `Some(true)` = apparence sombre demandée, `Some(false)` = claire, `None` = inconnue.
    pub dark: Option<bool>,
    pub high_contrast: bool,
}

type Provider = Box<dyn Fn() -> Prefs + Send + Sync>;
static PROVIDER: OnceLock<Provider> = OnceLock::new();

pub fn set_provider(f: impl Fn() -> Prefs + Send + Sync + 'static) {
    let _ = PROVIDER.set(Box::new(f));
}

// Bureau : 0 inconnu, 1 sombre, 2 clair.
static DESK_DARK: AtomicU8 = AtomicU8::new(0);
static DESK_HC: AtomicBool = AtomicBool::new(false);

/// Lance l'interrogation périodique de GNOME (PC seulement, sans effet si `gsettings` est absent).
pub fn start_desktop_watch() {
    #[cfg(not(target_os = "android"))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let _ = std::thread::Builder::new().name("sysprefs".into()).spawn(|| {
                loop {
                    if let Some(v) = gsettings("org.gnome.desktop.interface", "color-scheme") {
                        DESK_DARK.store(if v.contains("prefer-dark") { 1 } else { 2 }, Ordering::Relaxed);
                    }
                    if let Some(v) = gsettings("org.gnome.desktop.a11y.interface", "high-contrast") {
                        DESK_HC.store(v == "true", Ordering::Relaxed);
                    }
                    std::thread::sleep(std::time::Duration::from_secs(3));
                }
            });
        });
    }
}

#[cfg(not(target_os = "android"))]
fn gsettings(schema: &str, key: &str) -> Option<String> {
    let o = std::process::Command::new("gsettings").args(["get", schema, key]).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

pub fn current() -> Prefs {
    if let Some(p) = PROVIDER.get() {
        return p();
    }
    let forced = std::env::var("LAZARUS_THEME").ok().map(|v| v.to_lowercase());
    let dark = match forced.as_deref() {
        Some("dark") => Some(true),
        Some("light") => Some(false),
        _ => match DESK_DARK.load(Ordering::Relaxed) {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        },
    };
    Prefs {
        font_scale: 1.0,
        dark,
        high_contrast: DESK_HC.load(Ordering::Relaxed) || std::env::var("LAZARUS_HIGH_CONTRAST").is_ok_and(|v| v == "1"),
    }
}
