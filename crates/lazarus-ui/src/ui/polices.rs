//! Écritures que la police de l'interface n'a pas. Les lettres décorées des pseudos (« 𝐌𝐚𝐫𝐢𝐧 »), les symboles et les
//! alphabets proches du latin sont dans l'appli ; les écritures lourdes (chinois, thaï…) viennent du système, à la demande.
use eframe::egui::{Context, FontData, FontDefinitions, FontFamily};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};

const SECOURS: [(&str, &[u8]); 5] = [
    ("secours-lettres", include_bytes!("../../assets/fonts/secours-lettres.ttf")),
    ("secours-maths", include_bytes!("../../assets/fonts/secours-maths.ttf")),
    ("secours-signes", include_bytes!("../../assets/fonts/secours-signes.ttf")),
    ("secours-signes2", include_bytes!("../../assets/fonts/secours-signes2.ttf")),
    ("secours-cherokee", include_bytes!("../../assets/fonts/secours-cherokee.ttf")),
];

/// Une écriture : ses caractères, et le début du nom des polices qui l'ont (Linux, Android), la meilleure d'abord.
struct Ecriture {
    plages: &'static [(u32, u32)],
    polices: &'static [&'static str],
}

const fn e(plages: &'static [(u32, u32)], polices: &'static [&'static str]) -> Ecriture {
    Ecriture { plages, polices }
}

static ECRITURES: [Ecriture; 17] = [
    // Chinois, japonais, coréen, et les lettres latines « pleine largeur ».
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

/// Un bit par écriture vue dans un texte, puis par écriture déjà cherchée.
static VUES: AtomicU32 = AtomicU32::new(0);
static CHERCHEES: AtomicU32 = AtomicU32::new(0);

/// À appeler sur tout texte venu du réseau, avant de l'afficher.
pub fn voir(t: &str) {
    if t.is_ascii() {
        return;
    }
    for c in t.chars().map(u32::from).filter(|c| *c >= 0x0900) {
        if let Some(i) = ECRITURES.iter().position(|e| e.plages.iter().any(|(a, b)| (*a..=*b).contains(&c))) {
            VUES.fetch_or(1 << i, Ordering::Relaxed);
        }
    }
}

fn dossiers() -> Vec<PathBuf> {
    let mut l = vec!["/system/fonts".into(), "/usr/share/fonts".into(), "/usr/local/share/fonts".into()];
    l.extend(std::env::var_os("HOME").map(|h| Path::new(&h).join(".local/share/fonts")));
    l
}

fn parcourir(d: &Path, reste: u8, l: &mut Vec<PathBuf>) {
    for x in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = x.path();
        if p.is_dir() {
            if reste > 0 {
                parcourir(&p, reste - 1, l);
            }
        } else if p.extension().is_some_and(|e| ["ttf", "otf", "ttc"].iter().any(|x| e.eq_ignore_ascii_case(x))) {
            l.push(p);
        }
    }
}

static FICHIERS: LazyLock<Vec<PathBuf>> = LazyLock::new(|| {
    let mut l = vec![];
    dossiers().iter().for_each(|d| parcourir(d, 4, &mut l));
    l.sort();
    l
});

/// Le fichier normal plutôt que gras ou condensé ; à défaut, le premier venu.
fn choisir(fichiers: &[PathBuf], polices: &[&str]) -> Option<PathBuf> {
    let nom = |p: &PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    polices.iter().find_map(|x| {
        let l: Vec<_> = fichiers.iter().filter(|p| nom(p).starts_with(x)).collect();
        let normal = l.iter().find(|p| ["-Regular.", "-VF.", "[w", "Full."].iter().any(|m| nom(p).contains(m)));
        normal.or(l.first()).map(|p| p.to_path_buf())
    })
}

fn ajouter(f: &mut FontDefinitions, nom: &str, d: FontData) {
    f.font_data.insert(nom.into(), Arc::new(d));
    for famille in [FontFamily::Proportional, FontFamily::Monospace, FontFamily::Name("bold".into()), FontFamily::Name("monobold".into())] {
        f.families.entry(famille).or_default().push(nom.into());
    }
}

/// Famille des lettres coiffées d'un signe combinant. egui les dessine avec la police de la lettre, sans repli.
pub const MARQUES: &str = "marques";

/// Longueur de la première lettre suivie de signes combinants que la police du texte ne sait pas composer, et sa place.
/// « é » en deux caractères n'en est pas : il existe tout fait.
pub fn marquee(t: &str) -> Option<std::ops::Range<usize>> {
    let marque = |c: char| matches!(c, '\u{300}'..='\u{36F}' | '\u{20D0}'..='\u{20F0}');
    let mut l = t.char_indices().peekable();
    while let Some((i, c)) = l.next() {
        let Some((_, m)) = l.next_if(|x| marque(x.1)) else { continue };
        let mut fin = i + c.len_utf8() + m.len_utf8();
        let mut seule = true;
        while let Some((_, m)) = l.next_if(|x| marque(x.1)) {
            fin += m.len_utf8();
            seule = false;
        }
        // Au-delà des lettres européennes courantes, la police du texte n'a pas non plus la lettre toute faite.
        let toute_faite = seule && unicode_normalization::char::compose(c, m).is_some_and(|c| c <= '\u{17F}');
        if !toute_faite && matches!(c, 'a'..='z' | 'A'..='Z' | '0'..='9' | 'Α'..='ω' | 'ı') {
            return Some(i..fin);
        }
    }
    None
}

/// À la fin de chaque famille : ces polices ne servent que si les autres n'ont pas le caractère.
pub fn completer(f: &mut FontDefinitions) {
    f.font_data.insert(MARQUES.into(), Arc::new(FontData::from_static(include_bytes!("../../assets/fonts/secours-marques.ttf"))));
    f.families.insert(FontFamily::Name(MARQUES.into()), vec![MARQUES.into(), "sg-regular".into()]);
    for (nom, octets) in SECOURS {
        ajouter(f, nom, FontData::from_static(octets));
    }
    for (i, x) in ECRITURES.iter().enumerate().filter(|(i, _)| CHERCHEES.load(Ordering::Relaxed) & (1 << i) != 0) {
        match choisir(&FICHIERS, x.polices).map(std::fs::read) {
            Some(Ok(o)) => ajouter(f, &format!("systeme-{i}"), FontData::from_owned(o)),
            _ => log::info!("aucune police du système pour l'écriture {i}"),
        }
    }
}

/// Une fois par image : charge ce que les textes affichés ont fait découvrir.
pub fn suivre(ctx: &Context) {
    let vues = VUES.load(Ordering::Relaxed);
    if CHERCHEES.swap(vues, Ordering::Relaxed) != vues {
        super::theme::install_fonts(ctx);
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, FontId};

    #[test]
    fn pseudos_decores_sans_carres() {
        let ctx = Context::default();
        super::super::theme::install_fonts(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        for t in ["𝐌𝐚𝐫𝐢𝐧", "𝓜𝓲𝓷𝓪", "𝕯𝖊𝖛", "ᴊᴜʟᴇs", "🅻🅸", "ⓩ ⒜", "𝟙𝟚𝟯", "Юлия", "Ελένη", "שרה", "سارة", "ꮮꭺꮓ", "★ ꒰", "ℒℯ", "ǝʇ"]
        {
            for famille in [FontFamily::Proportional, FontFamily::Name("bold".into())] {
                let id = FontId::new(15.0, famille);
                for c in t.chars().filter(|c| *c != '꒰') {
                    assert!(ctx.fonts_mut(|f| f.has_glyph(&id, c)), "{c} U+{:04X}", u32::from(c));
                }
            }
        }
    }

    #[test]
    fn symboles_de_latex_sans_carres() {
        let ctx = Context::default();
        super::super::theme::install_fonts(&ctx);
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        let id = FontId::new(15.0, FontFamily::Proportional);
        // Dessinés par la police qui porte aussi le carré de remplacement : egui les dit absents à tort.
        let faux = "♣♠↪";
        // Les signes combinants ont leur propre famille.
        let marques = FontId::new(15.0, FontFamily::Name(MARQUES.into()));
        let absents: String = extension_latex::signes()
            .chars()
            .filter(|c| !faux.contains(*c))
            .filter(|c| {
                let id = if matches!(c, '\u{300}'..='\u{36F}' | '\u{20D0}'..='\u{20F0}') { &marques } else { &id };
                !ctx.fonts_mut(|f| f.has_glyph(id, *c))
            })
            .collect();
        assert_eq!(absents, "");
    }

    #[test]
    fn lettres_coiffees() {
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
    fn police_du_systeme_choisie() {
        let l: Vec<PathBuf> =
            ["/f/NotoSansCJK-Bold.ttc", "/f/NotoSansCJK-Regular.ttc", "/f/NotoSerifThai-Bold.ttf", "/f/NotoSansThaiLooped-Regular.ttf"]
                .map(Into::into)
                .into();
        assert_eq!(choisir(&l, ECRITURES[0].polices), Some("/f/NotoSansCJK-Regular.ttc".into()));
        assert_eq!(choisir(&l, &["NotoSerifThai"]), Some("/f/NotoSerifThai-Bold.ttf".into()));
        assert_eq!(choisir(&l, &["NotoSansTamil"]), None);
        voir("abc é 美");
        assert_eq!(VUES.load(Ordering::Relaxed) & 1, 1);
    }
}
