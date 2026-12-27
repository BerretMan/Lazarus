//! Liste unique des conversations, tous réseaux confondus : une ligne par personne.
use super::galerie::Galerie;
use super::{icone, theme, tronque};
use chrono::{Local, TimeZone};
use eframe::egui::{self, Align2, Sense, Stroke, pos2, vec2};
use lazarus_core::modele::{Conversation, IdConv, Reseau};
use lazarus_core::personnes::Personne;

/// Réglage : sorte de conversations montrée.
pub const SORTE: &str = "sorte";

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Sorte {
    #[default]
    Toutes,
    Privees,
    Groupes,
}

impl Sorte {
    const TOUTES: [Self; 3] = [Self::Toutes, Self::Privees, Self::Groupes];

    /// Valeur du réglage.
    pub fn cle(self) -> &'static str {
        ["", "privees", "groupes"][self as usize]
    }

    pub fn depuis_cle(c: &str) -> Self {
        Self::TOUTES.into_iter().find(|s| s.cle() == c).unwrap_or_default()
    }

    fn garde(self, groupe: bool) -> bool {
        self == Self::Toutes || (self == Self::Groupes) == groupe
    }
}

#[derive(Default)]
pub struct Filtre {
    pub sorte: Sorte,
    pub texte: String,
    pub reseau: Option<Reseau>,
}

impl Filtre {
    pub fn garde(&self, c: &Conversation) -> bool {
        let t = self.texte.trim().to_lowercase();
        self.sorte.garde(c.groupe)
            && self.reseau.is_none_or(|r| r == c.cle.reseau)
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

/// Renvoie la conversation touchée.
pub fn afficher(
    ui: &mut egui::Ui,
    f: &mut Filtre,
    reseaux: &[Reseau],
    l: &[Personne],
    active: Option<&IdConv>,
    g: &mut Galerie,
) -> Option<IdConv> {
    let rep = ui.add(
        egui::TextEdit::singleline(&mut f.texte)
            .id(egui::Id::new("recherche"))
            .hint_text("Rechercher")
            .desired_width(f32::INFINITY)
            .margin(vec2(10.0, 8.0)),
    );
    crate::clavier::suivre(&rep, &f.texte, crate::clavier::Genre::Ligne);
    let sorte = |p: &Personne| if p.comptes[0].groupe { Sorte::Groupes } else { Sorte::Privees };
    // Sans groupe, ou sans rien d'autre, il n'y a pas de choix à proposer.
    if [Sorte::Privees, Sorte::Groupes].iter().all(|s| l.iter().any(|p| sorte(p) == *s)) {
        // Ce que le choix masque reste annoncé : le nombre de conversations non lues suit le nom.
        let nom = |s: Sorte, n: &str| {
            let k = l.iter().filter(|p| f.sorte != Sorte::Toutes && f.sorte != s && sorte(p) == s && p.non_lus() > 0).count();
            if k > 0 { format!("{n} ({})", k.min(99)) } else { n.to_string() }
        };
        let noms = ["Toutes".to_string(), nom(Sorte::Privees, "Privées"), nom(Sorte::Groupes, "Groupes")];
        let mut i = f.sorte as usize;
        ui.add_space(2.0);
        theme::segments(ui, &mut i, &noms.each_ref().map(String::as_str), theme::ACCENT());
        f.sorte = Sorte::TOUTES[i];
    } else {
        f.sorte = Sorte::Toutes;
    }
    if reseaux.len() > 1 {
        // À la ligne plutôt qu'en défilement : aucun réseau ne reste caché.
        ui.horizontal_wrapped(|ui| {
            if ui.selectable_label(f.reseau.is_none(), "Tous").clicked() {
                f.reseau = None;
            }
            for r in reseaux {
                if ui.selectable_label(f.reseau == Some(*r), r.nom()).clicked() {
                    f.reseau = if f.reseau == Some(*r) { None } else { Some(*r) };
                }
            }
        });
    }
    ui.add_space(4.0);
    let vus: Vec<&Personne> = l.iter().filter(|p| p.comptes.iter().any(|c| f.garde(c))).collect();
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
        for p in &vus[plage] {
            if ligne(ui, p, h, active.is_some_and(|a| p.a(a)), g) {
                choix = Some(p.a_ouvrir(f.reseau, active).cle.clone());
            }
        }
    });
    choix
}

