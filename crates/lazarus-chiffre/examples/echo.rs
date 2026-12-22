//! Correspondant automatique pour les essais : accepte tout le monde et renvoie ce qu'il reçoit.
//! `cargo run -p lazarus-chiffre --example echo -- <relais> <nom> <dossier> [ticket à ajouter]`
use lazarus_chiffre::service::Lazarus;
use lazarus_core::base::{Base, EtatContact};
use lazarus_core::connecteur::{Commande, EtatConnexion};
use lazarus_core::hub::Hub;
use lazarus_core::modele::Reseau;
use lazarus_core::pilote::Pilote;
use std::sync::Arc;
use std::time::Duration;

const L: Reseau = Reseau::Lazarus;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [relais, nom, dossier, reste @ ..] = a.as_slice() else { return Err("usage : echo <relais> <nom> <dossier> [ticket]".into()) };
    std::fs::create_dir_all(dossier)?;
    let f = std::path::Path::new(dossier).join("lazarus.db");
    let rt = tokio::runtime::Runtime::new()?;
    let mut hub = Hub::new(Base::ouvrir(&f)?, Arc::new(|| {}))?;
    hub.ajouter(Box::new(Pilote::new(Lazarus::new(&f)?, hub.emetteur(L), rt.handle())));
    hub.commander(L, Commande::Connecter);
    let (mut avant, mut pret) = (EtatConnexion::Absent, false);
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let r = hub.relever();
        let e = hub.etat(L);
        if e != avant {
            if let EtatConnexion::Attend(d) = &e {
                hub.commander(L, Commande::Repondre(if d.titre == "Votre nom" { nom } else { relais }.clone()));
            }
            avant = e;
        }
        if !pret && let (EtatConnexion::Connecte { .. }, Some(t)) = (&avant, hub.ticket()) {
            println!("{t}");
            pret = true;
            if let Some(t) = reste.first() {
                hub.commander(L, Commande::AjouterContact(t.clone()));
            }
        }
        for c in hub.conversations()? {
            if hub.base().contact(&c.cle.id)?.is_some_and(|k| k.etat == EtatContact::Demande) {
                hub.commander(L, Commande::AccepterContact { conv: c.cle.id });
            }
        }
        for m in r.nouveaux {
            hub.envoyer(&m.conv, &format!("Bien reçu : {}", m.texte))?;
        }
    }
}
