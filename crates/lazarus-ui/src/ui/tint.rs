//! Derives a whole theme from two colours. Lightness comes from the first theme, in OKLCH: whatever the colours, the
//! contrasts stay those that have been checked.
use super::theme::Theme;

/// Lightness of each surface, dark then light, and how much of the tint it takes.
type Step = (f32, f32, f32, f32);

const BACKDROP: Step = (0.20, 0.965, 0.75, 0.25);
const PANEL_FILL: Step = (0.228, 0.983, 0.8, 0.12);
const CARD_FILL: Step = (0.272, 1.0, 1.0, 0.0);
const HOVER_FILL: Step = (0.31, 0.935, 1.1, 0.4);
const TRAIT: Step = (0.365, 0.838, 1.2, 0.8);
const FAINT_BORDER: Step = (0.29, 0.912, 1.0, 0.5);
const PRESS: Step = (0.354, 0.901, 1.2, 0.6);
const MUTED: Step = (0.765, 0.43, 0.7, 0.9);
const PALE: Step = (0.71, 0.49, 0.8, 0.9);

/// Hue of the seal, kept for the conversations encrypted by Lazarus. An accent stays away from it.
const SEAL: f32 = 335.0;
const AWAY: f32 = 32.0;

pub fn derive(name: &'static str, key: &'static str, surface: u32, accent: u32) -> Theme {
    let (_, c, h) = to_lch(surface);
    let chroma = c.min(0.055);
    let s = |(dark, light, a, b): Step| (from_lch(dark, chroma * a, h), from_lch(light, chroma * b, h));
    let (_, ac, mut ah) = to_lch(accent);
    let gap = (ah - SEAL + 540.0).rem_euclid(360.0) - 180.0;
    if ac > 0.04 && gap.abs() < AWAY {
        ah = SEAL + if gap < 0.0 { -AWAY } else { AWAY };
    }
    let ac = ac.min(0.19);
    Theme {
        name,
        key,
        backdrop: s(BACKDROP),
        panel_fill: s(PANEL_FILL),
        card_fill: s(CARD_FILL),
        hover_fill: s(HOVER_FILL),
        border: s(TRAIT),
        faint_border: s(FAINT_BORDER),
        press: s(PRESS),
        muted: s(MUTED),
        pale: s(PALE),
        wash: (from_lch(0.325, ac * 0.4, ah), from_lch(0.93, ac * 0.2, ah)),
        accent: (from_lch(0.78, ac, ah), from_lch(0.45, ac, ah)),
    }
}

pub fn under_white(c: u32) -> u32 {
    let (mut l, k, h) = to_lch(c & 0xFF_FFFF);
    let mut c = from_lch(l, k, h);
    while 1.05 / (luminance(c) + 0.05) < 3.2 && l > 0.1 {
        l -= 0.02;
        c = from_lch(l, k, h);
    }
    c
}

fn linear(v: u32) -> f32 {
    let v = (v & 0xFF) as f32 / 255.0;
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn luminance(c: u32) -> f32 {
    0.2126 * linear(c >> 16) + 0.7152 * linear(c >> 8) + 0.0722 * linear(c)
}

/// Lightness, chroma, hue in degrees.
fn to_lch(c: u32) -> (f32, f32, f32) {
    let (r, g, b) = (linear(c >> 16), linear(c >> 8), linear(c));
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    let a = 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s;
    let b = 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s;
    (0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0))
}

/// Less vivid if the screen can't show it.
fn from_lch(l: f32, c: f32, h: f32) -> u32 {
    let mut c = c;
    loop {
        let (a, b) = (c * h.to_radians().cos(), c * h.to_radians().sin());
        let x = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
        let y = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
        let z = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
        let rgb = [
            4.076_741_7 * x - 3.307_711_6 * y + 0.230_969_94 * z,
            -1.268_438 * x + 2.609_757_4 * y - 0.341_319_38 * z,
            -0.004_196_086_3 * x - 0.703_418_6 * y + 1.707_614_7 * z,
        ];
        if c < 0.002 || rgb.iter().all(|v| (-0.0005..=1.0005).contains(v)) {
            return rgb.iter().fold(0, |s, v| {
                let v = v.clamp(0.0, 1.0);
                let v = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
                s << 8 | (v * 255.0).round() as u32
            });
        }
        c -= 0.002;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ratio(a: u32, b: u32) -> f32 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// An extension can ask for anything: the text stays readable.
    #[test]
    fn every_colour_gives_a_readable_theme() {
        for n in 0..4096u32 {
            let c = (((n >> 8) & 15) * 17) << 16 | (((n >> 4) & 15) * 17) << 8 | ((n & 15) * 17);
            for t in [derive("", "", c, 0x7DB7FF), derive("", "", 0x202830, c), derive("", "", c, c)] {
                for (k, text) in
                    [(t.card_fill, (0xECF0F3, 0x15191D)), (t.backdrop, (0xECF0F3, 0x15191D)), (t.hover_fill, (0xECF0F3, 0x15191D))]
                {
                    for x in [text, t.muted, t.pale] {
                        assert!(ratio(x.0, k.0) >= 4.5 && ratio(x.1, k.1) >= 4.5, "{c:06X}");
                    }
                }
                for x in [(0xECF0F3, 0x15191D), t.muted, (0xE9A3D6, 0x8E2C74)] {
                    assert!(ratio(x.0, t.wash.0) >= 4.5 && ratio(x.1, t.wash.1) >= 4.5, "{c:06X} {:?} {x:?}", t.wash);
                }
                assert!(ratio(t.accent.0, t.card_fill.0) >= 4.5 && ratio(t.accent.1, t.card_fill.1) >= 4.5, "{c:06X}");
                assert!(ratio(t.accent.0, 0) >= 4.5 && ratio(t.accent.1, 0xFFFFFF) >= 4.5, "{c:06X}");
            }
            assert!(ratio(under_white(c), 0xFFFFFF) >= 3.0, "{c:06X}");
        }
    }

    #[test]
    fn same_colour_back() {
        for c in [0x7DB7FF, 0x000000, 0xFFFFFF, 0x0D7A5F, 0xFF0000] {
            let (l, k, h) = to_lch(c);
            let d = from_lch(l, k, h);
            assert!((0..3).all(|i| ((c >> (8 * i) & 255) as i32 - (d >> (8 * i) & 255) as i32).abs() <= 1), "{c:06X} {d:06X}");
        }
    }
}
