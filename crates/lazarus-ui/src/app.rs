//! État de l'application et boucle d'affichage.
use crate::ui::{comptes, emoji, fil, liste, theme};
use crate::{clipboard, insets, notify, sysprefs};
use eframe::egui::{self, Margin, RichText};
use lazarus_core::base::{Contact, EtatContact};
use lazarus_core::connecteur::Commande;
use lazarus_core::hub::Hub;
use lazarus_core::modele::{Conversation, IdConv, Message};
use std::time::Duration;

const MOBILE: f32 = 768.0;
const MAX_MESSAGES: u32 = 400;

pub struct App {
    hub: Hub,
    conversations: Vec<Conversation>,
    active: Option<IdConv>,
    messages: Vec<Message>,
    /// Contact Lazarus de la conversation ouverte.
    contact: Option<Contact>,
    fiche: bool,
    bloquer: bool,
    brouillon: String,
    filtre: liste::Filtre,
    comptes: comptes::Comptes,
    voir_comptes: bool,
    avis: Option<(String, f64)>,
    focus_saisie: bool,
    // Suivi du système
    marges: ([f32; 4], f64),
    prefs_vues: Option<f64>,
    style_mobile: Option<bool>,
    champ: Option<(egui::Id, f64)>,
    a_coller: Option<String>,
}

impl App {
    pub fn new(hub: Hub) -> Self {
        let mut a = Self {
            hub,
            conversations: vec![],
            active: None,
            messages: vec![],
            contact: None,
            fiche: false,
            bloquer: false,
            brouillon: String::new(),
            filtre: Default::default(),
            comptes: Default::default(),
            voir_comptes: false,
            avis: None,
            focus_saisie: false,
            marges: ([0.0; 4], -10.0),
            prefs_vues: None,
            style_mobile: None,
            champ: None,
            a_coller: None,
        };
        a.hub.relever();
        let r = a.hub.base().reglage("emojis");
        emoji::charger(a.signaler(r));
        a.recharger();
        a.voir_comptes = a.conversations.is_empty();
        a
    }

    fn signaler<T: Default>(&mut self, r: Result<T, impl std::fmt::Display>) -> T {
        r.unwrap_or_else(|e| {
            log::error!("base locale : {e}");
            self.avis = Some(("Erreur de la base locale".into(), 0.0));
            T::default()
        })
    }

    fn recharger(&mut self) {
        let l = self.hub.conversations();
        self.conversations = self.signaler(l);
        if let Some(c) = &self.active {
            let m = self.hub.base().messages(c, MAX_MESSAGES);
            self.messages = self.signaler(m);
            if let Some(c) = self.active.clone().filter(|c| c.reseau.chiffre()) {
                let k = self.hub.base().contact(&c.id);
                self.contact = self.signaler(k);
            }
        }
    }

    fn garder_brouillon(&mut self) {
        if let Some(c) = &self.active {
            let r = self.hub.base().garder_brouillon(c, &self.brouillon);
            self.signaler(r);
        }
    }

    fn choisir(&mut self, c: Option<IdConv>) {
        self.garder_brouillon();
        self.avis = None;
        self.voir_comptes = false;
        self.messages.clear();
        self.brouillon.clear();
        (self.contact, self.fiche, self.bloquer) = (None, false, false);
        self.active = c;
        if let Some(c) = self.active.clone() {
            let (o, b) = (self.hub.ouvrir(&c), self.hub.base().brouillon(&c));
            self.signaler(o);
            self.brouillon = self.signaler(b);
            self.focus_saisie = true;
        }
        self.recharger();
    }

    fn relever(&mut self, ctx: &egui::Context) {
        let r = self.hub.relever();
        let devant = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        for m in &r.nouveaux {
            if devant && self.active.as_ref() == Some(&m.conv) && !self.voir_comptes {
                let l = self.hub.lire(&m.conv);
                self.signaler(l);
            } else {
                notify::notifier(if m.auteur.is_empty() { m.conv.reseau.nom() } else { &m.auteur }, &m.texte);
            }
        }
        if let Some((res, t)) = r.avis.last() {
            self.avis = Some((format!("{} : {t}", res.nom()), 0.0));
        }
        if r.change {
            self.recharger();
        }
        if r.ouvrir.is_some() {
            self.choisir(r.ouvrir);
        }
    }

    /// Apparence, taille du texte et cibles tactiles suivent le système.
    fn suivre_systeme(&mut self, ctx: &egui::Context, mobile: bool) {
        let t = ctx.input(|i| i.time);
        let mut refaire = self.style_mobile != Some(mobile);
        if self.prefs_vues.is_none_or(|p| t - p > 2.0) {
            self.prefs_vues = Some(t);
            let p = sysprefs::current();
            refaire |= theme::set_appearance(!p.dark.unwrap_or(true), p.high_contrast);
            if clipboard::native() {
                ctx.set_zoom_factor(p.font_scale.clamp(0.8, 2.0));
            }
        }
        if refaire {
            theme::restyle(ctx, mobile);
            ctx.global_style_mut(|s| s.spacing.interact_size.y = if mobile { 44.0 } else { 28.0 });
            self.style_mobile = Some(mobile);
            ctx.request_repaint();
        }
    }

