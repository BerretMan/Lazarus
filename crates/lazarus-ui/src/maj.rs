//! Suivi d'une mise à jour, de la vérification au redémarrage.
use eframe::egui;
use lazarus_core::maj::{self, Version};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const PERIODE: Duration = Duration::from_secs(6 * 3600);

/// Ce que l'installeur Android rapporte.
pub enum Suivi {
    Progres(u64, Option<u64>),
    /// L'installeur du système est ouvert.
    Lance,
    Echec(String),
}

type Rappel = Box<dyn Fn(Suivi) + Send>;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static INSTALLEUR: OnceLock<Box<dyn Fn(String, Rappel) + Send + Sync>> = OnceLock::new();

/// Android : télécharge l'APK et ouvre l'installeur du système.
pub fn set_installeur(f: impl Fn(String, Rappel) + Send + Sync + 'static) {
    let _ = INSTALLEUR.set(Box::new(f));
}

static RELANCER: OnceLock<PathBuf> = OnceLock::new();

/// Programme à lancer une fois celui-ci terminé.
pub fn a_relancer() -> Option<&'static PathBuf> {
    RELANCER.get()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Etat {
    Repos,
    Cherche,
    AJour,
    Dispo(Version),
    Charge(Version, u64, Option<u64>),
    /// Nouvelle version en place, utilisée au prochain lancement.
    Prete(Version, PathBuf),
    /// Android attend l'accord de l'utilisateur.
    Installeur(Version),
    /// Avec la version, si on peut réessayer de l'installer.
    Echec(String, Option<Version>),
}

pub struct Maj {
    rt: tokio::runtime::Handle,
    etat: Arc<Mutex<Etat>>,
    derniere: Option<Instant>,
}

fn prendre(m: &Mutex<Etat>) -> MutexGuard<'_, Etat> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Maj {
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        Self { rt, etat: Arc::new(Mutex::new(Etat::Repos)), derniere: None }
    }

    pub fn etat(&self) -> Etat {
        prendre(&self.etat).clone()
    }

    /// Il est temps de regarder, et rien n'est déjà en route.
    pub fn a_verifier(&self) -> bool {
        maj::publiee()
            && self.derniere.is_none_or(|t| t.elapsed() >= PERIODE)
            && matches!(self.etat(), Etat::Repos | Etat::AJour | Etat::Dispo(_) | Etat::Echec(..))
    }

    /// `demande` : par l'utilisateur, qui choisira alors d'installer. Sinon, sur PC, l'installation suit d'elle-même.
    pub fn verifier(&mut self, ctx: &egui::Context, demande: bool) {
        self.derniere = Some(Instant::now());
        *prendre(&self.etat) = Etat::Cherche;
        let (etat, ctx) = (self.etat.clone(), ctx.clone());
        self.rt.spawn(async move {
            let suite = match maj::chercher().await {
                Ok(Some(v)) => Etat::Dispo(v),
                Ok(None) => Etat::AJour,
                Err(e) => Etat::Echec(e, None),
            };
            *prendre(&etat) = suite.clone();
            ctx.request_repaint();
            if let (Etat::Dispo(v), false, true) = (suite, demande, cfg!(not(target_os = "android"))) {
                charger(v, etat, ctx).await;
            }
        });
    }

    pub fn installer(&mut self, ctx: &egui::Context) {
        let v = match self.etat() {
            Etat::Dispo(v) | Etat::Echec(_, Some(v)) | Etat::Installeur(v) => v,
            _ => return,
        };
        *prendre(&self.etat) = Etat::Charge(v.clone(), 0, None);
        self.rt.spawn(charger(v, self.etat.clone(), ctx.clone()));
    }

    /// Ferme la fenêtre ; `main` lance ensuite la nouvelle version.
    pub fn redemarrer(&self, ctx: &egui::Context) {
        if let Etat::Prete(_, p) = self.etat() {
            let _ = RELANCER.set(p);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

async fn charger(v: Version, etat: Arc<Mutex<Etat>>, ctx: egui::Context) {
    let dire = {
        let ctx = ctx.clone();
        move |e: Etat| {
            *prendre(&etat) = e;
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    };
    #[cfg(target_os = "android")]
    if let Some(f) = INSTALLEUR.get() {
        let w = v.clone();
        let rappel = move |s| {
            dire(match s {
                Suivi::Progres(a, t) => Etat::Charge(w.clone(), a, t),
                Suivi::Lance => Etat::Installeur(w.clone()),
                Suivi::Echec(e) => Etat::Echec(e, Some(w.clone())),
            });
        };
        f(v.paquet, Box::new(rappel));
    }
    #[cfg(not(target_os = "android"))]
    {
        let r = maj::installer(&v, |a, t| dire(Etat::Charge(v.clone(), a, t))).await;
        dire(match r {
            Ok(p) => Etat::Prete(v, p),
            Err(e) => Etat::Echec(e, Some(v)),
        });
        ctx.request_repaint();
    }
}
