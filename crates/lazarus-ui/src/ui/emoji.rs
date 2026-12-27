//! Emojis en couleur dans le texte. egui ne connaît que des glyphes d'une couleur et découpe mal les suites
//! (drapeaux, teintes, familles) : une police vide réserve la place de chaque emoji, l'image est peinte par-dessus.
//! Le texte garde ses vrais caractères : sélection, copie et retour à la ligne restent ceux d'egui.
mod dessin;
mod selecteur;

pub use selecteur::{a_garder, bouton, charger, choisir, cote_bouton, fermer, ouvert, panneau};

use crate::clavier;
use eframe::egui::text::{CCursor, CCursorRange, CharIndex, LayoutJob, TextFormat, TextWrapping};
use eframe::egui::text_selection::LabelSelectionState;
use eframe::egui::{self, Color32, Context, FontData, FontDefinitions, FontFamily, FontId, Galley, Key, Painter, Pos2, Rect, vec2};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

const PLACE: &str = "emoji-place";
const SUITE: &str = "emoji-suite";
/// Côté d'un emoji, pour un texte de corps 1 ; centré sur le milieu des capitales.
const COTE: f32 = 1.25;
const MILIEU: f32 = 0.35;
/// Corps d'un message fait seulement d'emojis : 40 points de côté.
const GRAND: f32 = 40.0 / COTE;
/// Au-delà, on libère les images les moins récentes (1 image de 60 px = 14 Ko).
const MAX_IMAGES: usize = 700;
/// Temps de dessin permis par image d'écran ; le reste vient à la suivante, sans à-coup.
const BUDGET: Duration = Duration::from_millis(8);
/// Symboles qui restent du texte sans FE0F : ce sont des signes typographiques, pas des emojis envoyés.
const TYPOGRAPHIE: &str = "©®‼⁉™ℹ↔↕↖↗↘↙↩↪⌨⏏⏭⏮⏯⏱⏲⏸⏹⏺Ⓜ▪▫▶◀◻◼☑♀♂♟♠♣♦♾⚕⚛✔✖✳✴❇➡⤴⤵⬅⬆⬇〰〽㊗㊙";

// ------------------------------------------------------------------ catalogue

struct Fiche {
    /// Forme complète, avec ses FE0F : celle qu'on insère, pour que les autres applis la montrent aussi en couleur.
    suite: &'static str,
    glyphe: u32,
    categorie: Option<u8>,
    nom: &'static str,
    mots: &'static str,
}

struct Catalogue {
    fiches: Vec<Fiche>,
    /// Sans FE0F : bien des messages les omettent.
    par_suite: HashMap<Cow<'static, str>, u16>,
    premiers: HashSet<char>,
    longueur_max: usize,
}

/// Une ligne par emoji : suite, glyphe, catégorie, nom, mots-clés (voir `assets/emoji/fabriquer.py`).
static CATALOGUE: LazyLock<Catalogue> = LazyLock::new(|| {
    let mut c = Catalogue { fiches: vec![], par_suite: HashMap::new(), premiers: HashSet::new(), longueur_max: 0 };
    for l in include_str!("../../assets/emoji/index.tsv").lines() {
        let mut v = l.split('\t');
        let mut champ = || v.next().unwrap_or_default();
        let f =
            Fiche { suite: champ(), glyphe: champ().parse().unwrap_or(0), categorie: champ().parse().ok(), nom: champ(), mots: champ() };
        let cle = if f.suite.contains('\u{FE0F}') { Cow::Owned(f.suite.replace('\u{FE0F}', "")) } else { Cow::Borrowed(f.suite) };
        c.premiers.extend(cle.chars().next());
        c.longueur_max = c.longueur_max.max(cle.chars().count());
        c.par_suite.insert(cle, c.fiches.len() as u16);
        c.fiches.push(f);
    }
    c
});

/// Emoji repéré dans un texte.
#[derive(Clone, Debug, PartialEq)]
struct Morceau {
    octets: Range<usize>,
    id: u16,
}

