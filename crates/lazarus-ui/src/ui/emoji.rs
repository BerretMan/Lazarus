//! Colour emojis in text. egui only knows glyphs of one colour and cuts sequences badly (flags, tones, families): an
//! empty font reserves the place of each emoji, the image is painted over it. The text keeps its real characters:
//! selection, copy and line wrapping stay egui's.
mod drawing;
mod selector;

pub use selector::{button, button_side, close, is_open, load, panel_fill, pick, to_keep};

use crate::keyboard;
use eframe::egui::text::{CCursor, CCursorRange, CharIndex, LayoutJob, TextFormat, TextWrapping};
use eframe::egui::text_selection::LabelSelectionState;
use eframe::egui::{self, Color32, Context, FontData, FontDefinitions, FontFamily, FontId, Galley, Key, Painter, Pos2, Rect, vec2};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

const PLACE: &str = "emoji-place";
const REST_PART: &str = "emoji-rest";
/// Side of an emoji, for a text of size 1; centred on the middle of the capitals.
const SIDE: f32 = 1.25;
const MIDDLE: f32 = 0.35;
/// Size of a message made only of emojis: 40 points a side.
const BIG: f32 = 40.0 / SIDE;
/// Beyond that, the least recent images are freed (1 image of 60 px = 14 KB).
const MAX_IMAGES: usize = 700;
/// Drawing time allowed per screen image; the rest comes at the next one, without a jolt.
const BUDGET: Duration = Duration::from_millis(8);
/// Symbols that stay text without FE0F: they are typographic signs, not emojis that were sent.
const TYPOGRAPHY: &str = "©®‼⁉™ℹ↔↕↖↗↘↙↩↪⌨⏏⏭⏮⏯⏱⏲⏸⏹⏺Ⓜ▪▫▶◀◻◼☑♀♂♟♠♣♦♾⚕⚛✔✖✳✴❇➡⤴⤵⬅⬆⬇〰〽㊗㊙";

// ------------------------------------------------------------------ catalogue

struct Profile {
    /// Complete form, with its FE0F: the one we insert, so that other apps show it in colour too.
    rest_part: &'static str,
    glyph: u32,
    category: Option<u8>,
    name: &'static str,
    words: &'static str,
}

struct Catalogue {
    profiles: Vec<Profile>,
    /// Without FE0F: many messages leave them out.
    per_run: HashMap<Cow<'static, str>, u16>,
    first_ones: HashSet<char>,
    max_length: usize,
}

/// One line per emoji: sequence, glyph, category, name, keywords (see `assets/emoji/build.py`).
static CATALOGUE: LazyLock<Catalogue> = LazyLock::new(|| {
    let mut c = Catalogue { profiles: vec![], per_run: HashMap::new(), first_ones: HashSet::new(), max_length: 0 };
    for l in include_str!("../../assets/emoji/index.tsv").lines() {
        let mut v = l.split('\t');
        let mut field = || v.next().unwrap_or_default();
        let f = Profile {
            rest_part: field(),
            glyph: field().parse().unwrap_or(0),
            category: field().parse().ok(),
            name: field(),
            words: field(),
        };
        let key =
            if f.rest_part.contains('\u{FE0F}') { Cow::Owned(f.rest_part.replace('\u{FE0F}', "")) } else { Cow::Borrowed(f.rest_part) };
        c.first_ones.extend(key.chars().next());
        c.max_length = c.max_length.max(key.chars().count());
        c.per_run.insert(key, c.profiles.len() as u16);
        c.profiles.push(f);
    }
    c
});

/// Emoji found in a text.
#[derive(Clone, Debug, PartialEq)]
struct Chunk {
    bytes: Range<usize>,
    id: u16,
}

