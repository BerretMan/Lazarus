//! System clipboard provided by the host (Android: `ClipboardManager` through JNI).
//!
//! On Android with `NativeActivity`, there is no `InputConnection`: the keyboard's “Paste” never reaches the app and
//! egui-winit has no clipboard. So the app shows its own “Paste” badge and sends egui's copies to the system itself.
use std::sync::OnceLock;

type Get = Box<dyn Fn() -> Option<String> + Send + Sync>;
type Set = Box<dyn Fn(&str) + Send + Sync>;
static PROVIDER: OnceLock<(Get, Set)> = OnceLock::new();

pub fn set_provider(get: impl Fn() -> Option<String> + Send + Sync + 'static, set: impl Fn(&str) + Send + Sync + 'static) {
    let _ = PROVIDER.set((Box::new(get), Box::new(set)));
}

/// True if the host provides its own clipboard (Android).
pub fn native() -> bool {
    PROVIDER.get().is_some()
}

pub fn get() -> Option<String> {
    PROVIDER.get().and_then(|(g, _)| g()).filter(|s| !s.is_empty())
}

pub fn set(text: &str) {
    if let Some((_, s)) = PROVIDER.get() {
        s(text);
    }
}
