//! Choice of a file with the system's picker, provided by the host (Android). Elsewhere: `rfd`.
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, PoisonError};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WhatPart {
    Images,
    ImagesAndVideos,
    /// Any file: Android doesn't know the type of WebAssembly modules.
    File,
}

/// Blocks until the answer; `None` if nothing is chosen. The file is a copy to erase.
type Pick = Box<dyn Fn(WhatPart) -> Option<Result<PathBuf, String>> + Send + Sync>;
static HOST: OnceLock<Pick> = OnceLock::new();

pub fn set_provider(f: impl Fn(WhatPart) -> Option<Result<PathBuf, String>> + Send + Sync + 'static) {
    let _ = HOST.set(Box::new(f));
}

pub fn pick(q: WhatPart) -> Option<Result<PathBuf, String>> {
    HOST.get().and_then(|f| f(q))
}

/// Module of an extension. Blocks, like `pick`.
pub fn extension() -> Option<Result<Vec<u8>, String>> {
    #[cfg(target_os = "android")]
    let (p, copy) = match pick(WhatPart::File)? {
        Ok(p) => (p, true),
        Err(e) => return Some(Err(e)),
    };
    #[cfg(not(target_os = "android"))]
    let (p, copy) =
        (rfd::FileDialog::new().set_title("Choose an extension").add_filter("Lazarus extension", &["wasm"]).pick_file()?, false);
    let o = lazarus_core::extensions::read_module(&p);
    if copy {
        let _ = std::fs::remove_file(p);
    }
    Some(o)
}

static PROMPT: Mutex<Option<String>> = Mutex::new(None);

/// Link request from another device, opened from the phone's camera.
pub fn receive_request(t: String) {
    *PROMPT.lock().unwrap_or_else(PoisonError::into_inner) = Some(t);
}

pub fn prompt() -> Option<String> {
    PROMPT.lock().unwrap_or_else(PoisonError::into_inner).take()
}

type Received = Vec<Result<PathBuf, String>>;
static RECEIVED: Mutex<Received> = Mutex::new(vec![]);

/// Image sent by the keyboard (GIF, sticker). The file is a copy to erase.
pub fn receive(f: Result<PathBuf, String>) {
    RECEIVED.lock().unwrap_or_else(PoisonError::into_inner).push(f);
}

pub fn received() -> Received {
    std::mem::take(&mut RECEIVED.lock().unwrap_or_else(PoisonError::into_inner))
}
