//! System margins (status bar, navigation bar, notch, keyboard). The host (Android) provides a function that returns
//! them in physical pixels `[top, right, bottom, left]`; `App::raw_input_hook` passes them on to egui.
use std::sync::OnceLock;

type Provider = Box<dyn Fn() -> [f32; 4] + Send + Sync>;
static PROVIDER: OnceLock<Provider> = OnceLock::new();

pub fn set_provider(f: impl Fn() -> [f32; 4] + Send + Sync + 'static) {
    let _ = PROVIDER.set(Box::new(f));
}

pub fn current_px() -> Option<[f32; 4]> {
    PROVIDER.get().map(|f| f())
}
