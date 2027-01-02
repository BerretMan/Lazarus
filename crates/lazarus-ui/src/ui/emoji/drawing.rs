//! Drawing of an emoji at the wanted size, from the Noto vector font (COLRv1 format). egui can only fill glyphs of a
//! single colour: so we make the image ourselves.
use eframe::egui::ColorImage;
use skrifa::color::{Brush, ColorPainter, ColorStop, CompositeMode, Transform as GlyphTransform};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::types::BoundingBox;
use skrifa::{FontRef, GlyphId, MetadataProvider};
use std::sync::LazyLock;
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LinearGradient, Mask, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Point, RadialGradient,
    Rect, Shader, SpreadMode, Transform,
};

static FONT: LazyLock<FontRef<'static>> =
    LazyLock::new(|| FontRef::new(include_bytes!("../../../assets/emoji/Noto-COLRv1.ttf")).expect("embedded font"));
static PALETTE: LazyLock<Vec<Color>> = LazyLock::new(|| {
    let palettes = FONT.color_palettes();
    palettes.get(0).map(|p| p.colors().iter().map(|c| Color::from_rgba8(c.red, c.green, c.blue, c.alpha)).collect()).unwrap_or_default()
});

/// In the font, a drawing takes a square of 1200 units, 37.5 to the right of the origin and 950 above the line.
const SIDE: f32 = 1200.0;
const LEFT: f32 = 37.5;
const TOP: f32 = 950.0;

/// Square image, `px` pixels on each side.
pub fn give_back(glyph: u32, px: u32) -> Option<ColorImage> {
    // When small, the edges of shapes that touch leave a fringe: we draw at double size, then average.
    let k = if px < 64 { 2 } else { 1 };
    let s = (px * k) as f32 / SIDE;
    let mut t = Canvas {
        layers: vec![Pixmap::new(px * k, px * k)?],
        modes: vec![],
        landmark: vec![Transform::from_row(s, 0.0, 0.0, -s, -LEFT * s, TOP * s)],
        hidden_ones: vec![],
    };
    FONT.color_glyphs().get(GlyphId::new(glyph))?.paint(LocationRef::default(), &mut t).ok()?;
    let (n, k) = (px as usize, k as usize);
    let source = t.layers.first()?.data();
    let mut rgba_bytes = vec![0; n * n * 4];
    for (i, o) in rgba_bytes.iter_mut().enumerate() {
        let (x, y, channel) = (i / 4 % n, i / 4 / n, i % 4);
        let sum: usize = (0..k * k).map(|j| source[((y * k + j / k) * n * k + x * k + j % k) * 4 + channel] as usize).sum();
        *o = (sum / (k * k)) as u8;
    }
    Some(ColorImage::from_rgba_premultiplied([n, n], &rgba_bytes))
}

struct Canvas {
    layers: Vec<Pixmap>,
    modes: Vec<BlendMode>,
    landmark: Vec<Transform>,
    hidden_ones: Vec<Mask>,
}

fn transform(t: GlyphTransform) -> Transform {
    Transform::from_row(t.xx, t.yx, t.xy, t.yy, t.dx, t.dy)
}

fn hue(palette: u16, alpha: f32) -> Color {
    let mut c = PALETTE.get(palette as usize).copied().unwrap_or(Color::BLACK);
    c.apply_opacity(alpha.clamp(0.0, 1.0));
    c
}

