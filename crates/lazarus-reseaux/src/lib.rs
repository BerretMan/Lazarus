//! Connecteurs des messageries externes. Chacun implémente `lazarus_core::pilote::Session` ; le pilote gère le reste.
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "instagram")]
pub mod instagram;
#[cfg(all(any(feature = "instagram", feature = "google"), not(target_os = "android")))]
mod navigateur;
/// Compilé aussi pour les tests du PC, qui n'en utilisent qu'une partie.
#[cfg(all(feature = "google", any(target_os = "android", test)))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod navigateur_android;
#[cfg(feature = "telegram")]
pub mod telegram;
#[cfg(feature = "google")]
mod trousseau;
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
    #[cfg(feature = "google")]
    hub.ajouter(Box::new(Pilote::new(google::GoogleMessages::new(dossier, rt), hub.emetteur(Reseau::GoogleMessages), rt)));
    #[cfg(feature = "instagram")]
    hub.naviguer(Box::new(web::Service::new(rt)?));
    Ok(())
}

/// Relie cet appareil aux autres appareils de la même personne. Après `brancher`.
pub fn synchroniser(hub: &mut Hub, dossier: &Path, rt: &tokio::runtime::Handle) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let reveil = hub.reveil();
    let moteur = lazarus_synchro::Moteur::new(dossier, rt, move |n| {
        let _ = tx.send(n);
        reveil();
    });
    hub.synchroniser(Box::new(moteur), Box::new(Sessions(dossier.into())), rx)?;
    Ok(())
}

/// Session Instagram gardée sur le disque. WhatsApp et Telegram, eux, veulent une session propre à chaque appareil.
struct Sessions(std::path::PathBuf);

impl Sessions {
    fn fichier(&self, r: Reseau) -> Option<std::path::PathBuf> {
        (r == Reseau::Instagram).then(|| self.0.join("instagram.json"))
    }
}

impl lazarus_core::synchro::Comptes for Sessions {
    fn possede(&self, r: Reseau) -> bool {
        self.fichier(r).is_some_and(|f| f.exists())
    }

    fn lire(&self, r: Reseau) -> Option<String> {
        std::fs::read_to_string(self.fichier(r)?).ok()
    }

    #[cfg(feature = "instagram")]
    fn poser(&self, r: Reseau, donnees: &str) -> bool {
        // Relu puis réécrit par le connecteur : seuls les cookies attendus passent.
        let Some(f) = self.fichier(r).filter(|_| instagram::session_lisible(donnees)) else { return false };
        lazarus_core::dossiers::ecrire_prive(&f, donnees.as_bytes()).is_ok()
    }

    #[cfg(not(feature = "instagram"))]
    fn poser(&self, _: Reseau, _: &str) -> bool {
        false
    }
}

/// Conversations factices sur tous les réseaux, pour essayer l'interface sans compte.
pub fn demonstration(hub: &mut Hub, rt: &tokio::runtime::Handle) {
    for r in Reseau::TOUS {
        let d = lazarus_core::demo::Demo::new(hub.emetteur(r), rt.clone());
        d.commander(Commande::Connecter);
        hub.ajouter(Box::new(d));
    }
    hub.naviguer(Box::new(lazarus_core::demo::Demo::new(hub.emetteur(Reseau::Telegram), rt.clone())));
}
