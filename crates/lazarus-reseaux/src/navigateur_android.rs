//! Sur Android, la fenêtre de connexion est une page web dans l'application (`PageWeb.java`). Même contrat que
//! `navigateur.rs` : cookies neufs à l'ouverture, effacés à la fermeture, mot de passe jamais lu.
use lazarus_core::connecteur::{Commande, Emetteur, EtatConnexion};
use lazarus_core::pilote::{Ordres, echec};
use lazarus_core::platform::{self, PageWeb};
use serde_json::Value;
use std::time::Duration;

/// Nom et valeur.
pub type Biscuit = (String, String);

pub struct Fenetre(&'static dyn PageWeb);

fn biscuits(t: &str) -> Vec<Biscuit> {
    t.split(';').filter_map(|c| c.trim().split_once('=')).map(|(n, v)| (n.into(), v.into())).collect()
}

impl Fenetre {
    /// Ceux que recevrait `hote`, domaine parent compris.
    pub fn cookies(&self, hote: &str) -> Vec<Biscuit> {
        biscuits(&self.0.cookies(&format!("https://{hote}/")))
    }

    async fn evaluer(&self, script: String) -> Option<Value> {
        let p = self.0;
        // La page répond sur le fil de l'interface : ne pas bloquer le réseau en l'attendant.
        let r = tokio::task::spawn_blocking(move || p.evaluer(&script)).await.ok()??;
        serde_json::from_str(&r).ok()
    }

    /// Exécute `script` dans la page, une fois arrivée chez `hote`. Rend son résultat et les cookies de `hote`.
    pub async fn executer(&mut self, _page: &str, hote: &str, script: &str) -> Result<(Value, Vec<Biscuit>), String> {
        let debut = format!("https://{hote}/web/");
        let faire = async {
            while !self.0.adresse().starts_with(&debut)
                || self.evaluer("document.readyState === 'complete' && !!document.body?.innerText".into()).await != Some(Value::Bool(true))
            {
                if self.0.fermee() {
                    return Err("La fenêtre s'est fermée.".to_string());
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            // Une page Android ne sait pas attendre une promesse : son résultat est déposé, puis relu.
            let script = script.trim_end().trim_end_matches(';');
            self.evaluer(format!("window.lazarus = null; ({script}).then(v => window.lazarus = {{v}}, () => window.lazarus = {{}}); true"))
                .await;
            loop {
                match self.evaluer("window.lazarus".into()).await {
                    Some(Value::Object(mut o)) => {
                        let v = o.remove("v").ok_or("Le script de la page a échoué.")?;
                        return Ok((v, self.cookies(hote)));
                    }
                    _ if self.0.fermee() => return Err("La fenêtre s'est fermée.".into()),
                    _ => tokio::time::sleep(Duration::from_millis(300)).await,
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(75), faire).await.unwrap_or_else(|_| Err("La page n'a pas répondu à temps.".into()))
    }

    pub async fn finir(self) {}
}

impl Drop for Fenetre {
    fn drop(&mut self) {
        self.0.fermer();
    }
}

/// Ouvre `page` et attend que `lire` trouve la session. `None` : l'utilisateur renonce.
pub async fn attendre<T>(
    page: &str,
    aide: &str,
    ordres: &mut Ordres,
    e: &Emetteur,
    lire: impl Fn(&Fenetre) -> Option<T>,
) -> Result<Option<(T, Fenetre)>, String> {
    let Some(p) = platform::page_web() else { return Err("La page de connexion ne s'ouvre pas.".into()) };
    p.ouvrir(page);
    let f = Fenetre(p);
    e.etat(EtatConnexion::Ailleurs { aide: aide.into() });
    let mut ouverte = false;
    let x = loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                if let Some(x) = lire(&f) {
                    break x;
                }
                if f.0.fermee() {
                    // Fermée d'emblée : Android n'a pas de quoi l'afficher. Sinon, c'est l'utilisateur qui renonce.
                    return if ouverte { Ok(None) } else { Err("La page de connexion ne s'ouvre pas. Mettez à jour « Android System WebView ».".into()) };
                }
                ouverte = true;
            }
            c = ordres.recv() => match c {
                None | Some(Commande::Deconnecter) => return Ok(None),
                Some(Commande::Envoyer { conv, local, .. }) => echec(e, conv, local),
                Some(_) => {}
            }
        }
    };
    e.etat(EtatConnexion::EnCours);
    Ok(Some((x, f)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Page factice : `lazarus` vaut d'abord null, puis le résultat.
    struct Page(Mutex<u32>);
    impl PageWeb for Page {
        fn ouvrir(&self, _: &str) {}
        fn fermee(&self) -> bool {
            false
        }
        fn adresse(&self) -> String {
            "https://messages.google.com/web/config".into()
        }
        fn cookies(&self, u: &str) -> String {
            assert_eq!(u, "https://messages.google.com/");
            "SID=a=b; OSID=c;vide=".into()
        }
        fn evaluer(&self, js: &str) -> Option<String> {
            if js.starts_with("document.") || js.contains(".then(") {
                return Some("true".into());
            }
            let mut n = self.0.lock().unwrap();
            *n += 1;
            Some(if *n < 3 { "null" } else { r#"{"v":{"botguard_token":"t"}}"# }.into())
        }
        fn fermer(&self) {}
    }

    #[tokio::test(start_paused = true)]
    async fn script_et_cookies() {
        let mut f = Fenetre(Box::leak(Box::new(Page(Mutex::new(0)))));
        let (v, l) = f.executer("", "messages.google.com", "(async () => 1)()\n").await.unwrap();
        assert_eq!(v["botguard_token"], "t");
        assert_eq!(l, [("SID", "a=b"), ("OSID", "c"), ("vide", "")].map(|(n, v)| (n.into(), v.into())));
    }
}