fn brush(b: &Brush<'_>, t: Transform) -> Shader<'static> {
    let halts = |l: &[ColorStop]| l.iter().map(|s| GradientStop::new(s.offset, hue(s.palette_index, s.alpha))).collect();
    let pt = |p: &skrifa::raw::types::Point<f32>| Point::from_xy(p.x, p.y);
    let (gradient, l) = match b {
        Brush::Solid { palette_index, alpha } => return Shader::SolidColor(hue(*palette_index, *alpha)),
        Brush::LinearGradient { p0, p1, color_stops, .. } => {
            (LinearGradient::new(pt(p0), pt(p1), halts(color_stops), SpreadMode::Pad, t), color_stops)
        }
        Brush::RadialGradient { c0, r0, c1, r1, color_stops, .. } => {
            (RadialGradient::new(pt(c0), r0.max(0.0), pt(c1), r1.max(0.0), halts(color_stops), SpreadMode::Pad, t), color_stops)
        }
        // Missing from this font.
        Brush::SweepGradient { color_stops, .. } => (None, color_stops),
    };
    // Gradient reduced to a point: its last colour fills everything.
    gradient.unwrap_or_else(|| Shader::SolidColor(l.last().map_or(Color::TRANSPARENT, |s| hue(s.palette_index, s.alpha))))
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

fn outline(g: GlyphId) -> Option<Path> {
    let mut t = Trace::default();
    FONT.outline_glyphs().get(g)?.draw(DrawSettings::unhinted(Size::unscaled(), LocationRef::default()), &mut t).ok()?;
    t.0.finish()
}

impl Canvas {
    fn here(&self) -> Transform {
        self.landmark.last().copied().unwrap_or_default()
    }

    /// Copy of the current mask; at first, everything is visible.
    fn hidden_one(&self) -> Option<Mask> {
        self.hidden_ones.last().cloned().or_else(|| {
            let mut m = Mask::new(self.layers[0].width(), self.layers[0].height())?;
            m.data_mut().fill(255);
            Some(m)
        })
    }
}

impl ColorPainter for Canvas {
    fn push_transform(&mut self, t: GlyphTransform) {
        self.landmark.push(self.here().pre_concat(transform(t)));
    }

    fn pop_transform(&mut self) {
        self.landmark.pop();
    }

    fn push_clip_glyph(&mut self, g: GlyphId) {
        let (t, Some(mut m)) = (self.here(), self.hidden_one()) else { return };
        match outline(g) {
            Some(p) => m.intersect_path(&p, FillRule::Winding, true, t),
            None => m.clear(),
        }
        self.hidden_ones.push(m);
    }

    fn push_clip_box(&mut self, _: BoundingBox<f32>) {
        // Mere indication of extent: we keep the current mask, to stay in step with `pop_clip`.
        self.hidden_ones.extend(self.hidden_one());
    }

    fn pop_clip(&mut self) {
        self.hidden_ones.pop();
    }

    fn fill(&mut self, b: Brush<'_>) {
        let p = Paint { shader: brush(&b, self.here()), ..Default::default() };
        let Some(c) = self.layers.last_mut() else { return };
        if let Some(r) = Rect::from_xywh(0.0, 0.0, c.width() as f32, c.height() as f32) {
            c.fill_rect(r, &p, Transform::identity(), self.hidden_ones.last());
        }
    }

    /// Fast path of almost all shapes: a filled outline, without a mask to make.
    fn fill_glyph(&mut self, g: GlyphId, t: Option<GlyphTransform>, b: Brush<'_>) {
        let Some(trace) = outline(g) else { return };
        let p = Paint { shader: brush(&b, t.map(transform).unwrap_or_default()), anti_alias: true, ..Default::default() };
        let here = self.here();
        if let Some(c) = self.layers.last_mut() {
            c.fill_path(&trace, &p, FillRule::Winding, here, self.hidden_ones.last());
        }
    }

    fn push_layer(&mut self, m: CompositeMode) {
        self.modes.push(match m {
            CompositeMode::SrcIn => BlendMode::SourceIn,
            CompositeMode::SoftLight => BlendMode::SoftLight,
            // The other modes don't appear in this font.
            _ => BlendMode::SourceOver,
        });
        let (l, h) = (self.layers[0].width(), self.layers[0].height());
        self.layers.extend(Pixmap::new(l, h));
    }

    fn pop_layer(&mut self) {
        let (Some(top), Some(blend_mode)) = (self.layers.pop(), self.modes.pop()) else { return };
        if let Some(c) = self.layers.last_mut() {
            let p = PixmapPaint { blend_mode, ..Default::default() };
            c.draw_pixmap(0, 0, top.as_ref(), &p, Transform::identity(), self.hidden_ones.last());
        }
    }
}
