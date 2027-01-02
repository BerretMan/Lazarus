//! Single list of conversations, all networks together: one line per person.
use super::gallery::Gallery;
use super::{icon, pictograms, theme, truncated};
use chrono::{Local, TimeZone};
use eframe::egui::{self, Align2, Sense, Stroke, pos2, vec2};
use lazarus_core::model::{ConvId, Conversation, Network};
use lazarus_core::persons::{Person, simple};

/// Setting: sort of conversations shown.
pub const SORT: &str = "sorte";

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Sort {
    #[default]
    EveryOne,
    PrivateOnes,
    Groups,
}

impl Sort {
    const EVERY_ONE: [Self; 3] = [Self::EveryOne, Self::PrivateOnes, Self::Groups];

    /// Value of the setting.
    pub fn key(self) -> &'static str {
        ["", "privees", "groupes"][self as usize]
    }

    pub fn from_key(c: &str) -> Self {
        Self::EVERY_ONE.into_iter().find(|s| s.key() == c).unwrap_or_default()
    }

    fn guard(self, is_group: bool) -> bool {
        self == Self::EveryOne || (self == Self::Groups) == is_group
    }
}

#[derive(Default)]
pub struct Filter {
    pub sort: Sort,
    pub text: String,
    pub network: Option<Network>,
}

impl Filter {
    pub fn guard(&self, c: &Conversation) -> bool {
        let t = simple(self.text.trim());
        self.sort.guard(c.is_group)
            && self.network.is_none_or(|r| r == c.key.network)
            && (t.is_empty() || simple(&c.title).contains(&t) || simple(&c.preview).contains(&t))
    }
}

pub fn hour(ms: i64) -> String {
    Local.timestamp_millis_opt(ms).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

/// “Today”, “Yesterday” or the date: separator of the thread.
pub fn day(ms: i64) -> String {
    let Some(d) = Local.timestamp_millis_opt(ms).single() else { return String::new() };
    match (Local::now().date_naive() - d.date_naive()).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => d.format("%-d %b %Y").to_string(),
    }
}

/// Time of day, otherwise the date.
pub fn when(ms: i64) -> String {
    let Some(d) = Local.timestamp_millis_opt(ms).single().filter(|_| ms > 0) else { return String::new() };
    let today = Local::now().date_naive();
    if d.date_naive() == today { d.format("%H:%M").to_string() } else { d.format("%-d %b").to_string() }
}

/// Returns the conversation tapped.
pub fn display(
    ui: &mut egui::Ui,
    f: &mut Filter,
    networks: &[Network],
    l: &[Person],
    active: Option<&ConvId>,
    g: &mut Gallery,
) -> Option<ConvId> {
    let rep = ui.add(
        egui::TextEdit::singleline(&mut f.text)
            .id(egui::Id::new("search"))
            .hint_text("Search")
            .desired_width(f32::INFINITY)
            .background_color(theme::CARD())
            .margin(egui::Margin { left: 36, right: 12, top: 10, bottom: 10 }),
    );
    pictograms::draw(ui.painter(), pictograms::Pictogram::Search, rep.rect.left_center() + vec2(20.0, 0.0), 17.0, theme::MUTED());
    crate::keyboard::follow_up(&rep, &f.text, crate::keyboard::Purpose::Line);
    let sort = |p: &Person| if p.accounts[0].is_group { Sort::Groups } else { Sort::PrivateOnes };
    // Without a group, or with nothing else, there is no choice to offer.
    if [Sort::PrivateOnes, Sort::Groups].iter().all(|s| l.iter().any(|p| sort(p) == *s)) {
        // What the choice hides is still announced: the number of unread conversations follows the name.
        let name = |s: Sort, n: &str| {
            let k = l.iter().filter(|p| f.sort != Sort::EveryOne && f.sort != s && sort(p) == s && p.unread() > 0).count();
            if k > 0 { format!("{n} ({})", k.min(99)) } else { n.to_string() }
        };
        let names = ["All".to_string(), name(Sort::PrivateOnes, "Private"), name(Sort::Groups, "Groups")];
        let mut i = f.sort as usize;
        ui.add_space(2.0);
        theme::segments(ui, &mut i, &names.each_ref().map(String::as_str), theme::ACCENT());
        f.sort = Sort::EVERY_ONE[i];
    } else {
        f.sort = Sort::EveryOne;
    }
    if networks.len() > 1 {
        // On a new line rather than scrolling: no network stays hidden.
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            if theme::token(ui, "All", f.network.is_none()) {
                f.network = None;
            }
            for r in networks {
                if filter(ui, *r, f.network == Some(*r)) {
                    f.network = if f.network == Some(*r) { None } else { Some(*r) };
                }
            }
        });
    }
    ui.add_space(4.0);
    let seen_ones: Vec<&Person> = l.iter().filter(|p| p.accounts.iter().any(|c| f.guard(c))).collect();
    if seen_ones.is_empty() {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            let t = if l.is_empty() { "No conversations.\nOpen “Accounts” to link a messaging app." } else { "No results." };
            ui.label(egui::RichText::new(t).color(theme::MUTED()));
        });
        return None;
    }
    let mut choice = None;
    let h = 72.0;
    ui.spacing_mut().item_spacing.y = 2.0;
    egui::ScrollArea::vertical().id_salt("conversations").auto_shrink([false, false]).show_rows(ui, h, seen_ones.len(), |ui, range| {
        for p in &seen_ones[range] {
            if line(ui, p, h, active.is_some_and(|a| p.a(a)), g) {
                choice = Some(p.to_open(f.network, active).key.clone());
            }
        }
    });
    choice
}

