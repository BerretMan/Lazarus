//! Emoji picker: button of the input, then a floating bubble on PC, or a panel in the keyboard's place on a phone.
use super::{CATALOGUE, field_id, image, insert_into};
use crate::ui::theme;
use eframe::egui::{
    self, Context, EventFilter, Id, Key, Rect, RichText, Sense, Stroke, StrokeKind, Ui, WidgetInfo, WidgetType, pos2, vec2,
};
use std::sync::{Arc, Mutex, PoisonError};

/// Name and icon of the tabs; the rank minus one is the category of the catalogue.
const TABS: [(&str, &str); 10] = [
    ("Recent", "🕘"),
    ("Smileys and emotion", "😀"),
    ("People and gestures", "👋"),
    ("Animals and nature", "🐻"),
    ("Food and drink", "🍔"),
    ("Activities", "⚽"),
    ("Travel and places", "🚗"),
    ("Objects", "💡"),
    ("Symbols", "💯"),
    ("Flags", "🏁"),
];
const HUES: [(&str, &str); 6] =
    [("neutral", ""), ("light", "🏻"), ("medium-light", "🏼"), ("medium", "🏽"), ("medium-dark", "🏾"), ("dark", "🏿")];
const MAX_RECENTS: usize = 36;

// ------------------------------------------------------------------ preferences

struct Prefs {
    recents: Vec<u16>,
    hue: usize,
    change: bool,
}

/// Outside the egui context: the app reads them in its database before the first image.
static PREFS: Mutex<Prefs> = Mutex::new(Prefs { recents: vec![], hue: 0, change: false });

