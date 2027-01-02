//! Visual identity: a sealed letter among postcards. Calm blue-grey surfaces, a blue for what can be touched, and a
//! “seal” colour kept for the conversations encrypted by Lazarus.

use super::tint;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, LayerId, Margin, Mesh, Painter, Pos2, Rect, Shape,
    Stroke, TextureHandle, TextureOptions, Vec2, pos2, vec2,
};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

// ---- Appearance: dark (“instrument” identity) or light, according to the system's setting ---- HIG `dark-mode.md`: by default, we follow the system's appearance. The user can decide otherwise in the settings; the system's “high contrast” option always applies (`color.md › Best practices`).
static LIGHT: AtomicBool = AtomicBool::new(false);
static HIGH_CONTRAST: AtomicBool = AtomicBool::new(false);
static MOBILE: AtomicBool = AtomicBool::new(false);
static MIN_TEXT: AtomicU32 = AtomicU32::new(10.0f32.to_bits());

/// Changes the appearance; returns `true` if something changed (the styles must then be applied again).
pub fn set_appearance(light: bool, high_contrast: bool) -> bool {
    let a = LIGHT.swap(light, Ordering::Relaxed) != light;
    let b = HIGH_CONTRAST.swap(high_contrast, Ordering::Relaxed) != high_contrast;
    a || b
}

pub fn is_light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

fn hc() -> bool {
    HIGH_CONTRAST.load(Ordering::Relaxed)
}

/// Minimum text size (HIG `typography.md`: 11 pt on mobile, 10 pt on desktop).
pub fn set_min_text(px: f32) {
    MIN_TEXT.store(px.to_bits(), Ordering::Relaxed);
}

/// Touch interface (phone): 44 pt targets (HIG `accessibility.md › Mobility`).
pub fn is_mobile() -> bool {
    MOBILE.load(Ordering::Relaxed)
}

fn min_text() -> f32 {
    f32::from_bits(MIN_TEXT.load(Ordering::Relaxed))
}

