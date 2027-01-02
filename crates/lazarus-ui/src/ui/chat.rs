//! Thread of a conversation and message input.
use super::gallery::But;
use super::gallery::Gallery;
use super::gifs::Gifs;
use super::pictograms::{self, Pictogram};
use super::{color_of, emoji, icon, list, motion, theme, truncated, voice_note};
use eframe::egui::{self, Key, Modifiers, RichText};
use lazarus_call::dictation::Dictation;
use lazarus_core::base::Contact;
use lazarus_core::call::LINE;
use lazarus_core::links::{self, Preview};
use lazarus_core::model::{ConvId, Conversation, Media, MediaKind, Message, Network, Notes, State};
use lazarus_core::persons::Person;
use std::collections::HashMap;

/// Seconds before a resting finger opens the menu; `app.rs` sets the same duration so that egui no longer sees a click
/// in it.
pub const LONG_PRESS: f64 = 0.5;
/// A resting finger is never quite still. Beyond this, it is scrolling.
const SHAKE: f32 = 12.0;

#[derive(Default)]
pub struct Actions {
    pub send: bool,
    pub withdraw: bool,
    pub send_again: Option<String>,
    /// Message and emoji; empty emoji: withdraws my reaction.
    pub react_to: Option<(String, String)>,
    pub edit: Option<String>,
    pub delete: Option<String>,
    /// Gives up the current edit.
    pub cancel: bool,
    pub back_button: bool,
    pub details: bool,
    pub place_call: bool,
    pub dictate: Option<voice_note::Gesture>,
    pub accept: bool,
    pub block_out: bool,
    pub verified: Option<bool>,
    /// Show another account of the same person.
    pub go_there: Option<ConvId>,
    /// This account is also the displayed person's.
    pub attach: Option<ConvId>,
    pub separate: Option<ConvId>,
    /// Ticket of an accepted Lazarus invitation.
    pub invite: Option<String>,
    /// Go back to the last message.
    pub scroll_down: bool,
}

/// 44 x 44 back button, drawn chevron.
pub fn back_button(ui: &mut egui::Ui) -> bool {
    let (r, rep) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::click());
    rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Back"));
    if rep.hovered() || rep.is_pointer_button_down_on() {
        ui.painter().circle_filled(r.center(), 22.0, theme::PRESS());
    }
    let (c, s) = (r.center(), egui::Stroke::new(2.4, theme::ACCENT()));
    ui.painter().line_segment([c + egui::vec2(4.0, -9.0), c + egui::vec2(-5.0, 0.0)], s);
    ui.painter().line_segment([c + egui::vec2(-5.0, 0.0), c + egui::vec2(4.0, 9.0)], s);
    rep.clicked()
}

/// `call`: this contact can be called; false if a call is already in progress.
pub struct Header<'a> {
    pub c: &'a Conversation,
    pub contact: Option<&'a Contact>,
    pub profile: bool,
    pub call: Option<bool>,
    pub mobile: bool,
}

pub fn header(ui: &mut egui::Ui, e: Header<'_>, a: &mut Actions, g: &mut Gallery) {
    let Header { c, contact, profile, call, mobile } = e;
    ui.horizontal(|ui| {
        if mobile && back_button(ui) {
            a.back_button = true;
        }
        let buttons = if call.is_some() { 90.0 + icon::BUTTON + 8.0 } else { 90.0 };
        let wide = (ui.available_width() - buttons).max(0.0);
        // The whole header opens the profile; its background is painted under it, once its size is known.
        let backdrop = ui.painter().add(egui::Shape::Noop);
        let zone = ui.scope(|ui| who_is(ui, c, contact, wide, g)).response.rect;
        let name = format!("{} by {}", if c.is_group { "Members" } else { "Profile" }, c.title);
        let rep = ui.interact(zone, ui.id().with("profile"), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
        if rep.hovered() || rep.has_focus() {
            let edge_line = if rep.has_focus() { egui::Stroke::new(2.0, theme::ACCENT()) } else { egui::Stroke::NONE };
            let r = zone.expand2(egui::vec2(6.0, 3.0));
            ui.painter().set(backdrop, egui::epaint::RectShape::new(r, theme::RADIUS, theme::PRESS(), edge_line, egui::StrokeKind::Inside));
        }
        a.details |= rep.clicked();
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let (name, help) = match (profile, c.is_group) {
                (true, _) => ("Close", "Back to the messages"),
                (_, true) => ("Members", "The people in this group"),
                _ => ("Profile", "This person's photo, networks and settings"),
            };
            a.details |= ui.button(name).on_hover_text(help).clicked();
            if let Some(free) = call {
                a.place_call |= icon::combine(ui, "Call", free, false).clicked();
            }
        });
    });
}

