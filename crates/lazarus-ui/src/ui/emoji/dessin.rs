//! Dessin d'un emoji à la taille voulue, depuis la police vectorielle Noto (format COLRv1).
//! egui ne sait remplir que des glyphes d'une seule couleur : on fabrique donc l'image nous-mêmes.
use eframe::egui::ColorImage;
use skrifa::color::{Brush, ColorPainter, ColorStop, CompositeMode, Transform as Transfo};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::types::BoundingBox;
use skrifa::{FontRef, GlyphId, MetadataProvider};
use std::sync::LazyLock;
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LinearGradient, Mask, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Point, RadialGradient,
    Rect, Shader, SpreadMode, Transform,
};

static POLICE: LazyLock<FontRef<'static>> =
    LazyLock::new(|| FontRef::new(include_bytes!("../../../assets/emoji/Noto-COLRv1.ttf")).expect("police embarquée"));
static PALETTE: LazyLock<Vec<Color>> = LazyLock::new(|| {
    let palettes = POLICE.color_palettes();
    palettes.get(0).map(|p| p.colors().iter().map(|c| Color::from_rgba8(c.red, c.green, c.blue, c.alpha)).collect()).unwrap_or_default()
});

/// Dans la police, un dessin occupe un carré de 1200 unités, 37,5 à droite de l'origine et 950 au-dessus de la ligne.
const COTE: f32 = 1200.0;
const GAUCHE: f32 = 37.5;
const HAUT: f32 = 950.0;

/// Image carrée de `px` pixels de côté.
pub fn rendre(glyphe: u32, px: u32) -> Option<ColorImage> {
    // En petit, les bords de formes qui se touchent laissent un liseré : on dessine en double, puis on moyenne.
    let k = if px < 64 { 2 } else { 1 };
    let s = (px * k) as f32 / COTE;
    let mut t = Toile {
        calques: vec![Pixmap::new(px * k, px * k)?],
        modes: vec![],
        repere: vec![Transform::from_row(s, 0.0, 0.0, -s, -GAUCHE * s, HAUT * s)],
        masques: vec![],
    };
    POLICE.color_glyphs().get(GlyphId::new(glyphe))?.paint(LocationRef::default(), &mut t).ok()?;
    let (n, k) = (px as usize, k as usize);
    let source = t.calques.first()?.data();
    let mut rvba = vec![0; n * n * 4];
    for (i, o) in rvba.iter_mut().enumerate() {
        let (x, y, canal) = (i / 4 % n, i / 4 / n, i % 4);
        let somme: usize = (0..k * k).map(|j| source[((y * k + j / k) * n * k + x * k + j % k) * 4 + canal] as usize).sum();
        *o = (somme / (k * k)) as u8;
    }
    Some(ColorImage::from_rgba_premultiplied([n, n], &rvba))
}

struct Toile {
    calques: Vec<Pixmap>,
    modes: Vec<BlendMode>,
    repere: Vec<Transform>,
    masques: Vec<Mask>,
}

fn transfo(t: Transfo) -> Transform {
    Transform::from_row(t.xx, t.yx, t.xy, t.yy, t.dx, t.dy)
}

fn teinte(palette: u16, alpha: f32) -> Color {
    let mut c = PALETTE.get(palette as usize).copied().unwrap_or(Color::BLACK);
    c.apply_opacity(alpha.clamp(0.0, 1.0));
    c
}

