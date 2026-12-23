//! Connecteurs des messageries externes. Chacun implémente `lazarus_core::pilote::Session` ; le pilote gère le reste.
#[cfg(feature = "instagram")]
pub mod instagram;
#[cfg(feature = "telegram")]
pub mod telegram;
#[cfg(feature = "instagram")]
mod web;
#[cfg(feature = "whatsapp")]
pub mod whatsapp;

use lazarus_core::connecteur::{Commande, Connecteur};
use lazarus_core::hub::Hub;
use lazarus_core::modele::Reseau;
use lazarus_core::pilote::Pilote;
use std::path::Path;

/// Ajoute au hub tous les connecteurs compilés. Ceux qui ont une session enregistrée se reconnectent seuls.
pub fn brancher(hub: &mut Hub, dossier: &Path, rt: &tokio::runtime::Handle) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let lazarus = lazarus_chiffre::service::Lazarus::new(&dossier.join("lazarus.db"))?;
    hub.ajouter(Box::new(Pilote::new(lazarus, hub.emetteur(Reseau::Lazarus), rt)));
    #[cfg(feature = "whatsapp")]
    hub.ajouter(Box::new(Pilote::new(whatsapp::WhatsApp::new(dossier), hub.emetteur(Reseau::WhatsApp), rt)));
    #[cfg(feature = "telegram")]
    hub.ajouter(Box::new(Pilote::new(telegram::Telegram::new(dossier), hub.emetteur(Reseau::Telegram), rt)));
    #[cfg(feature = "instagram")]
    hub.ajouter(Box::new(Pilote::new(instagram::Instagram::new(dossier), hub.emetteur(Reseau::Instagram), rt)));
    #[cfg(feature = "instagram")]
    hub.naviguer(Box::new(web::Service::new(rt)?));
    Ok(())
}

/// Conversations factices sur les quatre réseaux, pour essayer l'interface sans compte.
pub fn demonstration(hub: &mut Hub, rt: &tokio::runtime::Handle) {
    for r in Reseau::TOUS {
        let d = lazarus_core::demo::Demo::new(hub.emetteur(r), rt.clone());
        d.commander(Commande::Connecter);
        hub.ajouter(Box::new(d));
    }
    hub.naviguer(Box::new(lazarus_core::demo::Demo::new(hub.emetteur(Reseau::Telegram), rt.clone())));
}
