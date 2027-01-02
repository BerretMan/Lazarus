//! Profile opened from the header: who this person is and which networks they are on, or who is in this group.
use super::chat::Actions;
use super::gallery::Gallery;
use super::{icon, theme, truncated};
use crate::keyboard;
use eframe::egui::{self, RichText, Sense, Vec2, pos2, vec2};
use lazarus_core::base::{Attendee, Contact};
use lazarus_core::model::{ConvId, Conversation};
use lazarus_core::persons::{Person, likeness, simple};
use std::collections::HashMap;

const PHOTO: f32 = 104.0;
/// Height of a line: comfortable with a finger as with a mouse.
const HEIGHT: f32 = 56.0;
/// Accounts offered at once: beyond that, searching is faster than browsing.
const MAX_OFFERED: usize = 8;

/// Known members of each conversation shown by the profile.
pub type Attendees = HashMap<ConvId, Vec<Attendee>>;

pub struct Profile<'a> {
    pub c: &'a Conversation,
    pub contact: Option<&'a Contact>,
    pub who_is: &'a Person,
    pub attendees: &'a Attendees,
    pub all: &'a [Person],
    pub search_query: &'a mut String,
    pub block_out: &'a mut bool,
}

pub fn display(ui: &mut egui::Ui, f: Profile, a: &mut Actions, g: &mut Gallery) {
    egui::ScrollArea::vertical().id_salt("profile").auto_shrink([false, false]).show(ui, |ui| {
        // A readable column, in the middle of a big window.
        let wide = ui.available_width().min(560.0);
        let margin = ((ui.available_width() - wide) / 2.0).floor();
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(margin);
            ui.allocate_ui_with_layout(vec2(wide, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.set_width(wide);
                ui.add_space(12.0);
                if f.c.is_group {
                    is_group(ui, &f, a, g)
                } else {
                    person(ui, f, a, g)
                }
                ui.add_space(20.0);
            });
        });
    });
}

/// Large photo, name and a line of detail, centred. Tapping the photo enlarges it.
fn portrait(ui: &mut egui::Ui, who_is: &Person, detail: &str, g: &mut Gallery) {
    let photo = who_is.accounts.iter().find_map(|c| c.avatar.clone());
    ui.vertical_centered(|ui| {
        let (r, rep) = ui.allocate_exact_size(Vec2::splat(PHOTO), if photo.is_some() { Sense::click() } else { Sense::hover() });
        g.person_avatar(ui, r.center(), PHOTO, who_is, theme::CARBON());
        if let Some(f) = photo {
            rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Enlarge the photo"));
            if rep.has_focus() {
                ui.painter().circle_stroke(r.center(), PHOTO / 2.0 + 2.0, egui::Stroke::new(2.0, theme::ACCENT()));
            }
            if rep.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                g.enlarge(f);
            }
        }
        ui.add_space(4.0);
        let wide = ui.available_width();
        truncated(ui.painter(), who_is.name(), theme::bold(24.0), theme::TEXT(), wide).display(ui, false);
        ui.label(RichText::new(detail).color(theme::MUTED()));
    });
    ui.add_space(16.0);
}

/// `rest_part`: tapping it leads to a conversation. `margin`: room kept on the right for a button.
struct Line<'a> {
    name: &'a str,
    detail: &'a str,
    rest_part: bool,
    margin: f32,
}

