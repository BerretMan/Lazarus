//! Follows an update, from the check to the restart.
use eframe::egui;
use lazarus_core::upgrade::{self, Version};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const PERIOD: Duration = Duration::from_secs(6 * 3600);

/// What Android's installer reports.
pub enum Tracking {
    Progress(u64, Option<u64>),
    /// The system's installer is open.
    Launched,
    Failure(String),
}

type Callback = Box<dyn Fn(Tracking) + Send>;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
static INSTALLER: OnceLock<Box<dyn Fn(String, Callback) + Send + Sync>> = OnceLock::new();

/// Android: downloads the APK and opens the system's installer.
pub fn set_installer(f: impl Fn(String, Callback) + Send + Sync + 'static) {
    let _ = INSTALLER.set(Box::new(f));
}

static RESTART: OnceLock<PathBuf> = OnceLock::new();

/// Program to start once this one has ended.
pub fn to_restart() -> Option<&'static PathBuf> {
    RESTART.get()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Searching,
    AJour,
    Available(Version),
    Charge(Version, u64, Option<u64>),
    /// New version in place, used at the next start.
    ReadyOne(Version, PathBuf),
    /// Android is waiting for the user's agreement.
    Installer(Version),
    /// With the version, if installing it can be tried again.
    Failure(String, Option<Version>),
}

pub struct Upgrade {
    rt: tokio::runtime::Handle,
    state: Arc<Mutex<State>>,
    last_one: Option<Instant>,
}

fn take(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Upgrade {
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        Self { rt, state: Arc::new(Mutex::new(State::Idle)), last_one: None }
    }

    pub fn state(&self) -> State {
        take(&self.state).clone()
    }

    /// It is time to look, and nothing is already under way.
    pub fn to_check(&self) -> bool {
        upgrade::published()
            && self.last_one.is_none_or(|t| t.elapsed() >= PERIOD)
            && matches!(self.state(), State::Idle | State::AJour | State::Available(_) | State::Failure(..))
    }

    /// `prompt`: by the user, who will then choose to install. Otherwise, on PC, the installation follows by itself.
    pub fn verify(&mut self, ctx: &egui::Context, prompt: bool) {
        self.last_one = Some(Instant::now());
        *take(&self.state) = State::Searching;
        let (state, ctx) = (self.state.clone(), ctx.clone());
        self.rt.spawn(async move {
            let rest_part = match upgrade::search().await {
                Ok(Some(v)) => State::Available(v),
                Ok(None) => State::AJour,
                Err(e) => State::Failure(e, None),
            };
            *take(&state) = rest_part.clone();
            ctx.request_repaint();
            if let (State::Available(v), false, true) = (rest_part, prompt, cfg!(not(target_os = "android"))) {
                load(v, state, ctx).await;
            }
        });
    }

    pub fn installer(&mut self, ctx: &egui::Context) {
        let v = match self.state() {
            State::Available(v) | State::Failure(_, Some(v)) | State::Installer(v) => v,
            _ => return,
        };
        *take(&self.state) = State::Charge(v.clone(), 0, None);
        self.rt.spawn(load(v, self.state.clone(), ctx.clone()));
    }

    /// Closes the window; `main` then starts the new version.
    pub fn reboot(&self, ctx: &egui::Context) {
        if let State::ReadyOne(_, p) = self.state() {
            let _ = RESTART.set(p);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

async fn load(v: Version, state: Arc<Mutex<State>>, ctx: egui::Context) {
    let tell = {
        let ctx = ctx.clone();
        move |e: State| {
            *take(&state) = e;
            ctx.request_repaint_after(Duration::from_millis(200));
        }
    };
    #[cfg(target_os = "android")]
    if let Some(f) = INSTALLER.get() {
        let w = v.clone();
        let callback = move |s| {
            tell(match s {
                Tracking::Progress(a, t) => State::Charge(w.clone(), a, t),
                Tracking::Launched => State::Installer(w.clone()),
                Tracking::Failure(e) => State::Failure(e, Some(w.clone())),
            });
        };
        f(v.packet, Box::new(callback));
    }
    #[cfg(not(target_os = "android"))]
    {
        let r = upgrade::installer(&v, |a, t| tell(State::Charge(v.clone(), a, t))).await;
        tell(match r {
            Ok(p) => State::ReadyOne(v, p),
            Err(e) => State::Failure(e, Some(v)),
        });
        ctx.request_repaint();
    }
}
