//! Identité visuelle : une lettre cachetée parmi des cartes postales. Surfaces bleu-gris calmes, un bleu pour
//! ce qui se touche, et une couleur « sceau » réservée aux conversations chiffrées par Lazarus.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, LayerId, Margin, Mesh, Painter, Pos2, Rect, Shape,
    Stroke, TextureHandle, TextureOptions, Vec2, pos2, vec2,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

// ---- Apparence : sombre (identité « instrument ») ou claire, selon le réglage du système ----
// HIG `dark-mode.md` : par défaut, on suit l'apparence du système. L'utilisateur peut en décider autrement dans les
// paramètres ; l'option « contraste élevé » du système, elle, s'applique toujours (`color.md › Best practices`).
static LIGHT: AtomicBool = AtomicBool::new(false);
static HIGH_CONTRAST: AtomicBool = AtomicBool::new(false);
static MOBILE: AtomicBool = AtomicBool::new(false);
static MIN_TEXT: AtomicU32 = AtomicU32::new(10.0f32.to_bits());

/// Change l'apparence ; renvoie `true` si quelque chose a changé (il faut alors réappliquer les styles).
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

/// Taille de texte minimale (HIG `typography.md` : 11 pt sur mobile, 10 pt sur bureau).
pub fn set_min_text(px: f32) {
    MIN_TEXT.store(px.to_bits(), Ordering::Relaxed);
}

/// Interface tactile (téléphone) : cibles de 44 pt (HIG `accessibility.md › Mobility`).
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

/// Couleurs d'un thème : (sombre, clair). Le sceau, les alertes et les réseaux gardent les leurs partout.
pub struct Theme {
    pub nom: &'static str,
    fond: (u32, u32),
    panneau: (u32, u32),
    carte: (u32, u32),
    survol: (u32, u32),
    trait_: (u32, u32),
    trait_leger: (u32, u32),
    appui: (u32, u32),
    discret: (u32, u32),
    pale: (u32, u32),
    voile: (u32, u32),
    accent: (u32, u32),
}

