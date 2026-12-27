//! Comptes reliés : connexion, QR, codes, déconnexion.
use super::galerie::But;
use super::galerie::Galerie;
use super::theme::{self, Role};
use super::{icone, qr};
use crate::clavier;
use eframe::egui::{self, Margin, RichText};
use lazarus_core::connecteur::{Commande, EtatConnexion};
use lazarus_core::hub::Hub;
use lazarus_core::modele::Reseau;
use std::collections::HashMap;

/// Réglage : nom du fichier de ma photo de profil Lazarus.
pub const MA_PHOTO: &str = "ma_photo";

#[derive(Default)]
pub struct Comptes {
    saisies: HashMap<Reseau, String>,
    /// Dernière question affichée.
    question: Option<(Reseau, String)>,
    ticket_recu: String,
    /// Numéro de la personne à inviter, et pourquoi il a été refusé.
    numero: String,
    refus: &'static str,
    /// Mon nom et mon numéro, d'après WhatsApp.
    identite: Option<(String, String)>,
    photo: Option<String>,
    /// Le compte Lazarus est tenu par un autre de mes appareils.
    invite: bool,
    /// Moment de la dernière copie, pour le confirmer sur le bouton.
    copie: Option<f64>,
    /// Réseau dont on attend la confirmation : (réseau, déconnexion ?).
    confirmer: Option<(Reseau, bool)>,
}

pub enum Action {
    Commander(Reseau, Commande),
    Deconnecter(Reseau),
    RetirerPhoto,
    Inviter(String),
}

fn risque(r: Reseau) -> Option<&'static str> {
    match r {
        Reseau::WhatsApp | Reseau::Instagram => Some(
            "Lazarus n'est pas un client officiel. Ce réseau peut suspendre votre compte s'il le détecte. \
             Mieux vaut commencer avec un compte secondaire.",
        ),
        Reseau::GoogleMessages => Some(if cfg!(target_os = "android") {
            "Lazarus n'est pas un client officiel : Google peut fermer cette liaison. Elle passe par Google Messages, qui doit être \
                 installé sur ce téléphone. La connexion à votre compte Google est gardée chiffrée par le téléphone."
        } else {
            "Lazarus n'est pas un client officiel : Google peut fermer cette liaison. Les SMS partent du téléphone, \
                 qui doit rester allumé et connecté. La connexion à votre compte Google est gardée dans le trousseau du système."
        }),
        _ => None,
    }
}

impl Comptes {
    pub fn afficher(&mut self, ui: &mut egui::Ui, hub: &Hub, g: &mut Galerie) -> Option<Action> {
        let mut action = None;
        self.photo = hub.base().reglage(MA_PHOTO).ok().flatten().filter(|f| !f.is_empty());
        self.invite = hub.invite();
        self.identite = hub.identite().map(|(n, t)| (n.to_string(), t.to_string()));
        for r in hub.reseaux() {
            theme::card(ui, Margin::same(16), |ui| {
                ui.set_width(ui.available_width());
                if let Some(a) = self.carte(ui, r, hub.etat(r), hub.ticket(), g) {
                    action = Some(a);
                }
            });
            ui.add_space(8.0);
        }
        action
    }

