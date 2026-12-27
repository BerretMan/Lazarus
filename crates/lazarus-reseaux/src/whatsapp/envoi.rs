//! Envois, un par un et dans l'ordre, sans bloquer la réception pendant qu'une image monte.
use super::medias::Medias;
use super::registre::{Acteur, Fiche, Geste, Partage};
use super::{DELAI, distant, film};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage};
use lazarus_core::connecteur::{Emetteur, Evenement};
use lazarus_core::modele::{Etat, Genre, Media, maintenant};
use lazarus_core::pilote::echec;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use whatsapp_rust::download::MediaType;
use whatsapp_rust::media::{self, AudioOptions, DocumentOptions, ImageOptions, VideoOptions};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::types::message_ref::{MessageId, MessageRef};
use whatsapp_rust::wacore::webp;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::{EditRequest, Jid, SendError, SendResult};

const DELAI_MONTEE: Duration = Duration::from_secs(180);
/// Plus grand côté d'une photo envoyée.
const COTE: u32 = 2560;
const COTE_VIGNETTE: u32 = 100;

/// Envoyé plus tard, WhatsApp refuse la modification, ou les autres l'ignorent sans le dire.
const DELAI_MODIFIER: i64 = 15 * 60;
const DELAI_SUPPRIMER: i64 = 60 * 3600;

pub enum Quoi {
    Message { texte: String, local: String, media: Option<Media> },
    Reagir { id: String, emoji: String },
    Supprimer { id: String },
    Modifier { id: String, texte: String },
}

/// Ordre à exécuter. Abandonné (déconnexion, arrêt), il est signalé en échec au lieu de rester sans réponse.
pub struct Envoi {
    e: Emetteur,
    conv: String,
    quoi: Quoi,
    fini: bool,
}

impl Drop for Envoi {
    fn drop(&mut self) {
        if !self.fini {
            self.echouer(None);
        }
    }
}

fn secondes() -> i64 {
    maintenant() / 1000
}

/// Un message envoyé depuis cette session garde un moment son identifiant local dans l'interface.
type Locaux = HashMap<String, String>;

impl Envoi {
    pub fn new(e: Emetteur, conv: String, quoi: Quoi) -> Self {
        Self { e, conv, quoi, fini: false }
    }

    /// `avis` : ce qu'il faut dire en plus de l'échec affiché sur le message.
    fn echouer(&mut self, avis: Option<String>) {
        self.fini = true;
        let dire = |t: String| self.e.emettre(Evenement::Avis(t));
        let conv = self.conv.clone();
        match &self.quoi {
            Quoi::Message { local, .. } => {
                avis.map(dire);
                echec(&self.e, conv, local.clone());
            }
            Quoi::Reagir { id, .. } => {
                dire(avis.unwrap_or("Réaction non envoyée.".into()));
                self.e.emettre(Evenement::Reaction { conv, id: id.clone(), auteur: String::new(), emoji: String::new() });
            }
            Quoi::Supprimer { .. } => dire(avis.unwrap_or("Message non supprimé.".into())),
            Quoi::Modifier { .. } => dire(avis.unwrap_or("Message non modifié.".into())),
        }
    }

    async fn partir(mut self, m: &Medias, r: &Partage, locaux: &mut Locaux) {
        match self.essayer(m, r, locaux).await {
            Ok(suite) => {
                self.fini = true;
                if let Some(x) = suite {
                    self.e.emettre(x);
                }
            }
            Err(avis) => self.echouer(avis),
        }
    }