/// Plus longue suite connue au début de `t` : longueur en octets, et l'emoji s'il doit être en couleur.
fn lire(t: &str) -> (usize, Option<u16>) {
    let Some(c) = t.chars().next() else { return (0, None) };
    let texte = (c.len_utf8(), None);
    if !CATALOGUE.premiers.contains(&c) {
        return texte;
    }
    let (mut cle, mut fins, mut variante) = (String::new(), vec![], false);
    for (i, c) in t.char_indices() {
        if c == '\u{FE0F}' {
            // Le sélecteur appartient à ce qui précède, et n'est pas dans le catalogue.
            variante |= fins.len() == 1;
            if let Some((fin, _)) = fins.last_mut() {
                *fin = i + c.len_utf8();
            }
            continue;
        }
        if fins.len() == CATALOGUE.longueur_max {
            break;
        }
        cle.push(c);
        fins.push((i + c.len_utf8(), cle.len()));
    }
    for (n, (fin, l)) in fins.into_iter().enumerate().rev() {
        let Some(id) = CATALOGUE.par_suite.get(&cle[..l]) else { continue };
        // FE0E demande la forme texte ; un signe typographique isolé ne passe en couleur qu'avec FE0F.
        if t[fin..].starts_with('\u{FE0E}') || (n == 0 && !variante && TYPOGRAPHIE.contains(c)) {
            return texte;
        }
        return (fin, Some(*id));
    }
    texte
}

fn decouper(t: &str) -> Vec<Morceau> {
    let (mut l, mut i) = (vec![], 0);
    while i < t.len() {
        let (n, id) = lire(&t[i..]);
        l.extend(id.map(|id| Morceau { octets: i..i + n, id }));
        i += n;
    }
    l
}

/// Message fait seulement d'un à trois emojis.
fn seuls(t: &str) -> bool {
    let (mut t, mut n) = (t.trim(), 0);
    while !t.is_empty() {
        let (l, Some(_)) = lire(t) else { return false };
        n += 1;
        if n > 3 {
            return false;
        }
        t = t[l..].trim_start();
    }
    n > 0
}

/// Police du corps d'un message : grande s'il n'y a que des emojis.
pub fn corps(t: &str, normal: FontId) -> FontId {
    if seuls(t) { FontId::new(GRAND, normal.family) } else { normal }
}

pub fn polices(f: &mut FontDefinitions) {
    let vides: [(&str, &'static [u8]); 2] =
        [(PLACE, include_bytes!("../../assets/emoji/emoji-place.ttf")), (SUITE, include_bytes!("../../assets/emoji/emoji-suite.ttf"))];
    for (nom, octets) in vides {
        f.font_data.insert(nom.into(), Arc::new(FontData::from_static(octets)));
        // La police du texte en repli : elle fournit le « … » d'une ligne coupée après un emoji.
        f.families.insert(FontFamily::Name(nom.into()), vec![nom.into(), "sg-regular".into()]);
    }
}

// ------------------------------------------------------------------ mise en page

/// Texte mis en page, avec la place de ses emojis.
#[derive(Clone)]
pub struct Texte {
    pub galley: Arc<Galley>,
    points: Arc<[(Pos2, u16)]>,
    cote: f32,
}

struct Entree {
    vu: u64,
    job: LayoutJob,
    /// Emojis en rangs de caractères : ceux qu'emploie egui.
    emojis: Vec<(Range<usize>, u16)>,
    /// Galley d'egui dont `texte` est tiré. S'il change (échelle, atlas refait), on recommence.
    source: Option<(Arc<Galley>, Texte)>,
}

#[derive(Default)]
struct Cache {
    passe: u64,
    depense: Duration,
    textes: HashMap<u64, Entree>,
    images: HashMap<(u16, u16), (egui::TextureHandle, u64)>,
}

impl Cache {
    /// À la première demande de chaque passe : oublie les textes qui ne sont plus affichés.
    fn avancer(&mut self, passe: u64) {
        if self.passe != passe {
            let avant = self.passe;
            self.textes.retain(|_, e| e.vu >= avant);
            (self.passe, self.depense) = (passe, Duration::ZERO);
        }
    }
}

/// Rangé dans le contexte egui : les textures meurent avec lui (Android recrée la fenêtre dans le même processus).
fn cache(ctx: &Context) -> Arc<Mutex<Cache>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<Cache>>>(egui::Id::NULL).clone())
}

