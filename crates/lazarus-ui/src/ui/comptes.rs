//! Comptes reliés : connexion, QR, codes, déconnexion.
use super::theme::{self, Role};
use super::{monogramme, qr};
use eframe::egui::{self, Margin, RichText};
use lazarus_core::connecteur::{Commande, EtatConnexion};
use lazarus_core::hub::Hub;
use lazarus_core::modele::Reseau;
use std::collections::HashMap;

#[derive(Default)]
pub struct Comptes {
    saisies: HashMap<Reseau, String>,
    /// Réseau dont on attend la confirmation : (réseau, déconnexion ?).
    confirmer: Option<(Reseau, bool)>,
}

pub enum Action {
    Commander(Reseau, Commande),
    Deconnecter(Reseau),
}

fn risque(r: Reseau) -> Option<&'static str> {
    match r {
        Reseau::WhatsApp | Reseau::Instagram => Some(
            "Lazarus n'est pas un client officiel. Ce réseau peut suspendre votre compte s'il le détecte. \
             Mieux vaut commencer avec un compte secondaire.",
        ),
        _ => None,
    }
}

impl Comptes {
    pub fn afficher(&mut self, ui: &mut egui::Ui, hub: &Hub) -> Option<Action> {
        let mut action = None;
        for r in hub.reseaux() {
            theme::card(ui, Margin::same(16), |ui| {
                ui.set_width(ui.available_width());
                if let Some(a) = self.carte(ui, r, hub.etat(r)) {
                    action = Some(a);
                }
            });
            ui.add_space(8.0);
        }
        action
    }

    fn carte(&mut self, ui: &mut egui::Ui, r: Reseau, etat: EtatConnexion) -> Option<Action> {
        let k = theme::ACCENT();
        let relie = !matches!(etat, EtatConnexion::Absent);
        ui.horizontal(|ui| {
            ui.label(RichText::new(r.nom()).font(theme::bold(17.0)).color(if r.chiffre() { theme::SCEAU() } else { theme::TEXT() }));
            ui.label(RichText::new(monogramme(r)).font(theme::bold(12.0)).color(theme::MUTED()));
        });
        match &etat {
            EtatConnexion::Absent => note(ui, "Aucun compte relié."),
            EtatConnexion::EnCours => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Connexion…");
                });
            }
            EtatConnexion::Qr { contenu, aide } => {
                ui.label(aide);
                qr::dessiner(ui, contenu, ui.available_width().min(260.0));
            }
            EtatConnexion::Attend(d) => {
                ui.label(RichText::new(&d.titre).font(theme::bold(14.0)));
                note(ui, &d.aide);
                let s = self.saisies.entry(r).or_default();
                let rep = ui.add(egui::TextEdit::singleline(s).password(d.secret).desired_width(320.0).margin(egui::vec2(10.0, 8.0)));
                let entree = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (theme::bouton_ex(ui, "Valider", Role::Primary, k, false, !s.trim().is_empty()) || entree) && !s.trim().is_empty() {
                    return Some(Action::Commander(r, Commande::Repondre(std::mem::take(s).trim().to_string())));
                }
            }
            EtatConnexion::Connecte { compte } => {
                ui.label(RichText::new(format!("Relié : {compte}")).color(theme::OK()));
            }
            EtatConnexion::HorsLigne(t) => {
                ui.label(RichText::new(format!("Hors ligne, nouvel essai automatique. {t}")).color(theme::WARN()));
            }
            EtatConnexion::Erreur(t) => {
                ui.label(RichText::new(t).color(theme::NOW()));
            }
        }
        ui.add_space(4.0);
        if let Some((_, quitter)) = self.confirmer.filter(|c| c.0 == r) {
            ui.label(if quitter {
                "Déconnecter ce compte et effacer ses conversations de cet appareil ?"
            } else {
                risque(r).unwrap_or_default()
            });
            return ui
                .horizontal(|ui| {
                    if theme::bouton(ui, "Annuler", Role::Normal, k, false) {
                        self.confirmer = None;
                    }
                    let (t, role) = if quitter { ("Déconnecter", Role::Destructive) } else { ("Continuer", Role::Primary) };
                    theme::bouton(ui, t, role, k, false).then(|| {
                        self.confirmer = None;
                        self.saisies.remove(&r);
                        if quitter { Action::Deconnecter(r) } else { Action::Commander(r, Commande::Connecter) }
                    })
                })
                .inner;
        }
        ui.horizontal(|ui| {
            if matches!(etat, EtatConnexion::Absent | EtatConnexion::Erreur(_)) && theme::bouton(ui, "Relier", Role::Normal, k, false) {
                if risque(r).is_none() {
                    return Some(Action::Commander(r, Commande::Connecter));
                }
                self.confirmer = Some((r, false));
            }
            if relie && theme::bouton(ui, "Déconnecter…", Role::Normal, k, false) {
                self.confirmer = Some((r, true));
            }
            None
        })
        .inner
    }
}

fn note(ui: &mut egui::Ui, t: &str) {
    if !t.is_empty() {
        ui.label(RichText::new(t).color(theme::MUTED()));
    }
}