    async fn essayer(&self, m: &Medias, r: &Partage, locaux: &mut Locaux) -> Result<Option<Evenement>, Option<String>> {
        let chat: Jid = self.conv.parse().map_err(|_| None)?;
        let conv = self.conv.clone();
        let refus = |t: &str| Err(Some(t.to_string()));
        let vise = |id: &String| locaux.get(id).unwrap_or(id).clone();
        match &self.quoi {
            Quoi::Message { texte, local, media } => {
                let msg = match media {
                    None => wa::Message::text(texte.clone()),
                    Some(k) => self.joindre(m, k, texte).await?,
                };
                let s = attendre(m.client.send_message(chat, msg), "Message non envoyé").await?;
                let id = distant(&s);
                let mut r = r.prendre();
                r.noter(&conv, &id, Fiche { joint: media.is_some(), date: secondes(), ..Default::default() });
                if media.is_some() {
                    r.garder_media(&id, (*s.message).clone());
                }
                locaux.insert(local.clone(), id.clone());
                Ok(Some(Evenement::Accuse { conv, local: local.clone(), distant: Some(id), etat: Etat::Envoye }))
            }
            Quoi::Reagir { id, emoji } => {
                let id = vise(id);
                let Some(f) = r.prendre().fiche(&conv, &id).cloned() else {
                    return refus("Réaction non envoyée : ce message est trop ancien, passez par le téléphone.");
                };
                let auteur: Option<Jid> = f.auteur.parse().ok();
                let cible = reference(&chat, &id, auteur.as_ref(), f.auteur.is_empty())?;
                attendre(m.client.send_reaction(&cible, emoji), "Réaction non envoyée").await?;
                Ok(None)
            }
            Quoi::Supprimer { id } => {
                let id = vise(id);
                le_mien(r.prendre().fiche(&conv, &id), secondes(), DELAI_SUPPRIMER)
                    .map_err(|x| Some(format!("Message non supprimé : {x}")))?;
                attendre(m.client.revoke_message(&reference(&chat, &id, None, true)?), "Message non supprimé").await?;
                Ok(r.prendre().agir(&conv, &id, Acteur::Sur, Geste::Retrait))
            }
            Quoi::Modifier { id, texte } => {
                let id = vise(id);
                let msg = {
                    let r = r.prendre();
                    let f = le_mien(r.fiche(&conv, &id), secondes(), DELAI_MODIFIER);
                    let f = f.map_err(|x| Some(format!("Message non modifié : {x}")))?;
                    match (f.joint, texte.trim().is_empty()) {
                        (true, _) => r.media(&id).and_then(|m| m.media_with_caption(texte)),
                        (false, true) => return refus("Message non modifié : il serait vide."),
                        (false, false) => Some(wa::Message::text(texte.clone())),
                    }
                };
                let Some(msg) = msg else { return refus("Légende non modifiée : passez par le téléphone.") };
                let demande = EditRequest::new(reference(&chat, &id, None, true)?, msg);
                attendre(m.client.edit_message(demande), "Message non modifié").await?;
                Ok(r.prendre().agir(&conv, &id, Acteur::Sur, Geste::Texte(texte.clone())))
            }
        }
    }

    async fn joindre(&self, m: &Medias, k: &Media, texte: &str) -> Result<wa::Message, Option<String>> {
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
        Ok(message(r, pret.forme, pret.vignette, texte, (k.largeur, k.hauteur)))
    }
}

async fn attendre(f: impl Future<Output = Result<SendResult, SendError>>, quoi: &str) -> Result<SendResult, Option<String>> {
    match tokio::time::timeout(DELAI, f).await {
        Ok(r) => r.map_err(|x| Some(format!("{quoi} : {x}"))),
        Err(_) => Err(Some(format!("{quoi} : WhatsApp ne répond pas."))),
    }
}

fn reference<'a>(chat: &'a Jid, id: &str, auteur: Option<&'a Jid>, moi: bool) -> Result<MessageRef<'a>, Option<String>> {
    MessageId::new(id).and_then(|id| MessageRef::new(chat, id, auteur, moi)).map_err(|_| None)
}

/// Refuse ici ce que WhatsApp laisserait partir sans effet chez les autres.
fn le_mien(f: Option<&Fiche>, t: i64, delai: i64) -> Result<&Fiche, &'static str> {
    match f {
        Some(f) if !f.auteur.is_empty() => Err("il n'est pas de vous."),
        Some(f) if t - f.date <= delai => Ok(f),
        _ => Err("il est trop ancien pour WhatsApp."),
    }
}

pub async fn expedier(m: Arc<Medias>, r: Partage, mut file: mpsc::UnboundedReceiver<Envoi>) {
    let mut locaux = Locaux::new();
    while let Some(x) = file.recv().await {
        x.partir(&m, &r, &mut locaux).await;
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
    Vocal {
        secondes: u32,
        onde: Vec<u8>,
    },
    /// Animation que l'on n'a pas su convertir en MP4 : jointe telle quelle, elle reste animée.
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
            Forme::Vocal { .. } => MediaType::Audio,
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
    if genre == Genre::Audio {
        let son = lazarus_vocal::lire(&octets).ok().filter(|_| lazarus_vocal::est_ogg(&octets))?;
        // WhatsApp attend 64 points, de 0 à 100.
        let onde = son.onde(64).into_iter().map(|x| (x * 100.0) as u8).collect();
        let secondes = son.millisecondes().div_ceil(1000);
        return Some(Pret { octets, forme: Forme::Vocal { secondes, onde }, vignette: None });
    }
    if octets.get(4..8) == Some(b"ftyp") {
        let quicktime = octets.get(8..12) == Some(b"qt  ");
        return (!quicktime).then_some(Pret { octets, forme: Forme::Video { gif: genre == Genre::Gif }, vignette: None });
    }
    let (image, format) = decoder(&octets)?;
    let vignette = jpeg(&image.thumbnail(COTE_VIGNETTE, COTE_VIGNETTE), 60);
    if matches!(format, ImageFormat::Gif | ImageFormat::WebP)
        && (format != ImageFormat::Gif || gif_anime(&octets))
        && let Some(octets) = film::convertir(&octets)
    {
        return Some(Pret { octets, forme: Forme::Video { gif: true }, vignette });
    }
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

pub(super) fn limites() -> Limits {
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

/// Ni le JPEG ni la vidéo n'ont de transparence : fond blanc, sinon elle deviendrait noire.
pub(super) fn sur_blanc(image: &DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let i = image.to_rgba8();
    RgbImage::from_fn(i.width(), i.height(), |x, y| {
        let [r, v, b, a] = i.get_pixel(x, y).0;
        let melange = |c: u8| ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a))) / 255) as u8;
        image::Rgb([melange(r), melange(v), melange(b)])
    })
}

