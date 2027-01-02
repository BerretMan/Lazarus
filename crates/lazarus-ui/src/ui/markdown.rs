//! Display of a Markdown document shipped with Lazarus (the guide of extensions): titles, lists, tables, coloured code.
use super::theme;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::text_selection::LabelSelectionState;
use eframe::egui::{self, Color32, Margin, RichText, Stroke, pos2, vec2};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::iter::Peekable;
use std::ops::Range;

#[derive(Clone, Default, PartialEq, Debug)]
struct Chunk {
    text: String,
    bold_text: bool,
    italic_text: bool,
    code: bool,
    link: Option<String>,
}

type Text = Vec<Chunk>;

#[derive(PartialEq, Debug)]
enum Block {
    Title(u8, Text),
    Paragraph(Text),
    Code { language: String, text: String },
    List { beginning: Option<u64>, elements: Vec<Vec<Block>> },
    Citation(Vec<Block>),
    Board(Vec<Vec<Text>>),
    Trait,
}

pub struct Document {
    blocks: Vec<Block>,
    /// Starting address of relative links.
    base: String,
    /// Title tapped in the table of contents, to show.
    target_one: Option<usize>,
    /// Copied code block, and when.
    copy: Option<(egui::Id, f64)>,
}

fn blocks<'a>(it: &mut Peekable<impl Iterator<Item = Event<'a>>>) -> Vec<Block> {
    let mut l = vec![];
    while let Some(e) = it.peek() {
        match e {
            Event::End(_) => {
                it.next();
                break;
            }
            Event::Rule => {
                it.next();
                l.push(Block::Trait);
            }
            Event::Start(t) if !on_line(t) => {
                let t = t.clone();
                it.next();
                match t {
                    Tag::Paragraph => {
                        l.push(Block::Paragraph(line(it)));
                        it.next();
                    }
                    Tag::Heading { level, .. } => {
                        l.push(Block::Title(level as u8, line(it)));
                        it.next();
                    }
                    Tag::CodeBlock(k) => {
                        let language = if let CodeBlockKind::Fenced(f) = k { f.to_string() } else { String::new() };
                        let mut text = String::new();
                        while let Some(Event::Text(t)) = it.next() {
                            text.push_str(&t);
                        }
                        l.push(Block::Code { language, text: text.trim_end().into() });
                    }
                    Tag::List(beginning) => {
                        let mut elements = vec![];
                        while let Some(Event::Start(Tag::Item)) = it.next() {
                            elements.push(blocks(it));
                        }
                        l.push(Block::List { beginning, elements });
                    }
                    Tag::BlockQuote(_) => l.push(Block::Citation(blocks(it))),
                    Tag::Table(_) => {
                        let (mut ranks, mut rank) = (vec![], vec![]);
                        loop {
                            match it.next() {
                                None | Some(Event::End(TagEnd::Table)) => break,
                                Some(Event::Start(Tag::TableCell)) => rank.push(line(it)),
                                Some(Event::End(TagEnd::TableRow | TagEnd::TableHead)) => ranks.push(std::mem::take(&mut rank)),
                                _ => {}
                            }
                        }
                        l.push(Block::Board(ranks));
                    }
                    // Nothing else in our documents: we keep what it contains.
                    _ => l.extend(blocks(it)),
                }
            }
            // Text of a tight list: it has no paragraph of its own.
            _ => {
                let t = line(it);
                if t.is_empty() {
                    it.next();
                } else {
                    l.push(Block::Paragraph(t));
                }
            }
        }
    }
    l
}

fn on_line(t: &Tag) -> bool {
    matches!(t, Tag::Strong | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. })
}

/// Text up to the first event that isn't one; the latter is left to read.
fn line<'a>(it: &mut Peekable<impl Iterator<Item = Event<'a>>>) -> Text {
    let (mut l, mut style) = (vec![], vec![Chunk::default()]);
    loop {
        let here = style.last().cloned().unwrap_or_default();
        match it.peek() {
            Some(Event::Text(t)) => l.push(Chunk { text: t.to_string(), ..here }),
            Some(Event::Code(t)) => l.push(Chunk { text: t.to_string(), code: true, ..here }),
            Some(Event::SoftBreak) => l.push(Chunk { text: " ".into(), ..here }),
            Some(Event::HardBreak) => l.push(Chunk { text: "\n".into(), ..here }),
            Some(Event::Start(Tag::Strong)) => style.push(Chunk { bold_text: true, ..here }),
            Some(Event::Start(Tag::Emphasis)) => style.push(Chunk { italic_text: true, ..here }),
            Some(Event::Start(Tag::Strikethrough)) => style.push(here),
            Some(Event::Start(Tag::Link { dest_url, .. })) => style.push(Chunk { link: Some(dest_url.to_string()), ..here }),
            Some(Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link)) => {
                style.pop();
            }
            _ => return l,
        }
        it.next();
    }
}