/// Photo, name and network, at the top of the conversation.
fn who_is(ui: &mut egui::Ui, c: &Conversation, contact: Option<&Contact>, wide: f32, g: &mut Gallery) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::Vec2::splat(42.0), egui::Sense::hover());
        g.avatar(ui, r.center(), 42.0, c, theme::CARBON());
        let wide = wide - 50.0;
        ui.vertical(|ui| {
            ui.spacing_mut().interact_size.y = 0.0;
            truncated(ui.painter(), &c.title, theme::bold(18.0), theme::TEXT(), wide).display(ui, false);
            ui.horizontal(|ui| {
                let t = match (c.key.network.encrypted(), contact.is_some_and(|k| k.verified)) {
                    (true, true) => "Encrypted, verified contact",
                    (true, false) => "End-to-end encrypted",
                    _ => c.key.network.name(),
                };
                ui.label(RichText::new(t).font(theme::regular(13.0)).color(color_of(c.key.network)));
            });
        });
    });
}

/// One tab per account of the person. Each keeps its thread: it is always clear which way a message leaves.
pub fn tabs(ui: &mut egui::Ui, c: &Conversation, p: &Person, a: &mut Actions) {
    if p.accounts.len() < 2 {
        return;
    }
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        for x in &p.accounts {
            let r = x.key.network;
            let mut t = r.name().to_string();
            if p.accounts.iter().filter(|y| y.key.network == r).count() > 1 {
                t = format!("{t}, {}", x.title.chars().take(24).collect::<String>());
            }
            if x.unread > 0 {
                t = format!("{t} ({})", x.unread);
            }
            let here = x.key == c.key;
            if ui.selectable_label(here, t).clicked() && !here {
                a.go_there = Some(x.key.clone());
            }
        }
    });
}

/// Replaces the input as long as the stranger isn't accepted.
pub fn prompt(ui: &mut egui::Ui, name: &str, a: &mut Actions) {
    theme::card(ui, egui::Margin::same(14), |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(format!("{name} wants to write to you")).font(theme::bold(16.0)));
        ui.label(RichText::new("This name was chosen by the person. Accept only if you know them.").color(theme::MUTED()));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            a.accept |= theme::button(ui, "Accept", theme::Role::Primary, theme::ACCENT(), false);
            a.block_out |= theme::button(ui, "Block", theme::Role::Destructive, theme::ACCENT(), false);
        });
    });
}

pub struct TypedInput<'a> {
    pub draft: &'a mut String,
    pub piece: Option<&'a Media>,
    /// The input contains the text of a message being edited.
    pub edited: bool,
    pub network: Network,
    pub mobile: bool,
    pub gifs: &'a mut Gifs,
    /// Voice message being recorded.
    pub dictation: Option<&'a Dictation>,
    /// The microphone is free.
    pub mic: bool,
    /// Buttons to show.
    pub with_gifs: bool,
    pub with_voice_notes: bool,
    /// What the extensions make of the draft, if they change anything in it.
    pub will_leave: Option<&'a str>,
}