/// Le premier est celui de départ. Les autres en reprennent les clartés (OKLCH) : mêmes contrastes, autre teinte. Kraft et
/// Minuit en mêlent deux : le papier d'une enveloppe et l'encre bleue, la nuit et la lune. Aucun ne s'approche de la teinte du sceau.
pub static THEMES: [Theme; 12] = [
    Theme {
        nom: "Carte postale",
        fond: (0x12171C, 0xF1F4F6),
        panneau: (0x171D23, 0xF8FAFB),
        carte: (0x202830, 0xFFFFFF),
        survol: (0x28323C, 0xE6EBEF),
        trait_: (0x34404B, 0xC3CCD4),
        trait_leger: (0x242D35, 0xDDE3E8),
        appui: (0x313D48, 0xD8E0E6),
        discret: (0xA9B5C0, 0x4A5661),
        pale: (0x95A2AE, 0x5B6772),
        voile: (0x20364D, 0xDCEAF9),
        accent: (0x7DB7FF, 0x0B5CAD),
    },
    Theme {
        nom: "Lagune",
        fond: (0x101818, 0xF1F4F4),
        panneau: (0x141F1E, 0xF8FAFA),
        carte: (0x1C2A2A, 0xFFFFFF),
        survol: (0x233534, 0xE5ECEC),
        trait_: (0x2F4342, 0xC0CECE),
        trait_leger: (0x212F2F, 0xDBE4E4),
        appui: (0x2C403F, 0xD6E1E1),
        discret: (0xA5B8B7, 0x465958),
        pale: (0x90A5A5, 0x576A69),
        voile: (0x0B3C3C, 0xD6EEED),
        accent: (0x34CBCB, 0x066B6B),
    },
    Theme {
        nom: "Sapin",
        fond: (0x121813, 0xF2F4F2),
        panneau: (0x181E19, 0xF8FAF9),
        carte: (0x212A22, 0xFFFFFF),
        survol: (0x29342B, 0xE7ECE8),
        trait_: (0x354238, 0xC4CEC6),
        trait_leger: (0x252F27, 0xDEE4DF),
        appui: (0x323F35, 0xD9E1DB),
        discret: (0xABB7AC, 0x4B584E),
        pale: (0x97A499, 0x5C695F),
        voile: (0x213C27, 0xDDEDDF),
        accent: (0x78C98A, 0x037032),
    },
    Theme {
        nom: "Cuivre",
        fond: (0x1B1511, 0xF6F3F1),
        panneau: (0x221A16, 0xFBF9F8),
        carte: (0x2F251F, 0xFFFFFF),
        survol: (0x3A2E26, 0xEFE9E6),
        trait_: (0x493B33, 0xD3C8C2),
        trait_leger: (0x342923, 0xE8E1DD),
        appui: (0x463830, 0xE6DDD8),
        discret: (0xBFB0A8, 0x5F5149),
        pale: (0xAC9D93, 0x71625A),
        voile: (0x492D1B, 0xF7E4D9),
        accent: (0xF09D69, 0x914400),
    },
    Theme {
        nom: "Encre",
        fond: (0x000000, 0xF4F4F4),
        panneau: (0x0B0B0B, 0xFAFAFA),
        carte: (0x171717, 0xFFFFFF),
        survol: (0x242424, 0xEAEAEA),
        trait_: (0x3A3A3A, 0xCBCBCB),
        trait_leger: (0x232323, 0xE2E2E2),
        appui: (0x303030, 0xDEDEDE),
        discret: (0xB4B4B4, 0x525252),
        pale: (0xA0A0A0, 0x636363),
        voile: (0x333333, 0xDEDEDE),
        accent: (0xE6E6E6, 0x262626),
    },
    Theme {
        nom: "Kraft",
        fond: (0x1E1507, 0xFBF2E6),
        panneau: (0x251A0A, 0xFFF9F1),
        carte: (0x33240E, 0xFFFFFF),
        survol: (0x402D11, 0xF8E8D3),
        trait_: (0x4F3A1B, 0xE3C69F),
        trait_leger: (0x382912, 0xF2DFC6),
        appui: (0x4C3718, 0xF3DBBB),
        discret: (0xC5B49C, 0x5D4C34),
        pale: (0xB3A087, 0x6E5D45),
        voile: (0x1B304A, 0xDBEAFD),
        accent: (0x81B7FC, 0x0155A8),
    },
    Theme {
        nom: "Minuit",
        fond: (0x0D152B, 0xF0F4FC),
        panneau: (0x121A35, 0xF8FAFE),
        carte: (0x192448, 0xFFFFFF),
        survol: (0x1F2D5A, 0xE4EAF9),
        trait_: (0x2A3B6D, 0xBFCAE6),
        trait_leger: (0x1D294E, 0xDBE2F4),
        appui: (0x27386A, 0xD5DFF5),
        discret: (0xACB6D0, 0x454E67),
        pale: (0x98A3BE, 0x555F78),
        voile: (0x1A2A61, 0xDFE8FE),
        accent: (0xBFB488, 0x62572F),
    },
    Theme {
        nom: "Océan",
        fond: (0x001A23, 0xEAF6FB),
        panneau: (0x00202C, 0xF4FBFE),
        carte: (0x002C3A, 0xFFFFFF),
        survol: (0x013747, 0xDAEEF7),
        trait_: (0x01465A, 0xACD2E2),
        trait_leger: (0x003141, 0xCEE7F1),
        appui: (0x004256, 0xC6E5F2),
        discret: (0x9DBCC9, 0x345461),
        pale: (0x88A9B7, 0x466572),
        voile: (0x00373C, 0xC6F2F7),
        accent: (0x35C9D8, 0x01646C),
    },
    Theme {
        nom: "Lavande",
        fond: (0x171421, 0xF3F2FB),
        panneau: (0x1C1A29, 0xFAF9FE),
        carte: (0x272438, 0xFFFFFF),
        survol: (0x312D46, 0xEAE8F7),
        trait_: (0x3F3A57, 0xCBC7E1),
        trait_leger: (0x2C283E, 0xE2E0F1),
        appui: (0x3C3754, 0xDFDCF2),
        discret: (0xB6B3CD, 0x4F4B65),
        pale: (0xA39FBC, 0x605C76),
        voile: (0x312556, 0xE8E5FE),
        accent: (0xB6A4FE, 0x5F35B6),
    },
    Theme {
        nom: "Olive",
        fond: (0x15180C, 0xF3F5EC),
        panneau: (0x1B1E0F, 0xF9FAF5),
        carte: (0x252916, 0xFFFFFF),
        survol: (0x2F341B, 0xE9ECDE),
        trait_: (0x3C4226, 0xC8CEB4),
        trait_leger: (0x2A2E1A, 0xE0E5D3),
        appui: (0x393F23, 0xDDE2CC),
        discret: (0xB4BA9F, 0x4D5237),
        pale: (0xA1A78A, 0x5D6348),
        voile: (0x2D330B, 0xE4EEC5),
        accent: (0xACBF4E, 0x535F01),
    },
    Theme {
        nom: "Menthe",
        fond: (0x141716, 0xF2F4F3),
        panneau: (0x191D1B, 0xF9FAF9),
        carte: (0x232926, 0xFFFFFF),
        survol: (0x2C332F, 0xE8EBE9),
        trait_: (0x39413D, 0xC6CCC9),
        trait_leger: (0x282D2B, 0xDFE3E1),
        appui: (0x363E3A, 0xDBE0DE),
        discret: (0xB1B9B5, 0x49514D),
        pale: (0x9DA6A1, 0x5A625E),
        voile: (0x093826, 0xCFF2DF),
        accent: (0x4DCF98, 0x016846),
    },
    Theme {
        nom: "Brume",
        fond: (0x13171A, 0xF1F4F7),
        panneau: (0x191D21, 0xF8FAFC),
        carte: (0x22282D, 0xFFFFFF),
        survol: (0x2B3239, 0xE6EBF0),
        trait_: (0x383F48, 0xC3CCD5),
        trait_leger: (0x272C33, 0xDDE3E9),
        appui: (0x353C45, 0xD9E0E7),
        discret: (0xB0B7C0, 0x45505C),
        pale: (0x9CA4AD, 0x56616D),
        voile: (0x24313E, 0xE0E9F4),
        accent: (0xA3B6CA, 0x47596D),
    },
];
static THEME: AtomicUsize = AtomicUsize::new(0);