const fn rgb(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

fn pick(dark: u32, light: u32) -> Color32 {
    rgb(if is_light() { light } else { dark })
}

/// Colours of a theme: (dark, light). The seal, the alerts and the networks keep theirs everywhere.
pub struct Theme {
    pub name: &'static str,
    /// Written in the settings: never change it. The first twelve keep the names they were born with.
    pub key: &'static str,
    pub(super) backdrop: (u32, u32),
    pub(super) panel_fill: (u32, u32),
    pub(super) card_fill: (u32, u32),
    pub(super) hover_fill: (u32, u32),
    pub(super) border: (u32, u32),
    pub(super) faint_border: (u32, u32),
    pub(super) press: (u32, u32),
    pub(super) muted: (u32, u32),
    pub(super) pale: (u32, u32),
    pub(super) wash: (u32, u32),
    pub(super) accent: (u32, u32),
}

/// The first one is the default. The others take over its lightness (OKLCH): same contrasts, another hue. Kraft and
/// Midnight mix two of them: the paper of an envelope and blue ink, the night and the moon. None comes close to the hue
/// of the seal.
static BUILT_IN: [Theme; 12] = [
    Theme {
        name: "Postcard",
        key: "Carte postale",
        backdrop: (0x12171C, 0xF1F4F6),
        panel_fill: (0x171D23, 0xF8FAFB),
        card_fill: (0x202830, 0xFFFFFF),
        hover_fill: (0x28323C, 0xE6EBEF),
        border: (0x34404B, 0xC3CCD4),
        faint_border: (0x242D35, 0xDDE3E8),
        press: (0x313D48, 0xD8E0E6),
        muted: (0xA9B5C0, 0x4A5661),
        pale: (0x95A2AE, 0x5B6772),
        wash: (0x20364D, 0xDCEAF9),
        accent: (0x7DB7FF, 0x0B5CAD),
    },
    Theme {
        name: "Lagoon",
        key: "Lagune",
        backdrop: (0x101818, 0xF1F4F4),
        panel_fill: (0x141F1E, 0xF8FAFA),
        card_fill: (0x1C2A2A, 0xFFFFFF),
        hover_fill: (0x233534, 0xE5ECEC),
        border: (0x2F4342, 0xC0CECE),
        faint_border: (0x212F2F, 0xDBE4E4),
        press: (0x2C403F, 0xD6E1E1),
        muted: (0xA5B8B7, 0x465958),
        pale: (0x90A5A5, 0x576A69),
        wash: (0x0B3C3C, 0xD6EEED),
        accent: (0x34CBCB, 0x066B6B),
    },
    Theme {
        name: "Fir",
        key: "Sapin",
        backdrop: (0x121813, 0xF2F4F2),
        panel_fill: (0x181E19, 0xF8FAF9),
        card_fill: (0x212A22, 0xFFFFFF),
        hover_fill: (0x29342B, 0xE7ECE8),
        border: (0x354238, 0xC4CEC6),
        faint_border: (0x252F27, 0xDEE4DF),
        press: (0x323F35, 0xD9E1DB),
        muted: (0xABB7AC, 0x4B584E),
        pale: (0x97A499, 0x5C695F),
        wash: (0x213C27, 0xDDEDDF),
        accent: (0x78C98A, 0x037032),
    },
    Theme {
        name: "Copper",
        key: "Cuivre",
        backdrop: (0x1B1511, 0xF6F3F1),
        panel_fill: (0x221A16, 0xFBF9F8),
        card_fill: (0x2F251F, 0xFFFFFF),
        hover_fill: (0x3A2E26, 0xEFE9E6),
        border: (0x493B33, 0xD3C8C2),
        faint_border: (0x342923, 0xE8E1DD),
        press: (0x463830, 0xE6DDD8),
        muted: (0xBFB0A8, 0x5F5149),
        pale: (0xAC9D93, 0x71625A),
        wash: (0x492D1B, 0xF7E4D9),
        accent: (0xF09D69, 0x914400),
    },
    Theme {
        name: "Ink",
        key: "Encre",
        backdrop: (0x000000, 0xF4F4F4),
        panel_fill: (0x0B0B0B, 0xFAFAFA),
        card_fill: (0x171717, 0xFFFFFF),
        hover_fill: (0x242424, 0xEAEAEA),
        border: (0x3A3A3A, 0xCBCBCB),
        faint_border: (0x232323, 0xE2E2E2),
        press: (0x303030, 0xDEDEDE),
        muted: (0xB4B4B4, 0x525252),
        pale: (0xA0A0A0, 0x636363),
        wash: (0x333333, 0xDEDEDE),
        accent: (0xE6E6E6, 0x262626),
    },
    Theme {
        name: "Kraft",
        key: "Kraft",
        backdrop: (0x1E1507, 0xFBF2E6),
        panel_fill: (0x251A0A, 0xFFF9F1),
        card_fill: (0x33240E, 0xFFFFFF),
        hover_fill: (0x402D11, 0xF8E8D3),
        border: (0x4F3A1B, 0xE3C69F),
        faint_border: (0x382912, 0xF2DFC6),
        press: (0x4C3718, 0xF3DBBB),
        muted: (0xC5B49C, 0x5D4C34),
        pale: (0xB3A087, 0x6E5D45),
        wash: (0x1B304A, 0xDBEAFD),
        accent: (0x81B7FC, 0x0155A8),
    },
    Theme {
        name: "Midnight",
        key: "Minuit",
        backdrop: (0x0D152B, 0xF0F4FC),
        panel_fill: (0x121A35, 0xF8FAFE),
        card_fill: (0x192448, 0xFFFFFF),
        hover_fill: (0x1F2D5A, 0xE4EAF9),
        border: (0x2A3B6D, 0xBFCAE6),
        faint_border: (0x1D294E, 0xDBE2F4),
        press: (0x27386A, 0xD5DFF5),
        muted: (0xACB6D0, 0x454E67),
        pale: (0x98A3BE, 0x555F78),
        wash: (0x1A2A61, 0xDFE8FE),
        accent: (0xBFB488, 0x62572F),
    },
    Theme {
        name: "Ocean",
        key: "Océan",
        backdrop: (0x001A23, 0xEAF6FB),
        panel_fill: (0x00202C, 0xF4FBFE),
        card_fill: (0x002C3A, 0xFFFFFF),
        hover_fill: (0x013747, 0xDAEEF7),
        border: (0x01465A, 0xACD2E2),
        faint_border: (0x003141, 0xCEE7F1),
        press: (0x004256, 0xC6E5F2),
        muted: (0x9DBCC9, 0x345461),
        pale: (0x88A9B7, 0x466572),
        wash: (0x00373C, 0xC6F2F7),
        accent: (0x35C9D8, 0x01646C),
    },
    Theme {
        name: "Lavender",
        key: "Lavande",
        backdrop: (0x171421, 0xF3F2FB),
        panel_fill: (0x1C1A29, 0xFAF9FE),
        card_fill: (0x272438, 0xFFFFFF),
        hover_fill: (0x312D46, 0xEAE8F7),
        border: (0x3F3A57, 0xCBC7E1),
        faint_border: (0x2C283E, 0xE2E0F1),
        press: (0x3C3754, 0xDFDCF2),
        muted: (0xB6B3CD, 0x4F4B65),
        pale: (0xA39FBC, 0x605C76),
        wash: (0x312556, 0xE8E5FE),
        accent: (0xB6A4FE, 0x5F35B6),
    },
    Theme {
        name: "Olive",
        key: "Olive",
        backdrop: (0x15180C, 0xF3F5EC),
        panel_fill: (0x1B1E0F, 0xF9FAF5),
        card_fill: (0x252916, 0xFFFFFF),
        hover_fill: (0x2F341B, 0xE9ECDE),
        border: (0x3C4226, 0xC8CEB4),
        faint_border: (0x2A2E1A, 0xE0E5D3),
        press: (0x393F23, 0xDDE2CC),
        muted: (0xB4BA9F, 0x4D5237),
        pale: (0xA1A78A, 0x5D6348),
        wash: (0x2D330B, 0xE4EEC5),
        accent: (0xACBF4E, 0x535F01),
    },
    Theme {
        name: "Mint",
        key: "Menthe",
        backdrop: (0x141716, 0xF2F4F3),
        panel_fill: (0x191D1B, 0xF9FAF9),
        card_fill: (0x232926, 0xFFFFFF),
        hover_fill: (0x2C332F, 0xE8EBE9),
        border: (0x39413D, 0xC6CCC9),
        faint_border: (0x282D2B, 0xDFE3E1),
        press: (0x363E3A, 0xDBE0DE),
        muted: (0xB1B9B5, 0x49514D),
        pale: (0x9DA6A1, 0x5A625E),
        wash: (0x093826, 0xCFF2DF),
        accent: (0x4DCF98, 0x016846),
    },
    Theme {
        name: "Mist",
        key: "Brume",
        backdrop: (0x13171A, 0xF1F4F7),
        panel_fill: (0x191D21, 0xF8FAFC),
        card_fill: (0x22282D, 0xFFFFFF),
        hover_fill: (0x2B3239, 0xE6EBF0),
        border: (0x383F48, 0xC3CCD5),
        faint_border: (0x272C33, 0xDDE3E9),
        press: (0x353C45, 0xD9E0E7),
        muted: (0xB0B7C0, 0x45505C),
        pale: (0x9CA4AD, 0x56616D),
        wash: (0x24313E, 0xE0E9F4),
        accent: (0xA3B6CA, 0x47596D),
    },
];
/// Name, tint of the surfaces, accent. The rest is derived.
const DERIVED: [(&str, u32, u32); 6] = [
    ("Solar", 0x0A3A46, 0xE0A93B),
    ("Coffee", 0x3A2A20, 0xE3C9A0),
    ("Neon", 0x14141A, 0xB6F23C),
    ("Glacier", 0x2C3644, 0x88D0EA),
    ("Terracotta", 0x3A211A, 0xF08A66),
    ("Iris", 0x1E1C3C, 0x8F9BFF),
];

static THEME: AtomicUsize = AtomicUsize::new(0);

/// Built in, then those of the active extensions. Shared forever: there are a handful of them.
static THEMES: RwLock<Vec<&'static Theme>> = RwLock::new(vec![]);

pub fn themes() -> Vec<&'static Theme> {
    let l = THEMES.read().unwrap_or_else(|e| e.into_inner());
    if !l.is_empty() {
        return l.clone();
    }
    drop(l);
    set_extra(&[]);
    THEMES.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Themes of the extensions: key, name, tint of the surfaces, accent. The theme in use stays, if it still exists.
pub fn set_extra(extra: &[(String, String, u32, u32)]) {
    let built = || BUILT_IN.iter().chain(derived());
    let before = { THEMES.read().unwrap_or_else(|e| e.into_inner()).get(theme()).map(|t| t.key) };
    let mut l: Vec<&'static Theme> = built().collect();
    for (key, name, surface, accent) in extra.iter().filter(|x| built().all(|t| t.key != x.0)) {
        // Leaked once: an extension switched off then on finds the same one.
        static KNOWN: Mutex<Vec<&'static Theme>> = Mutex::new(vec![]);
        let mut k = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        let t = tint::derive("", "", *surface, *accent);
        let t = match k.iter().find(|x| x.key == key && x.name == name && x.accent == t.accent && x.backdrop == t.backdrop) {
            Some(x) => x,
            None => {
                let fixed = |t: &String| -> &'static str { Box::leak(t.clone().into_boxed_str()) };
                k.push(Box::leak(Box::new(Theme { key: fixed(key), name: fixed(name), ..t })));
                k[k.len() - 1]
            }
        };
        l.push(t);
    }
    let i = before.and_then(|b| l.iter().position(|t| t.key == b)).unwrap_or(0);
    *THEMES.write().unwrap_or_else(|e| e.into_inner()) = l;
    THEME.store(i, Ordering::Relaxed);
}

fn derived() -> &'static [Theme] {
    static L: OnceLock<Vec<Theme>> = OnceLock::new();
    L.get_or_init(|| DERIVED.iter().map(|(n, s, a)| tint::derive(n, n, *s, *a)).collect())
}

