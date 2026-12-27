//! Page « Paramètres » : apparence, version, mises à jour, crédits.
use super::theme::{self, Role};
use super::{appareils, extensions};
use crate::maj::{Etat, Maj};
use eframe::egui::{self, Color32, Margin, RichText, TextureHandle, vec2};
use lazarus_core::extensions::{Extensions, Fonction};
use lazarus_core::hub::Hub;
use lazarus_core::maj::{DEPOT, VERSION, publiee};

/// Réglage : « non » si l'utilisateur ne veut pas de mise à jour automatique.
pub const MAJ_AUTO: &str = "maj_auto";

const COTE: usize = 128;
/// Nom, rôle, adresse, portrait en RGBA.
const AUTEURS: [(&str, &str, &str, &[u8]); 2] = [
    ("Lucas", "Idée, conception et tests", "https://github.com/BerretMan", include_bytes!("../../assets/avatar.rgba")),
    ("Claude", "Assistant IA d'Anthropic : développement", "https://claude.ai", include_bytes!("../../assets/claude.rgba")),
];
const BIBLIOTHEQUES: [(&str, &str); 8] = [
    ("libsignal", "https://github.com/signalapp/libsignal"),
    ("whatsapp-rust", "https://github.com/oxidezap/whatsapp-rust"),
    ("grammers", "https://codeberg.org/Lonami/grammers"),
    ("gmessages-proto", "https://github.com/louisrubet/gmessages-tui"),
    ("iroh", "https://github.com/n0-computer/iroh"),
    ("Opus", "https://opus-codec.org"),
    ("sonora", "https://github.com/dignifiedquire/sonora"),
    ("egui", "https://github.com/emilk/egui"),
];

/// Réglages : nom du thème ; `clair`, `sombre`, ou vide pour suivre le système.
pub const THEME: &str = "theme";
pub const APPARENCE: &str = "apparence";
pub const APPARENCES: [(&str, &str); 3] = [("", "Système"), ("clair", "Clair"), ("sombre", "Sombre")];

pub enum Action {
    Theme(usize),
    /// Rang dans `APPARENCES`.
    Apparence(usize),
    Appareils(appareils::Action),
    Extensions(extensions::Action),
    Verifier,
    Installer,
    Redemarrer,
    Auto(bool),
    /// Déformer ma voix dans les appels.
    Deformer(bool),
}

/// Réglages actuels.
#[derive(Clone, Copy)]
pub struct Choix<'a> {
    pub extensions: &'a Extensions,
    /// Mises à jour automatiques.
    pub auto: bool,
    /// Rang dans `APPARENCES`.
    pub apparence: usize,
    /// Déformer ma voix dans les appels.
    pub deformer: bool,
}

#[derive(Default)]
pub struct Parametres {
    portraits: Vec<TextureHandle>,
    pub appareils: appareils::Appareils,
    pub extensions: extensions::Page,
}

/// En haut de la liste, seulement quand l'utilisateur a quelque chose à faire.
pub fn bandeau(ui: &mut egui::Ui, m: &Maj) -> Option<Action> {
    let (t, b, a) = match m.etat() {
        Etat::Prete(v, _) => (format!("Lazarus {} est prêt", v.nom), "Redémarrer", Action::Redemarrer),
        Etat::Dispo(v) => (format!("Lazarus {} est disponible", v.nom), "Installer", Action::Installer),
        _ => return None,
    };
    let clic = theme::card(ui, Margin::same(10), |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(t).font(theme::bold(13.0)));
        theme::bouton(ui, b, Role::Primary, theme::ACCENT(), false)
    });
    ui.add_space(4.0);
    clic.inner.then_some(a)
}

fn gris(ui: &mut egui::Ui, t: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(t).color(theme::MUTED())).wrap());
}

