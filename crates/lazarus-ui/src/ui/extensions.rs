//! Section « Extensions » des paramètres : fonctions que l'on coupe, modules que l'on ajoute ou retire.
use super::theme::{self, Role};
use eframe::egui::{self, RichText};
use lazarus_core::extensions::{Candidate, Extensions, Fonction, Infos};
use lazarus_core::maj::DEPOT;
use std::sync::mpsc;

pub enum Action {
    Fonction(Fonction, bool),
    Activer(String, bool),
    Retirer(String),
    Choisir,
    /// La candidate affichée.
    Installer,
    Annuler,
}

type Lu = Result<Vec<u8>, String>;

pub struct Page {
    /// Lue, en attente d'un accord ; ou pourquoi elle est refusée.
    pub candidate: Option<Result<Candidate, String>>,
    tx: mpsc::Sender<Lu>,
    rx: mpsc::Receiver<Lu>,
}

impl Default for Page {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self { candidate: None, tx, rx }
    }
}

fn decrire(f: Fonction) -> (&'static str, &'static str) {
    match f {
        Fonction::Gifs => ("GIF", "Chercher un GIF et l'envoyer."),
        Fonction::Vocaux => ("Messages vocaux", "Enregistrer un message. Ceux que vous recevez se lisent toujours."),
        Fonction::Appels => {
            ("Appels", "Appeler vos contacts Lazarus. Désactivés, ils ne sonnent plus ici : la personne qui appelle reste sans réponse.")
        }
        Fonction::Liens => ("Aperçus des liens", "Montrer l'image et le titre de la page."),
    }
}

fn gris(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).color(theme::MUTED())).wrap());
}

fn origine(i: &Infos) -> String {
    [("Version ", &i.version), ("par ", &i.auteur)]
        .iter()
        .filter(|x| !x.1.is_empty())
        .map(|(a, b)| format!("{a}{b}"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Page {
    /// Ouvre le sélecteur de fichiers du système, sur un fil à part.
    pub fn choisir(&self, ctx: &egui::Context) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            if let Some(r) = crate::fichiers::extension() {
                let _ = tx.send(r);
                ctx.request_repaint();
            }
        });
    }

    pub fn relever(&mut self, e: &Extensions) {
        if let Some(r) = self.rx.try_iter().last() {
            self.candidate = Some(r.and_then(|m| e.lire(m)));
        }
    }

    pub fn afficher(&self, ui: &mut egui::Ui, e: &Extensions) -> Option<Action> {
        let mut action = None;
        ui.label(RichText::new("Extensions").font(theme::bold(16.0)));
        ui.add_space(4.0);
        gris(ui, "Choisissez ce que Lazarus sait faire.");
        ui.add_space(8.0);
        for f in Fonction::TOUTES {
            let (nom, detail) = decrire(f);
            let mut oui = e.a(f);
            if theme::reglage(ui, &mut oui, nom, Some(detail), theme::ACCENT()) {
                action = Some(Action::Fonction(f, oui));
            }
        }
        for u in e.toutes() {
            let mut oui = u.active;
            let detail = if u.livree { u.infos.description.clone() } else { format!("{}\n{}", u.infos.description, origine(&u.infos)) };
            if theme::reglage(ui, &mut oui, &u.infos.nom, Some(&detail), theme::ACCENT()) {
                action = Some(Action::Activer(u.id.clone(), oui));
            }
            if !u.livree {
                ui.push_id(&u.id, |ui| {
                    if theme::bouton(ui, &format!("Retirer {}", u.infos.nom), Role::Destructive, theme::ACCENT(), false) {
                        action = Some(Action::Retirer(u.id.clone()));
                    }
                });
                ui.add_space(6.0);
            }
        }
        ui.add_space(6.0);
        if let Some(Ok(c)) = &self.candidate {
            return self.accord(ui, c).or(action);
        }
        if let Some(Err(t)) = &self.candidate {
            ui.add(egui::Label::new(RichText::new(t).color(theme::WARN())).wrap());
            ui.add_space(6.0);
        }
        if theme::bouton(ui, "Installer une extension…", Role::Normal, theme::ACCENT(), false) {
            action = Some(Action::Choisir);
        }
        ui.add_space(6.0);
        gris(ui, "Une extension est un fichier .wasm, écrit en Rust.");
        ui.hyperlink_to("Écrire une extension", format!("{DEPOT}/blob/main/extensions/README.md"));
        action
    }

    fn accord(&self, ui: &mut egui::Ui, c: &Candidate) -> Option<Action> {
        let mut action = None;
        ui.separator();
        ui.add_space(4.0);
        let t = match &c.remplace {
            Some(v) if v.is_empty() => format!("Remplacer {} ?", c.infos.nom),
            Some(v) => format!("Remplacer {} {v} ?", c.infos.nom),
            None => format!("Installer {} ?", c.infos.nom),
        };
        ui.add(egui::Label::new(RichText::new(t).font(theme::bold(15.0))).wrap());
        ui.add(egui::Label::new(&c.infos.description).wrap());
        gris(ui, &origine(&c.infos));
        ui.add_space(4.0);
        let t = "Elle pourra lire et changer le texte de vos messages, y compris ceux des conversations chiffrées. \
                 Elle n'aura accès ni à Internet, ni à vos fichiers, ni à vos comptes.";
        ui.add(egui::Label::new(t).wrap());
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if theme::bouton(ui, "Annuler", Role::Normal, theme::ACCENT(), false) {
                action = Some(Action::Annuler);
            }
            let faire = if c.remplace.is_some() { "Remplacer" } else { "Installer" };
            if theme::bouton(ui, faire, Role::Primary, theme::ACCENT(), false) {
                action = Some(Action::Installer);
            }
        });
        action
    }
}
