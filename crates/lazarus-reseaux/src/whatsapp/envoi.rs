//! Envois, un par un et dans l'ordre, sans bloquer la réception pendant qu'une image monte.
use super::medias::Medias;
use super::{DELAI, distant};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage};
use lazarus_core::connecteur::{Emetteur, Evenement};
use lazarus_core::modele::{Etat, Genre, Media};
use lazarus_core::pilote::echec;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use whatsapp_rust::Jid;
use whatsapp_rust::download::MediaType;
use whatsapp_rust::media::{self, DocumentOptions, ImageOptions, VideoOptions};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::webp;
use whatsapp_rust::waproto::whatsapp as wa;

const DELAI_MONTEE: Duration = Duration::from_secs(180);
/// Plus grand côté d'une photo envoyée.
const COTE: u32 = 2560;
const COTE_VIGNETTE: u32 = 100;

/// Message à envoyer. Abandonné (déconnexion, arrêt), il est marqué en échec au lieu de rester « en cours ».
pub struct Envoi {
    e: Emetteur,
    conv: String,
    texte: String,
    local: String,
    media: Option<Media>,
    fini: bool,
}

impl Drop for Envoi {
    fn drop(&mut self) {
        if !self.fini {
            echec(&self.e, std::mem::take(&mut self.conv), std::mem::take(&mut self.local));
        }
    }
}

impl Envoi {
    pub fn new(e: Emetteur, conv: String, texte: String, local: String, media: Option<Media>) -> Self {
        Self { e, conv, texte, local, media, fini: false }
    }

    async fn partir(mut self, m: &Medias) {
        match self.essayer(m).await {
            Ok(id) => {
                self.fini = true;
                let (conv, local) = (self.conv.clone(), self.local.clone());
                self.e.emettre(Evenement::Accuse { conv, local, distant: Some(id), etat: Etat::Envoye });
            }
            Err(Some(avis)) => self.e.emettre(Evenement::Avis(avis)),
            Err(None) => {}
        }
    }

    /// Erreur : ce qu'il faut dire en plus de l'échec affiché sur le message.
    async fn essayer(&self, m: &Medias) -> Result<String, Option<String>> {
        let j: Jid = self.conv.parse().map_err(|_| None)?;
        let msg = match &self.media {
            None => wa::Message::text(self.texte.clone()),
            Some(k) => self.joindre(m, k).await?,
        };
        match tokio::time::timeout(DELAI, m.client.send_message(j, msg)).await {
            Ok(Ok(r)) => Ok(distant(&r)),
            Ok(Err(x)) => Err(Some(format!("Message non envoyé : {x}"))),
            Err(_) => Err(None),
        }
    }

    async fn joindre(&self, m: &Medias, k: &Media) -> Result<wa::Message, Option<String>> {
        let dit = |t: &str| Some(t.to_string());
        let illisible = || dit("Fichier non envoyé : WhatsApp n'accepte ici que JPEG, PNG, WebP, GIF et MP4.");
        if m.freine() {
            return Err(dit("WhatsApp demande de ralentir : envoi de fichiers suspendu pour une heure."));
        }
        let (medias, nom) = (self.e.medias().clone(), k.fichier.clone().ok_or_else(illisible)?);
        let genre = k.genre;
        let pret = tokio::task::spawn_blocking(move || preparer(medias.lire(&nom).ok()?, genre)).await;
        let pret = pret.ok().flatten().ok_or_else(illisible)?;
        let monte = m.client.upload(pret.octets, pret.forme.type_media(), Default::default());
        let r = match tokio::time::timeout(DELAI_MONTEE, monte).await {
            Ok(Ok(r)) => r,
            Ok(Err(x)) => {
                m.noter(&x);
                return Err(dit("Fichier non envoyé : WhatsApp ne l'a pas accepté."));
            }
            Err(_) => return Err(dit("Fichier non envoyé : la connexion est trop lente.")),
        };
        Ok(message(r, pret.forme, pret.vignette, &self.texte, (k.largeur, k.hauteur)))
    }
}

pub async fn expedier(m: Arc<Medias>, mut file: mpsc::UnboundedReceiver<Envoi>) {
    while let Some(x) = file.recv().await {
        x.partir(&m).await;
    }
}

#[derive(Debug, PartialEq)]
pub enum Forme {
    Photo {
        largeur: u32,
        hauteur: u32,
    },
    Video {
        gif: bool,
    },
    /// Animation que WhatsApp ne sait montrer que convertie en MP4 : jointe telle quelle, elle reste animée.
    Fichier {
        mime: &'static str,
        nom: &'static str,
    },
}

