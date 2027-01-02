//! Bytes received from the network → pixels. Everything is bounded: a booby-trapped image must neither freeze the app
//! nor fill the memory.
use image::codecs::{gif::GifDecoder, jpeg::JpegEncoder, webp::WebPDecoder};
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage, imageops::FilterType};
use lazarus_core::model::MediaKind;
use openh264::OpenH264API;
use openh264::decoder::{DecodedYUV, Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;
use std::io::Cursor;

const MAX_SIDE: u32 = 12_000;
const MAX_MEMORY: u64 = 256 * 1024 * 1024;
/// Animations: enough for a 10 s loop at 30 images per second.
const IMAGES_MAX: usize = 300;
const PIXELS_ANIMATION: usize = 24_000_000;
const ANIMATION_SIDE: u32 = 320;

pub struct View {
    /// Images and their duration in seconds. Never empty; only one for a photo.
    pub images: Vec<(RgbaImage, f32)>,
}

type Res<T> = Result<T, String>;

fn limits() -> Limits {
    let mut l = Limits::default();
    l.max_image_width = Some(MAX_SIDE);
    l.max_image_height = Some(MAX_SIDE);
    l.max_alloc = Some(MAX_MEMORY);
    l
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn is_mp4(o: &[u8]) -> bool {
    o.get(4..8) == Some(b"ftyp")
}

fn reduce(i: RgbaImage, side: u32) -> RgbaImage {
    let (l, h) = i.dimensions();
    if l.max(h) <= side {
        return i;
    }
    DynamicImage::from(i).resize(side, side, FilterType::Triangle).into_rgba8()
}

/// `side`: largest side wanted. `animated`: keep all the images of an animation.
pub fn decoder(o: &[u8], side: u32, animated: bool) -> Res<View> {
    if is_mp4(o) {
        return mp4(o, if animated { side.min(ANIMATION_SIDE) } else { side }, animated);
    }
    if animated && let Some(v) = animation(o, side.min(ANIMATION_SIDE))? {
        return Ok(v);
    }
    Ok(View { images: vec![(reduce(still(o)?.into_rgba8(), side), 0.0)] })
}

fn still(o: &[u8]) -> Res<DynamicImage> {
    let mut r = ImageReader::new(Cursor::new(o)).with_guessed_format().map_err(text)?;
    r.limits(limits());
    let mut d = r.into_decoder().map_err(text)?;
    let direction = d.orientation().map_err(text)?;
    let mut i = DynamicImage::from_decoder(d).map_err(text)?;
    i.apply_orientation(direction);
    Ok(i)
}

/// `None`: this isn't an animation.
fn animation(o: &[u8], side: u32) -> Res<Option<View>> {
    let frames = match image::guess_format(o) {
        Ok(ImageFormat::Gif) => {
            let mut d = GifDecoder::new(Cursor::new(o)).map_err(text)?;
            d.set_limits(limits()).map_err(text)?;
            d.into_frames()
        }
        Ok(ImageFormat::WebP) => {
            let mut d = WebPDecoder::new(Cursor::new(o)).map_err(text)?;
            if !d.has_animation() {
                return Ok(None);
            }
            d.set_limits(limits()).map_err(text)?;
            d.into_frames()
        }
        _ => return Ok(None),
    };
    let (mut images, mut pixels) = (vec![], 0);
    for t in frames.take(IMAGES_MAX) {
        // A file damaged near the end can still be shown.
        let Ok(t) = t else { break };
        let (n, d) = t.delay().numer_denom_ms();
        let duration = n as f32 / d.max(1) as f32 / 1000.0;
        let i = reduce(t.into_buffer(), side);
        pixels += i.len() / 4;
        if pixels > PIXELS_ANIMATION {
            break;
        }
        // Like browsers: a missing or tiny duration counts as a tenth of a second.
        images.push((i, if duration < 0.02 { 0.1 } else { duration.min(10.0) }));
    }
    if images.is_empty() { Err("empty animation".into()) } else { Ok(Some(View { images })) }
}

/// H.264 track of an MP4.
pub struct Track {
    pub images: Vec<Frame>,
    /// Decoder settings, to give before any complete image.
    head_part: Vec<u8>,
    /// Bytes of the size placed before each block.
    prefix: usize,
    /// Quarter turns to the right to show it upright (phone video).
    pub quarters: u8,
    pub duration: f64,
}

pub struct Frame {
    beginning: u64,
    size: u64,
    /// Start of display, in seconds. Images are stored in decoding order, which may differ.
    pub instant: f64,
    pub duration: f64,
    /// Decodes by itself: it is possible to start there.
    pub complete: bool,
}

impl Track {
    pub fn read(o: &[u8]) -> Res<Self> {
        use re_mp4::StsdBoxContent;
        let m = re_mp4::Mp4::read_bytes(o).map_err(text)?;
        let (track, avcc) = m
            .tracks()
            .values()
            .find_map(|t| match &t.trak(&m).mdia.minf.stbl.stsd.contents {
                StsdBoxContent::Avc1(a) => Some((t, &a.avcc.contents)),
                _ => None,
            })
            .ok_or("video without an H.264 track")?;
        if u32::from(track.width) > 4096 || u32::from(track.height) > 4096 {
            return Err("video too large".into());
        }
        let mut head_part = vec![];
        for n in avcc.sequence_parameter_sets.iter().chain(&avcc.picture_parameter_sets) {
            head_part.extend_from_slice(&BEGINNING);
            head_part.extend_from_slice(&n.bytes);
        }
        let t = &track.trak(&m).tkhd.matrix;
        let quarters = match (t.a.signum(), t.b.signum(), t.c.signum(), t.d.signum()) {
            (0, 1, -1, 0) => 1,
            (-1, 0, 0, -1) => 2,
            (0, -1, 1, 0) => 3,
            _ => 0,
        };
        let images: Vec<Frame> = track
            .samples
            .iter()
            .map(|s| {
                let e = s.timescale.max(1) as f64;
                let (instant, duration) = (s.composition_timestamp as f64 / e, s.duration as f64 / e);
                Frame { beginning: s.offset, size: s.size, instant, duration, complete: s.is_sync }
            })
            .collect();
        let duration = images.iter().map(|i| i.instant + i.duration).fold(0.0, f64::max);
        Ok(Self { images, head_part, prefix: usize::from(avcc.length_size_minus_one & 3) + 1, quarters, duration })
    }

    /// Without flushing at each image: B images arrive out of order, the decoder must be able to hold some back.
    pub fn decoder() -> Res<Decoder> {
        let setting = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
        Decoder::with_api_config(OpenH264API::from_source(), setting).map_err(text)
    }

    /// Image `n` as the decoder wants it: start markers instead of sizes. `None`: truncated file.
    pub fn packet(&self, o: &[u8], n: usize) -> Option<Vec<u8>> {
        let t = self.images.get(n)?;
        let beginning = usize::try_from(t.beginning).ok()?;
        let mut block = o.get(beginning..beginning.checked_add(usize::try_from(t.size).ok()?)?)?;
        let mut packet = if n == 0 || t.complete { self.head_part.clone() } else { vec![] };
        while block.len() > self.prefix {
            let l = block[..self.prefix].iter().fold(0usize, |a, b| a << 8 | usize::from(*b));
            let Some(nal) = block.get(self.prefix..).and_then(|b| b.get(..l)) else { break };
            packet.extend_from_slice(&BEGINNING);
            packet.extend_from_slice(nal);
            block = &block[self.prefix + l..];
        }
        Some(packet)
    }

    /// Display times from image `n` on, in the order the decoder returns them.
    pub fn directive(&self, n: usize) -> Vec<(f64, f64)> {
        let mut l: Vec<_> = self.images[n..].iter().map(|i| (i.instant, i.duration)).collect();
        l.sort_by(|a, b| a.0.total_cmp(&b.0));
        l
    }
}

const BEGINNING: [u8; 4] = [0, 0, 0, 1];

/// Width, height and pixels; `None` if the size is absurd.
pub fn pixels(y: &DecodedYUV<'_>) -> Option<(usize, usize, Vec<u8>)> {
    let (l, h) = y.dimensions();
    if l == 0 || h == 0 || l > 4096 || h > 4096 {
        return None;
    }
    let mut b = vec![0; l * h * 4];
    y.write_rgba8(&mut b);
    Some((l, h, b))
}

/// H.264 MP4 only. `everything` false: the first image, as a thumbnail.
fn mp4(o: &[u8], side: u32, everything: bool) -> Res<View> {
    let track = Track::read(o)?;
    let mut d = Track::decoder()?;
    let directive = track.directive(0);
    let (mut images, mut total) = (vec![], 0);
    let mut add = |y: &DecodedYUV<'_>| -> bool {
        let Some((l, h, b)) = pixels(y) else { return false };
        let Some(i) = RgbaImage::from_raw(l as u32, h as u32, b) else { return false };
        let i = reduce(i, side);
        let i = match track.quarters {
            1 => image::imageops::rotate90(&i),
            2 => image::imageops::rotate180(&i),
            3 => image::imageops::rotate270(&i),
            _ => i,
        };
        total += i.len() / 4;
        let duration = directive.get(images.len()).map_or(0.04, |s| s.1 as f32).clamp(0.01, 10.0);
        images.push((i, duration));
        everything && images.len() < IMAGES_MAX && total < PIXELS_ANIMATION
    };
    let mut rest_part = true;
    for n in 0..track.images.len() {
        let Some(packet) = track.packet(o, n) else { break };
        if let Ok(Some(y)) = d.decode(&packet) {
            rest_part = add(&y);
        }
        if !rest_part {
            break;
        }
    }
    if rest_part && let Ok(remainder) = d.flush_remaining() {
        for y in &remainder {
            if !add(y) {
                break;
            }
        }
    }
    if images.is_empty() { Err("unreadable video".into()) } else { Ok(View { images }) }
}

pub struct Piece {
    pub bytes: Vec<u8>,
    pub kind: MediaKind,
    pub width: u32,
    pub height: u32,
}

/// A video leaves as it is, without what the device noted in it (GPS position, model).
fn film(o: &[u8]) -> Res<Piece> {
    let unreadable = "The video can't be read. Choose an MP4 file.";
    let m = re_mp4::Mp4::read_bytes(o).map_err(|_| unreadable)?;
    let t = m.tracks().values().find(|t| t.width > 0 && t.height > 0).ok_or(unreadable)?;
    let lying = t.trak(&m).tkhd.matrix.a == 0;
    let (l, h) = (u32::from(t.width), u32::from(t.height));
    let (width, height) = if lying { (h, l) } else { (l, h) };
    let mut bytes = o.to_vec();
    anonymize(&mut bytes, 0);
    Ok(Piece { bytes, kind: MediaKind::Video, width, height })
}

/// Makes the note boxes of an MP4 unreadable. Their place stays taken: the images of the film don't move.
fn anonymize(mut o: &mut [u8], depth: u8) {
    while o.len() >= 8 {
        let size = u32::from_be_bytes([o[0], o[1], o[2], o[3]]) as usize;
        let (head_part, size) = match size {
            0 => (8, o.len()),
            1 if o.len() >= 16 => (16, u64::from_be_bytes(std::array::from_fn(|i| o[8 + i])) as usize),
            n => (8, n),
        };
        if size < head_part || size > o.len() {
            return;
        }
        let (mailbox, rest_part) = o.split_at_mut(size);
        match &mailbox[4..8] {
            b"udta" | b"meta" => {
                mailbox[4..8].copy_from_slice(b"free");
                mailbox[head_part..].fill(0);
            }
            b"moov" | b"trak" if depth < 4 => anonymize(&mut mailbox[head_part..], depth + 1),
            _ => {}
        }
        o = rest_part;
    }
}

/// Prepares a file chosen by the user. A photo is encoded again: neither the GPS position nor the device model leaves.
/// `square`: crops at the centre to this size (profile photo).
pub fn prepare(o: &[u8], square: Option<u32>) -> Res<Piece> {
    let unreadable = |_| "This format isn't supported. Choose a JPEG, PNG, WebP or GIF image, or an MP4 video.".to_string();
    if is_mp4(o) {
        return if square.is_some() { Err("Choose an image, not a video.".into()) } else { film(o) };
    }
    if square.is_none()
        && let Some(v) = animation(o, ANIMATION_SIDE).map_err(unreadable)?
        && v.images.len() > 1
    {
        let (width, height) = ImageReader::new(Cursor::new(o)).with_guessed_format().map_err(text)?.into_dimensions().map_err(text)?;
        return Ok(Piece { bytes: o.to_vec(), kind: MediaKind::Gif, width, height });
    }
    let i = still(o).map_err(unreadable)?;
    let i = match square {
        Some(c) => i.resize_to_fill(c, c, FilterType::Lanczos3),
        None if i.width().max(i.height()) > 2048 => i.resize(2048, 2048, FilterType::Lanczos3),
        None => i,
    };
    let mut bytes = vec![];
    // There is no transparency in JPEG.
    let see_through = i.color().has_alpha() && i.to_rgba8().pixels().any(|p| p[3] < 255);
    if see_through && square.is_none() {
        i.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png).map_err(text)?;
    } else {
        i.to_rgb8().write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, 88)).map_err(text)?;
    }
    Ok(Piece { bytes, kind: MediaKind::Image, width: i.width(), height: i.height() })
}