fn composer(t: &str, police: &FontId, couleur: Color32, coupe: TextWrapping) -> (LayoutJob, Vec<(Range<usize>, u16)>) {
    super::polices::voir(t);
    let mut job = LayoutJob { wrap: coupe, ..Default::default() };
    let format = |famille: FontFamily| TextFormat::simple(FontId::new(police.size, famille), couleur);
    let ecrire = |job: &mut LayoutJob, mut t: &str| {
        while let Some(r) = super::polices::marquee(t) {
            if r.start > 0 {
                job.append(&t[..r.start], 0.0, format(police.family.clone()));
            }
            job.append(&t[r.clone()], 0.0, format(FontFamily::Name(super::polices::MARQUES.into())));
            t = &t[r.end..];
        }
        if !t.is_empty() {
            job.append(t, 0.0, format(police.family.clone()));
        }
    };
    let (mut emojis, mut octet, mut rang) = (vec![], 0, 0);
    for m in decouper(t) {
        let avant = &t[octet..m.octets.start];
        if !avant.is_empty() {
            ecrire(&mut job, avant);
        }
        // Le premier caractère prend toute la place, les suivants aucune.
        let suite = &t[m.octets.clone()];
        let (a, b) = suite.split_at(suite.chars().next().map_or(0, char::len_utf8));
        job.append(a, 0.0, format(FontFamily::Name(PLACE.into())));
        if !b.is_empty() {
            job.append(b, 0.0, format(FontFamily::Name(SUITE.into())));
        }
        rang += avant.chars().count();
        let n = suite.chars().count();
        emojis.push((rang..rang + n, m.id));
        rang += n;
        octet = m.octets.end;
    }
    if t.is_empty() {
        job.append("", 0.0, format(police.family.clone()));
    }
    ecrire(&mut job, &t[octet..]);
    (job, emojis)
}

/// Relève la place de chaque emoji dans la mise en page d'egui.
fn placer(source: &Arc<Galley>, emojis: &[(Range<usize>, u16)], corps: f32) -> Texte {
    let mut t = Texte { galley: source.clone(), points: Arc::new([]), cote: corps * COTE };
    if emojis.is_empty() {
        return t;
    }
    let (g, mut points) = (Arc::make_mut(&mut t.galley), vec![]);
    let (mut rang, mut reste) = (0, emojis.iter().peekable());
    for rangee in &mut g.rows {
        let origine = rangee.pos;
        let mut milieu = None;
        for glyphe in &mut Arc::make_mut(&mut rangee.row).glyphs {
            while reste.next_if(|(r, _)| r.end <= rang).is_some() {
                milieu = None;
            }
            // Un « … » peut avoir pris la place d'un emoji coupé en fin de ligne.
            if let Some((r, id)) = reste.peek().filter(|(r, _)| r.contains(&rang) && glyphe.chr != '…') {
                if r.start == rang {
                    let x = glyphe.pos.x + glyphe.advance_width / 2.0;
                    milieu = Some(x);
                    points.push((origine + vec2(x, glyphe.pos.y - MILIEU * corps), *id));
                } else if let Some(x) = milieu {
                    // Suite ramenée au milieu : un clic tombe avant ou après l'emoji, jamais dedans.
                    glyphe.pos.x = x;
                }
            }
            rang += 1;
        }
        rang += rangee.ends_with_newline as usize;
    }
    t.points = points.into();
    t
}

fn mettre_en_page(ctx: &Context, t: &str, police: FontId, couleur: Color32, coupe: TextWrapping, saisie: bool) -> Texte {
    let cache = cache(ctx);
    let cle = egui::util::hash((t, &police, couleur, &coupe, saisie));
    let passe = ctx.cumulative_pass_nr();
    let mut c = cache.lock().unwrap_or_else(PoisonError::into_inner);
    c.avancer(passe);
    let e = c.textes.entry(cle).or_insert_with(|| {
        let (mut job, emojis) = composer(t, &police, couleur, coupe);
        job.keep_trailing_whitespace = saisie;
        Entree { vu: passe, job, emojis, source: None }
    });
    e.vu = passe;
    // egui garde lui aussi sa mise en page d'une image à l'autre : même pointeur, rien à refaire.
    let galley = ctx.fonts_mut(|f| f.layout_job(e.job.clone()));
    match &e.source {
        Some((s, t)) if Arc::ptr_eq(s, &galley) => t.clone(),
        _ => {
            let t = placer(&galley, &e.emojis, police.size);
            e.source = Some((galley, t.clone()));
            t
        }
    }
}