/// Longest known sequence at the start of `t`: length in bytes, and the emoji if it must be in colour.
fn read(t: &str) -> (usize, Option<u16>) {
    let Some(c) = t.chars().next() else { return (0, None) };
    let text = (c.len_utf8(), None);
    if !CATALOGUE.first_ones.contains(&c) {
        return text;
    }
    let (mut key, mut ends, mut variant_of) = (String::new(), vec![], false);
    for (i, c) in t.char_indices() {
        if c == '\u{FE0F}' {
            // The selector belongs to what comes before, and isn't in the catalogue.
            variant_of |= ends.len() == 1;
            if let Some((end, _)) = ends.last_mut() {
                *end = i + c.len_utf8();
            }
            continue;
        }
        if ends.len() == CATALOGUE.max_length {
            break;
        }
        key.push(c);
        ends.push((i + c.len_utf8(), key.len()));
    }
    for (n, (end, l)) in ends.into_iter().enumerate().rev() {
        let Some(id) = CATALOGUE.per_run.get(&key[..l]) else { continue };
        // FE0E asks for the text form; an isolated typographic sign only turns to colour with FE0F.
        if t[end..].starts_with('\u{FE0E}') || (n == 0 && !variant_of && TYPOGRAPHY.contains(c)) {
            return text;
        }
        return (end, Some(*id));
    }
    text
}

fn split_up(t: &str) -> Vec<Chunk> {
    let (mut l, mut i) = (vec![], 0);
    while i < t.len() {
        let (n, id) = read(&t[i..]);
        l.extend(id.map(|id| Chunk { bytes: i..i + n, id }));
        i += n;
    }
    l
}

/// Message made only of one to three emojis.
fn only_ones(t: &str) -> bool {
    let (mut t, mut n) = (t.trim(), 0);
    while !t.is_empty() {
        let (l, Some(_)) = read(t) else { return false };
        n += 1;
        if n > 3 {
            return false;
        }
        t = t[l..].trim_start();
    }
    n > 0
}

/// Font of the body of a message: large if there are only emojis.
pub fn body(t: &str, normal: FontId) -> FontId {
    if only_ones(t) { FontId::new(BIG, normal.family) } else { normal }
}

pub fn fonts(f: &mut FontDefinitions) {
    let empty_ones: [(&str, &'static [u8]); 2] =
        [(PLACE, include_bytes!("../../assets/emoji/emoji-place.ttf")), (REST_PART, include_bytes!("../../assets/emoji/emoji-rest.ttf"))];
    for (name, bytes) in empty_ones {
        f.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
        // The text font as a fallback: it provides the “…” of a line cut after an emoji.
        f.families.insert(FontFamily::Name(name.into()), vec![name.into(), "sg-regular".into()]);
    }
}

// ------------------------------------------------------------------ layout

/// Text laid out, with the place of its emojis.
#[derive(Clone)]
pub struct Text {
    pub galley: Arc<Galley>,
    points: Arc<[(Pos2, u16)]>,
    side: f32,
}

struct Entry {
    seen: u64,
    job: LayoutJob,
    /// Emojis in character ranks: those egui uses.
    emojis: Vec<(Range<usize>, u16)>,
    /// egui galley from which `text` is drawn. If it changes (scale, atlas rebuilt), we start again.
    source: Option<(Arc<Galley>, Text)>,
}

#[derive(Default)]
struct Cache {
    passes: u64,
    spent: Duration,
    texts: HashMap<u64, Entry>,
    images: HashMap<(u16, u16), (egui::TextureHandle, u64)>,
}

impl Cache {
    /// At the first request of each pass: forgets the texts that are no longer shown.
    fn advance(&mut self, passes: u64) {
        if self.passes != passes {
            let before = self.passes;
            self.texts.retain(|_, e| e.seen >= before);
            (self.passes, self.spent) = (passes, Duration::ZERO);
        }
    }
}

/// Kept in the egui context: the textures die with it (Android creates the window again in the same process).
fn cache(ctx: &Context) -> Arc<Mutex<Cache>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<Cache>>>(egui::Id::NULL).clone())
}