/// Extension for saving, from the content and not from what the network says.
pub fn extension(o: &[u8]) -> &'static str {
    match image::guess_format(o) {
        Ok(ImageFormat::Jpeg) => "jpg",
        Ok(ImageFormat::Png) => "png",
        Ok(ImageFormat::Gif) => "gif",
        Ok(ImageFormat::WebP) => "webp",
        _ => lazarus_voice::extension(o).unwrap_or(if is_mp4(o) { "mp4" } else { "bin" }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIF: &[u8] = include_bytes!("../../lazarus-core/demo/anim.gif");
    const JPG: &[u8] = include_bytes!("../../lazarus-core/demo/photo.jpg");
    const MP4: &[u8] = include_bytes!("../tests/anim.mp4");

    #[test]
    fn gif_photo_and_mp4() {
        let v = decoder(GIF, 1024, true).unwrap();
        assert_eq!((v.images.len(), v.images[0].0.dimensions()), (8, (160, 120)));
        assert!((v.images[0].1 - 0.1).abs() < 0.001);
        assert_eq!(decoder(GIF, 1024, false).unwrap().images.len(), 1);
        assert_eq!(decoder(JPG, 240, true).unwrap().images[0].0.dimensions(), (240, 160));
        let v = decoder(MP4, 1024, true).unwrap();
        assert_eq!((v.images.len(), v.images[0].0.dimensions()), (8, (160, 120)));
        assert_eq!(decoder(MP4, 1024, false).unwrap().images.len(), 1);
        // Same colours as the original GIF, give or take the compression: midnight blue background.
        let p = v.images[0].0.get_pixel(150, 110);
        assert!(p[0].abs_diff(0x20) < 12 && p[2].abs_diff(0x3f) < 12, "{p:?}");
    }

    #[test]
    fn damaged_content_refused_without_panic() {
        for o in [&b""[..], b"bonjour", b"\0\0\0\x18ftypisom", &JPG[..200], &GIF[..20]] {
            assert!(decoder(o, 1024, true).is_err());
            assert!(prepare(o, None).is_err());
        }
        // Each truncation and a few wrong bytes: an error or an image, never a panic.
        for n in (0..MP4.len()).step_by(97) {
            let _ = decoder(&MP4[..n], 256, true);
            let mut b = MP4.to_vec();
            b[n] ^= 0xff;
            let _ = decoder(&b, 256, true);
        }
    }

    #[test]
    fn prepared_sending() {
        // EXIF “Make” slipped into the JPEG: it must not survive.
        let mut o = JPG[..2].to_vec();
        let exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x0f\x01\x02\0\x08\0\0\0\x1a\0\0\0\0\0\0\0SECRET1\0";
        o.extend_from_slice(&[0xff, 0xe1, 0, exif.len() as u8 + 2]);
        o.extend_from_slice(exif);
        o.extend_from_slice(&JPG[2..]);
        let p = prepare(&o, None).unwrap();
        assert_eq!((p.kind, p.width, p.height, extension(&p.bytes)), (MediaKind::Image, 480, 320, "jpg"));
        assert!(!p.bytes.windows(6).any(|w| w == b"SECRET"));
        let p = prepare(JPG, Some(256)).unwrap();
        assert_eq!((p.width, p.height), (256, 256));
        let p = prepare(GIF, None).unwrap();
        assert_eq!((p.kind, p.bytes.as_slice()), (MediaKind::Gif, GIF));
        // GPS position noted in the video: erased, without moving the images of the film.
        assert!(prepare(MP4, Some(256)).is_err());
        let carries = |o: &[u8], t: &[u8]| o.windows(t.len()).any(|w| w == t);
        assert!(carries(MP4, b"udta") && carries(MP4, b"Lavf"));
        let p = prepare(MP4, None).unwrap();
        assert_eq!((p.kind, p.width, p.height, p.bytes.len()), (MediaKind::Video, 160, 120, MP4.len()));
        assert!(!carries(&p.bytes, b"udta") && !carries(&p.bytes, b"Lavf"));
        assert_eq!(decoder(&p.bytes, 1024, true).unwrap().images.len(), 8);
    }
}
