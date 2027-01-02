//! Animated GIF and WebP → silent H.264 MP4: the only animation WhatsApp can play in the conversation.
use image::{AnimationDecoder, DynamicImage, ImageFormat, RgbImage, imageops::FilterType};
use mp4::{AvcConfig, Bytes, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig, TrackType};
use openh264::OpenH264API;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, IntraFramePeriod, RateControlMode};
use openh264::formats::{RgbSliceU8, YUVBuffer};
use std::io::Cursor;

/// Bounds: a booby-trapped animation must neither freeze the app nor fill the memory.
const SIDE: u32 = 640;
const IMAGES: usize = 600;
const PIXELS: u64 = 120_000_000;
/// Clock of the film: the millisecond.
const SCALE: u32 = 1000;

/// `None`: not an animation, or conversion impossible.
pub fn convert(o: &[u8]) -> Option<Vec<u8>> {
    let mut film: Option<Editing> = None;
    let mut total = 0;
    for t in frames(o)?.take(IMAGES) {
        // A file damaged near the end can still be shown.
        let Ok(t) = t else { break };
        let (n, d) = t.delay().numer_denom_ms();
        // Like browsers: a missing or tiny duration counts as a tenth of a second.
        let duration = Some(n / d.max(1)).filter(|d| *d >= 20).unwrap_or(100).min(10_000);
        let image = t.into_buffer();
        total += u64::from(image.width()) * u64::from(image.height());
        if total > PIXELS {
            break;
        }
        let (l, h) = film.as_ref().map_or_else(|| size(image.width(), image.height()), |f| (f.width, f.height));
        let image = super::sending::on_white(&DynamicImage::from(image));
        let image = if image.dimensions() == (l, h) { image } else { image::imageops::resize(&image, l, h, FilterType::Triangle) };
        if film.is_none() {
            film = Some(Editing::is_new(l, h)?);
        }
        film.as_mut()?.add(&image, duration)?;
    }
    film?.finish()
}

type Frames<'a> = image::Frames<'a>;

fn frames(o: &[u8]) -> Option<Frames<'_>> {
    use image::ImageDecoder;
    let limits = super::sending::limits();
    match image::guess_format(o).ok()? {
        ImageFormat::Gif => {
            let mut d = image::codecs::gif::GifDecoder::new(Cursor::new(o)).ok()?;
            d.set_limits(limits).ok()?;
            Some(d.into_frames())
        }
        ImageFormat::WebP => {
            let mut d = image::codecs::webp::WebPDecoder::new(Cursor::new(o)).ok()?;
            d.set_limits(limits).ok()?;
            d.has_animation().then(|| d.into_frames())
        }
        _ => None,
    }
}

/// H.264 wants even sides; under 16 pixels, the encoder refuses.
fn size(l: u32, h: u32) -> (u32, u32) {
    let k = (f64::from(SIDE) / f64::from(l.max(h).max(1))).min(1.0);
    let side = |c: u32| ((f64::from(c) * k / 2.0).round() as u32 * 2).max(16);
    (side(l), side(h))
}

struct Editing {
    width: u32,
    height: u32,
    encoder: Encoder,
    /// Decoder settings, taken from the first image.
    sps: Vec<u8>,
    pps: Vec<u8>,
    images: Vec<(Vec<u8>, u32, bool)>,
}