fn prefs<R>(f: impl FnOnce(&mut Prefs) -> R) -> R {
    f(&mut PREFS.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Takes back what `to_keep` returned: the tone, then the recent ones, separated by spaces.
pub fn load(v: Option<String>) {
    let v = v.unwrap_or_default();
    let mut words = v.split(' ');
    let hue = words.next().and_then(|t| t.parse().ok()).filter(|t| *t < HUES.len()).unwrap_or(0);
    let recents = words.filter_map(find_it).take(MAX_RECENTS).collect();
    prefs(|p| *p = Prefs { recents, hue, change: false });
}

/// Preferences to store, if they changed since the last call.
pub fn to_keep() -> Option<String> {
    prefs(|p| {
        std::mem::take(&mut p.change).then(|| {
            let sequences = p.recents.iter().map(|id| CATALOGUE.profiles[*id as usize].rest_part);
            std::iter::once(p.hue.to_string().as_str()).chain(sequences).collect::<Vec<_>>().join(" ")
        })
    })
}

// ------------------------------------------------------------------ search

/// Lower case without accents: “Café”, “cafe” and “CAFÉ” are the same; so are “cœur” and “coeur”.
fn fold(t: &str) -> String {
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

/// Each searched word must start a word of the name or of the keywords; matches in the name come first.
pub(super) fn search(q: &str) -> Vec<u16> {
    let q = fold(q);
    let prompt: Vec<&str> = q.split_whitespace().collect();
    let mut l: Vec<(usize, u16)> = CATALOGUE
        .profiles
        .iter()
        .enumerate()
        .filter(|(_, f)| f.category.is_some())
        .filter_map(|(i, f)| {
            let (name, words) = (fold(f.name), fold(f.words));
            let started = |t: &str, m: &str| t.split(|c: char| !c.is_alphanumeric() && c != '+').any(|x| x.starts_with(m));
            let rank = prompt.iter().try_fold(0, |r, m| {
                Some(
                    r + if name.starts_with(m) {
                        0
                    } else if started(&name, m) {
                        1
                    } else if started(&words, m) {
                        2
                    } else {
                        return None;
                    },
                )
            })?;
            Some((rank, i as u16))
        })
        .collect();
    l.sort_by_key(|(r, _)| *r);
    l.into_iter().map(|(_, i)| i).collect()
}

fn find_it(rest_part: &str) -> Option<u16> {
    CATALOGUE.per_run.get(rest_part.replace('\u{FE0F}', "").as_str()).copied()
}

/// Skin variant, or the emoji itself if it has none.
fn tint_it(id: u16, hue: usize) -> u16 {
    let rest_part = CATALOGUE.profiles[id as usize].rest_part;
    let n = rest_part.chars().next().map_or(0, char::len_utf8);
    let variant_of = format!("{}{}{}", &rest_part[..n], HUES[hue].1, &rest_part[n..]);
    find_it(&variant_of).unwrap_or(id)
}

// ------------------------------------------------------------------ display

#[derive(Clone, Default)]
struct State {
    is_open: bool,
    mobile: bool,
    /// Last pass shown: if the conversation was left in the meantime, we start closed again.
    seen: u64,
    button: Option<Rect>,
    search_query: String,
    tab: usize,
    /// Displayed list and what produced it. Frozen as long as nothing changes: the recent ones don't move under the
    /// finger.
    list: Arc<Vec<u16>>,
    key: Option<(usize, String, usize)>,
    /// Give the focus to the search as soon as the bubble is visible: egui measures it first, inactive.
    aim: bool,
    /// Cell holding the keyboard focus.
    case: Option<usize>,
}

fn state_id() -> Id {
    Id::new("emoji-picker")
}

fn read(ctx: &Context) -> State {
    ctx.data(|d| d.get_temp(state_id())).unwrap_or_default()
}

fn write(ctx: &Context, e: State) {
    ctx.data_mut(|d| d.insert_temp(state_id(), e));
}

pub fn is_open(ctx: &Context) -> bool {
    read(ctx).is_open
}

/// Escape and Back: closes the picker and gives the keyboard back to the message. False if it wasn't open.
pub fn close(ctx: &Context) -> bool {
    let mut e = read(ctx);
    let is_open = std::mem::take(&mut e.is_open);
    if is_open && !e.mobile {
        ctx.memory_mut(|m| m.request_focus(field_id()));
    }
    write(ctx, e);
    is_open
}

pub fn button_side(mobile: bool) -> f32 {
    if mobile { 44.0 } else { 40.0 }
}

pub fn button(ui: &mut Ui, mobile: bool) {
    let side = button_side(mobile);
    let (r, rep) = ui.allocate_exact_size(vec2(side, side), Sense::click());
    let mut e = read(ui.ctx());
    e.is_open &= e.seen + 2 >= ui.ctx().cumulative_pass_nr();
    let name = if e.is_open { "Close the emojis" } else { "Emojis" };
    rep.widget_info(|| WidgetInfo::selected(WidgetType::Button, ui.is_enabled(), e.is_open, name));
    let (p, c) = (ui.painter(), r.center());
    if rep.hovered() || e.is_open {
        p.rect_filled(r, theme::RADIUS, if e.is_open { theme::accent_wash() } else { theme::CARD_HOVER() });
    }
    if rep.has_focus() {
        p.rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), StrokeKind::Inside);
    }
    let s = Stroke::new(1.8, if e.is_open || rep.hovered() { theme::ACCENT() } else { theme::MUTED() });
    p.circle_stroke(c, 10.5, s);
    p.circle_filled(c + vec2(-3.6, -2.8), 1.5, s.color);
    p.circle_filled(c + vec2(3.6, -2.8), 1.5, s.color);
    let smile = (0..=10).map(|i| {
        let a = std::f32::consts::PI * (0.12 + 0.076 * i as f32);
        c + vec2(-5.6 * a.cos(), 0.6 + 5.6 * a.sin())
    });
    p.line(smile.collect(), s);

    e.button = Some(r);
    if rep.clicked() {
        e.is_open = !e.is_open;
        e.seen = ui.ctx().cumulative_pass_nr();
        (e.mobile, e.search_query, e.key, e.case) = (mobile, String::new(), None, None);
        e.tab = usize::from(prefs(|p| p.recents.is_empty()));
        e.aim = e.is_open && !mobile;
        // On a phone, the panel takes the keyboard's place.
        ui.memory_mut(|m| if e.is_open { m.surrender_focus(field_id()) } else { m.request_focus(field_id()) });
    }
    write(ui.ctx(), e);
    rep.on_hover_text(name);
}

/// To be called under the input line. Stays open after a choice: people often put several.
pub fn panel_fill(ui: &mut Ui, draft: &mut String, mobile: bool) {
    let mut e = read(ui.ctx());
    if !e.is_open {
        return;
    }
    e.seen = ui.ctx().cumulative_pass_nr();
    let screen = ui.ctx().content_rect();
    if mobile {
        if ui.memory(|m| m.has_focus(field_id())) {
            e.is_open = false; // the keyboard comes back
        } else {
            ui.add_space(6.0);
            let h = (screen.height() * 0.45 - 130.0).clamp(96.0, 330.0);
            content(ui, &mut e, draft, h);
        }
    } else if let Some(b) = e.button {
        let h = (b.top() - screen.top() - 170.0).clamp(80.0, 280.0);
        let area = egui::Area::new(Id::new("emojis"))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_BOTTOM)
            .fixed_pos(pos2((b.center().x + 60.0).min(screen.right() - 8.0), b.top() - 8.0))
            .show(ui.ctx(), |ui| {
                let edge_line = Stroke::new(1.0, theme::LINE());
                theme::card_ex(ui, theme::WINDOW(), edge_line, 12, egui::Margin::same(10), |ui| {
                    ui.set_width(9.0 * 40.0 + 12.0);
                    content(ui, &mut e, draft, h);
                });
            });
        let outside = |p: egui::Pos2| !area.response.rect.contains(p) && !b.contains(p);
        if ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(outside)) {
            e.is_open = false;
        }
    }
    write(ui.ctx(), e);
}