impl Forme {
    fn type_media(&self) -> MediaType {
        match self {
            Forme::Photo { .. } => MediaType::Image,
            Forme::Video { gif: true } => MediaType::Gif,
            Forme::Video { gif: false } => MediaType::Video,
            Forme::Fichier { .. } => MediaType::Document,
        }
    }
}

pub struct Pret {
    pub octets: Vec<u8>,
    pub forme: Forme,
    pub vignette: Option<Vec<u8>>,
}

/// Le contenu décide du type, pas ce qui est annoncé. `None` : format non pris en charge.
pub fn preparer(octets: Vec<u8>, genre: Genre) -> Option<Pret> {
    if octets.get(4..8) == Some(b"ftyp") {
        let quicktime = octets.get(8..12) == Some(b"qt  ");
        return (!quicktime).then_some(Pret { octets, forme: Forme::Video { gif: genre == Genre::Gif }, vignette: None });
    }
    let (image, format) = decoder(&octets)?;
    let vignette = jpeg(&image.thumbnail(COTE_VIGNETTE, COTE_VIGNETTE), 60);
    let fichier = match format {
        ImageFormat::Gif if gif_anime(&octets) => Some(Forme::Fichier { mime: "image/gif", nom: "animation.gif" }),
        ImageFormat::WebP if webp::is_animated(&octets) => Some(Forme::Fichier { mime: "image/webp", nom: "animation.webp" }),
        _ => None,
    };
    if let Some(forme) = fichier {
        return Some(Pret { octets, forme, vignette });
    }
    // Toujours réencodée, même déjà en JPEG : la position GPS et le modèle de l'appareil ne partent pas.
    let image = if image.width().max(image.height()) > COTE { image.thumbnail(COTE, COTE) } else { image };
    let forme = Forme::Photo { largeur: image.width(), hauteur: image.height() };
    Some(Pret { octets: jpeg(&image, 88)?, forme, vignette })
}

fn limites() -> Limits {
    let mut l = Limits::default();
    (l.max_image_width, l.max_image_height) = (Some(16_384), Some(16_384));
    l
}

fn decoder(octets: &[u8]) -> Option<(DynamicImage, ImageFormat)> {
    let mut l = ImageReader::new(Cursor::new(octets)).with_guessed_format().ok()?;
    l.limits(limites());
    let format = l.format()?;
    let mut d = l.into_decoder().ok()?;
    let sens = d.orientation().ok();
    let mut image = DynamicImage::from_decoder(d).ok()?;
    if let Some(s) = sens {
        image.apply_orientation(s);
    }
    Some((image, format))
}

fn gif_anime(octets: &[u8]) -> bool {
    use image::AnimationDecoder;
    let Ok(mut d) = image::codecs::gif::GifDecoder::new(Cursor::new(octets)) else { return false };
    d.set_limits(limites()).is_ok() && d.into_frames().take(2).filter(Result::is_ok).count() == 2
}

/// Le JPEG n'a pas de transparence : fond blanc, sinon elle deviendrait noire.
fn jpeg(image: &DynamicImage, qualite: u8) -> Option<Vec<u8>> {
    let opaque: RgbImage = if image.color().has_alpha() {
        let i = image.to_rgba8();
        RgbImage::from_fn(i.width(), i.height(), |x, y| {
            let [r, v, b, a] = i.get_pixel(x, y).0;
            let sur_blanc = |c: u8| ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a))) / 255) as u8;
            image::Rgb([sur_blanc(r), sur_blanc(v), sur_blanc(b)])
        })
    } else {
        image.to_rgb8()
    };
    let mut s = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut s, qualite).encode_image(&opaque).ok()?;
    Some(s)
}