/// Change de thème ; renvoie `true` si quelque chose a changé.
pub fn set_theme(i: usize) -> bool {
    let i = if i < THEMES.len() { i } else { 0 };
    THEME.swap(i, Ordering::Relaxed) != i
}

pub fn theme() -> usize {
    THEME.load(Ordering::Relaxed)
}

fn teinte(f: impl Fn(&Theme) -> (u32, u32)) -> Color32 {
    let (sombre, clair) = f(&THEMES[theme()]);
    pick(sombre, clair)
}

// Surfaces (mates, sans transparence). Les noms restent en capitales : ce sont d'anciennes constantes.
#[allow(non_snake_case)]
pub fn CARBON() -> Color32 {
    teinte(|t| t.fond)
}
/// Fond des panneaux : transparent pour laisser voir la grille à points.
pub const BG: Color32 = Color32::TRANSPARENT;
#[allow(non_snake_case)]
pub fn PANEL() -> Color32 {
    teinte(|t| t.panneau)
}
#[allow(non_snake_case)]
pub fn CARD() -> Color32 {
    teinte(|t| t.carte)
}
#[allow(non_snake_case)]
pub fn CARD_HOVER() -> Color32 {
    teinte(|t| t.survol)
}
#[allow(non_snake_case)]
pub fn LINE() -> Color32 {
    match (is_light(), hc()) {
        (false, true) => rgb(0x70707E),
        (true, true) => rgb(0x6E6E7A),
        (_, false) => teinte(|t| t.trait_),
    }
}
#[allow(non_snake_case)]
pub fn LINE_FAINT() -> Color32 {
    if hc() { LINE() } else { teinte(|t| t.trait_leger) }
}
#[allow(non_snake_case)]
pub fn WINDOW() -> Color32 {
    CARD()
}
#[allow(non_snake_case)]
pub fn DOT() -> Color32 {
    pick(0x27272A, 0xD5D5DD)
}