pub fn texte(ctx: &Context, t: &str, police: FontId, couleur: Color32, coupe: TextWrapping) -> Texte {
    mettre_en_page(ctx, t, police, couleur, coupe, false)
}

impl Texte {
    pub fn peindre(&self, p: &Painter, pos: Pos2) {
        p.galley(pos, self.galley.clone(), Color32::PLACEHOLDER);
        self.images(p, pos);
    }

    fn images(&self, p: &Painter, pos: Pos2) {
        for (c, id) in self.points.iter() {
            image(p, *id, pos + c.to_vec2(), self.cote);
        }
    }

    /// Étiquette ; `selectionnable` permet de copier le texte, avec ses vrais emojis.
    pub fn afficher(&self, ui: &mut egui::Ui, selectionnable: bool) -> egui::Response {
        let (pos, galley, rep) = egui::Label::new(self.galley.clone()).selectable(selectionnable).layout_in_ui(ui);
        rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), galley.text()));
        if ui.is_rect_visible(rep.rect) {
            if selectionnable {
                LabelSelectionState::label_text_selection(ui, &rep, pos, galley, Color32::PLACEHOLDER, egui::Stroke::NONE);
            } else {
                ui.painter().galley(pos, galley, Color32::PLACEHOLDER);
            }
            self.images(ui.painter(), pos);
        }
        rep
    }
}