/// Input area: Enter sends, Shift+Enter starts a new line (on a phone, the button sends).
pub fn typed_input(ui: &mut egui::Ui, s: TypedInput, a: &mut Actions, g: &mut Gallery) -> egui::Response {
    let TypedInput { piece, edited, network, mobile, .. } = s;
    if let Some(d) = s.dictation {
        return voice_note::registration(ui, d, &mut a.dictate);
    }
    // Only the text of a message already sent can be changed.
    let images = !edited;
    if edited {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Edit the message").font(theme::bold(14.0)).color(theme::ACCENT()));
            a.cancel |= ui.button("Cancel").clicked();
        });
        ui.add_space(6.0);
    }
    let hint = match (edited, piece) {
        (true, _) => "New text".to_string(),
        (_, Some(k)) if k.kind != MediaKind::Audio => "Add a caption".to_string(),
        // On a phone, room is scarce: the network is already written at the top.
        _ if mobile => "Message".to_string(),
        _ => format!("Message via {}", network.name()),
    };
    if let Some(k) = piece {
        ui.horizontal(|ui| {
            if k.kind == MediaKind::Audio {
                let wide = ui.available_width() - 90.0;
                g.voice_note(ui, k, voice_note::place(wide));
                a.withdraw |= ui.button("Remove").clicked();
                return;
            }
            g.miniature(ui, k);
            ui.label(
                RichText::new(match k.kind {
                    MediaKind::Gif => "Animation ready to send",
                    MediaKind::Video => "Video ready to send",
                    _ => "Photo ready to send",
                })
                .color(theme::MUTED()),
            );
            a.withdraw |= ui.button("Remove").clicked();
        });
        ui.add_space(6.0);
    }
    if let Some(t) = s.will_leave {
        ui.label(RichText::new("Will be sent as").font(theme::bold(12.0)).color(theme::MUTED()));
        egui::ScrollArea::vertical().id_salt("to-send").max_height(72.0).show(ui, |ui| {
            let wide = ui.available_width();
            let font = egui::TextStyle::Body.resolve(ui.style());
            emoji::text(ui.ctx(), t, font, theme::TEXT(), egui::text::TextWrapping::wrap_at_width(wide)).display(ui, false);
        });
        ui.add_space(6.0);
    }
    // A single pill for the text and its buttons.
    let frame_box = egui::Frame::new().fill(theme::CARD()).corner_radius(24).inner_margin(egui::Margin::symmetric(4, 2));
    let r = frame_box.show(ui, |ui| {
        ui.horizontal(|ui| {
            // Room reserved first, button placed afterwards: it lines up with the input, whose height varies.
            ui.spacing_mut().item_spacing.x = 4.0;
            let side = if mobile { 44.0 } else { 40.0 };
            let left = ui.cursor().left();
            if images {
                ui.add_space(side + 4.0);
            }
            // On a phone, room is scarce: “GIF” takes the place of “Send” as long as there is nothing to send.
            let empty = piece.is_none() && s.draft.trim().is_empty();
            let buttons = s.with_gifs as u8 + s.with_voice_notes as u8;
            // Two buttons then fit in the place of one.
            let two = if images && mobile && empty && buttons == 2 { 48.0 } else { 0.0 };
            let apart = if images && !mobile { buttons as f32 * (side + 4.0) } else { 0.0 };
            let l = (ui.available_width() - DISC_SIZE - 4.0 - emoji::button_side(mobile) - 4.0 - apart - two).max(80.0);
            let rep = egui::ScrollArea::vertical()
                .id_salt("input")
                .min_scrolled_height(40.0)
                .max_height(120.0)
                .show(ui, |ui| {
                    emoji::field(ui, s.draft, |e| {
                        let e = e.hint_text(hint).desired_rows(1).desired_width(l).frame(egui::Frame::NONE).margin(egui::vec2(8.0, 9.0));
                        if mobile { e } else { e.return_key(egui::KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter)) }
                    })
                })
                .inner;
            if images {
                let place = egui::Rect::from_center_size(egui::pos2(left + side / 2.0, rep.rect.center().y), egui::Vec2::splat(side));
                if attach(ui, place) {
                    g.pick(ui.ctx(), But::Message);
                }
            }
            if !mobile && rep.has_focus() && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift) {
                a.send = true;
            }
            emoji::button(ui, mobile);
            if images && mobile && empty && buttons > 0 {
                if s.with_gifs {
                    s.gifs.button(ui, egui::Vec2::splat(44.0), true);
                }
                if s.with_voice_notes && ui.add_enabled_ui(s.mic, |ui| voice_note::button(ui, 44.0)).inner {
                    a.dictate = Some(voice_note::Gesture::Begin);
                }
                return rep;
            }
            if images && !mobile {
                if s.with_gifs {
                    s.gifs.button(ui, egui::Vec2::splat(side), false);
                }
                // A piece is already waiting: send it first.
                if s.with_voice_notes && ui.add_enabled_ui(s.mic && piece.is_none(), |ui| voice_note::button(ui, side)).inner {
                    a.dictate = Some(voice_note::Gesture::Begin);
                }
            }
            a.send |= pictograms::disc(ui, Pictogram::Send, if edited { "Save" } else { "Send" }, DISC_SIZE, !empty);
            rep
        })
        .inner
    });
    let edge_line = if r.inner.has_focus() { egui::Stroke::new(1.5, theme::ACCENT()) } else { egui::Stroke::new(1.0, theme::LINE()) };
    ui.painter().rect_stroke(r.response.rect, 24.0, edge_line, egui::StrokeKind::Inside);
    emoji::panel_fill(ui, s.draft, mobile);
    if images && s.with_gifs {
        s.gifs.panel_fill(ui, mobile);
    }
    r.inner
}