// Texte. Contrastes (sur CARD) : sombre TEXT 16,4 / MUTED 7,0 / DIM 5,3 ; clair TEXT 16,1 / MUTED 7,6 / DIM 5,4.
#[allow(non_snake_case)]
pub fn TEXT() -> Color32 {
    pick(0xECF0F3, 0x15191D)
}
#[allow(non_snake_case)]
pub fn MUTED() -> Color32 {
    if hc() { TEXT() } else { teinte(|t| t.discret) }
}
/// 5,28:1 sur CARD en sombre (0x71717A ne donnait que 3,73:1, sous le seuil de 4,5:1 pour du texte de 10 px).
#[allow(non_snake_case)]
pub fn DIM() -> Color32 {
    if hc() { pick(0xC4C4CC, 0x3E3E48) } else { teinte(|t| t.pale) }
}
/// Fond d'un élément pressé.
#[allow(non_snake_case)]
pub fn PRESS() -> Color32 {
    teinte(|t| t.appui)
}
/// Texte posé sur un aplat de couleur vive (bouton principal, jour sélectionné…).
#[allow(non_snake_case)]
pub fn ON_FILL() -> Color32 {
    if is_light() { Color32::WHITE } else { Color32::BLACK }
}
/// Fond de sélection / d'élément actif, teinté d'ACCENT.
pub fn accent_wash() -> Color32 {
    teinte(|t| t.voile)
}

// Accents « touches de synthé » : en clair, variantes assombries (≥ 4,5:1 sur blanc).
#[allow(non_snake_case)]
pub fn ACCENT() -> Color32 {
    teinte(|t| t.accent)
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
    pick(0xEBC04A, 0x7A5200) // jaune chantier
}

/// Sceau : réservé aux conversations chiffrées par Lazarus, jamais à autre chose.
#[allow(non_snake_case)]
pub fn SCEAU() -> Color32 {
    pick(0xE9A3D6, 0x8E2C74)
}
/// Fond des bulles envoyées sous sceau.
pub fn sceau_fond() -> Color32 {
    pick(0x432A3E, 0xF8E3F2)
}

/// Rayon des contrôles.
pub const RADIUS: u8 = 8;

// ------------------------------------------------------------------ polices

/// Titres et texte : Space Grotesk (géométrique, gras).
pub fn regular(size: f32) -> FontId {
    FontId::proportional(size.max(min_text()))
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size.max(min_text()), FontFamily::Name("bold".into()))
}

/// Données chiffrées : JetBrains Mono.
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
    super::polices::completer(&mut fonts);
    super::emoji::polices(&mut fonts);
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    restyle(ctx, false);
}

/// (Ré)applique les styles egui : à appeler au démarrage, quand l'apparence système change et
/// quand on passe du bureau au mobile (taille minimale du texte, corps de texte).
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
    // Ombre dure, décalée, façon sérigraphie : pas de flou.
    v.window_shadow =
        egui::Shadow { offset: [5, 5], blur: 0, spread: 0, color: Color32::from_black_alpha(if is_light() { 60 } else { 170 }) };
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
        // Un glisser à la souris fait défiler (comme au doigt) au lieu de sélectionner du texte ;
        // la sélection reste active là où on copie (corps des mails).
        s.interaction.selectable_labels = false;
        s.spacing.button_padding = Vec2::new(10.0, 5.0);
        s.spacing.window_margin = egui::Margin::same(16);
        s.text_styles.insert(egui::TextStyle::Body, regular(if mobile { 17.0 } else { 14.5 }));
        s.text_styles.insert(egui::TextStyle::Button, mono_bold(12.0));
        s.text_styles.insert(egui::TextStyle::Small, mono(11.0));
        s.text_styles.insert(egui::TextStyle::Monospace, mono(13.0));
        s.text_styles.insert(egui::TextStyle::Heading, bold(22.0));
    });
}

// ------------------------------------------------------------------ surfaces

/// Carte graphite : aplat solide, bordure nette 1 px, angles vifs.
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
    card_ex(ui, CARD(), Stroke::new(1.0, LINE()), RADIUS, margin, add)
}

/// Titre de section coloré (pastille + libellé en capitales), comme les étiquettes des mails.
pub fn section(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(4.0, 15.0), egui::Sense::hover());
        ui.painter().rect_filled(r, 1.0, color);
        ui.label(egui::RichText::new(text).font(bold(12.5)).color(color));
    });
    ui.add_space(4.0);
}

/// Carte teintée : bordure et liseré gauche de la couleur de la section.
pub fn card_tint<R>(ui: &mut egui::Ui, color: Color32, margin: Margin, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    let fill = CARD().lerp_to_gamma(color, 0.06);
    let r = card_ex(ui, fill, Stroke::new(1.0, color.gamma_multiply(0.35)), RADIUS, margin, add);
    let b = r.response.rect;
    ui.painter().rect_filled(Rect::from_min_max(b.left_top(), egui::pos2(b.left() + 3.0, b.bottom())), 1.0, color);
    r
}