/// Rank of the theme with this key; the first one if it has gone.
pub fn rank(key: &str) -> usize {
    themes().iter().position(|t| t.key == key).unwrap_or(0)
}

/// Returns `true` if something has changed.
pub fn set_theme(i: usize) -> bool {
    let i = if i < themes().len() { i } else { 0 };
    THEME.swap(i, Ordering::Relaxed) != i
}

pub fn theme() -> usize {
    THEME.load(Ordering::Relaxed)
}

/// Colour darkened until a white drawing stands out on it (3:1), whatever an extension has asked for.
pub fn under_white(c: u32) -> Color32 {
    rgb(tint::under_white(c))
}

fn hue(f: impl Fn(&Theme) -> (u32, u32)) -> Color32 {
    let l = themes();
    let (dark_one, plain) = f(l.get(theme()).unwrap_or(&l[0]));
    pick(dark_one, plain)
}

// Surfaces (matt, without transparency). The names stay in capitals: they used to be constants.
#[allow(non_snake_case)]
pub fn CARBON() -> Color32 {
    hue(|t| t.backdrop)
}
/// Background of the panels: transparent to let the dotted grid show.
pub const BG: Color32 = Color32::TRANSPARENT;
#[allow(non_snake_case)]
pub fn PANEL() -> Color32 {
    hue(|t| t.panel_fill)
}
#[allow(non_snake_case)]
pub fn CARD() -> Color32 {
    hue(|t| t.card_fill)
}
#[allow(non_snake_case)]
pub fn CARD_HOVER() -> Color32 {
    hue(|t| t.hover_fill)
}
#[allow(non_snake_case)]
pub fn LINE() -> Color32 {
    match (is_light(), hc()) {
        (false, true) => rgb(0x70707E),
        (true, true) => rgb(0x6E6E7A),
        (_, false) => hue(|t| t.border),
    }
}
#[allow(non_snake_case)]
pub fn LINE_FAINT() -> Color32 {
    if hc() { LINE() } else { hue(|t| t.faint_border) }
}
#[allow(non_snake_case)]
pub fn WINDOW() -> Color32 {
    CARD()
}
#[allow(non_snake_case)]
pub fn DOT() -> Color32 {
    pick(0x27272A, 0xD5D5DD)
}

