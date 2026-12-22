//! Liste unique des conversations, tous réseaux confondus.
use super::{couleur, monogramme, theme, tronque};
use chrono::{Local, TimeZone};
use eframe::egui::{self, Align2, Color32, Sense, Stroke, pos2, vec2};
use lazarus_core::modele::{Conversation, IdConv, Reseau};

#[derive(Default)]
pub struct Filtre {
    pub texte: String,
    pub reseau: Option<Reseau>,
}

impl Filtre {
    pub fn garde(&self, c: &Conversation) -> bool {
        let t = self.texte.trim().to_lowercase();
        self.reseau.is_none_or(|r| r == c.cle.reseau)
            && (t.is_empty() || c.titre.to_lowercase().contains(&t) || c.apercu.to_lowercase().contains(&t))
    }
}

pub fn heure(ms: i64) -> String {
    Local.timestamp_millis_opt(ms).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

/// « Aujourd'hui », « Hier » ou la date : séparateur du fil.
pub fn jour(ms: i64) -> String {
    let Some(d) = Local.timestamp_millis_opt(ms).single() else { return String::new() };
    match (Local::now().date_naive() - d.date_naive()).num_days() {
        0 => "Aujourd'hui".into(),
        1 => "Hier".into(),
        _ => d.format("%d/%m/%Y").to_string(),
    }
}

/// Heure du jour, sinon la date.
pub fn quand(ms: i64) -> String {
    let Some(d) = Local.timestamp_millis_opt(ms).single().filter(|_| ms > 0) else { return String::new() };
    let auj = Local::now().date_naive();
    if d.date_naive() == auj { d.format("%H:%M").to_string() } else { d.format("%d/%m").to_string() }
}

/// Cadenas dessiné (absent des polices) : réservé aux conversations chiffrées par Lazarus.
pub fn cadenas(p: &egui::Painter, c: egui::Pos2, couleur: Color32) {
    p.rect_filled(egui::Rect::from_center_size(c + vec2(0.0, 2.5), vec2(9.0, 7.0)), 1.0, couleur);
    let s = Stroke::new(1.5, couleur);
    p.line_segment([c + vec2(-2.8, -1.0), c + vec2(-2.8, -4.0)], s);
    p.line_segment([c + vec2(2.8, -1.0), c + vec2(2.8, -4.0)], s);
    p.line_segment([c + vec2(-2.8, -4.5), c + vec2(2.8, -4.5)], s);
}

/// Renvoie la conversation touchée.
pub fn afficher(ui: &mut egui::Ui, f: &mut Filtre, reseaux: &[Reseau], l: &[Conversation], active: Option<&IdConv>) -> Option<IdConv> {
    ui.add(
        egui::TextEdit::singleline(&mut f.texte)
            .id(egui::Id::new("recherche"))
            .hint_text("Rechercher")
            .desired_width(f32::INFINITY)
            .margin(vec2(10.0, 8.0)),
    );
    if reseaux.len() > 1 {
        egui::ScrollArea::horizontal().id_salt("filtres").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(
            ui,
            |ui| {
                ui.horizontal(|ui| {
                    if ui.selectable_label(f.reseau.is_none(), "Tout").clicked() {
                        f.reseau = None;
                    }
                    for r in reseaux {
                        if ui.selectable_label(f.reseau == Some(*r), r.nom()).clicked() {
                            f.reseau = if f.reseau == Some(*r) { None } else { Some(*r) };
                        }
                    }
                })
            },
        );
    }
    ui.add_space(4.0);
    let vus: Vec<&Conversation> = l.iter().filter(|c| f.garde(c)).collect();
    if vus.is_empty() {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            let t = if l.is_empty() {
                "Aucune conversation.\nReliez un compte ou ajoutez un contact dans Comptes."
            } else {
                "Aucun résultat."
            };
            ui.label(egui::RichText::new(t).color(theme::MUTED()));
        });
        return None;
    }
    let mut choix = None;
    let h = 68.0;
    ui.spacing_mut().item_spacing.y = 2.0;
    egui::ScrollArea::vertical().id_salt("conversations").auto_shrink([false, false]).show_rows(ui, h, vus.len(), |ui, plage| {
        for c in &vus[plage] {
            if ligne(ui, c, h, active == Some(&c.cle)) {
                choix = Some(c.cle.clone());
            }
        }
    });
    choix
}

fn ligne(ui: &mut egui::Ui, c: &Conversation, h: f32, active: bool) -> bool {
    let (r, rep) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    rep.widget_info(|| {
        let nl = if c.non_lus > 0 { format!(", {} non lus", c.non_lus) } else { String::new() };
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            true,
            active,
            format!("{} sur {}{nl}, {}", c.titre, c.cle.reseau.nom(), c.apercu),
        )
    });
    let p = ui.painter_at(r);
    if active || rep.hovered() {
        p.rect_filled(r, theme::RADIUS, if active { theme::accent_wash() } else { theme::CARD_HOVER() });
    }
    if rep.has_focus() {
        p.rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    // Vignette : le réseau se lit, il ne se devine pas à la couleur. Le sceau est plein, les autres sont ouvertes.
    let v = egui::Rect::from_min_size(r.min + vec2(10.0, 14.0), vec2(40.0, 40.0));
    if c.cle.reseau.chiffre() {
        p.rect_filled(v, 20.0, theme::SCEAU());
        cadenas(&p, v.center(), theme::ON_FILL());
    } else {
        p.rect_stroke(v, theme::RADIUS, Stroke::new(1.0, theme::DIM()), egui::StrokeKind::Inside);
        p.text(v.center(), Align2::CENTER_CENTER, monogramme(c.cle.reseau), theme::bold(13.0), couleur(c.cle.reseau));
    }
    let (x, droite) = (v.right() + 12.0, r.right() - 10.0);
    let nouveau = c.non_lus > 0;
    let teinte = if nouveau { theme::ACCENT() } else { theme::MUTED() };
    let heure = p.text(pos2(droite, r.top() + 14.0), Align2::RIGHT_TOP, quand(c.dernier), theme::regular(12.0), teinte);
    let titre = tronque(&p, &c.titre, theme::bold(15.5), theme::TEXT(), heure.left() - 8.0 - x);
    p.galley(pos2(x, r.top() + 12.0), titre, theme::TEXT());
    let mut fin = droite;
    if nouveau {
        let g = p.layout_no_wrap(c.non_lus.min(999).to_string(), theme::bold(12.0), theme::ON_FILL());
        let b = egui::Rect::from_min_size(
            pos2(droite - (g.size().x + 12.0).max(20.0), r.top() + 36.0),
            vec2((g.size().x + 12.0).max(20.0), 20.0),
        );
        p.rect_filled(b, 10.0, theme::ACCENT());
        p.galley(b.center() - g.size() / 2.0, g, theme::ON_FILL());
        fin = b.left() - 8.0;
    }
    let apercu = if c.apercu.is_empty() { "Aucun message" } else { &c.apercu };
    let ton = if nouveau { theme::TEXT() } else { theme::MUTED() };
    p.galley(pos2(x, r.top() + 37.0), tronque(&p, apercu, theme::regular(13.5), ton, fin - x), ton);
    rep.clicked()
}