/// “Attach a photo or a video” button: a frame with its mountain and its sun.
fn attach(ui: &mut egui::Ui, r: egui::Rect) -> bool {
    let rep = ui.interact(r, egui::Id::new("attach"), egui::Sense::click());
    rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Attach a photo or a video"));
    let (p, c) = (ui.painter(), r.center());
    if rep.hovered() || rep.has_focus() {
        p.rect_filled(r, theme::RADIUS, theme::CARD_HOVER());
    }
    let s = egui::Stroke::new(if rep.has_focus() { 2.5 } else { 1.7 }, theme::ACCENT());
    p.rect_stroke(egui::Rect::from_center_size(c, egui::vec2(21.0, 17.0)), 3.5, s, egui::StrokeKind::Middle);
    p.circle_filled(c + egui::vec2(-4.5, -3.0), 1.9, theme::ACCENT());
    let v = |x: f32, y: f32| c + egui::vec2(x, y);
    p.add(egui::Shape::line(vec![v(-9.5, 6.0), v(-3.5, 1.0), v(-0.5, 3.5), v(4.5, -2.0), v(9.5, 3.5)], s));
    rep.on_hover_text("Attach a photo or a video").clicked()
}

/// Side of the send button.
const DISC_SIZE: f32 = 44.0;

/// What all the bubbles of a thread have in common.
pub struct View<'a> {
    pub c: &'a Conversation,
    pub notes: &'a HashMap<String, Notes>,
    pub invitations: &'a HashMap<String, Invitation>,
    pub previews: &'a HashMap<String, Preview>,
    /// Name → (address, photo), in a group.
    pub members: &'a super::gallery::Members,
    /// Texts changed by an extension, by message.
    pub displayed: &'a HashMap<String, String>,
    /// Show link previews.
    pub links: bool,
    pub mobile: bool,
    /// Scroll to the last message, wherever we are.
    pub scroll_down: bool,
}

/// Message that carries a Lazarus ticket.
pub struct Invitation {
    pub ticket: String,
    /// Name the person gives themselves on Lazarus.
    pub name: String,
    /// The message without the ticket, which is unreadable for a human.
    pub text: String,
    /// Already in my contacts.
    pub known: bool,
}

/// Author's disc, to the left of received messages, and the room it takes.
const DISC: f32 = 28.0;
const MARGIN: f32 = DISC + 8.0;

pub fn messages(ui: &mut egui::Ui, v: &View, l: &[Message], a: &mut Actions, g: &mut Gallery) {
    let c = v.c;
    let view = egui::ScrollArea::vertical().id_salt(("fil", &c.key)).auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
        ui.add_space(8.0);
        if l.is_empty() {
            ui.vertical_centered(|ui| ui.label(RichText::new("Write the first message.").color(theme::MUTED())));
        }
        // The scroll bar goes next to the bubbles, not over them.
        ui.set_max_width(ui.available_width() - 10.0);
        let wide = ui.available_width();
        ui.spacing_mut().item_spacing.y = 3.0;
        let mut before: Option<&Message> = None;
        for m in l {
            let same = before.is_some_and(|p| p.mine == m.mine && p.author == m.author);
            if before.is_none_or(|p| list::day(p.date) != list::day(m.date)) {
                ui.add_space(8.0);
                ui.vertical_centered(|ui| ui.label(RichText::new(list::day(m.date)).font(theme::bold(12.0)).color(theme::MUTED())));
            }
            ui.add_space(if same { 0.0 } else { 8.0 });
            let direction =
                if m.mine { egui::Layout::right_to_left(egui::Align::Min) } else { egui::Layout::left_to_right(egui::Align::Min) };
            ui.with_layout(direction, |ui| {
                ui.set_max_width(wide);
                let mut wide = wide;
                if !m.mine {
                    let r = margin(ui, DISC);
                    if ui.is_rect_visible(r) {
                        g.author(ui, r.left_center() + egui::vec2(DISC / 2.0, 0.0), DISC, c, m, v.members);
                    }
                    wide -= MARGIN;
                }
                bubble(ui, v, m, wide, !same && c.is_group && !m.mine, a, g);
            });
            if let Some(i) = v.invitations.get(&m.id).filter(|_| !m.mine) {
                ui.with_layout(direction, |ui| {
                    margin(ui, 0.0);
                    ui.vertical(|ui| {
                        let t = format!("Their name on Lazarus: {}", i.name);
                        ui.label(RichText::new(t).font(theme::regular(13.0)).color(theme::MUTED()));
                        if i.known {
                            ui.label(RichText::new("In your Lazarus contacts").font(theme::regular(13.0)).color(theme::MUTED()));
                        } else if theme::button(ui, "Accept", theme::Role::Primary, theme::ACCENT(), false) {
                            a.invite = Some(i.ticket.clone());
                        }
                    });
                });
            }
            if let Some(n) = v.notes.get(&m.id).filter(|n| !n.reactions.is_empty()) {
                ui.with_layout(direction, |ui| {
                    if !m.mine {
                        margin(ui, 0.0);
                    }
                    reactions(ui, v, m, &n.reactions, a);
                });
                ui.add_space(3.0);
            }
            before = Some(m);
        }
        ui.add_space(8.0);
        if v.scroll_down {
            ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
        }
    });
    let remainder = view.content_size.y - view.inner_rect.height() - view.state.offset.y;
    a.scroll_down |= bottom(ui, v, l, view.inner_rect, remainder);
    menu(ui.ctx(), v, l, a);
}