// Text. Contrasts (on CARD): dark TEXT 16.4 / MUTED 7.0 / DIM 5.3; light TEXT 16.1 / MUTED 7.6 / DIM 5.4.
#[allow(non_snake_case)]
pub fn TEXT() -> Color32 {
    pick(0xECF0F3, 0x15191D)
}
#[allow(non_snake_case)]
pub fn MUTED() -> Color32 {
    if hc() { TEXT() } else { hue(|t| t.muted) }
}
/// 5.28:1 on CARD in dark (0x71717A only gave 3.73:1, under the 4.5:1 threshold for 10 px text).
#[allow(non_snake_case)]
pub fn DIM() -> Color32 {
    if hc() { pick(0xC4C4CC, 0x3E3E48) } else { hue(|t| t.pale) }
}
/// Background of a pressed item.
#[allow(non_snake_case)]
pub fn PRESS() -> Color32 {
    hue(|t| t.press)
}
/// Text placed on a fill of a bright colour (main button, selected day…).
#[allow(non_snake_case)]
pub fn ON_FILL() -> Color32 {
    if is_light() { Color32::WHITE } else { Color32::BLACK }
}
/// Background of a selection / of an active item, tinted with ACCENT.
pub fn accent_wash() -> Color32 {
    hue(|t| t.wash)
}

// “Synth key” accents: in light, darkened variants (≥ 4.5:1 on white).
#[allow(non_snake_case)]
pub fn ACCENT() -> Color32 {
    hue(|t| t.accent)
}
#[allow(non_snake_case)]
pub fn NOW() -> Color32 {
    pick(0xFF7A70, 0xB3261E)
}
#[allow(non_snake_case)]
pub fn OK() -> Color32 {
    pick(0x6FD69A, 0x1B6E3C)
}
#[allow(non_snake_case)]
pub fn WARN() -> Color32 {
    pick(0xEBC04A, 0x7A5200) // construction-site yellow
}

/// Seal: kept for the conversations encrypted by Lazarus, never for anything else.
#[allow(non_snake_case)]
pub fn SEAL_COLOR() -> Color32 {
    pick(0xE9A3D6, 0x8E2C74)
}
/// Background of the bubbles sent under seal.
pub fn seal_wash() -> Color32 {
    pick(0x432A3E, 0xF8E3F2)
}

/// Radius of the controls.
pub const RADIUS: u8 = 12;

// ------------------------------------------------------------------ fonts

/// Titles and text: Space Grotesk (geometric, bold).
pub fn regular(size: f32) -> FontId {
    FontId::proportional(size.max(min_text()))
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size.max(min_text()), FontFamily::Name("bold".into()))
}

/// Figures: JetBrains Mono.
pub fn mono(size: f32) -> FontId {
    FontId::monospace(size.max(min_text()))
}

pub fn mono_bold(size: f32) -> FontId {
    FontId::new(size.max(min_text()), FontFamily::Name("monobold".into()))
}

pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let fb_prop = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let fb_mono = fonts.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();

    let data: [(&str, &'static [u8]); 4] = [
        ("sg-regular", include_bytes!("../../assets/fonts/sg-regular.ttf")),
        ("sg-bold", include_bytes!("../../assets/fonts/sg.ttf")),
        ("jbm-regular", include_bytes!("../../assets/fonts/jbm-regular.ttf")),
        ("jbm-bold", include_bytes!("../../assets/fonts/jbm-bold.ttf")),
    ];
    for (name, bytes) in data {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
    }
    let chain = |first: &str, fb: &[String]| -> Vec<String> {
        let mut v = vec![first.to_string()];
        v.extend(fb.iter().cloned());
        v
    };
    fonts.families.insert(FontFamily::Proportional, chain("sg-regular", &fb_prop));
    fonts.families.insert(FontFamily::Name("bold".into()), chain("sg-bold", &fb_prop));
    fonts.families.insert(FontFamily::Monospace, chain("jbm-regular", &fb_mono));
    fonts.families.insert(FontFamily::Name("monobold".into()), chain("jbm-bold", &fb_mono));
    super::fonts::completer(&mut fonts);
    super::emoji::fonts(&mut fonts);
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    restyle(ctx, false);
}

/// Applies the egui styles (again): to be called at start, when the system's appearance changes and when going from
/// desktop to mobile (minimum text size, body text).
pub fn restyle(ctx: &egui::Context, mobile: bool) {
    MOBILE.store(mobile, Ordering::Relaxed);
    set_min_text(if mobile { 11.0 } else { 10.0 });
    let mut v = if is_light() { egui::Visuals::light() } else { egui::Visuals::dark() };
    v.panel_fill = CARBON();
    v.window_fill = WINDOW();
    v.extreme_bg_color = CARBON();
    v.faint_bg_color = CARD();
    v.override_text_color = Some(TEXT());
    v.window_stroke = Stroke::new(1.0, LINE());
    v.window_corner_radius = CornerRadius::same(RADIUS);
    v.window_shadow =
        egui::Shadow { offset: [0, 6], blur: 24, spread: 0, color: Color32::from_black_alpha(if is_light() { 40 } else { 110 }) };
    v.popup_shadow = v.window_shadow;
    v.selection.bg_fill = accent_wash();
    v.selection.stroke = Stroke::new(1.5, ACCENT());
    v.hyperlink_color = ACCENT();

    let r = CornerRadius::same(RADIUS);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = r;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE());
    v.widgets.inactive.bg_fill = CARD();
    v.widgets.inactive.weak_bg_fill = CARD();
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, LINE());
    v.widgets.hovered.bg_fill = CARD_HOVER();
    v.widgets.hovered.weak_bg_fill = CARD_HOVER();
    v.widgets.hovered.bg_stroke = Stroke::new(1.5, ACCENT());
    v.widgets.active.bg_fill = accent_wash();
    v.widgets.active.weak_bg_fill = accent_wash();
    v.widgets.active.bg_stroke = Stroke::new(1.5, ACCENT());
    ctx.set_visuals(v);

    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 7.0);
        // Dragging with the mouse scrolls (as with a finger) instead of selecting text; selection stays active where
        // people copy.
        s.interaction.selectable_labels = false;
        s.spacing.button_padding = Vec2::new(12.0, 6.0);
        s.spacing.window_margin = egui::Margin::same(16);
        s.text_styles.insert(egui::TextStyle::Body, regular(if mobile { 17.0 } else { 14.5 }));
        s.text_styles.insert(egui::TextStyle::Button, bold(13.5));
        s.text_styles.insert(egui::TextStyle::Small, mono(11.0));
        s.text_styles.insert(egui::TextStyle::Monospace, mono(13.0));
        s.text_styles.insert(egui::TextStyle::Heading, bold(22.0));
    });
}

