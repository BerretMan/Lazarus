//! Photos de profil : une à la fois, espacées, pour ne pas charger le serveur d'une liste entière d'un coup.
use super::medias::Medias;
use lazarus_core::connecteur::{Emetteur, Evenement};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use whatsapp_rust::http::{HttpClient, HttpRequest, UreqHttpClient};
use whatsapp_rust::wacore_binary::JidExt;
use whatsapp_rust::{Jid, ProfilePictureLookup, ProfilePictureRequest, ProfilePictureTarget, ProfilePictureType};

const ESPACE: Duration = Duration::from_millis(1500);
/// Une photo déjà demandée ne l'est pas de nouveau avant ce délai, sauf si WhatsApp annonce un changement.
const VALIDE: Duration = Duration::from_secs(3600);
/// Après un échec passager.
const REPRISE: Duration = Duration::from_secs(60);
const DELAI: Duration = Duration::from_secs(30);
const ATTENTE: Duration = Duration::from_secs(60);
const TAILLE_MAX: u64 = 2 * 1024 * 1024;

pub enum Ordre {
    /// La conversation est visible.
    Voir(String),
    /// WhatsApp annonce une nouvelle photo, ou son retrait.
    Changee { conv: String, retiree: bool },
}

#[derive(Debug, PartialEq)]
enum Suite {
    Demander(String),
    /// Dire « pas de photo » : elle est retirée, ou périmée et sera redemandée quand la conversation sera visible.
    Aucune(String),
    Rien,
}

/// Prochaine demande permise pour chaque conversation déjà vue pendant cette session.
#[derive(Default)]
struct Vues(HashMap<String, Instant>);

impl Vues {
    fn suite(&mut self, o: Ordre, t: Instant) -> Suite {
        match o {
            Ordre::Voir(c) if self.0.get(&c).is_some_and(|p| *p > t) => Suite::Rien,
            Ordre::Changee { conv, retiree: true } => {
                self.0.insert(conv.clone(), t + VALIDE);
                Suite::Aucune(conv)
            }
            Ordre::Changee { conv, .. } if !self.0.contains_key(&conv) => Suite::Aucune(conv),
            Ordre::Voir(c) | Ordre::Changee { conv: c, .. } => {
                self.0.insert(c.clone(), t + VALIDE);
                Suite::Demander(c)
            }
        }
    }
}

pub async fn servir(m: Arc<Medias>, e: Emetteur, mut file: mpsc::UnboundedReceiver<Ordre>) {
    let mut vues = Vues::default();
    let http = UreqHttpClient::new().with_max_body_bytes(TAILLE_MAX);
    while let Some(o) = file.recv().await {
        match vues.suite(o, Instant::now()) {
            Suite::Rien => {}
            Suite::Aucune(conv) => e.emettre(Evenement::Avatar { conv, fichier: None }),
            Suite::Demander(conv) => {
                // Hors ligne, la file attend au lieu de se perdre.
                while m.client.wait_for_session_ready(ATTENTE).await.is_err() {
                    tokio::time::sleep(ESPACE).await;
                }
                match chercher(&m, &http, &conv).await {
                    Ok(Some(o)) => {
                        let e = e.clone();
                        let _ = tokio::task::spawn_blocking(move || e.avatar(conv, &o)).await;
                    }
                    Ok(None) => e.emettre(Evenement::Avatar { conv, fichier: None }),
                    Err(()) => {
                        vues.0.insert(conv, Instant::now() + REPRISE);
                    }
                }
                tokio::time::sleep(ESPACE).await;
            }
        }
    }
}

/// `Ok(None)` : pas de photo, ou masquée. `Err` : échec passager, on ne sait pas.
async fn chercher(m: &Medias, http: &UreqHttpClient, conv: &str) -> Result<Option<Vec<u8>>, ()> {
    let j: Jid = conv.parse().map_err(drop)?;
    if m.freine() {
        return Err(());
    }
    let cible = if j.is_group() { ProfilePictureTarget::Group(&j) } else { ProfilePictureTarget::Contact(&j) };
    let demande = ProfilePictureRequest::new(cible, ProfilePictureType::Preview).timeout(Some(DELAI));
    let photo = match m.client.pictures().lookup(demande).await {
        Ok(ProfilePictureLookup::Found(p)) => p,
        Ok(ProfilePictureLookup::NotFound | ProfilePictureLookup::NotAuthorized) => return Ok(None),
        Ok(_) => return Err(()),
        Err(x) => {
            m.noter(&x);
            return Err(());
        }
    };
    if !adresse_permise(&photo.url) {
        return Err(());
    }
    // Ce client ne suit aucune redirection : l'hôte vérifié est bien celui qui répond.
    let r = tokio::time::timeout(DELAI, http.execute(HttpRequest::get(&photo.url))).await.map_err(drop)?.map_err(drop)?;
    if r.status_code == 200 && image::guess_format(&r.body).is_ok() { Ok(Some(r.body.to_vec())) } else { Err(()) }
}

/// L'adresse vient du réseau : on n'appelle que les serveurs de WhatsApp, en HTTPS.
fn adresse_permise(url: &str) -> bool {
    let Some(reste) = url.strip_prefix("https://") else { return false };
    let hote = reste.split(['/', '?', '#']).next().unwrap_or_default();
    hote.ends_with(".whatsapp.net") && hote.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotes_permis() {
        for (u, ok) in [
            ("https://pps.whatsapp.net/v/t61/a.jpg?oh=1", true),
            ("http://pps.whatsapp.net/a.jpg", false),
            ("https://pps.whatsapp.net.exemple.org/a.jpg", false),
            ("https://pps.whatsapp.net@exemple.org/a.jpg", false),
            ("https://exemple.org/.whatsapp.net", false),
            ("https://exemple.org\\.whatsapp.net/a", false),
            ("https://127.0.0.1/a.jpg", false),
        ] {
            assert_eq!(adresse_permise(u), ok, "{u}");
        }
    }

    #[test]
    fn demandes_espacees_et_changements() {
        let (mut v, t) = (Vues::default(), Instant::now());
        let c = || "1@s.whatsapp.net".to_string();
        // Jamais vue : on invalide sans télécharger.
        assert_eq!(v.suite(Ordre::Changee { conv: c(), retiree: false }, t), Suite::Aucune(c()));
        assert_eq!(v.suite(Ordre::Voir(c()), t), Suite::Demander(c()));
        assert_eq!(v.suite(Ordre::Voir(c()), t), Suite::Rien);
        assert_eq!(v.suite(Ordre::Changee { conv: c(), retiree: false }, t), Suite::Demander(c()));
        assert_eq!(v.suite(Ordre::Changee { conv: c(), retiree: true }, t), Suite::Aucune(c()));
        assert_eq!(v.suite(Ordre::Voir(c()), t + VALIDE + REPRISE), Suite::Demander(c()));
    }
}