fn pinceau(b: &Brush<'_>, t: Transform) -> Shader<'static> {
    let arrets = |l: &[ColorStop]| l.iter().map(|s| GradientStop::new(s.offset, teinte(s.palette_index, s.alpha))).collect();
    let pt = |p: &skrifa::raw::types::Point<f32>| Point::from_xy(p.x, p.y);
    let (degrade, l) = match b {
        Brush::Solid { palette_index, alpha } => return Shader::SolidColor(teinte(*palette_index, *alpha)),
        Brush::LinearGradient { p0, p1, color_stops, .. } => {
            (LinearGradient::new(pt(p0), pt(p1), arrets(color_stops), SpreadMode::Pad, t), color_stops)
        }
        Brush::RadialGradient { c0, r0, c1, r1, color_stops, .. } => {
            (RadialGradient::new(pt(c0), r0.max(0.0), pt(c1), r1.max(0.0), arrets(color_stops), SpreadMode::Pad, t), color_stops)
        }
        // Absent de cette police.
        Brush::SweepGradient { color_stops, .. } => (None, color_stops),
    };
    // Dégradé réduit à un point : sa dernière couleur remplit tout.
    degrade.unwrap_or_else(|| Shader::SolidColor(l.last().map_or(Color::TRANSPARENT, |s| teinte(s.palette_index, s.alpha))))
}

#[derive(Default)]
struct Trace(PathBuilder);

impl OutlinePen for Trace {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        self.0.quad_to(a, b, x, y);
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.0.cubic_to(a, b, c, d, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

fn contour(g: GlyphId) -> Option<Path> {
    let mut t = Trace::default();
    POLICE.outline_glyphs().get(g)?.draw(DrawSettings::unhinted(Size::unscaled(), LocationRef::default()), &mut t).ok()?;
    t.0.finish()
}

impl Toile {
    fn ici(&self) -> Transform {
        self.repere.last().copied().unwrap_or_default()
    }

    /// Copie du masque courant ; au départ, tout est visible.
    fn masque(&self) -> Option<Mask> {
        self.masques.last().cloned().or_else(|| {
            let mut m = Mask::new(self.calques[0].width(), self.calques[0].height())?;
            m.data_mut().fill(255);
            Some(m)
        })
    }
}

impl ColorPainter for Toile {
    fn push_transform(&mut self, t: Transfo) {
        self.repere.push(self.ici().pre_concat(transfo(t)));
    }

    fn pop_transform(&mut self) {
        self.repere.pop();
    }

    fn push_clip_glyph(&mut self, g: GlyphId) {
        let (t, Some(mut m)) = (self.ici(), self.masque()) else { return };
        match contour(g) {
            Some(p) => m.intersect_path(&p, FillRule::Winding, true, t),
            None => m.clear(),
        }
        self.masques.push(m);
    }

    fn push_clip_box(&mut self, _: BoundingBox<f32>) {
        // Simple indication d'étendue : on garde le masque courant, pour rester en phase avec `pop_clip`.
        self.masques.extend(self.masque());
    }

    fn pop_clip(&mut self) {
        self.masques.pop();
    }

    fn fill(&mut self, b: Brush<'_>) {
        let p = Paint { shader: pinceau(&b, self.ici()), ..Default::default() };
        let Some(c) = self.calques.last_mut() else { return };
        if let Some(r) = Rect::from_xywh(0.0, 0.0, c.width() as f32, c.height() as f32) {
            c.fill_rect(r, &p, Transform::identity(), self.masques.last());
        }
    }

    /// Chemin rapide de la quasi-totalité des formes : un contour rempli, sans masque à fabriquer.
    fn fill_glyph(&mut self, g: GlyphId, t: Option<Transfo>, b: Brush<'_>) {
        let Some(trace) = contour(g) else { return };
        let p = Paint { shader: pinceau(&b, t.map(transfo).unwrap_or_default()), anti_alias: true, ..Default::default() };
        let ici = self.ici();
        if let Some(c) = self.calques.last_mut() {
            c.fill_path(&trace, &p, FillRule::Winding, ici, self.masques.last());
        }
    }

    fn push_layer(&mut self, m: CompositeMode) {
        self.modes.push(match m {
            CompositeMode::SrcIn => BlendMode::SourceIn,
            CompositeMode::SoftLight => BlendMode::SoftLight,
            // Les autres modes n'apparaissent pas dans cette police.
            _ => BlendMode::SourceOver,
        });
        let (l, h) = (self.calques[0].width(), self.calques[0].height());
        self.calques.extend(Pixmap::new(l, h));
    }

    fn pop_layer(&mut self) {
        let (Some(haut), Some(blend_mode)) = (self.calques.pop(), self.modes.pop()) else { return };
        if let Some(c) = self.calques.last_mut() {
            let p = PixmapPaint { blend_mode, ..Default::default() };
            c.draw_pixmap(0, 0, haut.as_ref(), &p, Transform::identity(), self.masques.last());
        }
    }
}
