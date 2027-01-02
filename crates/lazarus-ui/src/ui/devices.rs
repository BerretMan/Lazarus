//! Settings, “Devices”: linking one's phone and PC, seeing and removing the linked devices.
use super::qr;
use super::theme::{self, Role};
use crate::keyboard;
use eframe::egui::{self, Margin, RichText};
use lazarus_core::hub::Hub;

pub enum Action {
    /// True: through my WhatsApp chat with myself.
    Search(bool),
    Cancel,
    /// Code typed, or refusal.
    Reply(Option<String>),
    /// Request pasted by hand.
    Read(String),
    Forget(String),
    /// Close the Lazarus account here in favour of the other device's.
    Adopt,
}

#[derive(Default)]
pub struct Devices {
    code: String,
    pasted_one: String,
    refused_one: bool,
    withdraw: Option<String>,
    adopt: bool,
    copy: Option<f64>,
}

const PHONE: bool = cfg!(target_os = "android");

/// The six-digit code, typed where the request goes.
fn is_a_code(t: &str) -> bool {
    let t = t.trim();
    t.chars().all(|c| c.is_ascii_digit() || c == ' ') && t.chars().filter(char::is_ascii_digit).count() == 6
}

fn grey(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(RichText::new(t).color(theme::MUTED())).wrap());
}

fn button(ui: &mut egui::Ui, t: &str, r: Role, active: bool) -> bool {
    theme::button_ex(ui, t, r, theme::ACCENT(), false, active) && active
}

impl Devices {
    /// At the top of the list: another of my devices asks to be linked.
    pub fn banner(&mut self, ui: &mut egui::Ui, hub: &Hub) -> Option<Action> {
        hub.link_request()?;
        let a = theme::card(ui, Margin::same(10), |ui| {
            ui.set_width(ui.available_width());
            self.prompt(ui, hub)
        });
        ui.add_space(4.0);
        a.inner
    }