fn compose(t: &str, font: &FontId, color_of: Color32, cut: TextWrapping) -> (LayoutJob, Vec<(Range<usize>, u16)>) {
    super::fonts::see(t);
    let mut job = LayoutJob { wrap: cut, ..Default::default() };
    let format = |family: FontFamily| TextFormat::simple(FontId::new(font.size, family), color_of);
    let write = |job: &mut LayoutJob, mut t: &str| {
        while let Some(r) = super::fonts::marquee(t) {
            if r.start > 0 {
                job.append(&t[..r.start], 0.0, format(font.family.clone()));
            }
            job.append(&t[r.clone()], 0.0, format(FontFamily::Name(super::fonts::MARKS.into())));
            t = &t[r.end..];
        }
        if !t.is_empty() {
            job.append(t, 0.0, format(font.family.clone()));
        }
    };
    let (mut emojis, mut byte, mut rank) = (vec![], 0, 0);
    for m in split_up(t) {
        let before = &t[byte..m.bytes.start];
        if !before.is_empty() {
            write(&mut job, before);
        }
        // The first character takes all the room, the next ones none.
        let rest_part = &t[m.bytes.clone()];
        let (a, b) = rest_part.split_at(rest_part.chars().next().map_or(0, char::len_utf8));
        job.append(a, 0.0, format(FontFamily::Name(PLACE.into())));
        if !b.is_empty() {
            job.append(b, 0.0, format(FontFamily::Name(REST_PART.into())));
        }
        rank += before.chars().count();
        let n = rest_part.chars().count();
        emojis.push((rank..rank + n, m.id));
        rank += n;
        byte = m.bytes.end;
    }
    if t.is_empty() {
        job.append("", 0.0, format(font.family.clone()));
    }
    write(&mut job, &t[byte..]);
    (job, emojis)
}

/// Notes the place of each emoji in egui's layout.
fn put_at(source: &Arc<Galley>, emojis: &[(Range<usize>, u16)], body: f32) -> Text {
    let mut t = Text { galley: source.clone(), points: Arc::new([]), side: body * SIDE };
    if emojis.is_empty() {
        return t;
    }
    let (g, mut points) = (Arc::make_mut(&mut t.galley), vec![]);
    let (mut rank, mut remainder) = (0, emojis.iter().peekable());
    for row_line in &mut g.rows {
        let origin = row_line.pos;
        let mut middle = None;
        for glyph in &mut Arc::make_mut(&mut row_line.row).glyphs {
            while remainder.next_if(|(r, _)| r.end <= rank).is_some() {
                middle = None;
            }
            // A “…” may have taken the place of an emoji cut at the end of a line.
            if let Some((r, id)) = remainder.peek().filter(|(r, _)| r.contains(&rank) && glyph.chr != '…') {
                if r.start == rank {
                    let x = glyph.pos.x + glyph.advance_width / 2.0;
                    middle = Some(x);
                    points.push((origin + vec2(x, glyph.pos.y - MIDDLE * body), *id));
                } else if let Some(x) = middle {
                    // Sequence brought back to the middle: a click falls before or after the emoji, never inside.
                    glyph.pos.x = x;
                }
            }
            rank += 1;
        }
        rank += row_line.ends_with_newline as usize;
    }
    t.points = points.into();
    t
}

fn lay_out(ctx: &Context, t: &str, font: FontId, color_of: Color32, cut: TextWrapping, typed_input: bool) -> Text {
    let cache = cache(ctx);
    let key = egui::util::hash((t, &font, color_of, &cut, typed_input));
    let passes = ctx.cumulative_pass_nr();
    let mut c = cache.lock().unwrap_or_else(PoisonError::into_inner);
    c.advance(passes);
    let e = c.texts.entry(key).or_insert_with(|| {
        let (mut job, emojis) = compose(t, &font, color_of, cut);
        job.keep_trailing_whitespace = typed_input;
        Entry { seen: passes, job, emojis, source: None }
    });
    e.seen = passes;
    // egui also keeps its layout from one image to the next: same pointer, nothing to redo.
    let galley = ctx.fonts_mut(|f| f.layout_job(e.job.clone()));
    match &e.source {
        Some((s, t)) if Arc::ptr_eq(s, &galley) => t.clone(),
        _ => {
            let t = put_at(&galley, &e.emojis, font.size);
            e.source = Some((galley, t.clone()));
            t
        }
    }
}

pub fn text(ctx: &Context, t: &str, font: FontId, color_of: Color32, cut: TextWrapping) -> Text {
    lay_out(ctx, t, font, color_of, cut, false)
}

