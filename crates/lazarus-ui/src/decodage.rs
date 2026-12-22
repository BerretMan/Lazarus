//! Octets reçus du réseau → pixels. Tout est borné : une image piégée ne doit ni geler l'appli ni remplir la mémoire.
use image::codecs::{gif::GifDecoder, jpeg::JpegEncoder, webp::WebPDecoder};
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage, imageops::FilterType};
use lazarus_core::modele::Genre;
use openh264::OpenH264API;
use openh264::decoder::{Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;
use std::io::Cursor;

const COTE_MAX: u32 = 12_000;
const MEMOIRE_MAX: u64 = 256 * 1024 * 1024;
/// Animations : assez pour une boucle de 10 s à 30 images par seconde.
const IMAGES_MAX: usize = 300;
const PIXELS_ANIMATION: usize = 24_000_000;
const COTE_ANIMATION: u32 = 320;

pub struct Vue {
    /// Images et leur durée en secondes. Jamais vide ; une seule pour une photo.
    pub images: Vec<(RgbaImage, f32)>,
}

type Res<T> = Result<T, String>;

fn limites() -> Limits {
    let mut l = Limits::default();
    l.max_image_width = Some(COTE_MAX);
    l.max_image_height = Some(COTE_MAX);
    l.max_alloc = Some(MEMOIRE_MAX);
    l
}

fn texte(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub fn est_mp4(o: &[u8]) -> bool {
    o.get(4..8) == Some(b"ftyp")
}

fn reduire(i: RgbaImage, cote: u32) -> RgbaImage {
    let (l, h) = i.dimensions();
    if l.max(h) <= cote {
        return i;
    }
    DynamicImage::from(i).resize(cote, cote, FilterType::Triangle).into_rgba8()
}

/// `cote` : plus grand côté voulu. `anime` : garder toutes les images d'une animation.
pub fn decoder(o: &[u8], cote: u32, anime: bool) -> Res<Vue> {
    if est_mp4(o) {
        return mp4(o, if anime { cote.min(COTE_ANIMATION) } else { cote }, anime);
    }
    if anime && let Some(v) = animation(o, cote.min(COTE_ANIMATION))? {
        return Ok(v);
    }
    Ok(Vue { images: vec![(reduire(fixe(o)?.into_rgba8(), cote), 0.0)] })
}

fn fixe(o: &[u8]) -> Res<DynamicImage> {
    let mut r = ImageReader::new(Cursor::new(o)).with_guessed_format().map_err(texte)?;
    r.limits(limites());
    let mut d = r.into_decoder().map_err(texte)?;
    let sens = d.orientation().map_err(texte)?;
    let mut i = DynamicImage::from_decoder(d).map_err(texte)?;
    i.apply_orientation(sens);
    Ok(i)
}

/// `None` : ce n'est pas une animation.
fn animation(o: &[u8], cote: u32) -> Res<Option<Vue>> {
    let trames = match image::guess_format(o) {
        Ok(ImageFormat::Gif) => {
            let mut d = GifDecoder::new(Cursor::new(o)).map_err(texte)?;
            d.set_limits(limites()).map_err(texte)?;
            d.into_frames()
        }
        Ok(ImageFormat::WebP) => {
            let mut d = WebPDecoder::new(Cursor::new(o)).map_err(texte)?;
            if !d.has_animation() {
                return Ok(None);
            }
            d.set_limits(limites()).map_err(texte)?;
            d.into_frames()
        }
        _ => return Ok(None),
    };
    let (mut images, mut pixels) = (vec![], 0);
    for t in trames.take(IMAGES_MAX) {
        // Un fichier abîmé vers la fin reste montrable.
        let Ok(t) = t else { break };
        let (n, d) = t.delay().numer_denom_ms();
        let duree = n as f32 / d.max(1) as f32 / 1000.0;
        let i = reduire(t.into_buffer(), cote);
        pixels += i.len() / 4;
        if pixels > PIXELS_ANIMATION {
            break;
        }
        // Comme les navigateurs : une durée absente ou minuscule vaut un dixième de seconde.
        images.push((i, if duree < 0.02 { 0.1 } else { duree.min(10.0) }));
    }
    if images.is_empty() { Err("animation vide".into()) } else { Ok(Some(Vue { images })) }
}

/// MP4 H.264 seulement. `tout` faux : la première image, comme vignette.
fn mp4(o: &[u8], cote: u32, tout: bool) -> Res<Vue> {
    use re_mp4::StsdBoxContent;
    let m = re_mp4::Mp4::read_bytes(o).map_err(texte)?;
    let (piste, avcc) = m
        .tracks()
        .values()
        .find_map(|t| match &t.trak(&m).mdia.minf.stbl.stsd.contents {
            StsdBoxContent::Avc1(a) => Some((t, &a.avcc.contents)),
            _ => None,
        })
        .ok_or("vidéo sans piste H.264")?;
    if u32::from(piste.width) > 4096 || u32::from(piste.height) > 4096 {
        return Err("vidéo trop grande".into());
    }
    // Le MP4 préfixe chaque bloc de sa taille ; le décodeur veut des marqueurs de début, et les réglages en tête.
    const DEBUT: [u8; 4] = [0, 0, 0, 1];
    let mut tete = vec![];
    for n in avcc.sequence_parameter_sets.iter().chain(&avcc.picture_parameter_sets) {
        tete.extend_from_slice(&DEBUT);
        tete.extend_from_slice(&n.bytes);
    }
    let taille = usize::from(avcc.length_size_minus_one & 3) + 1;
    // Sans vidage à chaque image : les images B arrivent dans le désordre, le décodeur doit pouvoir en retenir.
    let reglage = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
    let mut d = Decoder::with_api_config(OpenH264API::from_source(), reglage).map_err(texte)?;
    // Durées dans l'ordre d'affichage, qui est aussi l'ordre de sortie du décodeur.
    let mut ordre: Vec<_> =
        piste.samples.iter().map(|s| (s.composition_timestamp, s.duration as f32 / s.timescale.max(1) as f32)).collect();
    ordre.sort_by_key(|s| s.0);
    let (mut images, mut pixels) = (vec![], 0);
    let mut ajouter = |y: &openh264::decoder::DecodedYUV<'_>| -> bool {
        let (l, h) = y.dimensions();
        if l == 0 || h == 0 || l > 4096 || h > 4096 {
            return false;
        }
        let mut b = vec![0; l * h * 4];
        y.write_rgba8(&mut b);
        let Some(i) = RgbaImage::from_raw(l as u32, h as u32, b) else { return false };
        let i = reduire(i, cote);
        pixels += i.len() / 4;
        let duree = ordre.get(images.len()).map_or(0.04, |s| s.1).clamp(0.01, 10.0);
        images.push((i, duree));
        tout && images.len() < IMAGES_MAX && pixels < PIXELS_ANIMATION
    };
    let mut suite = true;
    for (n, s) in piste.samples.iter().enumerate() {
        let debut = usize::try_from(s.offset).map_err(texte)?;
        let Some(mut bloc) = usize::try_from(s.size).ok().and_then(|t| debut.checked_add(t)).and_then(|fin| o.get(debut..fin)) else {
            break;
        };
        let mut paquet = if n == 0 { tete.clone() } else { vec![] };
        while bloc.len() > taille {
            let l = bloc[..taille].iter().fold(0usize, |a, b| a << 8 | usize::from(*b));
            let Some(nal) = bloc.get(taille..).and_then(|b| b.get(..l)) else { break };
            paquet.extend_from_slice(&DEBUT);
            paquet.extend_from_slice(nal);
            bloc = &bloc[taille + l..];
        }
        if let Ok(Some(y)) = d.decode(&paquet) {
            suite = ajouter(&y);
        }
        if !suite {
            break;
        }
    }
    if suite && let Ok(reste) = d.flush_remaining() {
        for y in &reste {
            if !ajouter(y) {
                break;
            }
        }
    }
    if images.is_empty() { Err("vidéo illisible".into()) } else { Ok(Vue { images }) }
}

pub struct Piece {
    pub octets: Vec<u8>,
    pub genre: Genre,
    pub largeur: u32,
    pub hauteur: u32,
}

/// Prépare un fichier choisi par l'utilisateur. Une photo est réencodée : ni position GPS ni modèle d'appareil ne partent.
/// `carre` : recadre au centre à cette taille (photo de profil).
pub fn preparer(o: &[u8], carre: Option<u32>) -> Res<Piece> {
    let illisible = |_| "Format non pris en charge. Choisissez une image JPEG, PNG, WebP ou GIF.".to_string();
    if est_mp4(o) {
        return Err("L'envoi de vidéos n'est pas encore possible.".into());
    }
    if carre.is_none()
        && let Some(v) = animation(o, COTE_ANIMATION).map_err(illisible)?
        && v.images.len() > 1
    {
        let (largeur, hauteur) = ImageReader::new(Cursor::new(o)).with_guessed_format().map_err(texte)?.into_dimensions().map_err(texte)?;
        return Ok(Piece { octets: o.to_vec(), genre: Genre::Gif, largeur, hauteur });
    }
    let i = fixe(o).map_err(illisible)?;
    let i = match carre {
        Some(c) => i.resize_to_fill(c, c, FilterType::Lanczos3),
        None if i.width().max(i.height()) > 2048 => i.resize(2048, 2048, FilterType::Lanczos3),
        None => i,
    };
    let mut octets = vec![];
    // La transparence n'existe pas en JPEG.
    let transparente = i.color().has_alpha() && i.to_rgba8().pixels().any(|p| p[3] < 255);
    if transparente && carre.is_none() {
        i.write_to(&mut Cursor::new(&mut octets), ImageFormat::Png).map_err(texte)?;
    } else {
        i.to_rgb8().write_with_encoder(JpegEncoder::new_with_quality(&mut octets, 88)).map_err(texte)?;
    }
    Ok(Piece { octets, genre: Genre::Image, largeur: i.width(), hauteur: i.height() })
}

/// Extension pour l'enregistrement, d'après le contenu et non d'après ce que dit le réseau.
pub fn extension(o: &[u8]) -> &'static str {
    match image::guess_format(o) {
        Ok(ImageFormat::Jpeg) => "jpg",
        Ok(ImageFormat::Png) => "png",
        Ok(ImageFormat::Gif) => "gif",
        Ok(ImageFormat::WebP) => "webp",
        _ if est_mp4(o) => "mp4",
        _ => "bin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIF: &[u8] = include_bytes!("../../lazarus-core/demo/anim.gif");
    const JPG: &[u8] = include_bytes!("../../lazarus-core/demo/photo.jpg");
    const MP4: &[u8] = include_bytes!("../tests/anim.mp4");

    #[test]
    fn gif_photo_et_mp4() {
        let v = decoder(GIF, 1024, true).unwrap();
        assert_eq!((v.images.len(), v.images[0].0.dimensions()), (8, (160, 120)));
        assert!((v.images[0].1 - 0.1).abs() < 0.001);
        assert_eq!(decoder(GIF, 1024, false).unwrap().images.len(), 1);
        assert_eq!(decoder(JPG, 240, true).unwrap().images[0].0.dimensions(), (240, 160));
        let v = decoder(MP4, 1024, true).unwrap();
        assert_eq!((v.images.len(), v.images[0].0.dimensions()), (8, (160, 120)));
        assert_eq!(decoder(MP4, 1024, false).unwrap().images.len(), 1);
        // Mêmes couleurs que le GIF d'origine, à la compression près : fond bleu nuit.
        let p = v.images[0].0.get_pixel(150, 110);
        assert!(p[0].abs_diff(0x20) < 12 && p[2].abs_diff(0x3f) < 12, "{p:?}");
    }

    #[test]
    fn contenu_abime_refuse_sans_paniquer() {
        for o in [&b""[..], b"bonjour", b"\0\0\0\x18ftypisom", &JPG[..200], &GIF[..20]] {
            assert!(decoder(o, 1024, true).is_err());
            assert!(preparer(o, None).is_err());
        }
        // Chaque troncature et quelques octets faux : une erreur ou une image, jamais une panique.
        for n in (0..MP4.len()).step_by(97) {
            let _ = decoder(&MP4[..n], 256, true);
            let mut b = MP4.to_vec();
            b[n] ^= 0xff;
            let _ = decoder(&b, 256, true);
        }
    }

    #[test]
    fn envoi_prepare() {
        // EXIF « Make » glissé dans le JPEG : il ne doit pas survivre.
        let mut o = JPG[..2].to_vec();
        let exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x0f\x01\x02\0\x08\0\0\0\x1a\0\0\0\0\0\0\0SECRET1\0";
        o.extend_from_slice(&[0xff, 0xe1, 0, exif.len() as u8 + 2]);
        o.extend_from_slice(exif);
        o.extend_from_slice(&JPG[2..]);
        let p = preparer(&o, None).unwrap();
        assert_eq!((p.genre, p.largeur, p.hauteur, extension(&p.octets)), (Genre::Image, 480, 320, "jpg"));
        assert!(!p.octets.windows(6).any(|w| w == b"SECRET"));
        let p = preparer(JPG, Some(256)).unwrap();
        assert_eq!((p.largeur, p.hauteur), (256, 256));
        let p = preparer(GIF, None).unwrap();
        assert_eq!((p.genre, p.octets.as_slice()), (Genre::Gif, GIF));
        assert!(preparer(MP4, None).is_err());
    }
}