/// Icon of a network; chosen, it comes with its name.
fn filter(ui: &mut egui::Ui, r: Network, here: bool) -> bool {
    let h = if theme::is_mobile() { 40.0 } else { 30.0 };
    let g = ui.painter().layout_no_wrap(r.name().into(), theme::bold(13.0), theme::TEXT());
    let wide = if here { h + g.size().x + 12.0 } else { h };
    let (z, rep) = ui.allocate_exact_size(vec2(wide, h), Sense::click());
    rep.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, here, r.name()));
    let p = ui.painter();
    if here || rep.hovered() {
        p.rect_filled(z, h / 2.0, if here { theme::accent_wash() } else { theme::PRESS() });
    }
    if rep.has_focus() {
        p.rect_stroke(z, h / 2.0, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    icon::draw(p, pos2(z.left() + h / 2.0, z.center().y), h - 8.0, r);
    if here {
        p.galley(pos2(z.left() + h + 1.0, z.center().y - g.size().y / 2.0), g, theme::TEXT());
    }
    rep.on_hover_text(r.name()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

fn line(ui: &mut egui::Ui, who_is: &Person, h: f32, active: bool, g: &mut Gallery) -> bool {
    let (r, rep) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    let (c, unread, several) = (who_is.recent_one(), who_is.unread(), who_is.accounts.len() > 1);
    rep.widget_info(|| {
        let nl = if unread > 0 { format!(", {unread} unread") } else { String::new() };
        let at_where: Vec<_> = who_is.accounts.iter().map(|c| c.key.network.name()).collect();
        egui::WidgetInfo::selected(
            egui::WidgetType::Button,
            true,
            active,
            format!("{} on {}{nl}, {}", who_is.name(), at_where.join(" and "), c.preview),
        )
    });
    let p = ui.painter_at(r);
    if active || rep.hovered() {
        p.rect_filled(r, theme::RADIUS, if active { theme::accent_wash() } else { theme::CARD_HOVER() });
    }
    if rep.has_focus() {
        p.rect_stroke(r, theme::RADIUS, Stroke::new(2.0, theme::ACCENT()), egui::StrokeKind::Inside);
    }
    let v = egui::Rect::from_min_size(r.min + vec2(10.0, 12.0), vec2(48.0, 48.0));
    let backdrop = if active { theme::accent_wash() } else { theme::PANEL() };
    g.person_avatar(ui, v.center(), v.width(), who_is, backdrop);
    let (x, right) = (v.right() + 12.0, r.right() - 10.0);
    let is_new = unread > 0;
    let hue = if is_new { theme::ACCENT() } else { theme::MUTED() };
    let hour = p.text(pos2(right, r.top() + 16.0), Align2::RIGHT_TOP, when(c.last), theme::regular(12.0), hue);
    // A grouped person shows all their networks after their name, and the last message's one before the preview.
    let mut networks: Vec<Network> = if several { who_is.accounts.iter().map(|c| c.key.network).collect() } else { vec![] };
    networks.dedup();
    let place = hour.left() - 8.0 - x - 18.0 * networks.len() as f32;
    let title = truncated(&p, who_is.name(), theme::bold(15.5), theme::TEXT(), place);
    title.paint(&p, pos2(x, r.top() + 14.0));
    for (i, n) in networks.iter().enumerate() {
        icon::draw(&p, pos2(x + title.galley.size().x + 14.0 + 18.0 * i as f32, r.top() + 23.5), 15.0, *n);
    }
    let mut end = right;
    if is_new {
        let g = p.layout_no_wrap(unread.min(999).to_string(), theme::bold(12.0), theme::ON_FILL());
        let b = egui::Rect::from_min_size(
            pos2(right - (g.size().x + 12.0).max(20.0), r.top() + 38.0),
            vec2((g.size().x + 12.0).max(20.0), 20.0),
        );
        p.rect_filled(b, 10.0, theme::ACCENT());
        p.galley(b.center() - g.size() / 2.0, g, theme::ON_FILL());
        end = b.left() - 8.0;
    }
    let preview = if c.preview.is_empty() { "No messages" } else { &c.preview };
    let tone = if is_new { theme::TEXT() } else { theme::MUTED() };
    let mut x = x;
    if several {
        icon::draw(&p, pos2(x + 7.0, r.top() + 48.0), 14.0, c.key.network);
        x += 19.0;
    }
    truncated(&p, preview, theme::regular(13.5), tone, end - x).paint(&p, pos2(x, r.top() + 39.0));
    rep.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts() {
        let c = |is_group| Conversation {
            key: ConvId::new(Network::Telegram, "1"),
            title: "Léa".into(),
            is_group,
            unread: 0,
            last: 0,
            preview: String::new(),
            avatar: None,
        };
        for (s, private, is_group) in [(Sort::EveryOne, true, true), (Sort::PrivateOnes, true, false), (Sort::Groups, false, true)] {
            let f = Filter { sort: s, ..Default::default() };
            assert_eq!((f.guard(&c(false)), f.guard(&c(true))), (private, is_group), "{s:?}");
            assert_eq!(Sort::from_key(s.key()), s);
        }
        assert_eq!(Sort::from_key("inconnue"), Sort::EveryOne);
        let f = Filter { sort: Sort::Groups, text: "autre".into(), ..Default::default() };
        assert!(!f.guard(&c(true)));
    }
}
