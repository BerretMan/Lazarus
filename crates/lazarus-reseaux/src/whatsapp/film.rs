//! GIF et WebP animés → MP4 H.264 muet : la seule animation que WhatsApp sache jouer dans la conversation.
use image::{AnimationDecoder, DynamicImage, ImageFormat, RgbImage, imageops::FilterType};
use mp4::{AvcConfig, Bytes, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig, TrackType};
use openh264::OpenH264API;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, IntraFramePeriod, RateControlMode};
use openh264::formats::{RgbSliceU8, YUVBuffer};
use std::io::Cursor;

/// Bornes : une animation piégée ne doit ni geler l'appli ni remplir la mémoire.
const COTE: u32 = 640;
const IMAGES: usize = 600;
const PIXELS: u64 = 120_000_000;
/// Horloge du film : la milliseconde.
const ECHELLE: u32 = 1000;

/// `None` : pas une animation, ou conversion impossible.
pub fn convertir(o: &[u8]) -> Option<Vec<u8>> {
    let mut film: Option<Montage> = None;
    let mut total = 0;
    for t in trames(o)?.take(IMAGES) {
        // Un fichier abîmé vers la fin reste montrable.
        let Ok(t) = t else { break };
        let (n, d) = t.delay().numer_denom_ms();
        // Comme les navigateurs : une durée absente ou minuscule vaut un dixième de seconde.
        let duree = Some(n / d.max(1)).filter(|d| *d >= 20).unwrap_or(100).min(10_000);
        let image = t.into_buffer();
        total += u64::from(image.width()) * u64::from(image.height());
        if total > PIXELS {
            break;
        }
        let (l, h) = film.as_ref().map_or_else(|| taille(image.width(), image.height()), |f| (f.largeur, f.hauteur));
        let image = super::envoi::sur_blanc(&DynamicImage::from(image));
        let image = if image.dimensions() == (l, h) { image } else { image::imageops::resize(&image, l, h, FilterType::Triangle) };
        if film.is_none() {
            film = Some(Montage::nouveau(l, h)?);
        }
        film.as_mut()?.ajouter(&image, duree)?;
    }
    film?.finir()
}

type Trames<'a> = image::Frames<'a>;

fn trames(o: &[u8]) -> Option<Trames<'_>> {
    use image::ImageDecoder;
    let limites = super::envoi::limites();
    match image::guess_format(o).ok()? {
        ImageFormat::Gif => {
            let mut d = image::codecs::gif::GifDecoder::new(Cursor::new(o)).ok()?;
            d.set_limits(limites).ok()?;
            Some(d.into_frames())
        }
        ImageFormat::WebP => {
            let mut d = image::codecs::webp::WebPDecoder::new(Cursor::new(o)).ok()?;
            d.set_limits(limites).ok()?;
            d.has_animation().then(|| d.into_frames())
        }
        _ => None,
    }
}

/// H.264 veut des côtés pairs ; en dessous de 16 pixels, l'encodeur refuse.
fn taille(l: u32, h: u32) -> (u32, u32) {
    let k = (f64::from(COTE) / f64::from(l.max(h).max(1))).min(1.0);
    let cote = |c: u32| ((f64::from(c) * k / 2.0).round() as u32 * 2).max(16);
    (cote(l), cote(h))
}

struct Montage {
    largeur: u32,
    hauteur: u32,
    encodeur: Encoder,
    /// Réglages du décodeur, pris dans la première image.
    sps: Vec<u8>,
    pps: Vec<u8>,
    images: Vec<(Vec<u8>, u32, bool)>,
}

impl Montage {
    fn nouveau(largeur: u32, hauteur: u32) -> Option<Self> {
        let reglage = EncoderConfig::new()
            .rate_control_mode(RateControlMode::Off)
            .bitrate(BitRate::from_bps(2_000_000))
            // Aucune image sautée : chacune a sa durée.
            .skip_frames(false)
            .intra_frame_period(IntraFramePeriod::from_num_frames(60));
        let encodeur = Encoder::with_api_config(OpenH264API::from_source(), reglage).ok()?;
        Some(Self { largeur, hauteur, encodeur, sps: vec![], pps: vec![], images: vec![] })
    }