/// “Back to the bottom” button, shown as soon as the last message is far; it counts what arrived in the meantime.
fn bottom(ui: &mut egui::Ui, v: &View, l: &[Message], r: egui::Rect, remainder: f32) -> bool {
    // Last message seen at the bottom of the thread.
    let id = egui::Id::new(("chat-bottom", &v.c.key));
    let far = remainder > 160.0;
    if let Some(m) = l.last().filter(|_| !far) {
        ui.ctx().data_mut(|d| d.insert_temp(id, m.id.clone()));
    }
    let t = ui.ctx().animate_bool_with_time(id.with("show"), far, if motion::reduced() { 0.0 } else { 0.15 });
    if t == 0.0 {
        return false;
    }
    let seen: Option<String> = ui.ctx().data(|d| d.get_temp(id));
    let new_ones = seen.and_then(|i| l.iter().rposition(|m| m.id == i)).map_or(0, |i| l[i + 1..].iter().filter(|m| !m.mine).count());
    let side = if v.mobile { 48.0 } else { 40.0 };
    let b = egui::Rect::from_min_size(r.right_bottom() - egui::vec2(side + 14.0, side + 10.0 * t), egui::Vec2::splat(side));
    let rep = ui.interact(b, id.with("button"), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let name = if new_ones > 0 { format!("Back to the bottom, {new_ones} new messages") } else { "Back to the bottom".into() };
    rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
    let (p, c) = (ui.painter_at(r.expand(8.0)), b.center());
    p.circle_filled(c + egui::vec2(0.0, 2.0), side / 2.0 + 1.0, egui::Color32::from_black_alpha((50.0 * t) as u8));
    p.circle_filled(c, side / 2.0, if rep.hovered() { theme::PRESS() } else { theme::CARD_HOVER() }.gamma_multiply(t));
    if rep.has_focus() {
        p.circle_stroke(c, side / 2.0, egui::Stroke::new(2.0, theme::ACCENT()));
    }
    let k = |x: f32, y: f32| c + egui::vec2(x, y);
    p.line(vec![k(-6.0, -3.0), k(0.0, 3.5), k(6.0, -3.0)], egui::Stroke::new(2.2, theme::TEXT().gamma_multiply(t)));
    if new_ones > 0 {
        let g = p.layout_no_wrap(new_ones.min(99).to_string(), theme::bold(11.5), theme::ON_FILL());
        let e = egui::Rect::from_center_size(b.center_top(), egui::vec2((g.size().x + 11.0).max(20.0), 20.0));
        p.rect_filled(e, 10.0, theme::ACCENT());
        p.galley(e.center() - g.size() / 2.0, g, theme::ON_FILL());
    }
    rep.clicked()
}

/// Shifts what follows, on the same line, to the right of the author's disc.
fn margin(ui: &mut egui::Ui, top: f32) -> egui::Rect {
    let x = std::mem::take(&mut ui.spacing_mut().item_spacing.x);
    let r = ui.allocate_exact_size(egui::vec2(MARGIN, top), egui::Sense::hover()).0;
    ui.spacing_mut().item_spacing.x = x;
    r
}

fn state(e: State) -> (&'static str, egui::Color32) {
    match e {
        State::Failure => ("Not sent", theme::NOW()),
        State::InProgress => ("Sending…", theme::MUTED()),
        State::Sent => ("Sent", theme::MUTED()),
        State::ReadIt => ("Read", theme::MUTED()),
    }
}

fn bubble(ui: &mut egui::Ui, v: &View, m: &Message, wide: f32, author: bool, a: &mut Actions, g: &mut Gallery) {
    let backdrop = match (m.mine, v.c.key.network.encrypted()) {
        (true, true) => theme::seal_wash(),
        (true, false) => theme::accent_wash(),
        _ => theme::CARD(),
    };
    let edge_line = if m.state == State::Failure { theme::NOW() } else { egui::Color32::TRANSPARENT };
    let mut foot = list::hour(m.date);
    if v.notes.get(&m.id).is_some_and(|n| n.edited) {
        foot.push_str("  edited");
    }
    if m.mine && !m.id.starts_with(LINE) {
        foot = format!("{foot}  {}", state(m.state).0);
    }
    // The bubble hugs its content: we measure first, otherwise placing it on the right would stretch it.
    let max = (wide * 0.78).clamp(120.0, 560.0);
    let measure = |t: &str, f: egui::FontId, c| emoji::text(ui.ctx(), t, f, c, egui::text::TextWrapping::wrap_at_width(max));
    let invitation = v.invitations.get(&m.id);
    let text = invitation.map(|i| &i.text).or(v.displayed.get(&m.id)).unwrap_or(&m.text);
    let body = measure(text, emoji::body(text, egui::TextStyle::Body.resolve(ui.style())), theme::TEXT());
    let link = links::first(&m.text).filter(|_| v.links && invitation.is_none());
    let name = if author { m.author.as_str() } else { "" };
    let place = m.media.as_ref().map(|k| g.place(k, max));
    let name = measure(name, theme::bold(13.0), theme::ACCENT());
    let foot = measure(&foot, theme::regular(12.0), if m.mine { state(m.state).1 } else { theme::MUTED() });
    let l = [&body, &name, &foot].map(|t| t.galley.size().x).into_iter().fold(place.map_or(0.0, |p| p.x), f32::max).ceil() + 1.0;
    let l = if link.is_some() { l.max(max.min(340.0)) } else { l };
    // The tighter corner shows which side the message comes from.
    let (sw, se) = if m.mine { (18, 6) } else { (6, 18) };
    let frame_box = egui::Frame::new().fill(backdrop).stroke(egui::Stroke::new(1.0, edge_line)).corner_radius(egui::CornerRadius {
        nw: 18,
        ne: 18,
        sw,
        se,
    });
    let rep = frame_box.inner_margin(egui::Margin::symmetric(14, 9)).show(ui, |ui| {
        ui.allocate_ui_with_layout(egui::vec2(l, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.set_width(l);
            ui.spacing_mut().item_spacing.y = 3.0;
            if author {
                name.display(ui, false);
            }
            if let (Some(k), Some(p)) = (&m.media, place) {
                g.media(ui, m, k, p);
            }
            // Plain text: nothing that comes from the network is interpreted.
            if !m.text.is_empty() || m.media.is_none() {
                body.display(ui, true);
            }
            if let Some(x) = &link {
                g.card_fill(ui, m, x, v.previews.get(&m.id), l);
            }
            foot.display(ui, false);
        });
    });
    open_menu(ui, m, rep.response.rect, v.mobile);
    if m.state == State::Failure && ui.button("Send again").clicked() {
        a.send_again = Some(m.id.clone());
    }
}

// ---- Menu of a message and reactions ---------------------------------------------------------------------------

const QUICK: [&str; 6] = ["👍", "❤️", "😂", "😮", "😢", "🙏"];
/// Beyond that, the reactions would overflow a phone.
const MAX_BADGES: usize = 5;

#[derive(Clone)]
struct Menu {
    id: String,
    pos: egui::Pos2,
    /// All the emojis instead of the first six.
    all: bool,
    /// “Delete” was chosen: it is left to confirm.
    safe: bool,
    /// Give the focus to the first command (opened with the keyboard).
    aim: bool,
    /// Opening pass: the click that opens the menu must not close it too.
    ne: u64,
}

fn id_menu() -> egui::Id {
    egui::Id::new("menu-message")
}

/// Escape and Back. False if no menu was open.
pub fn close_menu(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| {
        let is_open = d.get_temp::<Menu>(id_menu()).is_some();
        d.remove::<Menu>(id_menu());
        is_open
    })
}