    /// Android : le « Coller » du clavier n'atteint pas une `NativeActivity`, d'où cette pastille.
    fn presse_papiers(&mut self, ctx: &egui::Context) {
        if !clipboard::native() {
            return;
        }
        let copies: Vec<String> = ctx.output(|o| {
            o.commands.iter().filter_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t.clone()) } else { None }).collect()
        });
        copies.iter().for_each(|t| clipboard::set(t));
        let t = ctx.input(|i| i.time);
        if ctx.egui_wants_keyboard_input()
            && let Some(id) = ctx.memory(|m| m.focused())
        {
            self.champ = Some((id, t));
        }
        let Some((id, vu)) = self.champ else { return };
        if t - vu > 0.8 {
            self.champ = None;
            return;
        }
        let rep = egui::Area::new(egui::Id::new("coller"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, [-14.0, -72.0])
            .show(ctx, |ui| {
                let b = egui::Button::new(RichText::new("Coller").font(theme::bold(14.0)).color(theme::ON_FILL()));
                ui.add(b.fill(theme::ACCENT()).corner_radius(22).min_size(egui::vec2(110.0, 44.0)))
            })
            .inner;
        if rep.contains_pointer() && ctx.input(|i| i.pointer.any_pressed()) {
            self.a_coller = clipboard::get();
            ctx.memory_mut(|m| m.request_focus(id));
            self.champ = Some((id, t));
            ctx.request_repaint();
        }
    }

    fn panneau_liste(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Lazarus").font(theme::bold(20.0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.selectable_label(self.voir_comptes, "Comptes").clicked() {
                    self.voir_comptes = !self.voir_comptes;
                }
            });
        });
        // Un filtre sans conversation ne mènerait à rien.
        let mut reseaux = self.hub.reseaux();
        reseaux.retain(|r| self.conversations.iter().any(|c| c.cle.reseau == *r));
        let choix = liste::afficher(ui, &mut self.filtre, &reseaux, &self.conversations, self.active.as_ref());
        if choix.is_some() {
            self.choisir(choix);
        }
    }

    fn panneau_comptes(&mut self, ui: &mut egui::Ui, mobile: bool) {
        ui.horizontal(|ui| {
            if mobile && fil::retour(ui) {
                self.voir_comptes = false;
            }
            ui.label(RichText::new("Comptes").font(theme::bold(20.0)));
        });
        ui.add_space(6.0);
        let action = egui::ScrollArea::vertical()
            .id_salt("comptes")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(640.0));
                self.comptes.afficher(ui, &self.hub)
            })
            .inner;
        match action {
            Some(comptes::Action::Commander(r, c)) => self.hub.commander(r, c),
            Some(comptes::Action::Deconnecter(r)) => {
                let x = self.hub.deconnecter(r);
                self.signaler(x);
                if self.active.as_ref().is_some_and(|c| c.reseau == r) {
                    self.active = None;
                    self.brouillon.clear();
                    self.messages.clear();
                }
                self.recharger();
            }
            None => {}
        }
    }

    fn panneau_fil(&mut self, ui: &mut egui::Ui, mobile: bool) {
        let Some(c) = self.active.as_ref().and_then(|a| self.conversations.iter().find(|c| c.cle == *a)).cloned() else {
            ui.centered_and_justified(|ui| ui.label(RichText::new("Choisissez une conversation.").color(theme::MUTED())));
            return;
        };
        let mut a = fil::Actions::default();
        fil::entete(ui, &c, self.contact.as_ref(), self.fiche, mobile, &mut a);
        ui.separator();
        if self.fiche {
            fil::fiche(ui, &c.titre, self.contact.as_ref(), &mut self.bloquer, &mut a);
        } else {
            let demande = self.contact.as_ref().is_some_and(|k| k.etat == EtatContact::Demande);
            egui::Panel::bottom("saisie").frame(egui::Frame::new().inner_margin(Margin::symmetric(0, 8))).show_separator_line(false).show(
                ui,
                |ui| {
                    if demande {
                        return fil::demande(ui, &c.titre, &mut a);
                    }
                    let r = fil::saisie(ui, &mut self.brouillon, c.cle.reseau.nom(), mobile, &mut a);
                    if let Some(v) = emoji::a_garder() {
                        let r = self.hub.base().regler("emojis", &v);
                        self.signaler(r);
                    }
                    if std::mem::take(&mut self.focus_saisie) && !mobile {
                        r.request_focus();
                    }
                    if r.lost_focus() {
                        self.garder_brouillon();
                    }
                },
            );
            fil::messages(ui, &c, &self.messages, &mut a);
        }

        if a.details {
            (self.fiche, self.bloquer) = (!self.fiche, false);
        }
        if let Some(v) = a.verifie {
            let r = self.hub.base().verifier_contact(&c.cle.id, v);
            self.signaler(r);
            self.recharger();
        }
        if a.accepter {
            self.hub.commander(c.cle.reseau, Commande::AccepterContact { conv: c.cle.id.clone() });
        }
        if a.bloquer {
            self.hub.commander(c.cle.reseau, Commande::BloquerContact { conv: c.cle.id.clone() });
            self.choisir(None);
            return;
        }
        if a.envoyer && !self.brouillon.trim().is_empty() {
            let r = self.hub.envoyer(&c.cle, &self.brouillon);
            let ok = r.is_ok();
            self.signaler(r);
            if ok {
                self.brouillon.clear();
                self.garder_brouillon();
            }
            self.focus_saisie = true;
            self.recharger();
        }
        if let Some(id) = a.renvoyer {
            let r = self.hub.renvoyer(&c.cle, &id);
            self.signaler(r);
            self.recharger();
        }
        if a.retour {
            if std::mem::take(&mut self.fiche) {
                return;
            }
            self.choisir(None);
        }
    }

    fn bandeau(&mut self, ctx: &egui::Context) {
        let t = ctx.input(|i| i.time);
        let Some((texte, fin)) = &mut self.avis else { return };
        if *fin == 0.0 {
            *fin = t + 6.0;
        }
        if t > *fin {
            self.avis = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Area::new(egui::Id::new("avis")).order(egui::Order::Foreground).anchor(egui::Align2::CENTER_BOTTOM, [0.0, -72.0]).show(
            ctx,
            |ui| {
                theme::card_ex(ui, theme::CARD(), egui::Stroke::new(1.0, theme::WARN()), 4, Margin::same(12), |ui| {
                    ui.set_max_width(360.0);
                    ui.label(texte.as_str());
                });
            },
        );
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if let Some(t) = self.a_coller.take() {
            raw.events.push(egui::Event::Paste(t));
        }
        if let Some(m) = insets::current_px() {
            if self.marges.0 != m {
                self.marges = (m, ctx.input(|i| i.time));
            }
            let k = ctx.pixels_per_point().max(0.5);
            raw.safe_area_insets =
                Some(egui::SafeAreaInsets(egui::epaint::MarginF32 { top: m[0] / k, right: m[1] / k, bottom: m[2] / k, left: m[3] / k }));
        }
    }

    fn on_exit(&mut self) {
        self.garder_brouillon();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.relever(&ctx);
        let t = ctx.input(|i| i.time);
        if t - self.marges.1 < 0.6 {
            ctx.request_repaint(); // clavier en mouvement
        }
        ctx.request_repaint_after(Duration::from_secs(if insets::current_px().is_some() { 1 } else { 5 }));
        let ecran = ctx.content_rect();
        let mobile = ecran.width() < MOBILE;
        self.suivre_systeme(&ctx, mobile);
        if ctx.input(|i| i.key_pressed(egui::Key::BrowserBack) || i.key_pressed(egui::Key::Escape)) && !emoji::fermer(&ctx) {
            if self.voir_comptes {
                self.voir_comptes = false;
            } else if self.fiche {
                self.fiche = false;
            } else if mobile && self.active.is_some() {
                self.choisir(None);
            }
        }
        // Ctrl+F : rechercher ; Ctrl+, : comptes.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("recherche")));
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)) {
            self.voir_comptes = !self.voir_comptes;
        }
        // Marges système (encoche, barre de navigation, clavier).
        let vue = ctx.viewport_rect();
        let marge = Margin {
            left: 12i8.saturating_add((ecran.left() - vue.left()).clamp(0.0, 100.0) as i8),
            right: 12i8.saturating_add((vue.right() - ecran.right()).clamp(0.0, 100.0) as i8),
            top: 10i8.saturating_add((ecran.top() - vue.top()).clamp(0.0, 100.0) as i8),
            bottom: 4,
        };
        let bas = (vue.bottom() - ecran.bottom()).max(0.0);
        if bas > 0.0 {
            // Le clavier dépasse ce que `Margin` (i8) peut exprimer : un panneau vide prend la place.
            egui::Panel::bottom("bas").exact_size(bas).show_separator_line(false).show(ui, |_| {});
        }
        let cadre = egui::Frame::new().fill(theme::CARBON()).inner_margin(marge);
        if mobile {
            egui::CentralPanel::default().frame(cadre).show(ui, |ui| {
                if self.voir_comptes {
                    self.panneau_comptes(ui, true);
                } else if self.active.is_some() {
                    self.panneau_fil(ui, true);
                } else {
                    self.panneau_liste(ui);
                }
            });
        } else {
            egui::Panel::left("liste")
                .default_size(330.0)
                .size_range(260.0..=460.0)
                .frame(egui::Frame::new().fill(theme::PANEL()).inner_margin(marge))
                .show(ui, |ui| self.panneau_liste(ui));
            egui::CentralPanel::default()
                .frame(cadre)
                .show(ui, |ui| if self.voir_comptes { self.panneau_comptes(ui, false) } else { self.panneau_fil(ui, false) });
        }
        self.bandeau(&ctx);
        self.presse_papiers(&ctx);
    }
}
