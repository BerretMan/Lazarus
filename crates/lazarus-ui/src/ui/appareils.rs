//! Paramètres, « Appareils » : relier son téléphone et son PC, voir et retirer les appareils reliés.
use super::qr;
use super::theme::{self, Role};
use crate::clavier;
use eframe::egui::{self, Margin, RichText};
use lazarus_core::hub::Hub;

pub enum Action {
    /// Vrai : en passant par ma discussion WhatsApp avec moi-même.
    Chercher(bool),
    Annuler,
    /// Code saisi, ou refus.
    Repondre(Option<String>),
    /// Demande collée à la main.
    Lire(String),
    Oublier(String),
    /// Fermer le compte Lazarus d'ici au profit de celui de l'autre appareil.
    Adopter,
}

#[derive(Default)]
pub struct Appareils {
    code: String,
    collee: String,
    refusee: bool,
    retirer: Option<String>,
    adopter: bool,
    copie: Option<f64>,
}

const TELEPHONE: bool = cfg!(target_os = "android");

/// Le code à six chiffres, tapé là où va la demande.
fn est_un_code(t: &str) -> bool {
    let t = t.trim();
    t.chars().all(|c| c.is_ascii_digit() || c == ' ') && t.chars().filter(char::is_ascii_digit).count() == 6
}

fn gris(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).color(theme::MUTED())).wrap());
}

fn bouton(ui: &mut egui::Ui, t: &str, r: Role, actif: bool) -> bool {
    theme::bouton_ex(ui, t, r, theme::ACCENT(), false, actif) && actif
}

impl Appareils {
    /// En haut de la liste : un autre de mes appareils demande à se relier.
    pub fn bandeau(&mut self, ui: &mut egui::Ui, hub: &Hub) -> Option<Action> {
        hub.demande_de_liaison()?;
        let a = theme::card(ui, Margin::same(10), |ui| {
            ui.set_width(ui.available_width());
            self.demande(ui, hub)
        });
        ui.add_space(4.0);
        a.inner
    }