/// Rôle d'un bouton (HIG « Buttons › Role ») : principal = couleur pleine, normal = teinté, destructif = rouge.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Primary,
    Normal,
    Destructive,
}

/// Bouton arrondi avec états survol / appui / focus clavier, teinté de la couleur de la section.
pub fn bouton(ui: &mut egui::Ui, texte: &str, role: Role, tint: Color32, grand: bool) -> bool {
    bouton_ex(ui, texte, role, tint, grand, true)
}

pub fn bouton_ex(ui: &mut egui::Ui, texte: &str, role: Role, tint: Color32, grand: bool, actif: bool) -> bool {
    let c = if role == Role::Destructive { NOW() } else { tint };
    let (fg, fond, trait_) = match role {
        Role::Primary => (ON_FILL(), c, Color32::TRANSPARENT),
        _ => (if role == Role::Destructive { c } else { TEXT() }, c.gamma_multiply(0.14), c.gamma_multiply(0.45)),
    };
    let font = bold(13.5);
    let g = ui.painter().layout_no_wrap(texte.to_owned(), font, fg);
    let h = if grand || is_mobile() { 44.0 } else { 32.0 };
    let size = vec2(g.size().x + 32.0, h);
    let (rect, resp) = ui.allocate_exact_size(size, if actif { egui::Sense::click() } else { egui::Sense::hover() });
    if ui.is_rect_visible(rect) {
        let (hover, press) = (resp.hovered() && actif, resp.is_pointer_button_down_on() && actif);
        let t = ui.ctx().animate_bool_with_time(resp.id, hover, 0.12);
        let mut fond = if role == Role::Primary { fond.lerp_to_gamma(Color32::WHITE, 0.14 * t) } else { fond.lerp_to_gamma(c, 0.14 * t) };
        if press {
            fond = if role == Role::Primary { c.gamma_multiply(0.75) } else { c.gamma_multiply(0.30) };
        }
        let mut fg = fg;
        if !actif {
            fond = fond.gamma_multiply(0.5);
            fg = fg.gamma_multiply(0.45);
        }
        let r = CornerRadius::same(9);
        ui.painter().rect_filled(rect, r, fond);
        if trait_ != Color32::TRANSPARENT {
            ui.painter().rect_stroke(rect, r, Stroke::new(1.0, trait_), egui::StrokeKind::Inside);
        }
        if resp.has_focus() {
            ui.painter().rect_stroke(rect.expand(2.0), CornerRadius::same(11), Stroke::new(2.0, ACCENT()), egui::StrokeKind::Outside);
        }
        ui.painter().galley(rect.center() - g.size() / 2.0, g, fg);
    }
    let resp = if actif { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    resp.clicked()
}

/// Interrupteur oui/non. L'état ne repose pas sur la couleur seule : position du bouton, coche quand
/// c'est allumé, piste vide cerclée quand c'est éteint (contraste ≥ 3:1, HIG `accessibility.md › Vision`).
pub fn interrupteur(ui: &mut egui::Ui, on: &mut bool, tint: Color32) -> egui::Response {
    let taille = if is_mobile() { vec2(51.0, 31.0) } else { vec2(40.0, 22.0) };
    let (rect, mut resp) = ui.allocate_exact_size(taille, egui::Sense::click());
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
        // coche dans le bouton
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

/// Ligne de réglage : interrupteur à gauche, titre (+ détail) cliquable à droite.
pub fn reglage(ui: &mut egui::Ui, on: &mut bool, titre: &str, detail: Option<&str>, tint: Color32) -> bool {
    let mut changed = false;
    ui.horizontal_top(|ui| {
        changed |= interrupteur(ui, on, tint).changed();
        ui.vertical(|ui| {
            let r = ui.add(egui::Label::new(egui::RichText::new(titre).font(bold(13.0))).wrap().sense(egui::Sense::click()));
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

/// Contrôle segmenté (HIG « Segmented controls ») : choix exclusif entre quelques options.
pub fn segments(ui: &mut egui::Ui, sel: &mut usize, labels: &[&str], tint: Color32) {
    let h = if is_mobile() { 44.0 } else { 30.0 };
    let w = ui.available_width().min(if is_mobile() { 560.0 } else { 380.0 });
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), egui::Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(9), tint.gamma_multiply(0.10));
    let n = labels.len().max(1) as f32;
    let sw = rect.width() / n;
    for (i, l) in labels.iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.left() + sw * i as f32, rect.top()), vec2(sw, h));
        let resp = ui.interact(r, ui.id().with(("seg", labels.len(), i)), egui::Sense::click());
        let on = *sel == i;
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, on, *l));
        let t = ui.ctx().animate_bool_with_time(resp.id, on, 0.12);
        if on {
            ui.painter().rect_filled(r.shrink(2.0), CornerRadius::same(7), tint.gamma_multiply(0.25 + 0.0 * t));
            ui.painter().rect_stroke(
                r.shrink(2.0),
                CornerRadius::same(7),
                Stroke::new(1.0, tint.gamma_multiply(0.7)),
                egui::StrokeKind::Inside,
            );
        } else if resp.hovered() {
            ui.painter().rect_filled(r.shrink(2.0), CornerRadius::same(7), tint.gamma_multiply(0.10));
        }
        if resp.has_focus() {
            ui.painter().rect_stroke(r, CornerRadius::same(9), Stroke::new(2.0, ACCENT()), egui::StrokeKind::Inside);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, *l, bold(12.5), if on { TEXT() } else { MUTED() });
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            *sel = i;
        }
    }
}