// ------------------------------------------------------------------ surfaces

/// Graphite card: solid fill, sharp 1 px border, crisp corners.
pub fn card_ex<R>(
    ui: &mut egui::Ui,
    fill: Color32,
    stroke: Stroke,
    radius: u8,
    margin: Margin,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    egui::Frame::new().fill(fill).stroke(stroke).corner_radius(CornerRadius::same(radius)).inner_margin(margin).show(ui, add)
}

pub fn card<R>(ui: &mut egui::Ui, margin: Margin, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    // The background is enough to set it apart in dark; in light, a discreet line helps.
    let edge_line = if is_light() || hc() { Stroke::new(1.0, LINE_FAINT()) } else { Stroke::NONE };
    card_ex(ui, CARD(), edge_line, 16, margin, add)
}

/// Card over the full width of a page, followed by a space.
pub fn block<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let r = card(ui, Margin::same(18), |ui| {
        ui.set_width(ui.available_width());
        add(ui)
    });
    ui.add_space(10.0);
    r.inner
}

/// Title of a card.
pub fn title(ui: &mut egui::Ui, t: &str) {
    ui.add(egui::Label::new(egui::RichText::new(t).font(bold(17.0))).wrap());
    ui.add_space(4.0);
}

/// Small rounded choice: filter, entry of a table of contents.
pub fn token(ui: &mut egui::Ui, t: &str, here: bool) -> bool {
    let (tone, font) = if here { (TEXT(), bold(13.0)) } else { (MUTED(), regular(13.0)) };
    let g = ui.painter().layout_no_wrap(t.to_owned(), font, tone);
    let (r, rep) = ui.allocate_exact_size(vec2(g.size().x + 24.0, if is_mobile() { 40.0 } else { 30.0 }), egui::Sense::click());
    rep.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, here, t));
    let backdrop = if here {
        accent_wash()
    } else if rep.hovered() {
        PRESS()
    } else {
        CARD_HOVER()
    };
    ui.painter().rect_filled(r, r.height() / 2.0, backdrop);
    if rep.has_focus() {
        ui.painter().rect_stroke(r, r.height() / 2.0, Stroke::new(2.0, ACCENT()), egui::StrokeKind::Inside);
    }
    ui.painter().galley(r.center() - g.size() / 2.0, g, tone);
    rep.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Coloured section title (badge + label in capitals).
pub fn section(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(4.0, 15.0), egui::Sense::hover());
        ui.painter().rect_filled(r, 1.0, color);
        ui.label(egui::RichText::new(text).font(bold(12.5)).color(color));
    });
    ui.add_space(4.0);
}

/// Tinted card: border and left edge in the section's colour.
pub fn card_tint<R>(ui: &mut egui::Ui, color: Color32, margin: Margin, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    let fill = CARD().lerp_to_gamma(color, 0.06);
    let r = card_ex(ui, fill, Stroke::new(1.0, color.gamma_multiply(0.35)), RADIUS, margin, add);
    let b = r.response.rect;
    ui.painter().rect_filled(Rect::from_min_max(b.left_top(), egui::pos2(b.left() + 3.0, b.bottom())), 1.0, color);
    r
}

/// Role of a button (HIG “Buttons › Role”): primary = solid colour, normal = tinted, destructive = red.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Primary,
    Normal,
    Destructive,
}

/// Rounded button with hover / press / keyboard focus states, tinted with the section's colour.
pub fn button(ui: &mut egui::Ui, text: &str, role: Role, tint: Color32, big: bool) -> bool {
    button_ex(ui, text, role, tint, big, true)
}