    fn demande(&mut self, ui: &mut egui::Ui, hub: &Hub) -> Option<Action> {
        let nom = hub.demande_de_liaison()?;
        ui.add(egui::Label::new(RichText::new(format!("« {nom} » veut se relier à cet appareil")).font(theme::bold(14.0))).wrap());
        gris(ui, "Si c'est bien vous, tapez le code affiché sur l'autre écran. Il aura accès à vos conversations.");
        if hub.liaison_en_cours() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Liaison…");
            });
            return None;
        }
        let champ = egui::TextEdit::singleline(&mut self.code).hint_text("Code à 6 chiffres").char_limit(7);
        let rep = ui.add(champ.desired_width(180.0).margin(egui::vec2(10.0, 8.0)));
        clavier::suivre(&rep, &self.code, clavier::Genre::Numero);
        let entree = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let ok = self.code.chars().filter(char::is_ascii_digit).count() == 6;
        ui.horizontal(|ui| {
            if (bouton(ui, "Relier", Role::Primary, ok) || entree) && ok {
                return Some(Action::Repondre(Some(std::mem::take(&mut self.code))));
            }
            theme::bouton(ui, "Refuser", Role::Normal, theme::ACCENT(), false).then(|| {
                self.code.clear();
                Action::Repondre(None)
            })
        })
        .inner
    }

    /// `mobile` : la liste n'est pas à l'écran, ni donc son bandeau.
    pub fn afficher(&mut self, ui: &mut egui::Ui, hub: &Hub, mobile: bool) -> Option<Action> {
        let mut action = None;
        ui.label(RichText::new("Appareils").font(theme::bold(16.0)));
        ui.add_space(4.0);
        gris(ui, "Retrouvez les mêmes conversations sur votre téléphone et votre PC. Tout passe directement de l'un à l'autre, chiffré.");
        ui.add_space(8.0);
        for a in hub.appareils() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&a.nom).font(theme::bold(15.0)));
                let (t, c) = if a.present { ("Synchronisé", theme::OK()) } else { ("Lazarus n'y est pas ouvert", theme::MUTED()) };
                ui.label(RichText::new(t).color(c));
            });
            if self.retirer.as_ref() == Some(&a.id) {
                gris(
                    ui,
                    "Il ne recevra plus rien, mais garde ce qu'il a déjà. S'il est perdu ou volé, fermez aussi ses sessions dans \
                     WhatsApp, Telegram et Instagram.",
                );
                ui.horizontal(|ui| {
                    if bouton(ui, "Annuler", Role::Normal, true) {
                        self.retirer = None;
                    }
                    if bouton(ui, "Retirer", Role::Destructive, true) {
                        self.retirer = None;
                        action = Some(Action::Oublier(a.id.clone()));
                    }
                });
            } else if bouton(ui, "Retirer…", Role::Normal, true) {
                self.retirer = Some(a.id.clone());
            }
            ui.add_space(8.0);
        }
        match hub.double_compte() {
            Some(nom) => action = self.double(ui, nom).or(action),
            None => self.adopter = false,
        }
        if !hub.appareils().is_empty() {
            gris(
                ui,
                "Instagram se relie tout seul sur vos appareils. WhatsApp et Telegram demandent de relier le même compte une fois \
                 sur chacun, dans « Comptes ». Les échanges se font quand Lazarus est ouvert des deux côtés.",
            );
            ui.add_space(8.0);
        }
        if hub.demande_de_liaison().is_some() {
            return if mobile { self.demande(ui, hub).or(action) } else { action };
        }
        if let Some((texte, code, par_whatsapp)) = hub.ma_demande() {
            return self.attente(ui, &texte, code, par_whatsapp).or(action);
        }
        if hub.liaison_en_cours() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Préparation…");
            });
            return action;
        }
        if hub.identite().is_some() {
            gris(ui, "Lazarus reconnaît vos appareils à votre numéro WhatsApp. Ouvrez-le aussi sur l'autre, relié au même numéro.");
            if bouton(ui, "Retrouver mes autres appareils", Role::Primary, true) {
                action = Some(Action::Chercher(true));
            }
        } else {
            gris(ui, "Reliez WhatsApp dans « Comptes » : Lazarus retrouvera vos autres appareils grâce à votre numéro.");
        }
        ui.add_space(8.0);
        let titre = RichText::new("Relier sans WhatsApp").font(theme::regular(14.0));
        let a = egui::CollapsingHeader::new(titre).show(ui, |ui| self.a_la_main(ui)).body_returned.flatten();
        a.or(action)
    }

    /// Chaque appareil a créé son propre compte Lazarus : proposer de n'en garder qu'un.
    fn double(&mut self, ui: &mut egui::Ui, nom: &str) -> Option<Action> {
        let mut action = None;
        ui.label(RichText::new("Vous avez deux comptes Lazarus").font(theme::bold(15.0)).color(theme::WARN()));
        gris(
            ui,
            &format!(
                "Un ici, un sur « {nom} ». Vos contacts vous voient en double et ces conversations ne se synchronisent pas. Gardez \
                 celui où sont les bonnes conversations. Pour garder celui d'ici, faites ceci sur « {nom} »."
            ),
        );
        if !self.adopter {
            self.adopter = bouton(ui, &format!("Garder le compte de « {nom} »…"), Role::Normal, true);
        } else {
            gris(
                ui,
                "Les conversations Lazarus de cet appareil seront effacées, sans retour possible, et remplacées par celles de l'autre. \
                 WhatsApp, Telegram et Instagram ne changent pas.",
            );
            ui.horizontal(|ui| {
                if bouton(ui, "Annuler", Role::Normal, true) {
                    self.adopter = false;
                }
                if bouton(ui, "Effacer et remplacer", Role::Destructive, true) {
                    self.adopter = false;
                    action = Some(Action::Adopter);
                }
            });
        }
        ui.add_space(8.0);
        action
    }

    /// Ma demande est partie : montrer le code à taper sur l'autre appareil.
    fn attente(&mut self, ui: &mut egui::Ui, texte: &str, code: &str, par_whatsapp: bool) -> Option<Action> {
        let lisible = format!("{} {}", &code[..code.len() / 2], &code[code.len() / 2..]);
        let etape = |ui: &mut egui::Ui, t: &str| ui.add(egui::Label::new(RichText::new(t).font(theme::bold(15.0))).wrap());
        if par_whatsapp {
            etape(ui, "Tapez ce code sur l'autre appareil");
            ui.label(RichText::new(lisible).font(theme::bold(32.0)));
            gris(ui, "Lazarus vient d'y afficher votre demande. Gardez les deux ouverts. Valable dix minutes.");
        } else {
            if TELEPHONE {
                etape(ui, "1. Copiez la demande et collez-la sur l'autre appareil");
                gris(ui, "Là-bas : Paramètres, « Relier sans WhatsApp ».");
            } else {
                etape(ui, "1. Scannez ceci avec l'appareil photo du téléphone, puis ouvrez Lazarus");
                ui.add_space(4.0);
                qr::dessiner(ui, texte, ui.available_width().min(380.0));
                ui.add_space(4.0);
                gris(
                    ui,
                    "Si le scan n'ouvre pas Lazarus : copiez la demande et collez-la sur le téléphone, dans Paramètres, « Relier sans WhatsApp ».",
                );
            }
            ui.add_space(8.0);
            etape(ui, "2. Tapez ce code sur l'autre appareil, quand il le demande");
            ui.label(RichText::new(lisible).font(theme::bold(32.0)));
            gris(ui, "Valable dix minutes. Ne donnez la demande à personne d'autre.");
        }
        let t = ui.input(|i| i.time);
        let copie = self.copie.is_some_and(|c| t - c < 2.0);
        ui.horizontal(|ui| {
            if bouton(ui, if copie { "Demande copiée" } else { "Copier la demande" }, Role::Normal, true) {
                ui.ctx().copy_text(texte.to_owned());
                self.copie = Some(t);
            }
            bouton(ui, "Annuler", Role::Normal, true).then_some(Action::Annuler)
        })
        .inner
    }

    fn a_la_main(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        gris(
            ui,
            if TELEPHONE {
                "Le plus simple : sur le PC, touchez « Créer une demande », puis scannez le QR code affiché avec l'appareil photo du téléphone."
            } else {
                "Créez une demande ici, puis scannez-la avec le téléphone."
            },
        );
        if bouton(ui, "Créer une demande", Role::Normal, true) {
            return Some(Action::Chercher(false));
        }
        ui.add_space(8.0);
        gris(ui, "Ou collez ici la demande créée sur l'autre appareil. Le code à six chiffres se tape juste après.");
        let champ = egui::TextEdit::singleline(&mut self.collee).hint_text("Demande de l'autre appareil").desired_width(320.0);
        let rep = ui.add(champ.margin(egui::vec2(10.0, 8.0)));
        clavier::suivre(&rep, &self.collee, clavier::Genre::Ligne);
        if rep.changed() {
            self.refusee = false;
        }
        let code_seul = est_un_code(&self.collee);
        if code_seul || self.refusee {
            let t = if !code_seul {
                "Demande illisible ou expirée. Créez-en une nouvelle."
            } else if TELEPHONE {
                "Ce code vient en second. Scannez d'abord le QR code du PC, ou collez ici sa demande : Lazarus demandera le code ensuite."
            } else {
                "Ce code vient en second. Collez d'abord ici la demande de l'autre appareil : Lazarus demandera le code ensuite."
            };
            ui.add(egui::Label::new(RichText::new(t).color(theme::WARN())).wrap());
        }
        let ok = !code_seul && !self.collee.trim().is_empty();
        bouton(ui, "Continuer", Role::Primary, ok).then(|| Action::Lire(std::mem::take(&mut self.collee)))
    }

    /// Réponse à `Action::Lire`.
    pub fn lue(&mut self, ok: bool) {
        self.refusee = !ok;
    }
}

#[cfg(test)]
mod tests {
    use super::est_un_code;

    #[test]
    fn code_ou_demande() {
        assert!(est_un_code("965 164") && est_un_code(" 965164 "));
        assert!(!est_un_code("") && !est_un_code("96516") && !est_un_code("lazarus-appareil1:965164"));
    }
}