impl Editing {
    fn is_new(width: u32, height: u32) -> Option<Self> {
        let setting = EncoderConfig::new()
            .rate_control_mode(RateControlMode::Off)
            .bitrate(BitRate::from_bps(2_000_000))
            // No image skipped: each has its duration.
            .skip_frames(false)
            .intra_frame_period(IntraFramePeriod::from_num_frames(60));
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), setting).ok()?;
        Some(Self { width, height, encoder, sps: vec![], pps: vec![], images: vec![] })
    }

    fn add(&mut self, i: &RgbImage, duration: u32) -> Option<()> {
        let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(i.as_raw(), (self.width as usize, self.height as usize)));
        let stream = self.encoder.encode(&yuv).ok()?;
        let (mut image, mut complete) = (vec![], false);
        for c in (0..stream.num_layers()).filter_map(|n| stream.layer(n)) {
            for nal in (0..c.nal_count()).filter_map(|n| c.nal_unit(n)) {
                // Start marker (00 00 01 or 00 00 00 01): an MP4 puts the size in its place.
                let nal = &nal[nal.iter().position(|b| *b == 1)? + 1..];
                match nal.first()? & 31 {
                    7 => self.sps = nal.to_vec(),
                    8 => self.pps = nal.to_vec(),
                    kind => {
                        complete |= kind == 5;
                        image.extend((nal.len() as u32).to_be_bytes());
                        image.extend(nal);
                    }
                }
            }
        }
        match self.images.last_mut() {
            _ if !image.is_empty() => self.images.push((image, duration, complete)),
            // Nothing new: the previous image stays on screen longer.
            Some(before) => before.1 += duration,
            None => return None,
        }
        Some(())
    }

    fn finish(self) -> Option<Vec<u8>> {
        if self.sps.is_empty() || self.pps.is_empty() {
            return None;
        }
        let mark = |m: &str| m.parse().ok();
        let c = Mp4Config {
            major_brand: mark("mp42")?,
            minor_version: 0,
            compatible_brands: vec![mark("mp42")?, mark("isom")?, mark("avc1")?],
            timescale: SCALE,
        };
        let mut w = Mp4Writer::write_start(Cursor::new(vec![]), &c).ok()?;
        let avc = AvcConfig { width: self.width as u16, height: self.height as u16, seq_param_set: self.sps, pic_param_set: self.pps };
        w.add_track(&TrackConfig {
            track_type: TrackType::Video,
            timescale: SCALE,
            language: "und".into(),
            media_conf: MediaConfig::AvcConfig(avc),
        })
        .ok()?;
        let mut instant = 0;
        for (o, duration, is_sync) in self.images {
            let s = Mp4Sample { start_time: instant, duration, rendering_offset: 0, is_sync, bytes: Bytes::from(o) };
            w.write_sample(1, &s).ok()?;
            instant += u64::from(duration);
        }
        w.write_end().ok()?;
        Some(w.into_writer().into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, Rgba, RgbaImage};
    use openh264::formats::YUVSource;

    /// Red, green, then transparent, of 50, 200 and 0 ms.
    fn gif(l: u32, h: u32) -> Vec<u8> {
        let mut s = vec![];
        let i = [([200, 0, 0, 255], 50), ([0, 200, 0, 255], 200), ([0, 0, 0, 0], 0)];
        let i = i.map(|(c, d)| Frame::from_parts(RgbaImage::from_pixel(l, h, Rgba(c)), 0, 0, Delay::from_numer_denom_ms(d, 1)));
        image::codecs::gif::GifEncoder::new(&mut s).encode_frames(i).unwrap();
        s
    }

    fn read_again(o: Vec<u8>) -> (Vec<u32>, Vec<[u8; 3]>) {
        let n = o.len() as u64;
        let mut m = mp4::Mp4Reader::read_header(Cursor::new(o), n).unwrap();
        let t = &m.tracks()[&1];
        let mut head_part = [&[0, 0, 0, 1], t.sequence_parameter_set().unwrap()].concat();
        head_part.extend([&[0, 0, 0, 1], t.picture_parameter_set().unwrap()].concat());
        let mut d = openh264::decoder::Decoder::new().unwrap();
        d.decode(&head_part).unwrap();
        let (mut durations, mut colors) = (vec![], vec![]);
        for i in 1..=m.sample_count(1).unwrap() {
            let s = m.read_sample(1, i).unwrap().unwrap();
            durations.push(s.duration);
            let (mut o, mut p) = (&s.bytes[..], vec![]);
            while let Some((l, rest_part)) = o.split_first_chunk::<4>() {
                let (nal, remainder) = rest_part.split_at(u32::from_be_bytes(*l) as usize);
                p.extend([0, 0, 0, 1]);
                p.extend(nal);
                o = remainder;
            }
            let y = d.decode(&p).unwrap().unwrap();
            let mut b = vec![0; y.dimensions().0 * y.dimensions().1 * 3];
            y.write_rgb8(&mut b);
            colors.push([b[0], b[1], b[2]]);
        }
        (durations, colors)
    }

    #[test]
    fn durations_colours_and_size_kept() {
        let f = convert(&gif(61, 40)).unwrap();
        let (durations, c) = read_again(f);
        assert_eq!(durations, [50, 200, 100]);
        for (seen, wanted_one) in c.iter().zip([[200, 0, 0], [0, 200, 0], [255, 255, 255]]) {
            assert!(seen.iter().zip(wanted_one).all(|(a, b)| a.abs_diff(b) < 25), "{seen:?} instead of {wanted_one:?}");
        }
    }

    #[test]
    fn large_one_reduced_tiny_one_enlarged() {
        assert_eq!((size(1280, 720), size(4, 3), size(500, 281)), ((640, 360), (16, 16), (500, 282)));
        assert!(convert(&gif(4, 3)).is_some());
        assert!(convert(b"GIF89a").is_none() && convert(b"").is_none());
    }

    #[test]
    fn real_gif() {
        let f = convert(include_bytes!("../../../lazarus-core/demo/anim.gif")).unwrap();
        assert!(read_again(f).0.len() > 1);
    }
}
