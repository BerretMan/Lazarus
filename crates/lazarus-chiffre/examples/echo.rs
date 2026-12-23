//! Correspondant automatique pour les essais : accepte tout le monde et renvoie ce qu'il reçoit, images comprises.
//! `cargo run -p lazarus-chiffre --example echo -- <relais> <nom> <dossier> [ticket à ajouter]`
use lazarus_chiffre::service::Lazarus;
use lazarus_core::base::{Base, EtatContact};
use lazarus_core::connecteur::{Commande, EtatConnexion};
use lazarus_core::hub::Hub;
use lazarus_core::modele::{IdConv, Media, Reseau};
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
    hub.ajouter(Box::new(Pilote::new(Lazarus::avec_relais(&f, None)?, hub.emetteur(L), rt.handle())));
    hub.commander(L, Commande::Connecter);
    let (mut avant, mut pret) = (EtatConnexion::Absent, false);
    // Images demandées, à renvoyer une fois téléchargées.
    let mut attendues: Vec<(IdConv, String)> = vec![];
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
                hub.commander(L, Commande::AjouterContact(t.clone(), None));
            }
        }
        for c in hub.conversations()? {
            if hub.base().contact(&c.cle.id)?.is_some_and(|k| k.etat == EtatContact::Demande) {
                hub.commander(L, Commande::AccepterContact { conv: c.cle.id });
            }
        }
        for m in r.nouveaux {
            hub.lire(&m.conv)?;
            match m.media {
                Some(media) => {
                    hub.commander(L, Commande::ChargerMedia { conv: m.conv.id.clone(), id: m.id.clone(), media });
                    attendues.push((m.conv, m.id));
                }
                None => hub.envoyer(&m.conv, &format!("Bien reçu : {}", m.texte))?,
            }
        }
        attendues.retain(|x| !r.medias_echec.contains(x));
        for (conv, id) in std::mem::take(&mut attendues) {
            let Some(m) = hub.base().message(&conv, &id)? else { continue };
            match m.media {
                Some(Media { fichier: Some(f), genre, largeur, hauteur, .. }) => {
                    let fichier = Some(hub.medias().ranger(L, &hub.medias().lire(&f)?)?);
                    let media = Media { genre, largeur, hauteur, reference: String::new(), fichier };
                    hub.envoyer_media(&conv, &format!("Bien reçu : {}", m.texte), Some(media))?;
                }
                _ => attendues.push((conv, id)),
            }
        }
    }
}
