//! Sélecteur d'emojis : bouton de la saisie, puis bulle flottante sur PC, ou panneau à la place du clavier sur téléphone.
use super::{CATALOGUE, id_champ, image, inserer};
use crate::ui::theme;
use eframe::egui::{
    self, Context, EventFilter, Id, Key, Rect, RichText, Sense, Stroke, StrokeKind, Ui, WidgetInfo, WidgetType, pos2, vec2,
};
use std::sync::{Arc, Mutex, PoisonError};

/// Nom et icône des onglets ; le rang moins un est la catégorie du catalogue.
const ONGLETS: [(&str, &str); 10] = [
    ("Récents", "🕘"),
    ("Sourires et émotions", "😀"),
    ("Personnes et gestes", "👋"),
    ("Animaux et nature", "🐻"),
    ("Nourriture et boissons", "🍔"),
    ("Activités", "⚽"),
    ("Voyages et lieux", "🚗"),
    ("Objets", "💡"),
    ("Symboles", "💯"),
    ("Drapeaux", "🏁"),
];
const TEINTES: [(&str, &str); 6] =
    [("neutre", ""), ("claire", "🏻"), ("moyennement claire", "🏼"), ("légèrement mate", "🏽"), ("mate", "🏾"), ("foncée", "🏿")];
const MAX_RECENTS: usize = 36;

// ------------------------------------------------------------------ préférences

struct Prefs {
    recents: Vec<u16>,
    teinte: usize,
    change: bool,
}

/// Hors du contexte egui : l'appli les lit dans sa base avant la première image.
static PREFS: Mutex<Prefs> = Mutex::new(Prefs { recents: vec![], teinte: 0, change: false });