impl Parametres {
    pub fn afficher(&mut self, ui: &mut egui::Ui, hub: &Hub, m: &Maj, c: Choix, mobile: bool) -> Option<Action> {
        egui::ScrollArea::vertical()
            .id_salt("parametres")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(640.0));
                let t = theme::card(ui, Margin::same(16), |ui| {
                    ui.set_width(ui.available_width());
                    style(ui, c.apparence)
                });
                ui.add_space(8.0);
                let x = theme::card(ui, Margin::same(16), |ui| {
                    ui.set_width(ui.available_width());
                    self.extensions.afficher(ui, c.extensions).map(Action::Extensions)
                });
                ui.add_space(8.0);
                let d = theme::card(ui, Margin::same(16), |ui| {
                    ui.set_width(ui.available_width());
                    self.appareils.afficher(ui, hub, mobile).map(Action::Appareils)
                });
                ui.add_space(8.0);
                // Rien à régler d'une fonction désactivée.
                let v = c.extensions.a(Fonction::Appels).then(|| {
                    let v = theme::card(ui, Margin::same(16), |ui| {
                        ui.set_width(ui.available_width());
                        appels(ui, c.deformer)
                    });
                    ui.add_space(8.0);
                    v.inner
                });
                let a = theme::card(ui, Margin::same(16), |ui| {
                    ui.set_width(ui.available_width());
                    mise_a_jour(ui, m, c.auto)
                });
                ui.add_space(8.0);
                theme::card(ui, Margin::same(16), |ui| {
                    ui.set_width(ui.available_width());
                    self.credits(ui);
                });
                ui.add_space(12.0);
                t.inner.or(x.inner).or(d.inner).or(v.flatten()).or(a.inner)
            })
            .inner
    }

    fn credits(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Crédits").font(theme::bold(16.0)));
        ui.add_space(6.0);
        if self.portraits.is_empty() {
            self.portraits = AUTEURS
                .iter()
                .map(|(nom, .., o)| {
                    let i = egui::ColorImage::from_rgba_unmultiplied([COTE, COTE], o);
                    ui.ctx().load_texture(*nom, i, egui::TextureOptions::LINEAR)
                })
                .collect();
        }
        for ((nom, role, url, _), t) in AUTEURS.iter().zip(&self.portraits) {
            ui.horizontal(|ui| {
                ui.add(egui::Image::new(t).fit_to_exact_size(vec2(48.0, 48.0)).corner_radius(24));
                ui.vertical(|ui| {
                    ui.label(RichText::new(*nom).font(theme::bold(15.0)));
                    gris(ui, *role);
                    ui.hyperlink_to(url.trim_start_matches("https://"), url);
                });
            });
            ui.add_space(8.0);
        }
        gris(ui, "Lazarus s'appuie sur ces logiciels libres, et bien d'autres :");
        ui.horizontal_wrapped(|ui| {
            for (nom, url) in BIBLIOTHEQUES {
                ui.hyperlink_to(nom, url);
            }
        });
        ui.add_space(8.0);
        gris(ui, "Logiciel libre sous licence AGPL-3.0, fourni sans garantie. Sans lien avec WhatsApp, Telegram, Instagram ni Signal.");
        ui.hyperlink_to("Code source", DEPOT);
    }
}

fn style(ui: &mut egui::Ui, apparence: usize) -> Option<Action> {
    let mut action = None;
    ui.label(RichText::new("Apparence").font(theme::bold(16.0)));
    ui.add_space(4.0);
    let mut a = apparence;
    theme::segments(ui, &mut a, &APPARENCES.map(|a| a.1), theme::ACCENT());
    if a != apparence {
        action = Some(Action::Apparence(a));
    }
    ui.add_space(10.0);
    ui.label(RichText::new("Thème").font(theme::bold(13.0)));
    // Autant d'échantillons par ligne que possible, tous de la même largeur.
    let (l, ecart) = (ui.available_width(), 10.0);
    let tous = theme::THEMES.len();
    let place = (((l + ecart) / (104.0 + ecart)) as usize).clamp(2, tous);
    // Des rangées pleines quand le compte tombe juste.
    let n = (2..=place).rev().find(|n| tous.is_multiple_of(*n)).unwrap_or(place);
    let large = ((l - ecart * (n - 1) as f32) / n as f32).floor().min(140.0);
    egui::Grid::new("themes").spacing(vec2(ecart, 8.0)).min_col_width(0.0).show(ui, |ui| {
        for i in 0..tous {
            if theme::echantillon(ui, i, vec2(large, 96.0)) {
                action = Some(Action::Theme(i));
            }
            if (i + 1) % n == 0 {
                ui.end_row();
            }
        }
    });
    action
}