    fn ajouter(&mut self, i: &RgbImage, duree: u32) -> Option<()> {
        let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(i.as_raw(), (self.largeur as usize, self.hauteur as usize)));
        let flux = self.encodeur.encode(&yuv).ok()?;
        let (mut image, mut complete) = (vec![], false);
        for c in (0..flux.num_layers()).filter_map(|n| flux.layer(n)) {
            for nal in (0..c.nal_count()).filter_map(|n| c.nal_unit(n)) {
                // Marqueur de début (00 00 01 ou 00 00 00 01) : un MP4 met la taille à la place.
                let nal = &nal[nal.iter().position(|b| *b == 1)? + 1..];
                match nal.first()? & 31 {
                    7 => self.sps = nal.to_vec(),
                    8 => self.pps = nal.to_vec(),
                    genre => {
                        complete |= genre == 5;
                        image.extend((nal.len() as u32).to_be_bytes());
                        image.extend(nal);
                    }
                }
            }
        }
        match self.images.last_mut() {
            _ if !image.is_empty() => self.images.push((image, duree, complete)),
            // Rien de neuf : l'image d'avant reste affichée plus longtemps.
            Some(avant) => avant.1 += duree,
            None => return None,
        }
        Some(())
    }

    fn finir(self) -> Option<Vec<u8>> {
        if self.sps.is_empty() || self.pps.is_empty() {
            return None;
        }
        let marque = |m: &str| m.parse().ok();
        let c = Mp4Config {
            major_brand: marque("mp42")?,
            minor_version: 0,
            compatible_brands: vec![marque("mp42")?, marque("isom")?, marque("avc1")?],
            timescale: ECHELLE,
        };
        let mut w = Mp4Writer::write_start(Cursor::new(vec![]), &c).ok()?;
        let avc = AvcConfig { width: self.largeur as u16, height: self.hauteur as u16, seq_param_set: self.sps, pic_param_set: self.pps };
        w.add_track(&TrackConfig {
            track_type: TrackType::Video,
            timescale: ECHELLE,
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

    /// Rouge, vert, puis transparent, de 50, 200 et 0 ms.
    fn gif(l: u32, h: u32) -> Vec<u8> {
        let mut s = vec![];
        let i = [([200, 0, 0, 255], 50), ([0, 200, 0, 255], 200), ([0, 0, 0, 0], 0)];
        let i = i.map(|(c, d)| Frame::from_parts(RgbaImage::from_pixel(l, h, Rgba(c)), 0, 0, Delay::from_numer_denom_ms(d, 1)));
        image::codecs::gif::GifEncoder::new(&mut s).encode_frames(i).unwrap();
        s
    }

    fn relire(o: Vec<u8>) -> (Vec<u32>, Vec<[u8; 3]>) {
        let n = o.len() as u64;
        let mut m = mp4::Mp4Reader::read_header(Cursor::new(o), n).unwrap();
        let t = &m.tracks()[&1];
        let mut tete = [&[0, 0, 0, 1], t.sequence_parameter_set().unwrap()].concat();
        tete.extend([&[0, 0, 0, 1], t.picture_parameter_set().unwrap()].concat());
        let mut d = openh264::decoder::Decoder::new().unwrap();
        d.decode(&tete).unwrap();
        let (mut durees, mut couleurs) = (vec![], vec![]);
        for i in 1..=m.sample_count(1).unwrap() {
            let s = m.read_sample(1, i).unwrap().unwrap();
            durees.push(s.duration);
            let (mut o, mut p) = (&s.bytes[..], vec![]);
            while let Some((l, suite)) = o.split_first_chunk::<4>() {
                let (nal, reste) = suite.split_at(u32::from_be_bytes(*l) as usize);
                p.extend([0, 0, 0, 1]);
                p.extend(nal);
                o = reste;
            }
            let y = d.decode(&p).unwrap().unwrap();
            let mut b = vec![0; y.dimensions().0 * y.dimensions().1 * 3];
            y.write_rgb8(&mut b);
            couleurs.push([b[0], b[1], b[2]]);
        }
        (durees, couleurs)
    }

    #[test]
    fn durees_couleurs_et_taille_gardees() {
        let f = convertir(&gif(61, 40)).unwrap();
        let (durees, c) = relire(f);
        assert_eq!(durees, [50, 200, 100]);
        for (vu, voulu) in c.iter().zip([[200, 0, 0], [0, 200, 0], [255, 255, 255]]) {
            assert!(vu.iter().zip(voulu).all(|(a, b)| a.abs_diff(b) < 25), "{vu:?} au lieu de {voulu:?}");
        }
    }

    #[test]
    fn grande_reduite_minuscule_agrandie() {
        assert_eq!((taille(1280, 720), taille(4, 3), taille(500, 281)), ((640, 360), (16, 16), (500, 282)));
        assert!(convertir(&gif(4, 3)).is_some());
        assert!(convertir(b"GIF89a").is_none() && convertir(b"").is_none());
    }

    #[test]
    fn vrai_gif() {
        let f = convertir(include_bytes!("../../../lazarus-core/demo/anim.gif")).unwrap();
        assert!(relire(f).0.len() > 1);
    }
}