    fn carte(&mut self, ui: &mut egui::Ui, r: Reseau, etat: EtatConnexion, ticket: Option<&str>, g: &mut Galerie) -> Option<Action> {
        let k = theme::ACCENT();
        let relie = !matches!(etat, EtatConnexion::Absent);
        ui.horizontal(|ui| {
            let (z, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
            icone::dessiner(ui.painter(), z.center(), 28.0, r);
            ui.label(RichText::new(r.nom()).font(theme::bold(17.0)).color(if r.chiffre() { theme::SCEAU() } else { theme::TEXT() }));
        });
        match &etat {
            EtatConnexion::Absent if r.chiffre() => note(ui, "Messages chiffrés de bout en bout. Il suffit d'un nom."),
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
            EtatConnexion::Code { code, aide } => {
                ui.label(aide);
                if code.is_ascii() {
                    // Groupé par quatre et en grand : il se recopie d'un écran à l'autre.
                    let lisible = code.as_bytes().chunks(4).map(String::from_utf8_lossy).collect::<Vec<_>>().join(" ");
                    ui.add(egui::Label::new(RichText::new(lisible).font(theme::bold(28.0)).color(theme::TEXT())).selectable(true));
                } else {
                    // Emoji à retrouver sur le téléphone.
                    let coupe = egui::text::TextWrapping::default();
                    super::emoji::texte(ui.ctx(), code, theme::bold(48.0), theme::TEXT(), coupe).afficher(ui, false);
                }
            }
            EtatConnexion::Attend(d) => {
                ui.label(RichText::new(&d.titre).font(theme::bold(14.0)));
                if !d.souci.is_empty() {
                    ui.label(RichText::new(&d.souci).color(theme::WARN()));
                }
                if d.navigateur {
                    note(ui, "Une fenêtre s'ouvre sur le site du réseau. Lazarus ne voit pas votre mot de passe.");
                    if theme::bouton(ui, "Se connecter dans une fenêtre", Role::Primary, k, false) {
                        return Some(Action::Commander(r, Commande::ParNavigateur));
                    }
                    ui.add_space(8.0);
                }
                note(ui, &d.aide);
                let s = self.saisies.entry(r).or_default();
                let rep = ui.add(egui::TextEdit::singleline(s).password(d.secret).desired_width(320.0).margin(egui::vec2(10.0, 8.0)));
                clavier::suivre(&rep, s, if d.secret { clavier::Genre::Secret } else { clavier::Genre::Ligne });
                // Une nouvelle question prend le clavier, une seule fois.
                if self.question.as_ref() != Some(&(r, d.titre.clone())) {
                    self.question = Some((r, d.titre.clone()));
                    // Lazarus ne demande qu'un nom : celui de WhatsApp convient, reste à valider.
                    if let Some((nom, _)) = self.identite.as_ref().filter(|_| r.chiffre() && s.is_empty() && d.titre == "Votre nom") {
                        s.clone_from(nom);
                    }
                    if !d.navigateur {
                        rep.request_focus();
                    }
                }
                let entree = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let role = if d.navigateur { Role::Normal } else { Role::Primary };
                if (theme::bouton_ex(ui, "Valider", role, k, false, !s.trim().is_empty()) || entree) && !s.trim().is_empty() {
                    return Some(Action::Commander(r, Commande::Repondre(std::mem::take(s).trim().to_string())));
                }
            }
            EtatConnexion::Ailleurs { aide } => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("En attente de votre connexion…");
                });
                note(ui, aide);
            }
            EtatConnexion::Connecte { compte } => {
                ui.label(RichText::new(format!("Relié : {compte}")).color(theme::OK()));
                if let Some(t) = ticket.filter(|_| r.chiffre())
                    && let Some(a) = self.contacts(ui, t, g)
                {
                    return Some(a);
                }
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
            if matches!(etat, EtatConnexion::Absent | EtatConnexion::Erreur(_))
                && theme::bouton(ui, if r.chiffre() { "Créer mon compte" } else { "Relier" }, Role::Normal, k, false)
            {
                if risque(r).is_none() {
                    return Some(Action::Commander(r, Commande::Connecter));
                }
                self.confirmer = Some((r, false));
            }
            // Rien n'est encore relié : abandonner ne détruit rien, donc pas de confirmation.
            if matches!(
                etat,
                EtatConnexion::Attend(_) | EtatConnexion::Ailleurs { .. } | EtatConnexion::Qr { .. } | EtatConnexion::Code { .. }
            ) {
                return theme::bouton(ui, "Annuler", Role::Normal, k, false).then(|| {
                    self.saisies.remove(&r);
                    Action::Deconnecter(r)
                });
            }
            if relie && theme::bouton(ui, "Déconnecter…", Role::Normal, k, false) {
                self.confirmer = Some((r, true));
            }
            None
        })
        .inner
    }
}

/// Ma photo Lazarus. Renvoie `true` pour la retirer.
fn ma_photo(ui: &mut egui::Ui, photo: Option<&str>, g: &mut Galerie) -> bool {
    let mut retirer = false;
    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.horizontal(|ui| {
            if let Some(f) = photo {
                g.rond(ui, f, 56.0);
            }
            let t = if photo.is_some() { "Changer ma photo" } else { "Ajouter ma photo" };
            if theme::bouton(ui, t, Role::Normal, theme::ACCENT(), false) {
                g.choisir(ui.ctx(), But::Profil);
            }
            retirer = photo.is_some() && theme::bouton(ui, "Retirer", Role::Normal, theme::ACCENT(), false);
        });
        note(ui, "Seuls vos contacts acceptés verront votre photo. Le relais ne peut pas la lire.");
        ui.add_space(8.0);
    });
    retirer
}

