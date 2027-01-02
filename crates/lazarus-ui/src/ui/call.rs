//! Call bar, at the top of the window: the conversation stays usable below it.
use super::theme::{self, Role};
use super::{icon, truncated};
use eframe::egui::{self, RichText, vec2};
use lazarus_call::{Stage, View};

/// Setting: “oui” if my voice is distorted in calls.
pub const DISTORT: &str = "voix_deformee";

pub enum Action {
    Reply,
    /// Or decline, or give up.
    HangUp,
    Silent(bool),
    Distort(bool),
    /// Open this contact's conversation.
    Show(String),
}

fn state(v: &View) -> (String, egui::Color32) {
    let calm = theme::MUTED();
    match v.stage {
        Stage::Calling => ("Calling…".into(), calm),
        Stage::Rings => ("Is calling you, end-to-end encrypted".into(), calm),
        Stage::Linked => ("Connecting…".into(), calm),
        Stage::Speaks { unstable: true, .. } => ("Unstable connection…".into(), theme::WARN()),
        Stage::Speaks { no_mic: true, .. } => ("No microphone: they can't hear you".into(), theme::WARN()),
        Stage::Speaks { .. } => {
            let s = v.duration.as_secs();
            let t = if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) };
            (format!("{t}, end-to-end encrypted"), theme::SEAL_COLOR())
        }
    }
}

/// Switch and its name, on one line: both can be clicked.
fn option(ui: &mut egui::Ui, mut yes: bool, name: &str) -> Option<bool> {
    let before = yes;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        theme::toggle_switch(ui, &mut yes, theme::ACCENT());
        let t = egui::Label::new(RichText::new(name).font(theme::bold(13.0))).selectable(false).sense(egui::Sense::click());
        if ui.add(t).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            yes = !yes;
        }
    });
    (yes != before).then_some(yes)
}

pub fn bar(ui: &mut egui::Ui, v: &View, name: &str, distort: bool, mobile: bool) -> Option<Action> {
    let mut a = None;
    let rings = v.stage == Stage::Rings;
    let options = |ui: &mut egui::Ui, a: &mut Option<Action>| {
        if let Some(x) = option(ui, distort, "Distort my voice") {
            *a = Some(Action::Distort(x));
        }
        // Not yet during the connection: the switch would be under the finger that has just answered.
        if !matches!(v.stage, Stage::Rings | Stage::Linked) {
            ui.add_space(12.0);
            if let Some(x) = option(ui, v.silent, "Microphone off") {
                *a = Some(Action::Silent(x));
            }
        }
    };
    ui.horizontal(|ui| {
        ui.set_min_height(icon::BUTTON);
        let (t, color_of) = state(v);
        // Reserved for the buttons on the right, and for the switches if they fit on the same line.
        let right = if rings { 220.0 } else { 60.0 } + if mobile { 0.0 } else { 340.0 };
        let wide = (ui.available_width() - right).max(80.0);
        let r = ui
            .allocate_ui_with_layout(vec2(wide, icon::BUTTON), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_width(wide);
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.spacing_mut().interact_size.y = 0.0;
                ui.add_space(3.0);
                truncated(ui.painter(), name, theme::bold(16.0), theme::TEXT(), wide).display(ui, false);
                truncated(ui.painter(), &t, theme::regular(13.0), color_of, wide).display(ui, false);
            })
            .response;
        let r = r.interact(egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{name}, {t}. Open the conversation")));
        if r.clicked() {
            a = Some(Action::Show(v.conv.clone()));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if rings {
                // In the place of “Hang up”: a double click on “Answer” doesn't cut the call.
                if theme::button(ui, "Decline", Role::Destructive, theme::NOW(), true) {
                    a = Some(Action::HangUp);
                }
                if theme::button(ui, "Answer", Role::Primary, theme::OK(), true) {
                    a = Some(Action::Reply);
                }
            } else if icon::combine(ui, "Hang up", true, true).clicked() {
                a = Some(Action::HangUp);
            }
            if !mobile {
                ui.add_space(14.0);
                ui.allocate_ui_with_layout(vec2(320.0, icon::BUTTON), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    options(ui, &mut a);
                });
            }
        });
    });
    if mobile {
        ui.add_space(6.0);
        ui.horizontal(|ui| options(ui, &mut a));
    }
    a
}