/// Round image, name, detail, and a chevron if the line leads somewhere.
fn line(ui: &mut egui::Ui, l: Line, image: impl FnOnce(&mut egui::Ui, egui::Pos2)) -> egui::Response {
    let (r, rep) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), if l.rest_part { Sense::click() } else { Sense::hover() });
    let kind = if l.rest_part { egui::WidgetType::Button } else { egui::WidgetType::Label };
    rep.widget_info(|| egui::WidgetInfo::labeled(kind, true, format!("{} {}", l.name, l.detail)));
    // A group can have a thousand members: only those on screen ask for their photo.
    if !ui.is_rect_visible(r) {
        return rep;
    }
    if l.rest_part && (rep.hovered() || rep.is_pointer_button_down_on()) {
        ui.painter().rect_filled(r, theme::RADIUS, theme::PRESS());
    }
    if rep.has_focus() {
        ui.painter().rect_stroke(r, theme::RADIUS, egui::Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    image(ui, pos2(r.left() + 30.0, r.center().y));
    let x = r.left() + 62.0;
    let place = r.right() - 12.0 - l.margin - if l.rest_part { 20.0 } else { 0.0 } - x;
    let name = truncated(ui.painter(), l.name, theme::bold(15.0), theme::TEXT(), place);
    let detail = (!l.detail.is_empty()).then(|| truncated(ui.painter(), l.detail, theme::regular(13.0), theme::MUTED(), place));
    let h = name.galley.size().y;
    let top = r.center().y - (h + detail.as_ref().map_or(0.0, |d| d.galley.size().y)) / 2.0;
    name.paint(ui.painter(), pos2(x, top));
    if let Some(d) = detail {
        d.paint(ui.painter(), pos2(x, top + h));
    }
    if !l.rest_part {
        return rep;
    }
    let c = pos2(r.right() - 16.0 - l.margin, r.center().y);
    ui.painter().line(vec![c + vec2(-3.0, -5.0), c + vec2(2.0, 0.0), c + vec2(-3.0, 5.0)], egui::Stroke::new(2.0, theme::MUTED()));
    rep.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn title(ui: &mut egui::Ui, t: &str) {
    ui.label(RichText::new(t).font(theme::bold(17.0)));
    ui.add_space(4.0);
}

fn list(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    theme::card(ui, egui::Margin::same(4), |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        content(ui);
    });
}

fn is_group(ui: &mut egui::Ui, f: &Profile, a: &mut Actions, g: &mut Gallery) {
    let l = f.attendees.get(&f.c.key).map_or(&[][..], |l| l);
    let r = f.c.key.network;
    let detail = match l.len() {
        0 => format!("{} group", r.name()),
        n => format!("{} group, {} people including you", r.name(), n + 1),
    };
    portrait(ui, f.who_is, &detail, g);
    title(ui, "Members");
    if l.is_empty() {
        let t = "The list hasn't arrived yet. Check that this network is connected.";
        ui.label(RichText::new(t).color(theme::MUTED()));
        return;
    }
    list(ui, |ui| {
        for p in l {
            // Without a name, the handle or the number stands in for it.
            let (name, detail) = match (p.who_is.name.as_str(), p.who_is.handle_name.as_str()) {
                ("", "") => ("Unnamed member", ""),
                ("", x) => (x, ""),
                x => x,
            };
            let x = Line { name, detail, rest_part: p.conv.is_some(), margin: 0.0 };
            if line(ui, x, |ui, c| g.participant(ui, c, 40.0, r, p, name)).clicked() {
                a.go_there = p.conv.as_ref().map(|c| ConvId::new(r, c.as_str()));
            }
        }
    });
}

/// What this network shows of the person: their handle or their number, and the name they have there.
fn identity(c: &Conversation, attendees: &Attendees) -> String {
    let handle_name = attendees.get(&c.key).and_then(|l| l.first()).map_or("", |p| p.who_is.handle_name.as_str());
    if handle_name.is_empty() || handle_name.trim_start_matches('@') == c.title {
        c.title.clone()
    } else {
        format!("{handle_name}, {}", c.title)
    }
}

fn person(ui: &mut egui::Ui, f: Profile, a: &mut Actions, g: &mut Gallery) {
    let Profile { c, contact: k, who_is, attendees, all, search_query, block_out } = f;
    let name = &c.title;
    let mut names: Vec<_> = who_is.accounts.iter().map(|x| x.key.network.name()).collect();
    names.dedup();
    portrait(ui, who_is, &format!("On {}", names.join(", ")), g);
    title(ui, "Networks");
    let separable = who_is.accounts.len() > 1;
    list(ui, |ui| {
        for x in &who_is.accounts {
            let l = Line {
                name: x.key.network.name(),
                detail: &identity(x, attendees),
                rest_part: true,
                margin: if separable { 100.0 } else { 0.0 },
            };
            let rep = line(ui, l, |ui, p| icon::draw(ui.painter(), p, 36.0, x.key.network));
            let (z, click) = (rep.rect, rep.on_hover_text("Open this conversation").clicked());
            let mut apart_from = false;
            if separable {
                let r = egui::Rect::from_min_max(pos2(z.right() - 88.0, z.top()), z.max - vec2(8.0, 0.0));
                let right = egui::Layout::right_to_left(egui::Align::Center);
                let mut u = ui.new_child(egui::UiBuilder::new().id_salt(&x.key).max_rect(r).layout(right));
                apart_from = u.button("Separate").on_hover_text("This account isn't theirs").clicked();
            }
            if apart_from {
                a.separate = Some(x.key.clone());
            } else if click {
                a.go_there = Some(x.key.clone());
            }
        }
    });
    ui.add_space(10.0);
    // Closed at first: people mostly come to see the person.
    let t = RichText::new("Add another of their accounts").font(theme::regular(14.5));
    egui::CollapsingHeader::new(t).id_salt("group-with").show(ui, |ui| group_with(ui, who_is, all, search_query, a));
    ui.add_space(20.0);
    if !c.key.network.encrypted() {
        return;
    }
    ui.label(RichText::new("Safety number").font(theme::bold(17.0)));
    match k.filter(|k| !k.safety.is_empty()) {
        None => {
            ui.label(RichText::new("It will appear after the first message is exchanged.").color(theme::MUTED()));
        }
        Some(k) => {
            ui.label(RichText::new(format!("Compare these digits with those of {name}, out loud or side by side. If they are identical, nobody has slipped in between you.")).color(theme::MUTED()));
            ui.add_space(8.0);
            // The seal of the conversation: twelve groups of five digits, easy to read out loud.
            theme::card_ex(ui, theme::seal_wash(), egui::Stroke::new(1.0, theme::SEAL_COLOR()), 14, egui::Margin::same(16), |ui| {
                let groups: Vec<&str> = (0..12).filter_map(|i| k.safety.get(i * 5..i * 5 + 5)).collect();
                egui::Grid::new("securite").num_columns(4).spacing([18.0, 10.0]).show(ui, |ui| {
                    for line in groups.chunks(4) {
                        line.iter().for_each(|g| {
                            ui.label(RichText::new(*g).font(theme::mono_bold(18.0)).color(theme::TEXT()));
                        });
                        ui.end_row();
                    }
                });
            });
            ui.add_space(10.0);
            let mut v = k.verified;
            if theme::setting(ui, &mut v, "Verified contact", Some("Turn on after comparing the digits."), theme::ACCENT()) {
                a.verified = Some(v);
            }
        }
    }
    ui.add_space(20.0);
    if !*block_out {
        *block_out = theme::button(ui, "Block this contact…", theme::Role::Normal, theme::ACCENT(), false);
        return;
    }
    ui.label(format!("Block {name} and erase this conversation from this device? Their messages will no longer reach you."));
    ui.horizontal(|ui| {
        if theme::button(ui, "Cancel", theme::Role::Normal, theme::ACCENT(), false) {
            *block_out = false;
        }
        a.block_out |= theme::button(ui, "Block", theme::Role::Destructive, theme::ACCENT(), false);
    });
}

/// Other one-to-one conversations, similar names first.
fn group_with(ui: &mut egui::Ui, p: &Person, all: &[Person], search_query: &mut String, a: &mut Actions) {
    ui.label(
        RichText::new("Check that it really is the same person: everyone chooses their own name. Nothing is sent, and you will be able to separate them.")
            .color(theme::MUTED()),
    );
    ui.add_space(4.0);
    let field = egui::TextEdit::singleline(search_query).id(egui::Id::new("account-search")).hint_text("Search for a name");
    let rep = ui.add(field.desired_width(f32::INFINITY).margin(egui::vec2(10.0, 8.0)));
    keyboard::follow_up(&rep, search_query, keyboard::Purpose::Line);
    ui.add_space(6.0);
    let t = simple(search_query.trim());
    let guard = |x: &&Person| {
        !x.accounts[0].is_group && !x.a(&p.accounts[0].key) && (t.is_empty() || x.accounts.iter().any(|c| simple(&c.title).contains(&t)))
    };
    let mut l: Vec<(usize, &Person)> = all.iter().filter(guard).map(|x| (likeness(p, x), x)).collect();
    // Stable sort: at equal likeness, the most recent stay in front.
    l.sort_by_key(|x| std::cmp::Reverse(x.0));
    if l.is_empty() {
        ui.label(RichText::new("No other conversation to group.").color(theme::MUTED()));
    }
    for (near, x) in l.iter().take(MAX_OFFERED) {
        let mut names: Vec<_> = x.accounts.iter().map(|c| c.key.network.name()).collect();
        names.dedup();
        let detail = format!("{}{}", names.join(", "), if *near > 0 { ", similar name" } else { "" });
        if proposition(ui, x, &detail) {
            a.attach = Some(x.accounts[0].key.clone());
        }
        ui.add_space(4.0);
    }
    if l.len() > MAX_OFFERED {
        ui.label(RichText::new(format!("And {} others: search for a name.", l.len() - MAX_OFFERED)).color(theme::MUTED()));
    }
}

fn proposition(ui: &mut egui::Ui, x: &Person, detail: &str) -> bool {
    ui.horizontal(|ui| {
        let mut networks: Vec<_> = x.accounts.iter().map(|c| c.key.network).collect();
        networks.dedup();
        for r in networks {
            let (z, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
            icon::draw(ui.painter(), z.center(), 22.0, r);
        }
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.spacing_mut().interact_size.y = 0.0;
            let wide = ui.available_width() - 110.0;
            truncated(ui.painter(), x.name(), theme::bold(15.0), theme::TEXT(), wide).display(ui, false);
            truncated(ui.painter(), detail, theme::regular(13.0), theme::MUTED(), wide).display(ui, false);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.button("Group").clicked()).inner
    })
    .inner
}