fn appels(ui: &mut egui::Ui, deformer: bool) -> Option<Action> {
    ui.label(RichText::new("Appels").font(theme::bold(16.0)));
    ui.add_space(6.0);
    let mut oui = deformer;
    let detail = "Vos contacts entendent une voix artificielle. Vos mots, votre accent et votre façon de parler restent reconnaissables. \
                  Se change aussi pendant un appel.";
    let change = theme::reglage(ui, &mut oui, "Déformer ma voix", Some(detail), theme::ACCENT());
    gris(ui, "Un appel relie directement les deux appareils : votre contact peut voir votre adresse IP.");
    change.then_some(Action::Deformer(oui))
}

fn mise_a_jour(ui: &mut egui::Ui, m: &Maj, auto: bool) -> Option<Action> {
    let mut action = None;
    ui.label(RichText::new(format!("Lazarus {VERSION}")).font(theme::bold(16.0)));
    ui.add_space(4.0);
    let etat = m.etat();
    let ligne = |ui: &mut egui::Ui, t: String, c: Color32| {
        ui.add(egui::Label::new(RichText::new(t).color(c)).wrap());
        ui.add_space(6.0);
    };
    let bouton = |ui: &mut egui::Ui, t: &str, r: Role| theme::bouton(ui, t, r, theme::ACCENT(), false);
    if !publiee() {
        ligne(ui, "Version compilée à la main : elle ne se met pas à jour seule.".into(), theme::MUTED());
    }
    match &etat {
        Etat::Repos => {}
        Etat::Cherche => ligne(ui, "Vérification…".into(), theme::MUTED()),
        Etat::AJour => ligne(ui, "Lazarus est à jour.".into(), theme::OK()),
        Etat::Dispo(v) => ligne(ui, format!("La version {} est disponible.", v.nom), theme::TEXT()),
        Etat::Charge(v, a, t) => {
            let mo = |o: u64| o as f64 / 1e6;
            let part = t.filter(|t| *t > 0).map(|t| *a as f32 / t as f32);
            ligne(ui, format!("Téléchargement de la version {} : {:.0} Mo", v.nom, mo(*a)), theme::MUTED());
            ui.add(egui::ProgressBar::new(part.unwrap_or(0.0)).desired_height(6.0));
            ui.add_space(6.0);
        }
        Etat::Prete(v, _) => ligne(ui, format!("La version {} est installée. Elle servira au prochain lancement.", v.nom), theme::TEXT()),
        Etat::Installeur(v) => ligne(ui, format!("Android vous demande de confirmer la version {}.", v.nom), theme::TEXT()),
        Etat::Echec(e, _) => ligne(ui, e.clone(), theme::WARN()),
    }
    match etat {
        Etat::Cherche | Etat::Charge(..) => {}
        Etat::Prete(..) => action = bouton(ui, "Redémarrer", Role::Primary).then_some(Action::Redemarrer),
        Etat::Dispo(_) => action = bouton(ui, "Installer", Role::Primary).then_some(Action::Installer),
        Etat::Installeur(_) | Etat::Echec(_, Some(_)) => action = bouton(ui, "Réessayer", Role::Normal).then_some(Action::Installer),
        _ => action = bouton(ui, "Vérifier les mises à jour", Role::Normal).then_some(Action::Verifier),
    }
    ui.add_space(10.0);
    let mut oui = auto;
    let detail = if cfg!(target_os = "android") {
        "Au lancement puis toutes les 6 heures, Lazarus demande à GitHub s'il existe une nouvelle version."
    } else {
        "Au lancement puis toutes les 6 heures, Lazarus cherche une nouvelle version sur GitHub et l'installe. Elle sert au lancement suivant."
    };
    if theme::reglage(ui, &mut oui, "Mises à jour automatiques", Some(detail), theme::ACCENT()) {
        action = Some(Action::Auto(oui));
    }
    action
}