/// Picker placed in a menu, for reacting: returns the chosen emoji instead of writing it in the input.
pub fn pick(ui: &mut Ui, mobile: bool) -> Option<String> {
    let id = Id::new("reaction-picker");
    let (ctx, passes) = (ui.ctx().clone(), ui.ctx().cumulative_pass_nr());
    let brand_new = || State { mobile, aim: !mobile, tab: usize::from(prefs(|p| p.recents.is_empty())), ..Default::default() };
    let mut e = ctx.data(|d| d.get_temp::<State>(id)).filter(|e| e.seen + 2 >= passes).unwrap_or_else(brand_new);
    e.seen = passes;
    // `content` moves the cursor of the input, which has nothing to do with this.
    let cursor = egui::TextEdit::load_state(&ctx, field_id());
    let mut t = String::new();
    content(ui, &mut e, &mut t, 220.0);
    ctx.data_mut(|d| d.insert_temp(id, e));
    if t.is_empty() {
        return None;
    }
    if let Some(c) = cursor {
        c.store(&ctx, field_id());
    }
    Some(t)
}

fn search_id() -> Id {
    Id::new("emoji-search")
}

fn id_case(i: usize) -> Id {
    Id::new(("case-emoji", i))
}

/// Clickable cell containing an emoji.
fn case(ui: &Ui, r: Rect, id: Id, emoji: u16, side: f32, chosen: bool, info: impl Fn() -> WidgetInfo) -> egui::Response {
    let rep = ui.interact(r, id, Sense::click());
    rep.widget_info(info);
    if chosen || rep.hovered() || rep.is_pointer_button_down_on() {
        ui.painter().rect_filled(r.shrink(1.0), theme::RADIUS, if chosen { theme::accent_wash() } else { theme::PRESS() });
    }
    if rep.has_focus() {
        ui.painter().rect_stroke(r.shrink(1.0), theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), StrokeKind::Inside);
    }
    image(ui.painter(), emoji, r.center(), side);
    rep
}