pub fn button_ex(ui: &mut egui::Ui, text: &str, role: Role, tint: Color32, big: bool, active: bool) -> bool {
    let c = if role == Role::Destructive { NOW() } else { tint };
    let (fg, backdrop, border) = match role {
        Role::Primary => (ON_FILL(), c, Color32::TRANSPARENT),
        _ => (if role == Role::Destructive { c } else { TEXT() }, c.gamma_multiply(0.16), if hc() { c } else { Color32::TRANSPARENT }),
    };
    let font = bold(13.5);
    let g = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let h = if big || is_mobile() { 44.0 } else { 36.0 };
    let size = vec2(g.size().x + 36.0, h);
    let (rect, resp) = ui.allocate_exact_size(size, if active { egui::Sense::click() } else { egui::Sense::hover() });
    if ui.is_rect_visible(rect) {
        let (hover, press) = (resp.hovered() && active, resp.is_pointer_button_down_on() && active);
        let t = ui.ctx().animate_bool_with_time(resp.id, hover, 0.12);
        let mut backdrop =
            if role == Role::Primary { backdrop.lerp_to_gamma(Color32::WHITE, 0.14 * t) } else { backdrop.lerp_to_gamma(c, 0.14 * t) };
        if press {
            backdrop = if role == Role::Primary { c.gamma_multiply(0.75) } else { c.gamma_multiply(0.30) };
        }
        let mut fg = fg;
        if !active {
            backdrop = backdrop.gamma_multiply(0.5);
            fg = fg.gamma_multiply(0.45);
        }
        let r = CornerRadius::same((h / 2.0) as u8);
        ui.painter().rect_filled(rect, r, backdrop);
        if border != Color32::TRANSPARENT {
            ui.painter().rect_stroke(rect, r, Stroke::new(1.0, border), egui::StrokeKind::Inside);
        }
        if resp.has_focus() {
            ui.painter().rect_stroke(
                rect.expand(2.0),
                CornerRadius::same((h / 2.0) as u8 + 2),
                Stroke::new(2.0, ACCENT()),
                egui::StrokeKind::Outside,
            );
        }
        ui.painter().galley(rect.center() - g.size() / 2.0, g, fg);
    }
    let resp = if active { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    resp.clicked()
}

/// On/off switch. The state doesn't rest on colour alone: position of the knob, tick when it is on, empty ringed track
/// when it is off (contrast ≥ 3:1, HIG `accessibility.md › Vision`).
pub fn toggle_switch(ui: &mut egui::Ui, on: &mut bool, tint: Color32) -> egui::Response {
    let size = if is_mobile() { vec2(51.0, 31.0) } else { vec2(40.0, 22.0) };
    let (rect, mut resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, *on, ""));
    let t = ui.ctx().animate_bool(resp.id, *on);
    let r = rect.height() / 2.0;
    let off_col = DIM();
    ui.painter().rect_filled(rect, r, CARD().lerp_to_gamma(tint, t));
    ui.painter().rect_stroke(rect, r, Stroke::new(1.5, off_col.lerp_to_gamma(tint, t)), egui::StrokeKind::Inside);
    let x = egui::lerp((rect.left() + r)..=(rect.right() - r), t);
    let knob = off_col.lerp_to_gamma(ON_FILL(), t);
    ui.painter().circle_filled(pos2(x, rect.center().y), r - 4.0, knob);
    if *on {
        // tick in the knob
        let c = pos2(x, rect.center().y);
        let k = (r - 4.0) * 0.45;
        let s = Stroke::new(1.8, tint);
        ui.painter().line_segment([pos2(c.x - k, c.y), pos2(c.x - k * 0.25, c.y + k * 0.75)], s);
        ui.painter().line_segment([pos2(c.x - k * 0.25, c.y + k * 0.75), pos2(c.x + k, c.y - k * 0.7)], s);
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(rect.expand(2.0), r + 2.0, Stroke::new(2.0, ACCENT()), egui::StrokeKind::Outside);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Setting line: switch on the left, clickable title (+ detail) on the right.
pub fn setting(ui: &mut egui::Ui, on: &mut bool, title: &str, detail: Option<&str>, tint: Color32) -> bool {
    let mut changed = false;
    ui.horizontal_top(|ui| {
        changed |= toggle_switch(ui, on, tint).changed();
        ui.vertical(|ui| {
            let r = ui.add(egui::Label::new(egui::RichText::new(title).font(bold(13.0))).wrap().sense(egui::Sense::click()));
            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                *on = !*on;
                changed = true;
            }
            if let Some(d) = detail {
                ui.add(egui::Label::new(egui::RichText::new(d).font(regular(12.0)).color(MUTED())).wrap());
            }
        });
    });
    ui.add_space(4.0);
    changed
}

/// Segmented control (HIG “Segmented controls”): exclusive choice between a few options.
pub fn segments(ui: &mut egui::Ui, salt_bytes: &mut usize, labels: &[&str], tint: Color32) {
    let h = if is_mobile() { 44.0 } else { 34.0 };
    let w = ui.available_width().min(if is_mobile() { 560.0 } else { 520.0 });
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), egui::Sense::hover());
    let disc = CornerRadius::same((h / 2.0) as u8);
    ui.painter().rect_filled(rect, disc, tint.gamma_multiply(0.10));
    let n = labels.len().max(1) as f32;
    let sw = rect.width() / n;
    for (i, l) in labels.iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.left() + sw * i as f32, rect.top()), vec2(sw, h));
        let resp = ui.interact(r, ui.id().with(("seg", labels.len(), i)), egui::Sense::click());
        let on = *salt_bytes == i;
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, on, *l));
        let t = ui.ctx().animate_bool_with_time(resp.id, on, 0.12);
        if on {
            ui.painter().rect_filled(r.shrink(3.0), disc, tint.gamma_multiply(0.12 + 0.16 * t));
            if hc() {
                ui.painter().rect_stroke(r.shrink(3.0), disc, Stroke::new(1.0, tint), egui::StrokeKind::Inside);
            }
        } else if resp.hovered() {
            ui.painter().rect_filled(r.shrink(3.0), disc, tint.gamma_multiply(0.10));
        }
        if resp.has_focus() {
            ui.painter().rect_stroke(r, disc, Stroke::new(2.0, ACCENT()), egui::StrokeKind::Inside);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, *l, bold(12.5), if on { TEXT() } else { MUTED() });
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            *salt_bytes = i;
        }
    }
}