/// Échantillon d'un thème : une petite conversation dans ses couleurs, et son nom. Vrai si on le choisit.
pub fn echantillon(ui: &mut egui::Ui, i: usize, taille: Vec2) -> bool {
    let (t, choisi) = (&THEMES[i], theme() == i);
    let (r, rep) = ui.allocate_exact_size(taille, egui::Sense::click());
    rep.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, choisi, t.nom));
    let c = |(sombre, clair): (u32, u32)| pick(sombre, clair);
    let vue = Rect::from_min_max(r.min, pos2(r.max.x, r.max.y - 24.0)).shrink(3.0);
    let p = ui.painter();
    p.rect_filled(vue, RADIUS, c(t.fond));
    let bulle = |x: f32, y: f32, l: f32, f: Color32| {
        p.rect_filled(
            Rect::from_min_size(vue.min + vec2(x * vue.width(), y * vue.height()), vec2(l * vue.width(), 0.22 * vue.height())),
            5.0,
            f,
        );
    };
    bulle(0.08, 0.13, 0.52, c(t.appui));
    bulle(0.34, 0.41, 0.58, c(t.voile));
    bulle(0.56, 0.69, 0.36, c(t.accent));
    let (e, trait_) = if choisi || rep.has_focus() { (2.0, ACCENT()) } else { (1.0, if rep.hovered() { MUTED() } else { LINE() }) };
    p.rect_stroke(vue, RADIUS, Stroke::new(e, trait_), egui::StrokeKind::Outside);
    if rep.has_focus() {
        p.rect_stroke(vue.expand(3.0), RADIUS + 2, Stroke::new(1.5, ACCENT()), egui::StrokeKind::Outside);
    }
    let (police, ton) = if choisi { (bold(12.5), TEXT()) } else { (regular(12.5), MUTED()) };
    let g = p.layout_no_wrap(t.nom.into(), police, ton);
    let coche = if choisi { 14.0 } else { 0.0 };
    let x = r.center().x - (g.size().x + coche) / 2.0;
    let y = r.max.y - 11.0;
    if choisi {
        // Une coche : le choix ne se lit pas qu'à la couleur.
        p.line(vec![pos2(x, y), pos2(x + 3.5, y + 3.5), pos2(x + 9.0, y - 4.0)], Stroke::new(2.0, ACCENT()));
    }
    p.galley(pos2(x + coche, y - g.size().y / 2.0), g, ton);
    rep.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Hachures diagonales à 45° (limitées à `rect`).
pub fn hatch(painter: &Painter, rect: Rect, spacing: f32, stroke: Stroke) {
    let clip = painter.with_clip_rect(rect);
    let h = rect.height();
    let mut x = rect.left() - h;
    while x < rect.right() {
        clip.line_segment([pos2(x, rect.bottom()), pos2(x + h, rect.top())], stroke);
        x += spacing;
    }
}

