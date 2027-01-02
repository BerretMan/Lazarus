//! Connectors of the external messaging apps. Each one implements `lazarus_core::driver::Session`; the driver handles
//! the rest.
#[cfg(all(any(feature = "instagram", feature = "google"), not(target_os = "android")))]
mod browser;
/// Also compiled for the PC tests, which only use part of it.
#[cfg(all(any(feature = "instagram", feature = "google"), any(target_os = "android", test)))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod browser_android;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "instagram")]
pub mod instagram;
#[cfg(feature = "google")]
mod keyring;
#[cfg(feature = "telegram")]
pub mod telegram;
#[cfg(feature = "instagram")]
mod web;
#[cfg(feature = "whatsapp")]
pub mod whatsapp;

use lazarus_core::connector::{Command, Connector};
use lazarus_core::driver::Driver;
use lazarus_core::hub::Hub;
use lazarus_core::model::Network;
use std::path::Path;

/// Adds all the compiled connectors to the hub. Those that have a stored session reconnect by themselves.
pub fn plug_in(hub: &mut Hub, folder: &Path, rt: &tokio::runtime::Handle) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let lazarus = lazarus_crypto::service::Lazarus::new(&folder.join("lazarus.db"))?;
    hub.add(Box::new(Driver::new(lazarus, hub.emitter(Network::Lazarus), rt)));
    #[cfg(feature = "whatsapp")]
    hub.add(Box::new(Driver::new(whatsapp::WhatsApp::new(folder), hub.emitter(Network::WhatsApp), rt)));
    #[cfg(feature = "telegram")]
    hub.add(Box::new(Driver::new(telegram::Telegram::new(folder), hub.emitter(Network::Telegram), rt)));
    #[cfg(feature = "instagram")]
    hub.add(Box::new(Driver::new(instagram::Instagram::new(folder), hub.emitter(Network::Instagram), rt)));
    #[cfg(feature = "google")]
    hub.add(Box::new(Driver::new(google::GoogleMessages::new(folder, rt), hub.emitter(Network::GoogleMessages), rt)));
    #[cfg(feature = "instagram")]
    hub.set_web(Box::new(web::Service::new(rt)?));
    Ok(())
}

/// Links this device to the same person's other devices. After `plug_in`.
pub fn synchronise(hub: &mut Hub, folder: &Path, rt: &tokio::runtime::Handle) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let wake = hub.wake();
    let motor = lazarus_sync::Motor::new(folder, rt, move |n| {
        let _ = tx.send(n);
        wake();
    });
    hub.synchronise(Box::new(motor), Box::new(Sessions(folder.into())), rx)?;
    Ok(())
}

/// Instagram session kept on the disk. WhatsApp and Telegram want a session of their own for each device.
struct Sessions(std::path::PathBuf);

impl Sessions {
    fn file(&self, r: Network) -> Option<std::path::PathBuf> {
        (r == Network::Instagram).then(|| self.0.join("instagram.json"))
    }
}

impl lazarus_core::sync::Accounts for Sessions {
    fn owns(&self, r: Network) -> bool {
        self.file(r).is_some_and(|f| f.exists())
    }

    fn read(&self, r: Network) -> Option<String> {
        std::fs::read_to_string(self.file(r)?).ok()
    }

    #[cfg(feature = "instagram")]
    fn put_down(&self, r: Network, data: &str) -> bool {
        // Read then rewritten by the connector: only the expected cookies get through.
        let Some(f) = self.file(r).filter(|_| instagram::readable_session(data)) else { return false };
        lazarus_core::folders::write_private(&f, data.as_bytes()).is_ok()
    }

    #[cfg(not(feature = "instagram"))]
    fn put_down(&self, _: Network, _: &str) -> bool {
        false
    }
}

/// Fake conversations on every network, to try the interface without an account.
pub fn run_demo(hub: &mut Hub, rt: &tokio::runtime::Handle) {
    for r in Network::ALL {
        let d = lazarus_core::demo::Demo::new(hub.emitter(r), rt.clone());
        d.order(Command::Connect);
        hub.add(Box::new(d));
    }
    hub.set_web(Box::new(lazarus_core::demo::Demo::new(hub.emitter(Network::Telegram), rt.clone())));
}