impl Comptes {
    /// Ajouter quelqu'un : par son numéro, ou en échangeant des tickets.
    fn contacts(&mut self, ui: &mut egui::Ui, ticket: &str, g: &mut Galerie) -> Option<Action> {
        // Appareil invité : la photo se change sur celui qui a le compte.
        if !self.invite && ma_photo(ui, self.photo.as_deref(), g) {
            return Some(Action::RetirerPhoto);
        }
        let k = theme::ACCENT();
        ui.add_space(8.0);
        ui.label(RichText::new("Ajouter un contact").font(theme::bold(15.0)));
        match &self.identite {
            None => note(ui, "Reliez WhatsApp ci-dessous : votre numéro sera reconnu, et vous pourrez ajouter quelqu'un avec le sien."),
            Some((_, mien)) => {
                note(ui, &format!("Votre numéro, repris de WhatsApp : +{mien}"));
                let rep = ui.add(
                    egui::TextEdit::singleline(&mut self.numero)
                        .hint_text("Numéro de téléphone")
                        .desired_width(320.0)
                        .margin(egui::vec2(10.0, 8.0)),
                );
                clavier::suivre(&rep, &self.numero, clavier::Genre::Numero);
                if rep.changed() {
                    self.refus = "";
                }
                let entree = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                note(ui, "La personne recevra une invitation dans WhatsApp. Elle s'ajoute ici dès qu'elle accepte depuis son Lazarus.");
                if !self.refus.is_empty() {
                    ui.label(RichText::new(self.refus).color(theme::WARN()));
                }
                let ok = !self.numero.trim().is_empty();
                if (theme::bouton_ex(ui, "Inviter", Role::Primary, k, false, ok) || entree) && ok {
                    return Some(Action::Inviter(self.numero.trim().to_string()));
                }
            }
        }
        ui.add_space(12.0);
        let titre = RichText::new("Sans WhatsApp : échanger un ticket").font(theme::regular(14.0));
        egui::CollapsingHeader::new(titre).show(ui, |ui| self.tickets(ui, ticket)).body_returned.flatten()
    }

    /// Réponse à `Action::Inviter`.
    pub fn invite(&mut self, r: Result<(), &'static str>) {
        match r {
            Ok(()) => self.numero.clear(),
            Err(t) => self.refus = t,
        }
    }

    fn tickets(&mut self, ui: &mut egui::Ui, ticket: &str) -> Option<Action> {
        let k = theme::ACCENT();
        ui.label(RichText::new("Mon ticket").font(theme::bold(15.0)));
        note(ui, "Qui le possède peut vous écrire. Montrez-le, ou envoyez-le à la personne par un moyen sûr.");
        qr::dessiner(ui, ticket, ui.available_width().min(240.0));
        let t = ui.input(|i| i.time);
        let copie = self.copie.is_some_and(|c| t - c < 2.0);
        if theme::bouton(ui, if copie { "Ticket copié" } else { "Copier mon ticket" }, Role::Normal, k, false) {
            ui.ctx().copy_text(ticket.to_owned());
            self.copie = Some(t);
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Son ticket").font(theme::bold(15.0)));
        note(ui, "Collez ici le ticket que la personne vous a donné.");
        let rep = ui.add(
            egui::TextEdit::singleline(&mut self.ticket_recu).hint_text("lazarus1:…").desired_width(320.0).margin(egui::vec2(10.0, 8.0)),
        );
        clavier::suivre(&rep, &self.ticket_recu, clavier::Genre::Ligne);
        // Vérifié pendant la saisie : le bouton ne s'active que sur un ticket plausible.
        let ok = self.ticket_recu.trim().starts_with("lazarus1:");
        if !ok && !self.ticket_recu.trim().is_empty() {
            ui.label(RichText::new("Un ticket commence par « lazarus1: ».").color(theme::WARN()));
        }
        let ajoute = theme::bouton_ex(ui, "Ajouter le contact", Role::Primary, k, false, ok) && ok;
        ui.add_space(8.0);
        ajoute.then(|| Action::Commander(Reseau::Lazarus, Commande::AjouterContact(std::mem::take(&mut self.ticket_recu), None)))
    }
}

fn note(ui: &mut egui::Ui, t: &str) {
    if !t.is_empty() {
        ui.label(RichText::new(t).color(theme::MUTED()));
    }
}