fn raw_data(t: &Text) -> String {
    t.iter().map(|m| m.text.as_str()).collect()
}

impl Document {
    pub fn read(t: &str, base: &str) -> Self {
        let blocks = blocks(&mut Parser::new_ext(t, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH).peekable());
        Self { blocks, base: base.into(), target_one: None, copy: None }
    }

    pub fn display(&mut self, ui: &mut egui::Ui) {
        // The first title opens the document; the sections form the table of contents.
        let sections: Vec<(usize, String)> = self
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| if let Block::Title(2, t) = b { Some((i, raw_data(t))) } else { None })
            .collect();
        let l = std::mem::take(&mut self.blocks);
        let mut shows = false;
        for (i, b) in l.iter().enumerate() {
            if let (Block::Title(2, _), false, true) = (b, shows, sections.len() > 2) {
                shows = true;
                self.contents_table(ui, &sections);
            }
            let y = ui.cursor().top();
            self.block(ui, b, i);
            if self.target_one == Some(i) {
                self.target_one = None;
                let r = egui::Rect::from_min_size(pos2(ui.min_rect().left(), y), vec2(1.0, 1.0));
                ui.scroll_to_rect(r, Some(egui::Align::TOP));
            }
        }
        self.blocks = l;
    }

    fn contents_table(&mut self, ui: &mut egui::Ui, l: &[(usize, String)]) {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (i, t) in l {
                if theme::token(ui, t, false) {
                    self.target_one = Some(*i);
                    ui.ctx().request_repaint();
                }
            }
        });
        ui.add_space(6.0);
    }

    fn block(&mut self, ui: &mut egui::Ui, b: &Block, n: usize) {
        match b {
            Block::Title(k, t) => {
                let (before, size) = match k {
                    1 => (0.0, 26.0),
                    2 => (20.0, 20.0),
                    _ => (12.0, 16.5),
                };
                ui.add_space(before);
                self.text(ui, t, size, theme::TEXT(), true);
                if *k == 2 {
                    let r = ui.allocate_exact_size(vec2(36.0, 3.0), egui::Sense::hover()).0;
                    ui.painter().rect_filled(r, 2.0, theme::ACCENT());
                }
                ui.add_space(4.0);
            }
            Block::Paragraph(t) => {
                self.text(ui, t, 15.0, theme::TEXT(), false);
                ui.add_space(6.0);
            }
            Block::Code { language, text } => self.code(ui, language, text, n),
            Block::List { beginning, elements } => {
                for (i, e) in elements.iter().enumerate() {
                    ui.horizontal_top(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), egui::Sense::hover());
                        match beginning {
                            Some(d) => {
                                let t = (d + i as u64).to_string();
                                ui.painter().circle_filled(r.center(), 11.0, theme::accent_wash());
                                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, t, theme::bold(12.0), theme::ACCENT());
                            }
                            None => {
                                ui.painter().circle_filled(r.center(), 3.0, theme::ACCENT());
                            }
                        }
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width());
                            e.iter().enumerate().for_each(|(j, b)| self.block(ui, b, n * 1000 + i * 30 + j + 1));
                        });
                    });
                }
                ui.add_space(4.0);
            }
            Block::Citation(l) => {
                let r = egui::Frame::new().fill(theme::accent_wash()).corner_radius(theme::RADIUS).inner_margin(Margin::symmetric(16, 10));
                r.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    l.iter().enumerate().for_each(|(j, b)| self.block(ui, b, n * 1000 + j + 1));
                });
                ui.add_space(8.0);
            }
            Block::Board(l) => self.board(ui, l, n),
            Block::Trait => {
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);
            }
        }
    }

    fn text(&self, ui: &mut egui::Ui, t: &Text, size: f32, color_of: Color32, title: bool) {
        let (mut j, mut links, mut rank) = (LayoutJob::default(), Vec::<(Range<usize>, &str)>::new(), 0);
        j.wrap.max_width = ui.available_width();
        for m in t {
            let font = if m.code {
                theme::mono(size * 0.9)
            } else if m.bold_text || title {
                theme::bold(size)
            } else {
                theme::regular(size)
            };
            let mut f =
                TextFormat { font_id: font, color: color_of, line_height: Some(size * 1.5), italics: m.italic_text, ..Default::default() };
            if m.code {
                f.background = theme::PRESS();
                f.expand_bg = 2.0;
            }
            let end = rank + m.text.chars().count();
            if let Some(u) = &m.link {
                f.color = theme::ACCENT();
                f.underline = Stroke::new(1.0, theme::ACCENT());
                links.push((rank..end, u));
            }
            rank = end;
            j.append(&m.text, 0.0, f);
        }
        let (pos, galley, rep) = egui::Label::new(j).selectable(true).layout_in_ui(ui);
        let below = rep.hover_pos().and_then(|p| {
            // The nearest rank, even far from the text: we require being in one of its lines.
            let inside = galley.rows.iter().any(|r| r.rect().contains(p - pos.to_vec2()));
            let i = galley.cursor_from_pos(p - pos).index.0;
            links.iter().find(|l| inside && l.0.contains(&i)).map(|l| l.1)
        });
        if let Some(u) = below {
            ui.set_cursor_icon(egui::CursorIcon::PointingHand);
            if ui.input(|i| i.pointer.primary_clicked()) {
                let u = if u.contains("://") { u.to_string() } else { format!("{}{u}", self.base) };
                ui.ctx().open_url(egui::OpenUrl::new_tab(u));
            }
        }
        LabelSelectionState::label_text_selection(ui, &rep, pos, galley, color_of, Stroke::NONE);
    }

    fn code(&mut self, ui: &mut egui::Ui, language: &str, t: &str, n: usize) {
        let id = ui.id().with(("code", n));
        egui::Frame::new().fill(theme::CARBON()).stroke(Stroke::new(1.0, theme::LINE_FAINT())).corner_radius(theme::RADIUS).show(
            ui,
            |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::Frame::new().inner_margin(Margin { left: 14, right: 6, top: 4, bottom: 0 }).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let name = match language {
                            "rust" => "Rust",
                            "toml" => "TOML",
                            "sh" | "bash" => "Terminal",
                            x => x,
                        };
                        ui.label(RichText::new(name).font(theme::bold(12.0)).color(theme::MUTED()));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let now_ms = ui.input(|i| i.time);
                            let done = self.copy.is_some_and(|c| c.0 == id && now_ms - c.1 < 2.0);
                            let t2 = RichText::new(if done { "Copied" } else { "Copy" }).font(theme::bold(12.0));
                            if ui.add(egui::Button::new(t2.color(theme::ACCENT())).frame_when_inactive(false)).clicked() {
                                ui.ctx().copy_text(t.to_owned());
                                self.copy = Some((id, now_ms));
                                ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
                            }
                        });
                    });
                });
                egui::ScrollArea::horizontal().id_salt(id).show(ui, |ui| {
                    egui::Frame::new().inner_margin(Margin { left: 14, right: 14, top: 4, bottom: 12 }).show(ui, |ui| {
                        ui.add(egui::Label::new(colour_in(language, t)).selectable(true).extend());
                    });
                });
            },
        );
        ui.add_space(10.0);
    }

    fn board(&self, ui: &mut egui::Ui, l: &[Vec<Text>], n: usize) {
        let columns = l.iter().map(Vec::len).max().unwrap_or(1).max(1);
        egui::Frame::new().fill(theme::CARD()).corner_radius(theme::RADIUS).inner_margin(Margin::symmetric(14, 8)).show(ui, |ui| {
            let wide = (ui.available_width() - 16.0 * (columns - 1) as f32) / columns as f32;
            egui::Grid::new(ui.id().with(("table", n))).spacing(vec2(16.0, 6.0)).min_col_width(wide).max_col_width(wide).show(ui, |ui| {
                for (i, rank) in l.iter().enumerate() {
                    for c in rank {
                        ui.vertical(|ui| {
                            ui.set_width(wide);
                            self.text(ui, c, 14.0, if i == 0 { theme::MUTED() } else { theme::TEXT() }, i == 0);
                        });
                    }
                    ui.end_row();
                }
            });
        });
        ui.add_space(10.0);
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Syntax {
    Normal,
    Word,
    Chain,
    Comment,
    Count,
}

const WORDS: [&str; 26] = [
    "use", "struct", "impl", "for", "const", "fn", "let", "mut", "pub", "self", "Self", "match", "if", "else", "return", "mod", "enum",
    "trait", "as", "in", "while", "loop", "move", "true", "false", "ref",
];

/// Cuts code into pieces: just what the examples of a guide need.
fn chunks<'a>(language: &str, t: &'a str) -> Vec<(&'a str, Syntax)> {
    let (rust, mut l, mut remainder, mut beginning) = (language == "rust", vec![], t, true);
    while let Some(c) = remainder.chars().next() {
        let up_to = |f: &dyn Fn(char) -> bool| remainder.find(|c| !f(c)).unwrap_or(remainder.len());
        let end_of_line = || remainder.find('\n').unwrap_or(remainder.len());
        let (n, g) = if (rust && remainder.starts_with("//")) || (!rust && c == '#') {
            (end_of_line(), Syntax::Comment)
        } else if c == '"' {
            let mut escaped = false;
            let end = remainder.char_indices().skip(1).find(|(_, c)| {
                let f = *c == '"' && !escaped;
                escaped = *c == '\\' && !escaped;
                f
            });
            (end.map_or(remainder.len(), |x| x.0 + 1), Syntax::Chain)
        } else if c.is_alphabetic() || c == '_' {
            let n = up_to(&|c| c.is_alphanumeric() || c == '_' || (!rust && c == '-'));
            let word = if rust { WORDS.contains(&&remainder[..n]) } else { language == "sh" && beginning };
            (n, if word { Syntax::Word } else { Syntax::Normal })
        } else if c.is_ascii_digit() {
            (up_to(&|c| c.is_ascii_digit() || c == '.' || c == '_'), Syntax::Count)
        } else if language == "toml" && beginning && c == '[' {
            (end_of_line(), Syntax::Word)
        } else {
            (c.len_utf8(), Syntax::Normal)
        };
        beginning = c == '\n' || (beginning && c == ' ');
        l.push((&remainder[..n], g));
        remainder = &remainder[n..];
    }
    l
}