fn prefs<R>(f: impl FnOnce(&mut Prefs) -> R) -> R {
    f(&mut PREFS.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Reprend ce qu'a rendu `a_garder` : la teinte, puis les récents, séparés par des espaces.
pub fn charger(v: Option<String>) {
    let v = v.unwrap_or_default();
    let mut mots = v.split(' ');
    let teinte = mots.next().and_then(|t| t.parse().ok()).filter(|t| *t < TEINTES.len()).unwrap_or(0);
    let recents = mots.filter_map(trouver).take(MAX_RECENTS).collect();
    prefs(|p| *p = Prefs { recents, teinte, change: false });
}

/// Préférences à enregistrer, si elles ont changé depuis le dernier appel.
pub fn a_garder() -> Option<String> {
    prefs(|p| {
        std::mem::take(&mut p.change).then(|| {
            let suites = p.recents.iter().map(|id| CATALOGUE.fiches[*id as usize].suite);
            std::iter::once(p.teinte.to_string().as_str()).chain(suites).collect::<Vec<_>>().join(" ")
        })
    })
}

// ------------------------------------------------------------------ recherche

/// Minuscules sans accents : « Coeur », « cœur » et « COEUR » se valent.
fn plier(t: &str) -> String {
    let mut s = String::with_capacity(t.len());
    for c in t.chars().flat_map(char::to_lowercase) {
        match c {
            'à' | 'â' | 'ä' | 'á' | 'ã' | 'å' => s.push('a'),
            'ç' => s.push('c'),
            'é' | 'è' | 'ê' | 'ë' => s.push('e'),
            'î' | 'ï' | 'í' => s.push('i'),
            'ñ' => s.push('n'),
            'ô' | 'ö' | 'ó' | 'õ' => s.push('o'),
            'ù' | 'û' | 'ü' | 'ú' => s.push('u'),
            'œ' => s.push_str("oe"),
            'æ' => s.push_str("ae"),
            '’' => s.push('\''),
            _ => s.push(c),
        }
    }
    s
}

/// Chaque mot cherché doit commencer un mot du nom ou des mots-clés ; les correspondances du nom viennent d'abord.
pub(super) fn chercher(q: &str) -> Vec<u16> {
    let q = plier(q);
    let demande: Vec<&str> = q.split_whitespace().collect();
    let mut l: Vec<(usize, u16)> = CATALOGUE
        .fiches
        .iter()
        .enumerate()
        .filter(|(_, f)| f.categorie.is_some())
        .filter_map(|(i, f)| {
            let (nom, mots) = (plier(f.nom), plier(f.mots));
            let commence = |t: &str, m: &str| t.split(|c: char| !c.is_alphanumeric() && c != '+').any(|x| x.starts_with(m));
            let rang = demande.iter().try_fold(0, |r, m| {
                Some(
                    r + if nom.starts_with(m) {
                        0
                    } else if commence(&nom, m) {
                        1
                    } else if commence(&mots, m) {
                        2
                    } else {
                        return None;
                    },
                )
            })?;
            Some((rang, i as u16))
        })
        .collect();
    l.sort_by_key(|(r, _)| *r);
    l.into_iter().map(|(_, i)| i).collect()
}

fn trouver(suite: &str) -> Option<u16> {
    CATALOGUE.par_suite.get(suite.replace('\u{FE0F}', "").as_str()).copied()
}

/// Variante de peau, ou l'emoji lui-même s'il n'en a pas.
fn teinter(id: u16, teinte: usize) -> u16 {
    let suite = CATALOGUE.fiches[id as usize].suite;
    let n = suite.chars().next().map_or(0, char::len_utf8);
    let variante = format!("{}{}{}", &suite[..n], TEINTES[teinte].1, &suite[n..]);
    trouver(&variante).unwrap_or(id)
}

// ------------------------------------------------------------------ affichage

#[derive(Clone, Default)]
struct Etat {
    ouvert: bool,
    mobile: bool,
    /// Dernière passe affichée : si la conversation a été quittée entre-temps, on repart fermé.
    vu: u64,
    bouton: Option<Rect>,
    recherche: String,
    onglet: usize,
    /// Liste affichée et ce qui l'a produite. Figée tant que rien ne change : les récents ne bougent pas sous le doigt.
    liste: Arc<Vec<u16>>,
    cle: Option<(usize, String, usize)>,
    /// Donner le focus à la recherche dès que la bulle est visible : egui la mesure d'abord, inactive.
    viser: bool,
    /// Case tenant le focus du clavier.
    case: Option<usize>,
}

fn id_etat() -> Id {
    Id::new("selecteur-emojis")
}

fn lire(ctx: &Context) -> Etat {
    ctx.data(|d| d.get_temp(id_etat())).unwrap_or_default()
}

fn ecrire(ctx: &Context, e: Etat) {
    ctx.data_mut(|d| d.insert_temp(id_etat(), e));
}

pub fn ouvert(ctx: &Context) -> bool {
    lire(ctx).ouvert
}

/// Échap et Retour : ferme le sélecteur et rend le clavier au message. Faux s'il n'était pas ouvert.
pub fn fermer(ctx: &Context) -> bool {
    let mut e = lire(ctx);
    let ouvert = std::mem::take(&mut e.ouvert);
    if ouvert && !e.mobile {
        ctx.memory_mut(|m| m.request_focus(id_champ()));
    }
    ecrire(ctx, e);
    ouvert
}

pub fn cote_bouton(mobile: bool) -> f32 {
    if mobile { 44.0 } else { 40.0 }
}

pub fn bouton(ui: &mut Ui, mobile: bool) {
    let cote = cote_bouton(mobile);
    let (r, rep) = ui.allocate_exact_size(vec2(cote, cote), Sense::click());
    let mut e = lire(ui.ctx());
    e.ouvert &= e.vu + 2 >= ui.ctx().cumulative_pass_nr();
    let nom = if e.ouvert { "Fermer les emojis" } else { "Emojis" };
    rep.widget_info(|| WidgetInfo::selected(WidgetType::Button, ui.is_enabled(), e.ouvert, nom));
    let (p, c) = (ui.painter(), r.center());
    if rep.hovered() || e.ouvert {
        p.rect_filled(r, theme::RADIUS, if e.ouvert { theme::accent_wash() } else { theme::CARD_HOVER() });
    }
    if rep.has_focus() {
        p.rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), StrokeKind::Inside);
    }
    let s = Stroke::new(1.8, if e.ouvert || rep.hovered() { theme::ACCENT() } else { theme::MUTED() });
    p.circle_stroke(c, 10.5, s);
    p.circle_filled(c + vec2(-3.6, -2.8), 1.5, s.color);
    p.circle_filled(c + vec2(3.6, -2.8), 1.5, s.color);
    let sourire = (0..=10).map(|i| {
        let a = std::f32::consts::PI * (0.12 + 0.076 * i as f32);
        c + vec2(-5.6 * a.cos(), 0.6 + 5.6 * a.sin())
    });
    p.line(sourire.collect(), s);

    e.bouton = Some(r);
    if rep.clicked() {
        e.ouvert = !e.ouvert;
        e.vu = ui.ctx().cumulative_pass_nr();
        (e.mobile, e.recherche, e.cle, e.case) = (mobile, String::new(), None, None);
        e.onglet = usize::from(prefs(|p| p.recents.is_empty()));
        e.viser = e.ouvert && !mobile;
        // Sur téléphone, le panneau prend la place du clavier.
        ui.memory_mut(|m| if e.ouvert { m.surrender_focus(id_champ()) } else { m.request_focus(id_champ()) });
    }
    ecrire(ui.ctx(), e);
    rep.on_hover_text(nom);
}