fn content(ui: &mut Ui, e: &mut State, draft: &mut String, top: f32) {
    let (l, h) = (ui.available_width(), if e.mobile { 44.0 } else { 36.0 });
    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
    let hue = prefs(|p| p.hue);

    // Search and skin tone.
    let search_text = ui
        .horizontal(|ui| {
            let margin = vec2(10.0, if e.mobile { 12.0 } else { 9.0 });
            let t = egui::TextEdit::singleline(&mut e.search_query).id(search_id()).hint_text("Search for an emoji").margin(margin);
            let rep = ui.add_sized([l - h - 8.0, h], t);
            crate::keyboard::follow_up(&rep, &e.search_query, crate::keyboard::Purpose::Line);
            rep.widget_info(|| WidgetInfo::labeled(WidgetType::TextEdit, true, "Search for an emoji"));
            let (r, _) = ui.allocate_exact_size(vec2(h, h), Sense::hover());
            let main = CATALOGUE.per_run["👋"];
            let name = format!("Skin tone: {}", HUES[hue].0);
            let info = || WidgetInfo::labeled(WidgetType::Button, true, &name);
            if case(ui, r, Id::new("emoji-tone"), tint_it(main, hue), 24.0, false, info).on_hover_text(&name).clicked() {
                prefs(|p| (p.hue, p.change) = ((hue + 1) % HUES.len(), true));
            }
            rep
        })
        .inner;
    if e.aim && !ui.is_sizing_pass() {
        search_text.request_focus();
        e.aim = false;
    }
    let searching = !e.search_query.trim().is_empty();

    // Tabs: on a narrow phone they scroll rather than go below 44 points, the last one cut in half to hint at it.
    ui.spacing_mut().item_spacing.x = 0.0;
    let all = l / TABS.len() as f32;
    let wide = if e.mobile && all < 44.0 { l / ((l / 44.0).floor() - 0.5) } else { all };
    egui::ScrollArea::horizontal().id_salt("emoji-tabs").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(
        ui,
        |ui| {
            ui.horizontal(|ui| {
                for (i, (name, icon)) in TABS.iter().enumerate() {
                    let (r, _) = ui.allocate_exact_size(vec2(wide, h), Sense::hover());
                    let picked = !searching && e.tab == i;
                    let info = || WidgetInfo::selected(WidgetType::SelectableLabel, true, picked, name);
                    let rep = case(ui, r, Id::new(("emoji-tab", i)), CATALOGUE.per_run[*icon], 22.0, picked, info);
                    if rep.on_hover_text(*name).clicked() {
                        (e.tab, e.case) = (i, None);
                        e.search_query.clear();
                    }
                }
            });
        },
    );

    let key = (e.tab, e.search_query.trim().to_owned(), hue);
    let news = e.key.as_ref() != Some(&key);
    if news {
        let l = if searching {
            search(&key.1)
        } else if e.tab == 0 {
            prefs(|p| p.recents.clone())
        } else {
            let c = Some(e.tab as u8 - 1);
            (0u16..).zip(&CATALOGUE.profiles).filter(|(_, f)| f.category == c).map(|(i, _)| i).collect()
        };
        // The recent ones keep the tone they were sent with.
        let hue = if e.tab == 0 && !searching { 0 } else { hue };
        e.list = Arc::new(l.into_iter().map(|i| tint_it(i, hue)).collect());
        e.key = Some(key);
    }
    let title = if searching { "Results" } else { TABS[e.tab].0 };
    ui.label(RichText::new(title).font(theme::bold(12.0)).color(theme::MUTED()));
    grid(ui, e, draft, top, news, &search_text);
}

