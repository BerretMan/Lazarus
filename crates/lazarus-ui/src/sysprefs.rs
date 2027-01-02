//! Display preferences of the system: light/dark appearance, high contrast, text size. HIG `dark-mode.md` (no
//! appearance setting specific to the app), `accessibility.md › Vision` (enlarge text by at least 200%, increased
//! contrast).
//!
//! Android provides the values through JNI (`set_provider`); on PC, we query GNOME (`gsettings`) in a background
//! thread. `LAZARUS_THEME=dark|light` forces the appearance (tests, screenshots).
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prefs {
    /// Font scale of the system (1.0 = normal).
    pub font_scale: f32,
    /// `Some(true)` = dark appearance requested, `Some(false)` = light, `None` = unknown.
    pub dark: Option<bool>,
    pub high_contrast: bool,
}

type Provider = Box<dyn Fn() -> Prefs + Send + Sync>;
static PROVIDER: OnceLock<Provider> = OnceLock::new();

pub fn set_provider(f: impl Fn() -> Prefs + Send + Sync + 'static) {
    let _ = PROVIDER.set(Box::new(f));
}

// Desktop: 0 unknown, 1 dark, 2 light.
static DESK_DARK: AtomicU8 = AtomicU8::new(0);
static DESK_HC: AtomicBool = AtomicBool::new(false);

/// Starts the periodic query of GNOME (PC only, no effect if `gsettings` is missing).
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