/// À appeler sous la ligne de saisie. Reste ouvert après un choix : on en met souvent plusieurs.
pub fn panneau(ui: &mut Ui, brouillon: &mut String, mobile: bool) {
    let mut e = lire(ui.ctx());
    if !e.ouvert {
        return;
    }
    e.vu = ui.ctx().cumulative_pass_nr();
    let ecran = ui.ctx().content_rect();
    if mobile {
        if ui.memory(|m| m.has_focus(id_champ())) {
            e.ouvert = false; // le clavier revient
        } else {
            ui.add_space(6.0);
            let h = (ecran.height() * 0.45 - 130.0).clamp(96.0, 330.0);
            contenu(ui, &mut e, brouillon, h);
        }
    } else if let Some(b) = e.bouton {
        let h = (b.top() - ecran.top() - 170.0).clamp(80.0, 280.0);
        let aire = egui::Area::new(Id::new("emojis"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_BOTTOM)
            .fixed_pos(pos2((b.center().x + 60.0).min(ecran.right() - 8.0), b.top() - 8.0))
            .show(ui.ctx(), |ui| {
                let bord = Stroke::new(1.0, theme::LINE());
                theme::card_ex(ui, theme::WINDOW(), bord, 12, egui::Margin::same(10), |ui| {
                    ui.set_width(9.0 * 40.0 + 12.0);
                    contenu(ui, &mut e, brouillon, h);
                });
            });
        let dehors = |p: egui::Pos2| !aire.response.rect.contains(p) && !b.contains(p);
        if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(dehors)) {
            e.ouvert = false;
        }
    }
    ecrire(ui.ctx(), e);
}

/// Sélecteur posé dans un menu, pour réagir : rend l'emoji choisi au lieu de l'écrire dans la saisie.
pub fn choisir(ui: &mut Ui, mobile: bool) -> Option<String> {
    let id = Id::new("selecteur-reaction");
    let (ctx, passe) = (ui.ctx().clone(), ui.ctx().cumulative_pass_nr());
    let neuf = || Etat { mobile, viser: !mobile, onglet: usize::from(prefs(|p| p.recents.is_empty())), ..Default::default() };
    let mut e = ctx.data(|d| d.get_temp::<Etat>(id)).filter(|e| e.vu + 2 >= passe).unwrap_or_else(neuf);
    e.vu = passe;
    // `contenu` déplace le curseur de la saisie, qui n'a rien à voir ici.
    let curseur = egui::TextEdit::load_state(&ctx, id_champ());
    let mut t = String::new();
    contenu(ui, &mut e, &mut t, 220.0);
    ctx.data_mut(|d| d.insert_temp(id, e));
    if t.is_empty() {
        return None;
    }
    if let Some(c) = curseur {
        c.store(&ctx, id_champ());
    }
    Some(t)
}

fn id_recherche() -> Id {
    Id::new("recherche-emoji")
}

fn id_case(i: usize) -> Id {
    Id::new(("case-emoji", i))
}

/// Case cliquable contenant un emoji.
fn case(ui: &Ui, r: Rect, id: Id, emoji: u16, cote: f32, choisie: bool, info: impl Fn() -> WidgetInfo) -> egui::Response {
    let rep = ui.interact(r, id, Sense::click());
    rep.widget_info(info);
    if choisie || rep.hovered() || rep.is_pointer_button_down_on() {
        ui.painter().rect_filled(r.shrink(1.0), theme::RADIUS, if choisie { theme::accent_wash() } else { theme::PRESS() });
    }
    if rep.has_focus() {
        ui.painter().rect_stroke(r.shrink(1.0), theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), StrokeKind::Inside);
    }
    image(ui.painter(), emoji, r.center(), cote);
    rep
}