/// Sample of a theme: a small conversation in its colours, and its name. True if it is chosen.
pub fn sample(ui: &mut egui::Ui, i: usize, size: Vec2) -> bool {
    let (t, picked) = (themes()[i], theme() == i);
    let (r, rep) = ui.allocate_exact_size(size, egui::Sense::click());
    rep.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, picked, t.name));
    let c = |(dark_one, plain): (u32, u32)| pick(dark_one, plain);
    let view = Rect::from_min_max(r.min, pos2(r.max.x, r.max.y - 24.0)).shrink(3.0);
    let p = ui.painter();
    p.rect_filled(view, RADIUS, c(t.backdrop));
    let bubble = |x: f32, y: f32, l: f32, f: Color32| {
        p.rect_filled(
            Rect::from_min_size(view.min + vec2(x * view.width(), y * view.height()), vec2(l * view.width(), 0.22 * view.height())),
            5.0,
            f,
        );
    };
    bubble(0.08, 0.13, 0.52, c(t.press));
    bubble(0.34, 0.41, 0.58, c(t.wash));
    bubble(0.56, 0.69, 0.36, c(t.accent));
    let (e, border) = if picked || rep.has_focus() { (2.0, ACCENT()) } else { (1.0, if rep.hovered() { MUTED() } else { LINE() }) };
    p.rect_stroke(view, RADIUS, Stroke::new(e, border), egui::StrokeKind::Outside);
    if rep.has_focus() {
        p.rect_stroke(view.expand(3.0), RADIUS + 2, Stroke::new(1.5, ACCENT()), egui::StrokeKind::Outside);
    }
    let (font, tone) = if picked { (bold(12.5), TEXT()) } else { (regular(12.5), MUTED()) };
    let g = p.layout_no_wrap(t.name.into(), font, tone);
    let checked = if picked { 14.0 } else { 0.0 };
    let x = r.center().x - (g.size().x + checked) / 2.0;
    let y = r.max.y - 11.0;
    if picked {
        // A tick: the choice doesn't only show through colour.
        p.line(vec![pos2(x, y), pos2(x + 3.5, y + 3.5), pos2(x + 9.0, y - 4.0)], Stroke::new(2.0, ACCENT()));
    }
    p.galley(pos2(x + checked, y - g.size().y / 2.0), g, tone);
    rep.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Diagonal hatching at 45° (limited to `rect`).
pub fn hatch(painter: &Painter, rect: Rect, spacing: f32, stroke: Stroke) {
    let clip = painter.with_clip_rect(rect);
    let h = rect.height();
    let mut x = rect.left() - h;
    while x < rect.right() {
        clip.line_segment([pos2(x, rect.bottom()), pos2(x + h, rect.top())], stroke);
        x += spacing;
    }
}

/// Corner marks like a viewfinder / circuit board: four small “L”s at the corners of `rect`.
pub fn corner_ticks(painter: &Painter, rect: Rect, color: Color32) {
    let r = rect.expand(2.0);
    let (l, st) = (7.0, Stroke::new(1.5, color));
    for (c, dx, dy) in [(r.left_top(), 1.0, 1.0), (r.right_top(), -1.0, 1.0), (r.left_bottom(), 1.0, -1.0), (r.right_bottom(), -1.0, -1.0)]
    {
        painter.line_segment([c, pos2(c.x + dx * l, c.y)], st);
        painter.line_segment([c, pos2(c.x, c.y + dy * l)], st);
    }
}

/// Construction tape: slanted strips `a` / `b`.
pub fn tape(painter: &Painter, rect: Rect, a: Color32, b: Color32, s: f32) {
    let clip = painter.with_clip_rect(rect);
    clip.rect_filled(rect, CornerRadius::ZERO, a);
    let h = rect.height();
    let mut x = rect.left() - h;
    while x < rect.right() {
        clip.add(Shape::convex_polygon(
            vec![pos2(x, rect.bottom()), pos2(x + s, rect.bottom()), pos2(x + s + h, rect.top()), pos2(x + h, rect.top())],
            b,
            Stroke::NONE,
        ));
        x += s * 2.0;
    }
}

/// Hardware chip: bordered case with small legs.
pub fn chip(painter: &Painter, anchor: Pos2, align: Align2, text: &str, font: FontId, color: Color32) -> Rect {
    let g = painter.layout_no_wrap(text.to_string(), font, color);
    let size = g.size() + vec2(12.0, 4.0);
    let rect = align.anchor_size(anchor, size);
    painter.rect_filled(rect, CornerRadius::same(2), CARBON());
    painter.rect_stroke(rect, CornerRadius::same(2), Stroke::new(1.0, Color32::from_rgb(0x46, 0x46, 0x52)), egui::StrokeKind::Inside);
    let leg = Stroke::new(1.0, Color32::from_rgb(0x46, 0x46, 0x52));
    for f in [0.3, 0.7] {
        let y = rect.top() + rect.height() * f;
        painter.line_segment([pos2(rect.left() - 2.0, y), pos2(rect.left(), y)], leg);
        painter.line_segment([pos2(rect.right(), y), pos2(rect.right() + 2.0, y)], leg);
    }
    painter.galley(rect.center() - g.size() / 2.0, g, color);
    rect
}

/// Width of a chip for `text`.
pub fn chip_width(painter: &Painter, text: &str, font: FontId) -> f32 {
    painter.layout_no_wrap(text.to_string(), font, TEXT()).size().x + 12.0
}

/// Gentle opacity 0.3..1.0 to make the colon of the clock “breathe”.
pub fn blink(ctx: &egui::Context) -> f32 {
    if super::motion::reduced() {
        return 1.0;
    }
    // Quantised to 10 images/s: a full repaint at 30 Hz for a mere blinking kept almost one CPU core busy all the time.
    const STEP: f64 = 0.1;
    let t = ctx.input(|i| i.time);
    let t = (t / STEP).floor() * STEP;
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    0.30 + 0.70 * (0.5 + 0.5 * (t * std::f64::consts::TAU * 0.9).sin()) as f32
}