    fn prompt(&mut self, ui: &mut egui::Ui, hub: &Hub) -> Option<Action> {
        let name = hub.link_request()?;
        ui.add(egui::Label::new(RichText::new(format!("“{name}” wants to link to this device")).font(theme::bold(14.0))).wrap());
        grey(ui, "If it is you, type the code shown on the other screen. It will have access to your conversations and linked accounts.");
        if hub.link_up_in_progress() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Linking…");
            });
            return None;
        }
        let field = egui::TextEdit::singleline(&mut self.code).hint_text("6-digit code").char_limit(7);
        let rep = ui.add(field.desired_width(180.0).margin(egui::vec2(10.0, 8.0)));
        keyboard::follow_up(&rep, &self.code, keyboard::Purpose::Number);
        let entry = rep.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let ok = self.code.chars().filter(char::is_ascii_digit).count() == 6;
        ui.horizontal(|ui| {
            if (button(ui, "Link", Role::Primary, ok) || entry) && ok {
                return Some(Action::Reply(Some(std::mem::take(&mut self.code))));
            }
            theme::button(ui, "Decline", Role::Normal, theme::ACCENT(), false).then(|| {
                self.code.clear();
                Action::Reply(None)
            })
        })
        .inner
    }

    pub fn display(&mut self, ui: &mut egui::Ui, hub: &Hub) -> Option<Action> {
        let mut action = None;
        ui.label(RichText::new("Devices").font(theme::bold(16.0)));
        ui.add_space(4.0);
        grey(
            ui,
            "Find the same conversations and the same accounts on your phone and your PC. Everything goes straight from one to the other, encrypted.",
        );
        ui.add_space(8.0);
        for a in hub.devices() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&a.name).font(theme::bold(15.0)));
                let (t, c) = if a.attendee { ("Synced", theme::OK()) } else { ("Lazarus isn't open on it", theme::MUTED()) };
                ui.label(RichText::new(t).color(c));
            });
            let l = hub.accounts_of(&a.id);
            if !l.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    grey(ui, "Accounts linked there:");
                    for r in l {
                        let (z, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
                        super::icon::draw(ui.painter(), z.center(), 20.0, r);
                        ui.label(r.name());
                    }
                });
            }
            if self.withdraw.as_ref() == Some(&a.id) {
                grey(
                    ui,
                    "It will no longer receive anything, but keeps what it already has. If it was lost or stolen, also close its sessions in WhatsApp, Telegram and Instagram.",
                );
                ui.horizontal(|ui| {
                    if button(ui, "Cancel", Role::Normal, true) {
                        self.withdraw = None;
                    }
                    if button(ui, "Remove", Role::Destructive, true) {
                        self.withdraw = None;
                        action = Some(Action::Forget(a.id.clone()));
                    }
                });
            } else if button(ui, "Remove…", Role::Normal, true) {
                self.withdraw = Some(a.id.clone());
            }
            ui.add_space(8.0);
        }
        match hub.doubled_account() {
            Some(name) => action = self.double(ui, name).or(action),
            None => self.adopt = false,
        }
        if !hub.devices().is_empty() {
            grey(
                ui,
                "An account linked on one device also works on the other. Instagram and Telegram open their own session there; WhatsApp and SMS go through the device where they are linked, when Lazarus is open on it.",
            );
            ui.add_space(8.0);
        }
        if hub.link_request().is_some() {
            return self.prompt(ui, hub).or(action);
        }
        if let Some((text, code, by_whatsapp)) = hub.my_request() {
            return self.wait(ui, &text, code, by_whatsapp).or(action);
        }
        if hub.link_up_in_progress() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Getting ready…");
            });
            return action;
        }
        if hub.identity().is_some() {
            grey(ui, "Lazarus recognises your devices by your WhatsApp number. Open it on the other one too, linked to the same number.");
            if button(ui, "Find my other devices", Role::Primary, true) {
                action = Some(Action::Search(true));
            }
        } else {
            grey(ui, "Link WhatsApp in “Accounts”: Lazarus will find your other devices by your number.");
        }
        ui.add_space(8.0);
        let title = RichText::new("Link without WhatsApp").font(theme::regular(14.0));
        let a = egui::CollapsingHeader::new(title).show(ui, |ui| self.by_hand(ui)).body_returned.flatten();
        a.or(action)
    }

    /// Each device created its own Lazarus account: offer to keep only one.
    fn double(&mut self, ui: &mut egui::Ui, name: &str) -> Option<Action> {
        let mut action = None;
        ui.label(RichText::new("You have two Lazarus accounts").font(theme::bold(15.0)).color(theme::WARN()));
        grey(
            ui,
            &format!(
                "One here, one on “{name}”. Your contacts see you twice and these conversations don't sync. Keep the one with the right conversations. To keep the one here, do this on “{name}”."
            ),
        );
        if !self.adopt {
            self.adopt = button(ui, &format!("Keep the account of “{name}”…"), Role::Normal, true);
        } else {
            grey(
                ui,
                "The Lazarus conversations on this device will be erased for good, and replaced by those of the other one. WhatsApp, Telegram and Instagram don't change.",
            );
            ui.horizontal(|ui| {
                if button(ui, "Cancel", Role::Normal, true) {
                    self.adopt = false;
                }
                if button(ui, "Erase and replace", Role::Destructive, true) {
                    self.adopt = false;
                    action = Some(Action::Adopt);
                }
            });
        }
        ui.add_space(8.0);
        action
    }

    /// My request has left: show the code to type on the other device.
    fn wait(&mut self, ui: &mut egui::Ui, text: &str, code: &str, by_whatsapp: bool) -> Option<Action> {
        let readable = format!("{} {}", &code[..code.len() / 2], &code[code.len() / 2..]);
        let stage = |ui: &mut egui::Ui, t: &str| ui.add(egui::Label::new(RichText::new(t).font(theme::bold(15.0))).wrap());
        if by_whatsapp {
            stage(ui, "Type this code on the other device");
            ui.label(RichText::new(readable).font(theme::bold(32.0)));
            grey(ui, "Lazarus has just shown your request there. Keep both open. Valid for ten minutes.");
        } else {
            if PHONE {
                stage(ui, "1. Copy the request and paste it on the other device");
                grey(ui, "Over there: Settings, “Link without WhatsApp”.");
            } else {
                stage(ui, "1. Scan this with the phone's camera, then open Lazarus");
                ui.add_space(4.0);
                qr::draw(ui, text, ui.available_width().min(380.0));
                ui.add_space(4.0);
                grey(
                    ui,
                    "If scanning doesn't open Lazarus: copy the request and paste it on the phone, in Settings, “Link without WhatsApp”.",
                );
            }
            ui.add_space(8.0);
            stage(ui, "2. Type this code on the other device, when it asks for it");
            ui.label(RichText::new(readable).font(theme::bold(32.0)));
            grey(ui, "Valid for ten minutes. Don't give the request to anyone else.");
        }
        let t = ui.input(|i| i.time);
        let copy = self.copy.is_some_and(|c| t - c < 2.0);
        ui.horizontal(|ui| {
            if button(ui, if copy { "Request copied" } else { "Copy the request" }, Role::Normal, true) {
                ui.ctx().copy_text(text.to_owned());
                self.copy = Some(t);
            }
            button(ui, "Cancel", Role::Normal, true).then_some(Action::Cancel)
        })
        .inner
    }

    fn by_hand(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        grey(
            ui,
            if PHONE {
                "The simplest way: on the PC, tap “Create a request”, then scan the QR code it shows with the phone's camera."
            } else {
                "Create a request here, then scan it with the phone."
            },
        );
        if button(ui, "Create a request", Role::Normal, true) {
            return Some(Action::Search(false));
        }
        ui.add_space(8.0);
        grey(ui, "Or paste here the request created on the other device. The six-digit code comes right after.");
        let field = egui::TextEdit::singleline(&mut self.pasted_one).hint_text("Request from the other device").desired_width(320.0);
        let rep = ui.add(field.margin(egui::vec2(10.0, 8.0)));
        keyboard::follow_up(&rep, &self.pasted_one, keyboard::Purpose::Line);
        if rep.changed() {
            self.refused_one = false;
        }
        let code_alone = is_a_code(&self.pasted_one);
        if code_alone || self.refused_one {
            let t = if !code_alone {
                "The request can't be read or has expired. Create a new one."
            } else if PHONE {
                "This code comes second. First scan the PC's QR code, or paste its request here: Lazarus will ask for the code afterwards."
            } else {
                "This code comes second. First paste the other device's request here: Lazarus will ask for the code afterwards."
            };
            ui.add(egui::Label::new(RichText::new(t).color(theme::WARN())).wrap());
        }
        let ok = !code_alone && !self.pasted_one.trim().is_empty();
        button(ui, "Continue", Role::Primary, ok).then(|| Action::Read(std::mem::take(&mut self.pasted_one)))
    }

    /// Answer to `Action::Read`.
    pub fn was_read(&mut self, ok: bool) {
        self.refused_one = !ok;
    }
}

#[cfg(test)]
mod tests {
    use super::is_a_code;

    #[test]
    fn code_or_prompt() {
        assert!(is_a_code("965 164") && is_a_code(" 965164 "));
        assert!(!is_a_code("") && !is_a_code("96516") && !is_a_code("lazarus-appareil1:965164"));
    }
}