fn contenu(ui: &mut Ui, e: &mut Etat, brouillon: &mut String, haut: f32) {
    let (l, h) = (ui.available_width(), if e.mobile { 44.0 } else { 36.0 });
    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
    let teinte = prefs(|p| p.teinte);

    // Recherche et teinte de peau.
    let rech = ui
        .horizontal(|ui| {
            let marge = vec2(10.0, if e.mobile { 12.0 } else { 9.0 });
            let t = egui::TextEdit::singleline(&mut e.recherche).id(id_recherche()).hint_text("Rechercher un emoji").margin(marge);
            let rep = ui.add_sized([l - h - 8.0, h], t);
            crate::clavier::suivre(&rep, &e.recherche, crate::clavier::Genre::Ligne);
            rep.widget_info(|| WidgetInfo::labeled(WidgetType::TextEdit, true, "Rechercher un emoji"));
            let (r, _) = ui.allocate_exact_size(vec2(h, h), Sense::hover());
            let main = CATALOGUE.par_suite["👋"];
            let nom = format!("Teinte de peau : {}", TEINTES[teinte].0);
            let info = || WidgetInfo::labeled(WidgetType::Button, true, &nom);
            if case(ui, r, Id::new("teinte-emoji"), teinter(main, teinte), 24.0, false, info).on_hover_text(&nom).clicked() {
                prefs(|p| (p.teinte, p.change) = ((teinte + 1) % TEINTES.len(), true));
            }
            rep
        })
        .inner;
    if e.viser && !ui.is_sizing_pass() {
        rech.request_focus();
        e.viser = false;
    }
    let cherche = !e.recherche.trim().is_empty();

    // Onglets : sur un téléphone étroit ils défilent plutôt que de passer sous 44 points, le dernier coupé en deux pour l'annoncer.
    ui.spacing_mut().item_spacing.x = 0.0;
    let tous = l / ONGLETS.len() as f32;
    let large = if e.mobile && tous < 44.0 { l / ((l / 44.0).floor() - 0.5) } else { tous };
    egui::ScrollArea::horizontal()
        .id_salt("onglets-emoji")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for (i, (nom, icone)) in ONGLETS.iter().enumerate() {
                    let (r, _) = ui.allocate_exact_size(vec2(large, h), Sense::hover());
                    let choisi = !cherche && e.onglet == i;
                    let info = || WidgetInfo::selected(WidgetType::SelectableLabel, true, choisi, nom);
                    let rep = case(ui, r, Id::new(("onglet-emoji", i)), CATALOGUE.par_suite[*icone], 22.0, choisi, info);
                    if rep.on_hover_text(*nom).clicked() {
                        (e.onglet, e.case) = (i, None);
                        e.recherche.clear();
                    }
                }
            });
        });

    let cle = (e.onglet, e.recherche.trim().to_owned(), teinte);
    let nouvelle = e.cle.as_ref() != Some(&cle);
    if nouvelle {
        let l = if cherche {
            chercher(&cle.1)
        } else if e.onglet == 0 {
            prefs(|p| p.recents.clone())
        } else {
            let c = Some(e.onglet as u8 - 1);
            (0u16..).zip(&CATALOGUE.fiches).filter(|(_, f)| f.categorie == c).map(|(i, _)| i).collect()
        };
        // Les récents gardent la teinte avec laquelle ils ont été envoyés.
        let teinte = if e.onglet == 0 && !cherche { 0 } else { teinte };
        e.liste = Arc::new(l.into_iter().map(|i| teinter(i, teinte)).collect());
        e.cle = Some(cle);
    }
    let titre = if cherche { "Résultats" } else { ONGLETS[e.onglet].0 };
    ui.label(RichText::new(titre).font(theme::bold(12.0)).color(theme::MUTED()));
    grille(ui, e, brouillon, haut, nouvelle, &rech);
}