fn dot_texture(ctx: &egui::Context) -> TextureHandle {
    let id = egui::Id::new(("dot_grid_tex", is_light()));
    if let Some(t) = ctx.data(|d| d.get_temp::<TextureHandle>(id)) {
        return t;
    }
    let mut img = egui::ColorImage::filled([20, 20], Color32::TRANSPARENT);
    img.pixels[10 * 20 + 10] = DOT();
    let t = ctx.load_texture(
        if is_light() { "dot-grid-l" } else { "dot-grid" },
        img,
        TextureOptions { wrap_mode: egui::TextureWrapMode::Repeat, ..TextureOptions::NEAREST },
    );
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    t
}

/// Carbon black background + dotted grid of 20 px.
pub fn paint_background(ctx: &egui::Context) {
    let r = ctx.content_rect();
    let p = ctx.layer_painter(LayerId::background());
    p.rect_filled(r, CornerRadius::ZERO, CARBON());
    let tex = dot_texture(ctx);
    let mut m = Mesh::with_texture(tex.id());
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(r.width() / 20.0, r.height() / 20.0));
    m.add_rect_with_uv(r, uv, Color32::WHITE);
    p.add(Shape::mesh(m));
}

// ------------------------------------------------------------------ tabular figures

/// Draws `text` character by character with fixed-width digits. (With a monospace font this is already the case; useful
/// for proportional fonts.)
pub fn tabular(painter: &Painter, pos: Pos2, anchor: Align2, text: &str, font: FontId, color: Color32) -> Rect {
    let dw = painter.layout_no_wrap("0".into(), font.clone(), color).size().x;
    let mut parts = Vec::new();
    let (mut w, mut h) = (0.0f32, 0.0f32);
    for ch in text.chars() {
        let g = painter.layout_no_wrap(ch.to_string(), font.clone(), color);
        let adv = if ch.is_ascii_digit() { dw } else { g.size().x };
        h = h.max(g.size().y);
        parts.push((g, adv, ch.is_ascii_digit()));
        w += adv;
    }
    let rect = anchor.anchor_size(pos, vec2(w, h));
    let mut x = rect.left();
    for (g, adv, digit) in parts {
        let off = if digit { (adv - g.size().x) / 2.0 } else { 0.0 };
        painter.galley(pos2(x + off, rect.top()), g, color);
        x += adv;
    }
    rect
}

pub fn tabular_size(painter: &Painter, text: &str, font: &FontId) -> Vec2 {
    let dw = painter.layout_no_wrap("0".into(), font.clone(), Color32::WHITE).size().x;
    let (mut w, mut h) = (0.0f32, 0.0f32);
    for ch in text.chars() {
        let g = painter.layout_no_wrap(ch.to_string(), font.clone(), Color32::WHITE);
        w += if ch.is_ascii_digit() { dw } else { g.size().x };
        h = h.max(g.size().y);
    }
    vec2(w, h)
}

pub fn tabular_label(ui: &mut egui::Ui, text: &str, font: FontId, color: Color32) -> egui::Response {
    let size = tabular_size(ui.painter(), text, &font);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
    tabular(ui.painter(), rect.min, Align2::LEFT_TOP, text, font, color);
    resp
}

/// Aligned monospace text (equivalent to `ui.label` with JetBrains Mono).
pub fn mono_label(ui: &mut egui::Ui, text: impl Into<String>, size: f32, color: Color32) -> egui::Response {
    ui.label(egui::RichText::new(text.into()).font(mono(size)).color(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lum(c: Color32) -> f32 {
        let f = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }

    fn ratio(a: Color32, b: Color32) -> f32 {
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// HIG `accessibility.md › Vision`: 4.5:1 for text, 3:1 for graphical items, in dark, in light and in high contrast
    /// (a single test: the appearance is global).
    #[test]
    fn contrasts_of_both_appearances() {
        for (th, light, hc) in (0..themes().len()).flat_map(|t| [(t, false, false), (t, true, false), (t, false, true), (t, true, true)]) {
            set_theme(th);
            set_appearance(light, hc);
            let mode = format!("{} light={light} contrast={hc}", themes()[th].name);
            for backdrop in [CARD(), CARBON(), CARD_HOVER()] {
                for (name, c) in [("TEXT", TEXT()), ("MUTED", MUTED()), ("DIM", DIM())] {
                    let r = ratio(c, backdrop);
                    assert!(r >= 4.5, "{name} on {backdrop:?} = {r:.2} ({mode})");
                }
            }
            for (name, c) in [("ACCENT", ACCENT()), ("NOW", NOW()), ("OK", OK()), ("WARN", WARN())] {
                let r = ratio(c, CARD());
                assert!(r >= 4.5, "{name} on CARD = {r:.2} ({mode})");
            }
            for r in lazarus_core::model::Network::ALL {
                let c = ratio(crate::ui::color_of(r), CARD());
                assert!(c >= 3.0, "{r:?}: {c:.2}");
                let c = ratio(crate::ui::icon::border(r), crate::ui::icon::backdrop(r));
                assert!(c >= 3.0, "icon {r:?}: {c:.2}");
            }
            assert!(ratio(ON_FILL(), ACCENT()) >= 4.5, "text of the main button ({mode})");
            assert!(ratio(DIM(), CARD()) >= 3.0, "switch turned off ({mode})");
            for backdrop in [CARD(), CARBON(), PANEL(), CARD_HOVER(), accent_wash(), seal_wash()] {
                for (name, c) in [("TEXT", TEXT()), ("MUTED", MUTED()), ("SCEAU", SEAL_COLOR())] {
                    let r = ratio(c, backdrop);
                    assert!(r >= 4.5, "{name} on {backdrop:?} = {r:.2} ({mode})");
                }
            }
            assert!(ratio(ON_FILL(), SEAL_COLOR()) >= 4.5, "padlock on the seal ({mode})");
        }
        set_theme(0);
        set_appearance(false, false);
    }
}
