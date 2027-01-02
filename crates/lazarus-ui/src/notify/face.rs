//! Round image of a notification: the person's photo, or their initials on a coloured disc.
use crate::decoding;
use crate::ui::gallery::{hue, initials};
use image::RgbaImage;
use image::imageops::{self, FilterType};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, MetadataProvider};
use std::path::PathBuf;
use std::time::Duration;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};

const SIDE: u32 = 128;

/// In-memory folder when the system offers one: these faces don't have to stay on the disk.
fn folder() -> Option<PathBuf> {
    let d = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir()).or_else(lazarus_core::platform::cache_dir)?;
    let d = d.join("lazarus-notifications");
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(&d).ok()?;
    Some(d)
}

/// Removes the images of past days. Another Lazarus window may still be using the recent ones.
pub fn clean_up() {
    for f in folder().and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten() {
        let old_man =
            f.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > Duration::from_secs(86_400));
        if old_man && f.path().extension().is_some_and(|e| e == "png") {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// Same face, same file: the system may read it again as long as the notification is shown.
pub fn prepare(name: &str, photo: Option<&[u8]>) -> Option<PathBuf> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    (name, photo).hash(&mut h);
    let f = folder()?.join(format!("{:016x}.png", h.finish()));
    if !f.exists() {
        let i = photo.and_then(disc).or_else(|| letters(name))?;
        let mut o = std::io::Cursor::new(vec![]);
        i.write_to(&mut o, image::ImageFormat::Png).ok()?;
        lazarus_core::folders::write_private(&f, o.get_ref()).ok()?;
    }
    Some(f)
}

/// Photo cropped at the centre, cut round.
fn disc(o: &[u8]) -> Option<RgbaImage> {
    let (i, _) = decoding::decoder(o, 2 * SIDE, false).ok()?.images.into_iter().next()?;
    let c = i.width().min(i.height());
    let i = imageops::crop_imm(&i, (i.width() - c) / 2, (i.height() - c) / 2, c, c).to_image();
    let mut i = imageops::resize(&i, SIDE, SIDE, FilterType::Triangle);
    let r = SIDE as f32 / 2.0;
    for (x, y, p) in i.enumerate_pixels_mut() {
        let d = (x as f32 + 0.5 - r).hypot(y as f32 + 0.5 - r);
        p.0[3] = (f32::from(p.0[3]) * (r - d).clamp(0.0, 1.0)) as u8;
    }
    Some(i)
}

struct Trace(PathBuilder, f32);

impl OutlinePen for Trace {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x + self.1, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x + self.1, y);
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        self.0.quad_to(a + self.1, b, x + self.1, y);
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.0.cubic_to(a + self.1, b, c + self.1, d, x + self.1, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

fn letters(name: &str) -> Option<RgbaImage> {
    let font = FontRef::new(include_bytes!("../../assets/fonts/sg.ttf")).ok()?;
    let size = Size::new(SIDE as f32 * 0.42);
    let (advances, contours) = (font.glyph_metrics(size, LocationRef::default()), font.outline_glyphs());
    let mut t = Trace(PathBuilder::new(), 0.0);
    // A script missing from the font only leaves the disc: better than an empty square.
    for g in initials(name).chars().filter_map(|c| font.charmap().map(c)) {
        if let Some(o) = contours.get(g) {
            let _ = o.draw(DrawSettings::unhinted(size, LocationRef::default()), &mut t);
        }
        t.1 += advances.advance_width(g).unwrap_or_default();
    }
    let mut canvas = Pixmap::new(SIDE, SIDE)?;
    let (r, mut p) = (SIDE as f32 / 2.0, Paint { anti_alias: true, ..Default::default() });
    let c = hue(name);
    p.set_color_rgba8(c.r(), c.g(), c.b(), 255);
    canvas.fill_path(&PathBuilder::from_circle(r, r, r)?, &p, FillRule::Winding, Transform::identity(), None);
    if let Some(l) = t.0.finish() {
        let b = l.bounds();
        p.set_color_rgba8(255, 255, 255, 255);
        let centre = Transform::from_row(1.0, 0.0, 0.0, -1.0, r - (b.left() + b.right()) / 2.0, r + (b.top() + b.bottom()) / 2.0);
        canvas.fill_path(&l, &p, FillRule::Winding, centre, None);
    }
    let o = canvas.pixels().iter().flat_map(|p| {
        let c = p.demultiply();
        [c.red(), c.green(), c.blue(), c.alpha()]
    });
    RgbaImage::from_raw(SIDE, SIDE, o.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disc_and_initials() {
        let whites = |i: &RgbaImage| i.pixels().filter(|p| p.0 == [255; 4]).count();
        let (i, empty) = (letters("Camille Durand").unwrap(), letters("美咲").unwrap());
        for i in [&i, &empty] {
            assert_eq!((i.get_pixel(0, 0).0[3], i.get_pixel(64, 4).0[3]), (0, 255), "round, transparent corners");
        }
        assert!(whites(&i) > 300 && whites(&empty) == 0);
    }

    #[test]
    fn round_photo() {
        let i = disc(include_bytes!("../../../lazarus-core/demo/photo.jpg")).unwrap();
        assert_eq!(i.dimensions(), (SIDE, SIDE));
        assert_eq!((i.get_pixel(0, 0).0[3], i.get_pixel(64, 64).0[3]), (0, 255));
        assert!(disc(b"not an image").is_none());
    }
}