fn grille(ui: &mut Ui, e: &mut Etat, brouillon: &mut String, haut: f32, nouvelle: bool, rech: &egui::Response) {
    let l = ui.available_width();
    let liste = e.liste.clone();
    if liste.is_empty() {
        let t =
            if e.onglet == 0 && e.recherche.trim().is_empty() { "Vos derniers emojis apparaîtront ici." } else { "Aucun emoji trouvé." };
        ui.allocate_ui(vec2(l, haut), |ui| {
            ui.set_min_size(vec2(l, haut));
            ui.label(RichText::new(t).color(theme::MUTED()));
        });
        return;
    }
    // La barre de défilement a sa marge à droite : elle ne recouvre pas la dernière colonne.
    let (min, cote) = if e.mobile { (46.0, 32.0) } else { (40.0, 27.0) };
    let l = l - 10.0;
    let colonnes = ((l / min) as usize).max(1);
    let c = vec2(l / colonnes as f32, min);
    let mut aire =
        egui::ScrollArea::vertical().id_salt("grille-emoji").max_height(haut).min_scrolled_height(haut).auto_shrink([false, false]);
    if nouvelle {
        aire = aire.vertical_scroll_offset(0.0);
    }

    // Clavier : Entrée prend le premier résultat ; bas entre dans la grille, les flèches y circulent.
    let touche = |k: Key| ui.input(|i| i.key_pressed(k));
    let mut choix = None;
    let mut cible = None;
    if rech.lost_focus() && touche(Key::Enter) {
        choix = liste.first().copied();
        rech.request_focus();
    } else if rech.has_focus() && touche(Key::ArrowDown) {
        cible = Some(0);
    }
    if let Some(i) = e.case.filter(|i| ui.memory(|m| m.has_focus(id_case(*i)))) {
        let fleches = EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
        ui.memory_mut(|m| m.set_focus_lock_filter(id_case(i), fleches));
        let fin = liste.len() - 1;
        cible = if touche(Key::ArrowRight) {
            Some((i + 1).min(fin))
        } else if touche(Key::ArrowLeft) {
            Some(i.saturating_sub(1))
        } else if touche(Key::ArrowDown) {
            Some((i + colonnes).min(fin))
        } else if touche(Key::ArrowUp) && i >= colonnes {
            Some(i - colonnes)
        } else {
            if touche(Key::ArrowUp) {
                rech.request_focus();
            }
            None
        };
    }
    let id_aire = ui.make_persistent_id("grille-emoji");
    if let Some(i) = cible {
        // La case visée doit exister dès cette image, sinon egui lui retire le focus.
        let y = (i / colonnes) as f32 * c.y;
        let vu = egui::scroll_area::State::load(ui.ctx(), id_aire).map_or(0.0, |s| s.offset.y);
        aire = aire.vertical_scroll_offset(vu.clamp((y + c.y - haut).max(0.0), y));
        ui.memory_mut(|m| m.request_focus(id_case(i)));
        e.case = Some(i);
    }

    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    aire.show_rows(ui, c.y, liste.len().div_ceil(colonnes), |ui, plage| {
        for n in plage {
            let (rangee, _) = ui.allocate_exact_size(vec2(l, c.y), Sense::hover());
            for (i, id) in liste.iter().enumerate().skip(n * colonnes).take(colonnes) {
                let r = Rect::from_min_size(rangee.min + vec2((i - n * colonnes) as f32 * c.x, 0.0), c);
                let nom = nom(*id);
                let rep = case(ui, r, id_case(i), *id, cote, false, || WidgetInfo::labeled(WidgetType::Button, true, &nom));
                if rep.gained_focus() {
                    e.case = Some(i);
                }
                if rep.clicked() {
                    choix = Some(*id);
                    // À la souris, on reprend aussitôt la frappe ; au clavier, on reste dans la grille.
                    if !e.mobile && ui.input(|i| i.pointer.any_released()) {
                        ui.memory_mut(|m| m.request_focus(id_champ()));
                    }
                }
                rep.on_hover_text(nom);
            }
        }
    });
    if let Some(id) = choix {
        inserer(ui.ctx(), brouillon, CATALOGUE.fiches[id as usize].suite);
        prefs(|p| {
            p.recents.retain(|r| *r != id);
            p.recents.insert(0, id);
            p.recents.truncate(MAX_RECENTS);
            p.change = true;
        });
    }
}

/// Nom français ; une variante de peau porte celui de l'emoji neutre et sa teinte.
fn nom(id: u16) -> String {
    let f = &CATALOGUE.fiches[id as usize];
    if !f.nom.is_empty() {
        return f.nom.to_owned();
    }
    let Some((nom, signe)) = TEINTES[1..].iter().find(|(_, s)| f.suite.contains(s)) else { return f.suite.to_owned() };
    let neutre = trouver(&f.suite.replace(signe, ""));
    neutre.map_or(f.suite.to_owned(), |n| format!("{}, peau {nom}", CATALOGUE.fiches[n as usize].nom))
}