impl Text {
    pub fn paint(&self, p: &Painter, pos: Pos2) {
        p.galley(pos, self.galley.clone(), Color32::PLACEHOLDER);
        self.images(p, pos);
    }

    fn images(&self, p: &Painter, pos: Pos2) {
        for (c, id) in self.points.iter() {
            image(p, *id, pos + c.to_vec2(), self.side);
        }
    }

    /// Label; `selectable` allows copying the text, with its real emojis.
    pub fn display(&self, ui: &mut egui::Ui, selectable: bool) -> egui::Response {
        let (pos, galley, rep) = egui::Label::new(self.galley.clone()).selectable(selectable).layout_in_ui(ui);
        rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), galley.text()));
        if ui.is_rect_visible(rep.rect) {
            if selectable {
                LabelSelectionState::label_text_selection(ui, &rep, pos, galley, Color32::PLACEHOLDER, egui::Stroke::NONE);
            } else {
                ui.painter().galley(pos, galley, Color32::PLACEHOLDER);
            }
            self.images(ui.painter(), pos);
        }
        rep
    }
}

/// Paints an emoji centred on `c`. One texture per emoji and per size: pixel for pixel, hence sharp at any scale.
fn image(p: &Painter, id: u16, c: Pos2, side: f32) {
    if !p.clip_rect().intersects(Rect::from_center_size(c, vec2(side, side))) {
        return;
    }
    let ctx = p.ctx();
    let ppp = ctx.pixels_per_point();
    let px = (side * ppp).round().clamp(1.0, 512.0);
    let (cache, passes) = (cache(ctx), ctx.cumulative_pass_nr());
    let mut k = cache.lock().unwrap_or_else(PoisonError::into_inner);
    k.advance(passes);
    let key = (id, px as u16);
    if !k.images.contains_key(&key) {
        if k.spent > BUDGET {
            ctx.request_repaint();
            return;
        }
        let beginning = Instant::now();
        let Some(i) = CATALOGUE.profiles.get(id as usize).and_then(|f| drawing::give_back(f.glyph, px as u32)) else { return };
        if k.images.len() >= MAX_IMAGES {
            let mut ages: Vec<u64> = k.images.values().map(|(_, seen)| *seen).collect();
            ages.sort_unstable();
            let limit = ages[ages.len() / 2];
            // Never those of the current image, even if there are a great many.
            k.images.retain(|_, (_, seen)| *seen > limit || *seen + 1 >= passes);
        }
        let t = ctx.load_texture("emoji", i, egui::TextureOptions::LINEAR);
        k.images.insert(key, (t, passes));
        k.spent += beginning.elapsed();
    }
    let Some((t, seen)) = k.images.get_mut(&key) else { return };
    *seen = passes;
    let t = t.id();
    drop(k);
    let coin = ((c - vec2(px, px) / ppp / 2.0) * ppp).round() / ppp;
    let r = Rect::from_min_size(coin, vec2(px, px) / ppp);
    p.image(t, r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
}

// ------------------------------------------------------------------ input

/// Input field of the message: the picker inserts into it, hence a fixed identifier. Gives the keyboard back to the
/// message.
pub fn aim(ctx: &Context) {
    ctx.memory_mut(|m| m.request_focus(field_id()));
}

pub fn leave_field(ctx: &Context) {
    ctx.memory_mut(|m| m.surrender_focus(field_id()));
}

/// The message has the keyboard, or the emojis are open.
pub fn busy(ctx: &Context) -> bool {
    is_open(ctx) || ctx.memory(|m| m.has_focus(field_id()))
}

fn field_id() -> egui::Id {
    egui::Id::new("message-field")
}

/// Text area with colour emojis. `set_setting` adds the caller's own options.
pub fn field(ui: &mut egui::Ui, t: &mut String, set_setting: impl FnOnce(egui::TextEdit<'_>) -> egui::TextEdit<'_>) -> egui::Response {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let color_of = ui.visuals().text_color();
    if ui.memory(|m| m.has_focus(field_id())) {
        step_over(ui, t);
    }
    let mut seen = None;
    let mut available = |ui: &egui::Ui, t: &dyn egui::TextBuffer, l: f32| {
        let cut = TextWrapping { max_width: l, ..Default::default() };
        let x = lay_out(ui.ctx(), t.as_str(), font.clone(), color_of, cut, true);
        seen = Some(x.clone());
        x.galley
    };
    let mut s = set_setting(egui::TextEdit::multiline(t)).id(field_id()).layouter(&mut available).show(ui);
    if let Some(x) = seen {
        x.images(&ui.painter().with_clip_rect(s.text_clip_rect.intersect(ui.clip_rect())), s.galley_pos);
    }
    // Safety net: a move by line or an undo may still put the cursor in the middle of a sequence.
    if let Some(mut r) = s.state.cursor.char_range() {
        let before = r;
        for c in [&mut r.primary, &mut r.secondary] {
            if let Some(m) = ranks(t).into_iter().find(|m| m.start < c.index.0 && c.index.0 < m.end) {
                *c = CCursor::new(m.end);
            }
        }
        if r != before {
            s.state.cursor.set_char_range(Some(r));
            s.state.store(ui.ctx(), field_id());
        }
    }
    keyboard::follow_up(&s.response.response, t, keyboard::Purpose::Message);
    s.response.response
}

/// Emojis of `t`, in character ranks.
fn ranks(t: &str) -> Vec<Range<usize>> {
    let (mut byte, mut rank) = (0, 0);
    let l = split_up(t);
    l.into_iter()
        .map(|m| {
            rank += t[byte..m.bytes.start].chars().count();
            let n = t[m.bytes.clone()].chars().count();
            byte = m.bytes.end;
            rank += n;
            rank - n..rank
        })
        .collect()
}

/// egui moves and erases character by character: a flag would take two presses and go through a broken state. Before it
/// handles the key, we place the cursor so that a single press crosses or erases the whole emoji.
fn step_over(ui: &egui::Ui, t: &str) {
    let key_press = ui.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::Key { key, pressed: true, modifiers: m, .. } if !m.alt && !m.command && !m.ctrl => {
                matches!(key, Key::Backspace | Key::Delete | Key::ArrowLeft | Key::ArrowRight).then_some((*key, m.shift))
            }
            _ => None,
        })
    });
    let Some((key_press, upgrade)) = key_press else { return };
    let Some(mut e) = egui::TextEdit::load_state(ui.ctx(), field_id()) else { return };
    let Some(mut r) = e.cursor.char_range() else { return };
    let here = r.primary.index.0;
    if !r.is_empty() && !(upgrade && matches!(key_press, Key::ArrowLeft | Key::ArrowRight)) {
        return; // egui erases or leaves the selection: nothing to correct
    }
    let before = matches!(key_press, Key::Backspace | Key::ArrowLeft);
    let Some(m) = ranks(t).into_iter().find(|m| if before { m.end == here } else { m.start == here }) else { return };
    match key_press {
        Key::Backspace | Key::Delete => r = CCursorRange::two(CCursor::new(m.start), CCursor::new(m.end)),
        _ => {
            r.primary.index = CharIndex(if before { m.start + 1 } else { m.end - 1 });
            if !upgrade {
                r.secondary = r.primary;
            }
        }
    }
    e.cursor.set_char_range(Some(r));
    e.store(ui.ctx(), field_id());
}

/// Inserts at the cursor, or in place of the selection.
fn insert_into(ctx: &Context, t: &mut String, rest_part: &str) {
    let mut e = egui::TextEdit::load_state(ctx, field_id()).unwrap_or_default();
    let n = t.chars().count();
    let [a, b] = e.cursor.char_range().map_or([n, n], |r| {
        let [a, b] = r.sorted_cursors();
        [a.index.0.min(n), b.index.0.min(n)]
    });
    let byte = |rank: usize| t.char_indices().nth(rank).map_or(t.len(), |(i, _)| i);
    t.replace_range(byte(a)..byte(b), rest_part);
    e.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(a + rest_part.chars().count()))));
    e.store(ctx, field_id());
}

#[cfg(test)]
mod tests;
