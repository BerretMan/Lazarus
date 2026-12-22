//! Connecteurs des messageries externes. Chacun implémente `pilote::Session` ; le pilote gère le reste.
pub mod pilote;
#[cfg(feature = "telegram")]
pub mod telegram;

use lazarus_core::connecteur::{Commande, Connecteur};
use lazarus_core::hub::Hub;
use lazarus_core::modele::Reseau;
use std::path::Path;

/// Ajoute au hub tous les connecteurs compilés. Ceux qui ont une session enregistrée se reconnectent seuls.
pub fn brancher(hub: &mut Hub, dossier: &Path, rt: &tokio::runtime::Handle) {
    #[cfg(feature = "telegram")]
    hub.ajouter(Box::new(pilote::Pilote::new(telegram::Telegram::new(dossier), hub.emetteur(Reseau::Telegram), rt)));
}

/// Conversations factices sur les quatre réseaux, pour essayer l'interface sans compte.
pub fn demonstration(hub: &mut Hub, rt: &tokio::runtime::Handle) {
    for r in Reseau::TOUS {
        let d = lazarus_core::demo::Demo::new(hub.emetteur(r), rt.clone());
        d.commander(Commande::Connecter);
        hub.ajouter(Box::new(d));
    }
}