fn colour_in(language: &str, t: &str) -> LayoutJob {
    let mut j = LayoutJob::default();
    for (m, g) in chunks(language, t) {
        let color = match g {
            Syntax::Normal => theme::TEXT(),
            Syntax::Word => theme::ACCENT(),
            Syntax::Chain => theme::OK(),
            Syntax::Comment => theme::DIM(),
            Syntax::Count => theme::WARN(),
        };
        j.append(m, 0.0, TextFormat { font_id: theme::mono(13.0), color, line_height: Some(20.0), ..Default::default() });
    }
    j
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_read() {
        let d = Document::read(
            "# T\n\nUn **mot** et [ici](x/) `c`\n\n- a\n- b\n  1. c\n\n> note\n\n```rust\nfn f() {}\n```\n\n|A|B|\n|-|-|\n|1|2|\n\n---\n",
            "",
        );
        let m = |t: &str| Chunk { text: t.into(), ..Default::default() };
        assert_eq!(d.blocks[0], Block::Title(1, vec![m("T")]));
        let Block::Paragraph(p) = &d.blocks[1] else { panic!() };
        assert!(p[1].bold_text && p[3].link.as_deref() == Some("x/") && p[5].code && raw_data(p) == "Un mot et ici c");
        let Block::List { beginning: None, elements } = &d.blocks[2] else { panic!("{:?}", d.blocks[2]) };
        assert!(elements.len() == 2 && matches!(elements[1][1], Block::List { beginning: Some(1), .. }), "{elements:?}");
        assert_eq!(d.blocks[3], Block::Citation(vec![Block::Paragraph(vec![m("note")])]));
        assert_eq!(d.blocks[4], Block::Code { language: "rust".into(), text: "fn f() {}".into() });
        assert_eq!(d.blocks[5], Block::Board(vec![vec![vec![m("A")], vec![m("B")]], vec![vec![m("1")], vec![m("2")]]]));
        assert_eq!((&d.blocks[6], d.blocks.len()), (&Block::Trait, 7));
    }

    #[test]
    fn code_in_colour() {
        for (language, t) in
            [("rust", "let é = \"a\\\"b\"; // fin\nx1 2"), ("toml", "[lib]\na = \"b\" # c"), ("sh", "cargo build"), ("", "\"ouvert")]
        {
            assert_eq!(chunks(language, t).iter().map(|m| m.0).collect::<String>(), t, "nothing gets lost");
        }
        let l = chunks("rust", "let s = \"a\\\"b\"; // fin");
        assert!(
            l.contains(&("let", Syntax::Word)) && l.contains(&("\"a\\\"b\"", Syntax::Chain)) && l.contains(&("// fin", Syntax::Comment))
        );
        assert_eq!(chunks("sh", "cargo build")[0], ("cargo", Syntax::Word));
    }
}
