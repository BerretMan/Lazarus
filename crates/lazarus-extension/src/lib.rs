//! Kit for writing a Lazarus extension in Rust. Guide: `extensions/README.md`.
//!
//! ```
//! use lazarus_extension::{Extension, Info, export};
//!
//! #[derive(Default)]
//! struct Shout;
//!
//! impl Extension for Shout {
//!     const INFO: Info = Info {
//!         name: "Shout",
//!         description: "A message starting with \"!\" is sent in capitals.",
//!         version: "1.0",
//!         author: "Me",
//!         text: true,
//!         ..Info::EMPTY
//!     };
//!
//!     fn on_send(&mut self, text: &str) -> Option<String> {
//!         text.strip_prefix('!').map(str::to_uppercase)
//!     }
//! }
//!
//! export!(Shout);
//! ```

pub mod network;

pub use network::{Action, Attachment, Body, Event, Kind, Media, Network, Request};
/// So that an extension can read and write JSON without choosing a version of its own.
pub use serde_json as json;

use serde::Serialize;

/// Version of the contract between Lazarus and its extensions.
pub const CONTRACT: u32 = 2;

/// What Lazarus shows before installing. The name identifies the extension: installing it again replaces it.
/// Everything the extension needs is declared here; Lazarus refuses the rest.
#[derive(Serialize)]
pub struct Info {
    pub name: &'static str,
    pub description: &'static str,
    pub version: &'static str,
    pub author: &'static str,
    /// Reads and changes the text of messages (`on_send`, `on_display`), on every network.
    pub text: bool,
    /// Adds a network to Lazarus (`on_event`).
    pub network: Option<Network>,
    /// Adds themes to the settings.
    pub themes: &'static [Theme],
}

impl Info {
    /// For what an extension does not use: `..Info::EMPTY`.
    pub const EMPTY: Info = Info { name: "", description: "", version: "", author: "", text: false, network: None, themes: &[] };
}

/// Two colours (0xRRGGBB) are enough: Lazarus derives the light and dark versions, and keeps the text readable.
#[derive(Serialize)]
pub struct Theme {
    pub name: &'static str,
    /// Gives its tint to the surfaces. A grey gives neutral surfaces.
    pub surface: u32,
    /// Buttons, links and sent messages.
    pub accent: u32,
}

/// Every function has a default: write only those the extension needs, and declare them in `INFO`.
pub trait Extension: Default + 'static {
    const INFO: Info;

    /// Text being typed, as it will be sent. Called while typing: the result is shown before sending. `None` leaves it
    /// unchanged. Must be fast, and always give the same result for the same text.
    fn on_send(&mut self, _text: &str) -> Option<String> {
        None
    }

    /// Text of a message, as shown here. The stored message does not change. Same rules as `on_send`.
    fn on_display(&mut self, _text: &str) -> Option<String> {
        None
    }

    /// Something happened on the network this extension adds. The answer is what Lazarus must do next.
    fn on_event(&mut self, _event: Event) -> Vec<Action> {
        vec![]
    }
}

/// Makes the given type the extension of this WebAssembly module. No effect outside WebAssembly (tests, native build).
#[macro_export]
macro_rules! export {
    ($t:ty) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            ::std::thread_local! {
                static EXTENSION: ::std::cell::RefCell<$t> = ::std::default::Default::default();
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_contract() -> u32 {
                $crate::CONTRACT
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_reserve(size: u32) -> u32 {
                $crate::bridge::reserve(size)
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_info() -> u64 {
                $crate::bridge::info(&<$t as $crate::Extension>::INFO)
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_send() -> u64 {
                $crate::bridge::call(|t| EXTENSION.with_borrow_mut(|e| $crate::Extension::on_send(e, t)))
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_display() -> u64 {
                $crate::bridge::call(|t| EXTENSION.with_borrow_mut(|e| $crate::Extension::on_display(e, t)))
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_event() -> u64 {
                $crate::bridge::event(|v| EXTENSION.with_borrow_mut(|e| $crate::Extension::on_event(e, v)))
            }
        };
    };
}

/// Texts go through the module's memory: the host writes where `reserve` says, and reads where the answer points.
#[doc(hidden)]
#[cfg(target_arch = "wasm32")]
pub mod bridge {
    use super::{Action, Event, Info};
    use std::cell::RefCell;

    thread_local! {
        static INPUT: RefCell<Vec<u8>> = const { RefCell::new(vec![]) };
        static OUTPUT: RefCell<String> = const { RefCell::new(String::new()) };
    }

    pub fn reserve(size: u32) -> u32 {
        INPUT.with_borrow_mut(|i| {
            *i = vec![0; size as usize];
            i.as_ptr() as u32
        })
    }

    /// Address in the upper 32 bits, length in the lower 32.
    fn answer(t: String) -> u64 {
        OUTPUT.with_borrow_mut(|o| {
            *o = t;
            (o.as_ptr() as u64) << 32 | o.len() as u64
        })
    }

    pub fn info(i: &Info) -> u64 {
        answer(serde_json::to_string(i).unwrap_or_default())
    }

    /// Zero: text unchanged.
    pub fn call(f: impl FnOnce(&str) -> Option<String>) -> u64 {
        let t = String::from_utf8(INPUT.take()).unwrap_or_default();
        f(&t).map_or(0, answer)
    }

    /// Zero: nothing to do.
    pub fn event(f: impl FnOnce(Event) -> Vec<Action>) -> u64 {
        match serde_json::from_slice(&INPUT.take()).map(f) {
            Ok(l) if !l.is_empty() => answer(serde_json::to_string(&l).unwrap_or_default()),
            _ => 0,
        }
    }
}