/// Right click or long press on the bubble; on PC, also a “…” button visible on hover and with the keyboard.
fn open_menu(ui: &mut egui::Ui, m: &Message, r: egui::Rect, mobile: bool) {
    // A call line only exists on my side: the other person would see neither a reaction nor a deletion.
    if m.state == State::InProgress || m.id.starts_with(LINE) {
        return;
    }
    let mut at_where = None;
    let mut aim = false;
    if ui.rect_contains_pointer(r) {
        ui.input(|i| {
            let p = &i.pointer;
            // Not `is_decidedly_dragging`: past this duration, egui takes any press for a drag.
            let motionless = p.press_origin().zip(p.interact_pos()).is_some_and(|(o, x)| r.contains(o) && o.distance(x) <= SHAKE);
            let long = p.press_start_time().is_some_and(|t| i.time - t >= LONG_PRESS);
            if p.secondary_clicked() || (i.any_touches() && p.primary_down() && long && motionless) {
                at_where = p.interact_pos();
            }
        });
        if ui.input(|i| i.any_touches() && i.pointer.primary_pressed()) {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(LONG_PRESS + 0.02));
        }
    }
    if !mobile {
        let (b, rep) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
        rep.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Message actions"));
        if ui.rect_contains_pointer(r.union(b)) || rep.has_focus() {
            if rep.hovered() || rep.has_focus() {
                ui.painter().rect_filled(b, theme::RADIUS, theme::CARD_HOVER());
            }
            for x in [-6.0, 0.0, 6.0] {
                ui.painter().circle_filled(
                    b.center() + egui::vec2(x, 0.0),
                    1.8,
                    if rep.has_focus() { theme::ACCENT() } else { theme::MUTED() },
                );
            }
        }
        if rep.clicked() {
            at_where = Some(b.left_bottom());
            aim = !ui.input(|i| i.pointer.any_released());
        }
        rep.on_hover_text("React, copy…");
    }
    if let Some(pos) = at_where.filter(|_| ui.ctx().data(|d| d.get_temp::<Menu>(id_menu())).is_none_or(|x| x.id != m.id)) {
        emoji::close(ui.ctx());
        let k = Menu { id: m.id.clone(), pos, all: false, safe: false, aim, ne: ui.ctx().cumulative_pass_nr() };
        ui.ctx().data_mut(|d| d.insert_temp(id_menu(), k));
        ui.ctx().request_repaint();
    }
}

