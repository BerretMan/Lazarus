//! Scripts the interface font doesn't have. The decorated letters of handles (“𝐌𝐚𝐫𝐢𝐧”), symbols and alphabets close to
//! Latin are in the app; heavy scripts (Chinese, Thai…) come from the system, on request.
use eframe::egui::{Context, FontData, FontDefinitions, FontFamily};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};

const FALLBACK: [(&str, &[u8]); 5] = [
    ("fallback-letters", include_bytes!("../../assets/fonts/fallback-letters.ttf")),
    ("fallback-maths", include_bytes!("../../assets/fonts/fallback-maths.ttf")),
    ("fallback-signs", include_bytes!("../../assets/fonts/fallback-signs.ttf")),
    ("fallback-signs2", include_bytes!("../../assets/fonts/fallback-signs2.ttf")),
    ("fallback-cherokee", include_bytes!("../../assets/fonts/fallback-cherokee.ttf")),
];

/// A script: its characters, and the beginning of the name of the fonts that have it (Linux, Android), the best first.
struct Writing {
    ranges: &'static [(u32, u32)],
    fonts: &'static [&'static str],
}

const fn e(ranges: &'static [(u32, u32)], fonts: &'static [&'static str]) -> Writing {
    Writing { ranges, fonts }
}

static SCRIPTS: [Writing; 17] = [
    // Chinese, Japanese, Korean, and “full width” Latin letters.
    e(
        &[
            (0x1100, 0x11FF),
            (0x2E80, 0xA4CF),
            (0xAC00, 0xD7FF),
            (0xF900, 0xFAFF),
            (0xFE30, 0xFE4F),
            (0xFF00, 0xFFEF),
            (0x1F200, 0x1F2FF),
            (0x20000, 0x323AF),
        ],
        &["NotoSansCJK", "NotoSansSC", "NotoSansJP", "SourceHanSans", "DroidSansFallback", "wqy-"],
    ),
    e(&[(0x0900, 0x097F), (0xA8E0, 0xA8FF)], &["NotoSansDevanagari", "NotoSerifDevanagari", "Lohit-Devanagari"]),
    e(&[(0x0980, 0x09FF)], &["NotoSansBengali", "NotoSerifBengali", "Lohit-Bengali"]),
    e(&[(0x0A00, 0x0A7F)], &["NotoSansGurmukhi", "NotoSerifGurmukhi", "Lohit-Gurmukhi"]),
    e(&[(0x0A80, 0x0AFF)], &["NotoSansGujarati", "NotoSerifGujarati", "Lohit-Gujarati"]),
    e(&[(0x0B00, 0x0B7F)], &["NotoSansOriya", "NotoSerifOriya", "Lohit-Odia"]),
    e(&[(0x0B80, 0x0BFF)], &["NotoSansTamil", "NotoSerifTamil", "Lohit-Tamil"]),
    e(&[(0x0C00, 0x0C7F)], &["NotoSansTelugu", "NotoSerifTelugu", "Lohit-Telugu"]),
    e(&[(0x0C80, 0x0CFF)], &["NotoSansKannada", "NotoSerifKannada", "Lohit-Kannada"]),
    e(&[(0x0D00, 0x0D7F)], &["NotoSansMalayalam", "NotoSerifMalayalam", "Lohit-Malayalam"]),
    e(&[(0x0D80, 0x0DFF)], &["NotoSansSinhala", "NotoSerifSinhala"]),
    e(&[(0x0E00, 0x0E7F)], &["NotoSansThai", "NotoLoopedThai", "NotoSerifThai"]),
    e(&[(0x0E80, 0x0EFF)], &["NotoSansLao", "NotoLoopedLao", "NotoSerifLao"]),
    e(&[(0x0F00, 0x0FFF)], &["NotoSansTibetan", "NotoSerifTibetan"]),
    e(&[(0x1000, 0x109F)], &["NotoSansMyanmar", "NotoSerifMyanmar"]),
    e(&[(0x1200, 0x139F)], &["NotoSansEthiopic", "NotoSerifEthiopic"]),
    e(&[(0x1780, 0x17FF)], &["NotoSansKhmer", "NotoSerifKhmer"]),
];

/// One bit per script seen in a text, then per script already looked for.
static VIEWS: AtomicU32 = AtomicU32::new(0);
static SEARCHED: AtomicU32 = AtomicU32::new(0);

/// To be called on any text that comes from the network, before showing it.
pub fn see(t: &str) {
    if t.is_ascii() {
        return;
    }
    for c in t.chars().map(u32::from).filter(|c| *c >= 0x0900) {
        if let Some(i) = SCRIPTS.iter().position(|e| e.ranges.iter().any(|(a, b)| (*a..=*b).contains(&c))) {
            VIEWS.fetch_or(1 << i, Ordering::Relaxed);
        }
    }
}

fn folders() -> Vec<PathBuf> {
    let mut l = vec!["/system/fonts".into(), "/usr/share/fonts".into(), "/usr/local/share/fonts".into()];
    l.extend(std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share/fonts")));
    l
}

fn walk_through(d: &Path, remainder: u8, l: &mut Vec<PathBuf>) {
    for x in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = x.path();
        if p.is_dir() {
            if remainder > 0 {
                walk_through(&p, remainder - 1, l);
            }
        } else if p.extension().is_some_and(|e| ["ttf", "otf", "ttc"].iter().any(|x| e.eq_ignore_ascii_case(x))) {
            l.push(p);
        }
    }
}

static FILES: LazyLock<Vec<PathBuf>> = LazyLock::new(|| {
    let mut l = vec![];
    folders().iter().for_each(|d| walk_through(d, 4, &mut l));
    l.sort();
    l
});

/// The regular file rather than bold or condensed; failing that, the first one found.
fn pick(files: &[PathBuf], fonts: &[&str]) -> Option<PathBuf> {
    let name = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    fonts.iter().find_map(|x| {
        let l: Vec<_> = files.iter().filter(|p| name(p).starts_with(x)).collect();
        let normal = l.iter().find(|p| ["-Regular.", "-VF.", "[w", "Full."].iter().any(|m| name(p).contains(m)));
        normal.or(l.first()).map(|p| p.to_path_buf())
    })
}

fn add(f: &mut FontDefinitions, name: &str, d: FontData) {
    f.font_data.insert(name.into(), Arc::new(d));
    for family in [FontFamily::Proportional, FontFamily::Monospace, FontFamily::Name("bold".into()), FontFamily::Name("monobold".into())] {
        f.families.entry(family).or_default().push(name.into());
    }
}

/// Family of letters topped with a combining mark. egui draws them with the letter's font, without a fallback.
pub const MARKS: &str = "marques";

/// Length of the first letter followed by combining marks that the text font can't compose, and its place. “é” in two
/// characters isn't one: it exists ready-made.
pub fn marquee(t: &str) -> Option<std::ops::Range<usize>> {
    let mark = |c: char| matches!(c, '\u{300}'..='\u{36F}' | '\u{20D0}'..='\u{20F0}');
    let mut l = t.char_indices().peekable();
    while let Some((i, c)) = l.next() {
        let Some((_, m)) = l.next_if(|x| mark(x.1)) else { continue };
        let mut end = i + c.len_utf8() + m.len_utf8();
        let mut alone_one = true;
        while let Some((_, m)) = l.next_if(|x| mark(x.1)) {
            end += m.len_utf8();
            alone_one = false;
        }
        // Beyond common European letters, the text font doesn't have the ready-made letter either.
        let ready_made = alone_one && unicode_normalization::char::compose(c, m).is_some_and(|c| c <= '\u{17F}');
        if !ready_made && matches!(c, 'a'..='z' | 'A'..='Z' | '0'..='9' | 'Α'..='ω' | 'ı') {
            return Some(i..end);
        }
    }
    None
}

/// At the end of each family: these fonts only serve if the others don't have the character.
pub fn completer(f: &mut FontDefinitions) {
    f.font_data.insert(MARKS.into(), Arc::new(FontData::from_static(include_bytes!("../../assets/fonts/fallback-marks.ttf"))));
    f.families.insert(FontFamily::Name(MARKS.into()), vec![MARKS.into(), "sg-regular".into()]);
    for (name, bytes) in FALLBACK {
        add(f, name, FontData::from_static(bytes));
    }
    for (i, x) in SCRIPTS.iter().enumerate().filter(|(i, _)| SEARCHED.load(Ordering::Relaxed) & (1 << i) != 0) {
        match pick(&FILES, x.fonts).map(std::fs::read) {
            Some(Ok(o)) => add(f, &format!("systeme-{i}"), FontData::from_owned(o)),
            _ => log::info!("no system font for script {i}"),
        }
    }
}

/// Once per image: loads what the displayed texts led us to discover.
pub fn follow_up(ctx: &Context) {
    let views = VIEWS.load(Ordering::Relaxed);
    if SEARCHED.swap(views, Ordering::Relaxed) != views {
        super::theme::install_fonts(ctx);
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, FontId};

    #[test]
    fn decorated_handles_without_boxes() {
        let ctx = Context::default();
        super::super::theme::install_fonts(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        for t in ["𝐌𝐚𝐫𝐢𝐧", "𝓜𝓲𝓷𝓪", "𝕯𝖊𝖛", "ᴊᴜʟᴇs", "🅻🅸", "ⓩ ⒜", "𝟙𝟚𝟯", "Юлия", "Ελένη", "שרה", "سارة", "ꮮꭺꮓ", "★ ꒰", "ℒℯ", "ǝʇ"]
        {
            for family in [FontFamily::Proportional, FontFamily::Name("bold".into())] {
                let id = FontId::new(15.0, family);
                for c in t.chars().filter(|c| *c != '꒰') {
                    assert!(ctx.fonts_mut(|f| f.has_glyph(&id, c)), "{c} U+{:04X}", u32::from(c));
                }
            }
        }
    }

    #[test]
    fn latex_symbols_without_boxes() {
        let ctx = Context::default();
        super::super::theme::install_fonts(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        let id = FontId::new(15.0, FontFamily::Proportional);
        // Drawn by the font that also carries the replacement box: egui wrongly says they are missing.
        let fake = "♣♠↪";
        // Combining marks have their own family.
        let marks = FontId::new(15.0, FontFamily::Name(MARKS.into()));
        let absentees: String = extension_latex::signs()
            .chars()
            .filter(|c| !fake.contains(*c))
            .filter(|c| {
                let id = if matches!(c, '\u{300}'..='\u{36F}' | '\u{20D0}'..='\u{20F0}') { &marks } else { &id };
                !ctx.fonts_mut(|f| f.has_glyph(id, *c))
            })
            .collect();
        assert_eq!(absentees, "");
    }

    #[test]
    fn accented_letters() {
        for (t, r) in [
            ("soit u\u{20D7}.", Some(5..9)),
            ("x\u{302}y", Some(0..3)),
            ("e\u{301}t", None),
            ("x\u{307}", Some(0..3)),
            ("美\u{302}", None),
            ("abc", None),
            ("\u{302}", None),
        ] {
            assert_eq!(marquee(t), r, "{t}");
        }
    }

    #[test]
    fn system_font_chosen() {
        let l: Vec<PathBuf> =
            ["/f/NotoSansCJK-Bold.ttc", "/f/NotoSansCJK-Regular.ttc", "/f/NotoSerifThai-Bold.ttf", "/f/NotoSansThaiLooped-Regular.ttf"]
                .map(Into::into)
                .into();
        assert_eq!(pick(&l, SCRIPTS[0].fonts), Some("/f/NotoSansCJK-Regular.ttc".into()));
        assert_eq!(pick(&l, &["NotoSerifThai"]), Some("/f/NotoSerifThai-Bold.ttf".into()));
        assert_eq!(pick(&l, &["NotoSansTamil"]), None);
        see("abc é 美");
        assert_eq!(VIEWS.load(Ordering::Relaxed) & 1, 1);
    }
}