fn jpeg(image: &DynamicImage, qualite: u8) -> Option<Vec<u8>> {
    let opaque = sur_blanc(image);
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
            o.jpeg_thumbnail = vignette;
            let mut m = media::video_message(r, o);
            if annonce.0 > 0 && annonce.1 > 0 {
                m.video_message.modify(|v| (v.width, v.height) = (Some(annonce.0), Some(annonce.1)));
            }
            m
        }
        Forme::Vocal { secondes, onde } => {
            let mut o = AudioOptions::default();
            (o.mimetype, o.ptt) = (Some(lazarus_vocal::MIME.into()), Some(true));
            (o.duration_seconds, o.waveform) = (Some(secondes), Some(onde));
            media::audio_message(r, o)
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

    #[test]
    fn vocal() {
        let son: Vec<f32> = (0..72_000).map(|i| (i as f32 * 0.03).sin() * i as f32 / 72_000.0).collect();
        let o = lazarus_vocal::coder(&son).unwrap();
        let p = preparer(o.clone(), Genre::Audio).unwrap();
        assert!(p.octets == o && p.forme.type_media() == MediaType::Audio, "part tel quel");
        let Forme::Vocal { secondes, onde } = p.forme else { panic!() };
        assert_eq!((secondes, onde.len(), onde.iter().max()), (2, 64, Some(&100)));
        assert!(onde[5] < onde[60]);
        // Un son que WhatsApp ne lirait pas.
        assert!(preparer(b"RIFF....WAVEfmt ".to_vec(), Genre::Audio).is_none());
    }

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
        let p = preparer(gif(3), Genre::Gif).unwrap();
        assert_eq!(p.forme, Forme::Video { gif: true });
        assert!(p.octets.get(4..8) == Some(b"ftyp") && p.vignette.is_some());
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
    fn abandon_signale() {
        let (tx, rx) = std::sync::mpsc::channel();
        let e = Emetteur::new(Reseau::WhatsApp, tx, Arc::new(|| {}));
        let id = || "A".to_string();
        let abandonner = |q| {
            drop(Envoi::new(e.clone(), "c".into(), q));
            rx.try_iter().map(|(_, e)| e).collect::<Vec<_>>()
        };
        let l = abandonner(Quoi::Message { texte: "t".into(), local: "l".into(), media: None });
        assert_eq!(l, [Evenement::Accuse { conv: "c".into(), local: "l".into(), distant: None, etat: Etat::Echec }]);
        // L'avis, puis la réaction retirée de l'écran.
        let l = abandonner(Quoi::Reagir { id: id(), emoji: "👍".into() });
        let retiree = Evenement::Reaction { conv: "c".into(), id: id(), auteur: String::new(), emoji: String::new() };
        assert!(matches!(&l[..], [Evenement::Avis(_), r] if *r == retiree));
        assert!(matches!(&abandonner(Quoi::Supprimer { id: id() })[..], [Evenement::Avis(_)]));
        assert!(matches!(&abandonner(Quoi::Modifier { id: id(), texte: "t".into() })[..], [Evenement::Avis(_)]));
    }

    #[test]
    fn seulement_les_miens_et_a_temps() {
        let f = |a: &str| Fiche { auteur: a.into(), date: 1000, ..Default::default() };
        assert!(le_mien(Some(&f("")), 1000 + DELAI_MODIFIER, DELAI_MODIFIER).is_ok());
        assert!(le_mien(Some(&f("")), 1001 + DELAI_MODIFIER, DELAI_MODIFIER).is_err());
        assert!(le_mien(Some(&f("7@lid")), 1000, DELAI_MODIFIER).is_err());
        assert!(le_mien(None, 1000, DELAI_MODIFIER).is_err());
    }
}