/// Repères d'angle façon viseur / carte électronique : quatre petits « L » aux coins de `rect`.
pub fn corner_ticks(painter: &Painter, rect: Rect, color: Color32) {
    let r = rect.expand(2.0);
    let (l, st) = (7.0, Stroke::new(1.5, color));
    for (c, dx, dy) in [(r.left_top(), 1.0, 1.0), (r.right_top(), -1.0, 1.0), (r.left_bottom(), 1.0, -1.0), (r.right_bottom(), -1.0, -1.0)]
    {
        painter.line_segment([c, pos2(c.x + dx * l, c.y)], st);
        painter.line_segment([c, pos2(c.x, c.y + dy * l)], st);
    }
}

/// Ruban de chantier : bandes obliques `a` / `b`.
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

/// Puce matérielle : boîtier bordé avec petites pattes (numéro de salle).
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

/// Largeur d'une puce pour `text`.
pub fn chip_width(painter: &Painter, text: &str, font: FontId) -> f32 {
    painter.layout_no_wrap(text.to_string(), font, TEXT()).size().x + 12.0
}

/// Opacité douce 0.3..1.0 pour faire « respirer » les deux-points de l'horloge.
pub fn blink(ctx: &egui::Context) -> f32 {
    if super::motion::reduced() {
        return 1.0;
    }
    // Quantifié à 10 images/s : un repaint complet à 30 Hz pour un simple clignotement
    // occupait presque un cœur CPU en permanence.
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

/// Fond noir carbone + grille à points de 20 px.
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

// ------------------------------------------------------------------ chiffres tabulaires

/// Dessine `text` caractère par caractère avec des chiffres de largeur fixe.
/// (Avec une police monospace c'est déjà le cas ; utile pour les polices proportionnelles.)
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

/// Texte monospace aligné (équivalent `ui.label` avec JetBrains Mono).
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

    /// HIG `accessibility.md › Vision` : 4,5:1 pour le texte, 3:1 pour les éléments graphiques,
    /// en sombre, en clair et en contraste élevé (un seul test : l'apparence est globale).
    #[test]
    fn contrastes_des_deux_apparences() {
        for (th, light, hc) in (0..THEMES.len()).flat_map(|t| [(t, false, false), (t, true, false), (t, false, true), (t, true, true)]) {
            set_theme(th);
            set_appearance(light, hc);
            let mode = format!("{} clair={light} contraste={hc}", THEMES[th].nom);
            for fond in [CARD(), CARBON(), CARD_HOVER()] {
                for (nom, c) in [("TEXT", TEXT()), ("MUTED", MUTED()), ("DIM", DIM())] {
                    let r = ratio(c, fond);
                    assert!(r >= 4.5, "{nom} sur {fond:?} = {r:.2} ({mode})");
                }
            }
            for (nom, c) in [("ACCENT", ACCENT()), ("NOW", NOW()), ("OK", OK()), ("WARN", WARN())] {
                let r = ratio(c, CARD());
                assert!(r >= 4.5, "{nom} sur CARD = {r:.2} ({mode})");
            }
            for r in lazarus_core::modele::Reseau::TOUS {
                let c = ratio(crate::ui::couleur(r), CARD());
                assert!(c >= 3.0, "{r:?} : {c:.2}");
                let c = ratio(crate::ui::icone::trait_(r), crate::ui::icone::fond(r));
                assert!(c >= 3.0, "icône {r:?} : {c:.2}");
            }
            assert!(ratio(ON_FILL(), ACCENT()) >= 4.5, "texte du bouton principal ({mode})");
            assert!(ratio(DIM(), CARD()) >= 3.0, "interrupteur éteint ({mode})");
            for fond in [CARD(), CARBON(), PANEL(), CARD_HOVER(), accent_wash(), sceau_fond()] {
                for (nom, c) in [("TEXT", TEXT()), ("MUTED", MUTED()), ("SCEAU", SCEAU())] {
                    let r = ratio(c, fond);
                    assert!(r >= 4.5, "{nom} sur {fond:?} = {r:.2} ({mode})");
                }
            }
            assert!(ratio(ON_FILL(), SCEAU()) >= 4.5, "cadenas sur sceau ({mode})");
        }
        set_theme(0);
        set_appearance(false, false);
    }
}