fn message(
    r: whatsapp_rust::upload::UploadResponse,
    forme: Forme,
    vignette: Option<Vec<u8>>,
    legende: &str,
    annonce: (u32, u32),
) -> wa::Message {
    let legende = Some(legende.to_string()).filter(|t| !t.is_empty());
    match forme {
        Forme::Photo { largeur, hauteur } => {
            let mut o = ImageOptions::default();
            (o.caption, o.jpeg_thumbnail) = (legende, vignette);
            let mut m = media::image_message(r, o);
            m.image_message.modify(|i| (i.width, i.height) = (Some(largeur), Some(hauteur)));
            m
        }
        Forme::Video { gif } => {
            let mut o = VideoOptions::default();
            (o.caption, o.gif_playback) = (legende, gif.then_some(true));
            let mut m = media::video_message(r, o);
            if annonce.0 > 0 && annonce.1 > 0 {
                m.video_message.modify(|v| (v.width, v.height) = (Some(annonce.0), Some(annonce.1)));
            }
            m
        }
        Forme::Fichier { mime, nom } => {
            let mut o = DocumentOptions::default();
            (o.caption, o.jpeg_thumbnail) = (legende, vignette);
            (o.mimetype, o.file_name) = (Some(mime.into()), Some(nom.into()));
            media::document_message(r, o)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, Rgba, RgbaImage};
    use lazarus_core::modele::Reseau;

    fn uni(l: u32, h: u32, p: [u8; 4]) -> DynamicImage {
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(l, h, Rgba(p)))
    }

    fn coder(i: &DynamicImage, f: ImageFormat) -> Vec<u8> {
        let mut s = Cursor::new(vec![]);
        i.write_to(&mut s, f).unwrap();
        s.into_inner()
    }

    fn gif(images: usize) -> Vec<u8> {
        let mut s = vec![];
        let i = (0..images)
            .map(|n| Frame::from_parts(uni(8, 6, [n as u8 * 90, 0, 0, 255]).into_rgba8(), 0, 0, Delay::from_numer_denom_ms(100, 1)));
        image::codecs::gif::GifEncoder::new(&mut s).encode_frames(i).unwrap();
        s
    }

    #[test]
    fn photo_reencodee_en_jpeg_opaque() {
        for f in [ImageFormat::Png, ImageFormat::WebP] {
            let p = preparer(coder(&uni(300, 200, [0, 0, 0, 0]), f), Genre::Image).unwrap();
            assert_eq!(p.forme, Forme::Photo { largeur: 300, hauteur: 200 });
            assert_eq!(image::guess_format(&p.octets).unwrap(), ImageFormat::Jpeg);
            // Transparent devient blanc.
            assert!(image::load_from_memory(&p.octets).unwrap().to_rgb8().get_pixel(5, 5).0.iter().all(|c| *c > 250));
            let v = image::load_from_memory(&p.vignette.unwrap()).unwrap();
            assert_eq!(v.width(), COTE_VIGNETTE);
        }
    }

    #[test]
    fn exif_applique_puis_retire() {
        // JPEG 40x20 avec un bloc EXIF « tourner de 90° » : il doit partir redressé et sans métadonnées.
        let nu = jpeg(&uni(40, 20, [9, 9, 9, 255]), 80).unwrap();
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
        let mut o = vec![0xFF, 0xD8, 0xFF, 0xE1];
        o.extend(((exif.len() + 2) as u16).to_be_bytes());
        o.append(&mut exif);
        o.extend(&nu[2..]);
        let p = preparer(o, Genre::Image).unwrap();
        assert_eq!(p.forme, Forme::Photo { largeur: 20, hauteur: 40 });
        assert!(!p.octets.windows(4).any(|w| w == b"Exif"));
    }

    #[test]
    fn photo_trop_grande_reduite() {
        let p = preparer(coder(&uni(COTE * 2, 100, [1, 2, 3, 255]), ImageFormat::Png), Genre::Image).unwrap();
        assert_eq!(p.forme, Forme::Photo { largeur: COTE, hauteur: 50 });
    }

    #[test]
    fn gif_et_video() {
        let anime = gif(2);
        let p = preparer(anime.clone(), Genre::Gif).unwrap();
        assert_eq!(p.forme, Forme::Fichier { mime: "image/gif", nom: "animation.gif" });
        assert!(p.octets == anime && p.vignette.is_some());
        assert!(matches!(preparer(gif(1), Genre::Gif).unwrap().forme, Forme::Photo { .. }));
        let mp4 = b"\0\0\0\x18ftypmp42....".to_vec();
        assert_eq!(preparer(mp4.clone(), Genre::Gif).unwrap().forme, Forme::Video { gif: true });
        assert_eq!(preparer(mp4, Genre::Video).unwrap().forme, Forme::Video { gif: false });
        assert!(preparer(b"\0\0\0\x18ftypqt  ....".to_vec(), Genre::Video).is_none());
        assert!(preparer(b"pas une image".to_vec(), Genre::Image).is_none());
        // Coupée en route : refusée, pas envoyée à moitié.
        assert!(preparer(coder(&uni(90, 90, [1, 2, 3, 255]), ImageFormat::Png)[..60].to_vec(), Genre::Image).is_none());
    }

    #[test]
    fn envoi_abandonne_signale() {
        let (tx, rx) = std::sync::mpsc::channel();
        let e = Emetteur::new(Reseau::WhatsApp, tx, Arc::new(|| {}));
        drop(Envoi::new(e, "c".into(), "t".into(), "l".into(), None));
        let attendu = Evenement::Accuse { conv: "c".into(), local: "l".into(), distant: None, etat: Etat::Echec };
        assert_eq!(rx.try_iter().map(|(_, e)| e).collect::<Vec<_>>(), [attendu]);
    }
}