fn grid(ui: &mut Ui, e: &mut State, draft: &mut String, top: f32, news: bool, search_text: &egui::Response) {
    let l = ui.available_width();
    let list = e.list.clone();
    if list.is_empty() {
        let t = if e.tab == 0 && e.search_query.trim().is_empty() { "Your latest emojis will show up here." } else { "No emoji found." };
        ui.allocate_ui(vec2(l, top), |ui| {
            ui.set_min_size(vec2(l, top));
            ui.label(RichText::new(t).color(theme::MUTED()));
        });
        return;
    }
    // The scroll bar has its margin on the right: it doesn't cover the last column.
    let (min, side) = if e.mobile { (46.0, 32.0) } else { (40.0, 27.0) };
    let l = l - 10.0;
    let columns = ((l / min) as usize).max(1);
    let c = vec2(l / columns as f32, min);
    let mut area = egui::ScrollArea::vertical().id_salt("emoji-grid").max_height(top).min_scrolled_height(top).auto_shrink([false, false]);
    if news {
        area = area.vertical_scroll_offset(0.0);
    }

    // Keyboard: Enter takes the first result; down goes into the grid, the arrows move around it.
    let key_press = |k: Key| ui.input(|i| i.key_pressed(k));
    let mut choice = None;
    let mut target_one = None;
    if search_text.lost_focus() && key_press(Key::Enter) {
        choice = list.first().copied();
        search_text.request_focus();
    } else if search_text.has_focus() && key_press(Key::ArrowDown) {
        target_one = Some(0);
    }
    if let Some(i) = e.case.filter(|i| ui.memory(|m| m.has_focus(id_case(*i)))) {
        let arrows = EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
        ui.memory_mut(|m| m.set_focus_lock_filter(id_case(i), arrows));
        let end = list.len() - 1;
        target_one = if key_press(Key::ArrowRight) {
            Some((i + 1).min(end))
        } else if key_press(Key::ArrowLeft) {
            Some(i.saturating_sub(1))
        } else if key_press(Key::ArrowDown) {
            Some((i + columns).min(end))
        } else if key_press(Key::ArrowUp) && i >= columns {
            Some(i - columns)
        } else {
            if key_press(Key::ArrowUp) {
                search_text.request_focus();
            }
            None
        };
    }
    let area_id = ui.make_persistent_id("emoji-grid");
    if let Some(i) = target_one {
        // The cell aimed at must exist from this image on, otherwise egui takes its focus away.
        let y = (i / columns) as f32 * c.y;
        let seen = egui::scroll_area::State::load(ui.ctx(), area_id).map_or(0.0, |s| s.offset.y);
        area = area.vertical_scroll_offset(seen.clamp((y + c.y - top).max(0.0), y));
        ui.memory_mut(|m| m.request_focus(id_case(i)));
        e.case = Some(i);
    }

    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    area.show_rows(ui, c.y, list.len().div_ceil(columns), |ui, range| {
        for n in range {
            let (row_line, _) = ui.allocate_exact_size(vec2(l, c.y), Sense::hover());
            for (i, id) in list.iter().enumerate().skip(n * columns).take(columns) {
                let r = Rect::from_min_size(row_line.min + vec2((i - n * columns) as f32 * c.x, 0.0), c);
                let name = name(*id);
                let rep = case(ui, r, id_case(i), *id, side, false, || WidgetInfo::labeled(WidgetType::Button, true, &name));
                if rep.gained_focus() {
                    e.case = Some(i);
                }
                if rep.clicked() {
                    choice = Some(*id);
                    // With the mouse, typing resumes at once; with the keyboard, we stay in the grid.
                    if !e.mobile && ui.input(|i| i.pointer.any_released()) {
                        ui.memory_mut(|m| m.request_focus(field_id()));
                    }
                }
                rep.on_hover_text(name);
            }
        }
    });
    if let Some(id) = choice {
        insert_into(ui.ctx(), draft, CATALOGUE.profiles[id as usize].rest_part);
        prefs(|p| {
            p.recents.retain(|r| *r != id);
            p.recents.insert(0, id);
            p.recents.truncate(MAX_RECENTS);
            p.change = true;
        });
    }
}

/// English name; a skin variant carries that of the neutral emoji and its tone.
fn name(id: u16) -> String {
    let f = &CATALOGUE.profiles[id as usize];
    if !f.name.is_empty() {
        return f.name.to_owned();
    }
    let Some((name, sign)) = HUES[1..].iter().find(|(_, s)| f.rest_part.contains(s)) else { return f.rest_part.to_owned() };
    let neutral = find_it(&f.rest_part.replace(sign, ""));
    neutral.map_or(f.rest_part.to_owned(), |n| format!("{}, {name} skin", CATALOGUE.profiles[n as usize].name))
}