fn menu(ctx: &egui::Context, v: &View, l: &[Message], a: &mut Actions) {
    let Some(mut k) = ctx.data(|d| d.get_temp::<Menu>(id_menu())) else { return };
    let Some(m) = l.iter().find(|m| m.id == k.id) else {
        close_menu(ctx); // taken back in the meantime, or another conversation
        return;
    };
    let (network, gone) = (v.c.key.network, m.state != State::Failure);
    let age = lazarus_core::model::now_ms() - m.date;
    let my_one = v.notes.get(&m.id).and_then(|n| n.reactions.iter().find(|r| r.2)).map(|r| r.0.as_str());
    let top = if v.mobile { 44.0 } else { 32.0 };
    let mut finished = false;
    let area = egui::Area::new(id_menu())
        .order(egui::Order::Foreground)
        .fixed_pos(k.pos)
        .constrain_to(ctx.content_rect().shrink(8.0))
        .show(ctx, |ui| {
            theme::card_ex(ui, theme::WINDOW(), egui::Stroke::new(1.0, theme::LINE()), 12, egui::Margin::same(8), |ui| {
                if k.all {
                    ui.set_width(if v.mobile { 316.0 } else { 372.0 });
                    if let Some(e) = emoji::pick(ui, v.mobile) {
                        a.react_to = Some((m.id.clone(), e));
                        finished = true;
                    }
                    return;
                }
                ui.set_width(7.0 * 44.0);
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 2.0);
                if gone && !k.safe {
                    ui.horizontal(|ui| {
                        for e in QUICK {
                            let chosen = my_one == Some(e);
                            let name = if chosen { format!("Remove {e}") } else { format!("React with {e}") };
                            let rep = badge(ui, e, egui::vec2(44.0, 44.0), 26.0, chosen, true, &name);
                            if std::mem::take(&mut k.aim) {
                                rep.request_focus();
                            }
                            if rep.clicked() {
                                a.react_to = Some((m.id.clone(), if chosen { String::new() } else { e.into() }));
                                finished = true;
                            }
                        }
                        let rep = badge(ui, "+", egui::vec2(44.0, 44.0), 24.0, false, true, "Other emojis");
                        k.all = rep.clicked();
                    });
                    ui.add_space(4.0);
                }
                let mut line = |ui: &mut egui::Ui, t: &str, c: egui::Color32| {
                    let b = egui::Button::new(RichText::new(t).color(c))
                        .frame_when_inactive(false)
                        .min_size(egui::vec2(ui.available_width(), top));
                    let rep = ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| ui.add(b)).inner;
                    if std::mem::take(&mut k.aim) {
                        rep.request_focus();
                    }
                    rep.clicked()
                };
                if k.safe {
                    ui.label(
                        RichText::new(if gone { "Delete this message for everyone?" } else { "Delete this unsent message?" })
                            .font(theme::bold(14.0)),
                    );
                    if line(ui, "Delete", theme::NOW()) {
                        a.delete = Some(m.id.clone());
                        finished = true;
                    }
                    finished |= line(ui, "Cancel", theme::TEXT());
                    return;
                }
                if !m.text.is_empty() && line(ui, "Copy the text", theme::TEXT()) {
                    ui.ctx().copy_text(m.text.clone());
                    finished = true;
                }
                if m.mine
                    && gone
                    && network.edited()
                    && !m.text.is_empty()
                    && network.edit_delay().is_none_or(|d| age < d)
                    && line(ui, "Edit", theme::TEXT())
                {
                    a.edit = Some(m.id.clone());
                    finished = true;
                }
                if m.mine && (network.deleted() || !gone) && network.delete_delay().is_none_or(|d| age < d || !gone) {
                    k.safe = line(ui, if gone { "Delete for everyone" } else { "Delete" }, theme::NOW());
                }
            });
        });
    let outside = |p: egui::Pos2| !area.response.rect.contains(p);
    finished |=
        ctx.cumulative_pass_nr() > k.ne + 1 && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(outside));
    if finished {
        close_menu(ctx);
    } else {
        ctx.data_mut(|d| d.insert_temp(id_menu(), k));
    }
}