fn ligne(ui: &mut egui::Ui, qui: &Personne, h: f32, active: bool, g: &mut Galerie) -> bool {
    let (r, rep) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    let (c, non_lus, plusieurs) = (qui.recente(), qui.non_lus(), qui.comptes.len() > 1);
    rep.widget_info(|| {
        let nl = if non_lus > 0 { format!(", {non_lus} non lus") } else { String::new() };
        let ou: Vec<_> = qui.comptes.iter().map(|c| c.cle.reseau.nom()).collect();
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            true,
            active,
            format!("{} sur {}{nl}, {}", qui.nom(), ou.join(" et "), c.apercu),
        )
    });
    let p = ui.painter_at(r);
    if active || rep.hovered() {
        p.rect_filled(r, theme::RADIUS, if active { theme::accent_wash() } else { theme::CARD_HOVER() });
    }
    if rep.has_focus() {
        p.rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    let v = egui::Rect::from_min_size(r.min + vec2(10.0, 14.0), vec2(40.0, 40.0));
    let fond = if active { theme::accent_wash() } else { theme::PANEL() };
    g.avatar_personne(ui, v.center(), v.width(), qui, fond);
    let (x, droite) = (v.right() + 12.0, r.right() - 10.0);
    let nouveau = non_lus > 0;
    let teinte = if nouveau { theme::ACCENT() } else { theme::MUTED() };
    let heure = p.text(pos2(droite, r.top() + 14.0), Align2::RIGHT_TOP, quand(c.dernier), theme::regular(12.0), teinte);
    // Une personne regroupée montre tous ses réseaux après son nom, et celui du dernier message devant l'aperçu.
    let mut reseaux: Vec<Reseau> = if plusieurs { qui.comptes.iter().map(|c| c.cle.reseau).collect() } else { vec![] };
    reseaux.dedup();
    let place = heure.left() - 8.0 - x - 18.0 * reseaux.len() as f32;
    let titre = tronque(&p, qui.nom(), theme::bold(15.5), theme::TEXT(), place);
    titre.peindre(&p, pos2(x, r.top() + 12.0));
    for (i, n) in reseaux.iter().enumerate() {
        icone::dessiner(&p, pos2(x + titre.galley.size().x + 14.0 + 18.0 * i as f32, r.top() + 21.5), 15.0, *n);
    }
    let mut fin = droite;
    if nouveau {
        let g = p.layout_no_wrap(non_lus.min(999).to_string(), theme::bold(12.0), theme::ON_FILL());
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
    let mut x = x;
    if plusieurs {
        icone::dessiner(&p, pos2(x + 7.0, r.top() + 46.0), 14.0, c.cle.reseau);
        x += 19.0;
    }
    tronque(&p, apercu, theme::regular(13.5), ton, fin - x).peindre(&p, pos2(x, r.top() + 37.0));
    rep.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sortes() {
        let c = |groupe| Conversation {
            cle: IdConv::new(Reseau::Telegram, "1"),
            titre: "Léa".into(),
            groupe,
            non_lus: 0,
            dernier: 0,
            apercu: String::new(),
            avatar: None,
        };
        for (s, prive, groupe) in [(Sorte::Toutes, true, true), (Sorte::Privees, true, false), (Sorte::Groupes, false, true)] {
            let f = Filtre { sorte: s, ..Default::default() };
            assert_eq!((f.garde(&c(false)), f.garde(&c(true))), (prive, groupe), "{s:?}");
            assert_eq!(Sorte::depuis_cle(s.cle()), s);
        }
        assert_eq!(Sorte::depuis_cle("inconnue"), Sorte::Toutes);
        let f = Filtre { sorte: Sorte::Groupes, texte: "autre".into(), ..Default::default() };
        assert!(!f.garde(&c(true)));
    }
}