/// Peint un emoji centré en `c`. Une texture par emoji et par taille : pixel pour pixel, donc nette à toute échelle.
fn image(p: &Painter, id: u16, c: Pos2, cote: f32) {
    if !p.clip_rect().intersects(Rect::from_center_size(c, vec2(cote, cote))) {
        return;
    }
    let ctx = p.ctx();
    let ppp = ctx.pixels_per_point();
    let px = (cote * ppp).round().clamp(1.0, 512.0);
    let (cache, passe) = (cache(ctx), ctx.cumulative_pass_nr());
    let mut k = cache.lock().unwrap_or_else(PoisonError::into_inner);
    k.avancer(passe);
    let cle = (id, px as u16);
    if !k.images.contains_key(&cle) {
        if k.depense > BUDGET {
            ctx.request_repaint();
            return;
        }
        let debut = Instant::now();
        let Some(i) = CATALOGUE.fiches.get(id as usize).and_then(|f| dessin::rendre(f.glyphe, px as u32)) else { return };
        if k.images.len() >= MAX_IMAGES {
            let mut ages: Vec<u64> = k.images.values().map(|(_, vu)| *vu).collect();
            ages.sort_unstable();
            let limite = ages[ages.len() / 2];
            // Jamais celles de l'image en cours, même si elles sont très nombreuses.
            k.images.retain(|_, (_, vu)| *vu > limite || *vu + 1 >= passe);
        }
        let t = ctx.load_texture("emoji", i, egui::TextureOptions::LINEAR);
        k.images.insert(cle, (t, passe));
        k.depense += debut.elapsed();
    }
    let Some((t, vu)) = k.images.get_mut(&cle) else { return };
    *vu = passe;
    let t = t.id();
    drop(k);
    let coin = ((c - vec2(px, px) / ppp / 2.0) * ppp).round() / ppp;
    let r = Rect::from_min_size(coin, vec2(px, px) / ppp);
    p.image(t, r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
}

// ------------------------------------------------------------------ saisie

/// Champ de saisie du message : le sélecteur y insère, d'où un identifiant fixe.
/// Rend le clavier au message.
pub fn viser(ctx: &Context) {
    ctx.memory_mut(|m| m.request_focus(id_champ()));
}

pub fn quitter_champ(ctx: &Context) {
    ctx.memory_mut(|m| m.surrender_focus(id_champ()));
}

/// Le message a le clavier, ou les emojis sont ouverts.
pub fn occupe(ctx: &Context) -> bool {
    ouvert(ctx) || ctx.memory(|m| m.has_focus(id_champ()))
}

fn id_champ() -> egui::Id {
    egui::Id::new("champ-message")
}

/// Zone de texte avec emojis en couleur. `regler` ajoute les options propres à l'appelant.
pub fn champ(ui: &mut egui::Ui, t: &mut String, regler: impl FnOnce(egui::TextEdit<'_>) -> egui::TextEdit<'_>) -> egui::Response {
    let police = egui::TextStyle::Body.resolve(ui.style());
    let couleur = ui.visuals().text_color();
    if ui.memory(|m| m.has_focus(id_champ())) {
        enjamber(ui, t);
    }
    let mut vu = None;
    let mut dispo = |ui: &egui::Ui, t: &dyn egui::TextBuffer, l: f32| {
        let coupe = TextWrapping { max_width: l, ..Default::default() };
        let x = mettre_en_page(ui.ctx(), t.as_str(), police.clone(), couleur, coupe, true);
        vu = Some(x.clone());
        x.galley
    };
    let mut s = regler(egui::TextEdit::multiline(t)).id(id_champ()).layouter(&mut dispo).show(ui);
    if let Some(x) = vu {
        x.images(&ui.painter().with_clip_rect(s.text_clip_rect.intersect(ui.clip_rect())), s.galley_pos);
    }
    // Filet : un déplacement par ligne ou une annulation peut encore poser le curseur au milieu d'une suite.
    if let Some(mut r) = s.state.cursor.char_range() {
        let avant = r;
        for c in [&mut r.primary, &mut r.secondary] {
            if let Some(m) = rangs(t).into_iter().find(|m| m.start < c.index.0 && c.index.0 < m.end) {
                *c = CCursor::new(m.end);
            }
        }
        if r != avant {
            s.state.cursor.set_char_range(Some(r));
            s.state.store(ui.ctx(), id_champ());
        }
    }
    clavier::suivre(&s.response.response, t, clavier::Genre::Message);
    s.response.response
}

/// Emojis de `t`, en rangs de caractères.
fn rangs(t: &str) -> Vec<Range<usize>> {
    let (mut octet, mut rang) = (0, 0);
    let l = decouper(t);
    l.into_iter()
        .map(|m| {
            rang += t[octet..m.octets.start].chars().count();
            let n = t[m.octets.clone()].chars().count();
            octet = m.octets.end;
            rang += n;
            rang - n..rang
        })
        .collect()
}

/// egui avance et efface caractère par caractère : un drapeau demanderait deux appuis et passerait par un état cassé.
/// Avant qu'il ne traite la touche, on place le curseur pour qu'un seul appui franchisse ou efface l'emoji entier.
fn enjamber(ui: &egui::Ui, t: &str) {
    let touche = ui.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::Key { key, pressed: true, modifiers: m, .. } if !m.alt && !m.command && !m.ctrl => {
                matches!(key, Key::Backspace | Key::Delete | Key::ArrowLeft | Key::ArrowRight).then_some((*key, m.shift))
            }
            _ => None,
        })
    });
    let Some((touche, maj)) = touche else { return };
    let Some(mut e) = egui::TextEdit::load_state(ui.ctx(), id_champ()) else { return };
    let Some(mut r) = e.cursor.char_range() else { return };
    let ici = r.primary.index.0;
    if !r.is_empty() && !(maj && matches!(touche, Key::ArrowLeft | Key::ArrowRight)) {
        return; // egui efface ou quitte la sélection : rien à corriger
    }
    let avant = matches!(touche, Key::Backspace | Key::ArrowLeft);
    let Some(m) = rangs(t).into_iter().find(|m| if avant { m.end == ici } else { m.start == ici }) else { return };
    match touche {
        Key::Backspace | Key::Delete => r = CCursorRange::two(CCursor::new(m.start), CCursor::new(m.end)),
        _ => {
            r.primary.index = CharIndex(if avant { m.start + 1 } else { m.end - 1 });
            if !maj {
                r.secondary = r.primary;
            }
        }
    }
    e.cursor.set_char_range(Some(r));
    e.store(ui.ctx(), id_champ());
}

/// Insère à l'endroit du curseur, ou à la place de la sélection.
fn inserer(ctx: &Context, t: &mut String, suite: &str) {
    let mut e = egui::TextEdit::load_state(ctx, id_champ()).unwrap_or_default();
    let n = t.chars().count();
    let [a, b] = e.cursor.char_range().map_or([n, n], |r| {
        let [a, b] = r.sorted_cursors();
        [a.index.0.min(n), b.index.0.min(n)]
    });
    let octet = |rang: usize| t.char_indices().nth(rang).map_or(t.len(), |(i, _)| i);
    t.replace_range(octet(a)..octet(b), suite);
    e.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(a + suite.chars().count()))));
    e.store(ctx, id_champ());
}

#[cfg(test)]
mod tests;