/// Button carrying an emoji, with a frame if it is chosen.
fn badge(ui: &mut egui::Ui, t: &str, side: egui::Vec2, body: f32, chosen: bool, active: bool, name: &str) -> egui::Response {
    let (r, rep) = ui.allocate_exact_size(side, if active { egui::Sense::click() } else { egui::Sense::hover() });
    rep.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, active, chosen, name));
    let p = ui.painter();
    if chosen || (active && rep.hovered()) {
        p.rect_filled(r, 12.0, if chosen { theme::accent_wash() } else { theme::PRESS() });
    }
    if chosen || rep.has_focus() {
        p.rect_stroke(r, 12.0, egui::Stroke::new(if rep.has_focus() { 2.0 } else { 1.0 }, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    let t = emoji::text(ui.ctx(), t, theme::regular(body), theme::TEXT(), egui::text::TextWrapping::no_max_width());
    t.paint(p, r.center() - t.galley.size() / 2.0);
    rep
}

/// Reactions under the bubble; tapping mine withdraws it, tapping another adds it.
fn reactions(ui: &mut egui::Ui, v: &View, m: &Message, l: &[(String, u32, bool)], a: &mut Actions) {
    ui.spacing_mut().item_spacing.x = 4.0;
    let h = if v.mobile { 32.0 } else { 26.0 };
    let views = l.iter().take(MAX_BADGES);
    // Placed from right to left under my messages: we reverse to keep the most numerous on the left.
    let views: Vec<_> = if m.mine { views.rev().collect() } else { views.collect() };
    for (e, n, mine) in views {
        let t = if *n > 1 { format!("{e} {n}") } else { e.clone() };
        let name = format!("{e}, {n}{}", if *mine { ", including you" } else { "" });
        let rep =
            badge(ui, &t, egui::vec2(if *n > 1 { 30.0 + 9.0 * n.to_string().len() as f32 } else { 34.0 }, h), 14.0, *mine, true, &name);
        if rep.clicked() {
            a.react_to = Some((m.id.clone(), if *mine { String::new() } else { e.clone() }));
        }
    }
    if l.len() > MAX_BADGES {
        ui.label(RichText::new(format!("+{}", l.len() - MAX_BADGES)).font(theme::regular(12.0)).color(theme::MUTED()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, TouchPhase, pos2, vec2};

    /// Puts a finger on a message, moves it by `moves`, waits for `duration`. True if the menu opened before it was
    /// lifted.
    fn touch(moves: egui::Vec2, duration: f64) -> bool {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.input_options.max_click_duration = LONG_PRESS);
        let m = Message {
            conv: ConvId::new(lazarus_core::model::Network::Instagram, "c"),
            id: "m".into(),
            author: String::new(),
            mine: false,
            text: "Hi".into(),
            date: 0,
            state: State::Sent,
            media: None,
        };
        let (departure, id) = (pos2(100.0, 100.0), egui::TouchId(1));
        let finger = |phase, pos| Event::Touch { device_id: egui::TouchDeviceId(1), id, phase, pos, force: None };
        let press = Event::PointerButton { pos: departure, button: PointerButton::Primary, pressed: true, modifiers: Default::default() };
        let passes = |time: f64, events: Vec<Event>| {
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 800.0)));
            let _ = ctx.run_ui(egui::RawInput { screen_rect, time: Some(time), events, ..Default::default() }, |ui| {
                open_menu(ui, &m, egui::Rect::from_min_size(pos2(50.0, 50.0), vec2(200.0, 100.0)), true);
            });
        };
        passes(0.0, vec![]);
        passes(0.1, vec![finger(TouchPhase::Start, departure), Event::PointerMoved(departure), press]);
        let pos = departure + moves;
        passes(0.2, vec![finger(TouchPhase::Move, pos), Event::PointerMoved(pos)]);
        passes(0.1 + duration, vec![]);
        close_menu(&ctx)
    }

    #[test]
    fn long_press_opens_the_menu() {
        assert!(touch(vec2(0.0, 0.0), 0.53), "motionless finger");
        assert!(touch(vec2(5.0, 7.0), 0.9), "shaking finger");
        assert!(!touch(vec2(0.0, 0.0), 0.3), "simple tap");
        assert!(!touch(vec2(0.0, 40.0), 0.9), "scrolling");
    }
}
