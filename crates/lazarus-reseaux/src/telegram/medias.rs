//! Médias de Telegram : ce qu'un message contient, le téléchargement, et la mise en forme d'un envoi.
use grammers_client::media::{Downloadable, Media as MediaTg};
use grammers_client::{Client, tl};
use grammers_mtsender::InvocationError;
use grammers_session::types::PeerRef;
use lazarus_core::medias::{MAX, MAX_ENVOI};
use lazarus_core::modele::{Genre, Media};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tl::enums::{DocumentAttribute as Attribut, InputFileLocation, InputMedia, PhotoSize};

/// Assez net pour un écran, bien plus léger que l'original.
const COTE: u32 = 1280;
/// Limites d'une photo chez Telegram ; au-delà, l'image part comme document.
const MAX_PHOTO: usize = 10 * 1024 * 1024;
const COTES_PHOTO: u32 = 10_000;
/// La bibliothèque attend déjà seule jusqu'à 60 s dans un morceau.
const DELAI_MORCEAU: Duration = Duration::from_secs(90);
const MAX_ATTENTE: u32 = 120;
const MAX_ATTENTES: u32 = 4;

/// De quoi retélécharger un fichier : contenu de `Media::reference`. Pas de `Debug` hors tests, `acces` est un secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(Debug))]
pub struct Reference {
    document: bool,
    id: i64,
    acces: i64,
    /// `file_reference` : expire au bout de quelques heures, il faut alors relire le message.
    preuve: Vec<u8>,
    /// Taille choisie d'une photo, ou vignette d'un document ; vide : le document entier.
    vignette: String,
    taille: u64,
    dc: i32,
    /// Taille du document entier quand `vignette` n'en montre que l'image fixe.
    #[serde(default)]
    entier: u64,
}

impl Reference {
    /// La vidéo elle-même, et non son image fixe.
    fn film(self) -> Self {
        Self { vignette: String::new(), taille: self.entier.max(if self.vignette.is_empty() { self.taille } else { 0 }), ..self }
    }

    pub fn lire(s: &str) -> Option<Self> {
        serde_json::from_str(s).ok()
    }

    fn ecrire(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Même fichier, à la preuve près : un téléchargement entamé peut continuer.
    fn meme_fichier(&self, r: &Self) -> bool {
        (self.document, self.id, &self.vignette) == (r.document, r.id, &r.vignette)
    }

    fn fichier(&self) -> Fichier {
        let (id, access_hash, file_reference, thumb_size) = (self.id, self.acces, self.preuve.clone(), self.vignette.clone());
        let lieu = if self.document {
            tl::types::InputDocumentFileLocation { id, access_hash, file_reference, thumb_size }.into()
        } else {
            tl::types::InputPhotoFileLocation { id, access_hash, file_reference, thumb_size }.into()
        };
        Fichier { lieu, dc: self.dc }
    }
}

/// Emplacement avec son centre de données : évite un premier refus à chaque morceau.
pub struct Fichier {
    pub lieu: InputFileLocation,
    pub dc: i32,
}

impl Fichier {
    pub fn portrait(pair: PeerRef, photo_id: i64, dc: i32) -> Self {
        Self { lieu: tl::types::InputPeerPhotoFileLocation { big: false, peer: pair.into(), photo_id }.into(), dc }
    }
}

// `size` reste inconnue : la bibliothèque s'arrêterait à la taille annoncée, même fausse.
impl Downloadable for Fichier {
    fn to_raw_input_location(&self) -> Option<InputFileLocation> {
        Some(self.lieu.clone())
    }

    fn dc_id(&self) -> Option<i32> {
        Some(self.dc)
    }
}

// ---- Réception -------------------------------------------------------------------------------------------------

/// Ce qu'un message porte en plus de son texte.
#[cfg_attr(test, derive(Debug, PartialEq))]
pub enum Jointe {
    Rien,
    Media(Media),
    /// Type que l'appli ne montre pas : dit en toutes lettres.
    Etiquette(String),
}

pub fn jointe(m: Option<&MediaTg>) -> Jointe {
    let etiquette = |t: &str| Jointe::Etiquette(t.into());
    match m {
        None | Some(MediaTg::WebPage(_)) => Jointe::Rien,
        // Un média éphémère ne doit pas rester sur le disque : l'expéditeur compte sur sa disparition.
        Some(MediaTg::Photo(p)) if p.raw.ttl_seconds.is_some() => etiquette("[photo éphémère]"),
        Some(MediaTg::Document(d)) if d.raw.ttl_seconds.is_some() => etiquette("[média éphémère]"),
        Some(MediaTg::Photo(p)) => match &p.raw.photo {
            Some(tl::enums::Photo::Photo(p)) => photo(p).map_or_else(|| etiquette("[photo]"), Jointe::Media),
            _ => etiquette("[photo]"),
        },
        Some(MediaTg::Document(d)) => document(d.raw.document.as_ref()),
        Some(MediaTg::Sticker(s)) => document(s.document.raw.document.as_ref()),
        Some(MediaTg::Contact(_)) => etiquette("[contact]"),
        Some(MediaTg::Poll(_)) => etiquette("[sondage]"),
        Some(MediaTg::Dice(d)) => Jointe::Etiquette(format!("{} {}", d.emoji(), d.value())),
        Some(MediaTg::Geo(_) | MediaTg::GeoLive(_) | MediaTg::Venue(_)) => etiquette("[position]"),
        Some(_) => etiquette("[pièce jointe]"),
    }
}

/// Une dimension annoncée par le réseau peut être absurde.
fn cote(n: i32) -> u32 {
    n.clamp(0, 16_384) as u32
}

struct Taille {
    nom: String,
    l: u32,
    h: u32,
    octets: u64,
}

/// La plus grande taille qui tient dans `COTE`, sinon la plus petite. Les aperçus minuscules (`stripped`, tracé) sont ignorés.
fn choisir(tailles: &[PhotoSize]) -> Option<Taille> {
    let l = tailles.iter().filter_map(|t| {
        let (nom, l, h, octets) = match t {
            PhotoSize::Size(t) => (&t.r#type, t.w, t.h, t.size),
            PhotoSize::Progressive(t) => (&t.r#type, t.w, t.h, t.sizes.iter().copied().max()?),
            PhotoSize::PhotoCachedSize(t) => (&t.r#type, t.w, t.h, t.bytes.len() as i32),
            _ => return None,
        };
        let octets = u64::try_from(octets).ok().filter(|n| (1..=MAX as u64).contains(n))?;
        Some(Taille { nom: nom.clone(), l: cote(l), h: cote(h), octets })
    });
    let (petites, grandes): (Vec<_>, Vec<_>) = l.partition(|t| t.l.max(t.h) <= COTE);
    petites.into_iter().max_by_key(|t| (t.l * t.h, t.octets)).or_else(|| grandes.into_iter().min_by_key(|t| t.l * t.h))
}

fn photo(p: &tl::types::Photo) -> Option<Media> {
    let t = choisir(&p.sizes)?;
    let r = Reference {
        document: false,
        id: p.id,
        acces: p.access_hash,
        preuve: p.file_reference.clone(),
        vignette: t.nom,
        taille: t.octets,
        dc: p.dc_id,
        entier: 0,
    };
    Some(Media { genre: Genre::Image, largeur: t.l, hauteur: t.h, reference: r.ecrire(), fichier: None })
}

fn document(d: Option<&tl::enums::Document>) -> Jointe {
    let Some(tl::enums::Document::Document(d)) = d else { return Jointe::Etiquette("[fichier]".into()) };
    let (mut l, mut h) = (0, 0);
    let (mut anime, mut video, mut vocal) = (false, false, false);
    let (mut emoji, mut nom, mut duree) = (None, "", 0);
    for a in &d.attributes {
        match a {
            Attribut::ImageSize(t) => (l, h) = (cote(t.w), cote(t.h)),
            Attribut::Video(t) => (video, l, h) = (true, cote(t.w), cote(t.h)),
            Attribut::Animated => anime = true,
            Attribut::Audio(t) => (vocal, duree) = (t.voice, u32::try_from(t.duration).unwrap_or(0).saturating_mul(1000)),
            Attribut::Sticker(t) => emoji = Some(t.alt.as_str()),
            Attribut::Filename(t) => nom = &t.file_name,
            _ => {}
        }
    }
    let taille = u64::try_from(d.size).unwrap_or(u64::MAX);
    let entier = || Some((String::new(), taille, l, h));
    let vignette = || choisir(d.thumbs.as_deref().unwrap_or_default()).map(|t| (t.nom, t.octets, t.l, t.h));
    let mime = d.mime_type.as_str();
    let image = matches!(mime, "image/jpeg" | "image/png" | "image/webp");
    let (genre, choix) = match emoji {
        // Autocollants animés (TGS, WebM) : l'appli ne sait pas les jouer, leur vignette fixe suffit.
        Some(_) => (Genre::Image, if mime == "image/webp" { entier() } else { vignette() }),
        None if mime == "image/gif" || (anime && mime == "video/mp4") => (Genre::Gif, entier()),
        // L'image fixe d'abord : la vidéo ne vient qu'à la demande.
        None if video || mime.starts_with("video/") => (Genre::Video, vignette().or_else(entier)),
        None if image && taille <= MAX as u64 => (Genre::Image, entier()),
        None if mime.starts_with("image/") => (Genre::Image, vignette()),
        None if vocal || mime == "audio/ogg" => (Genre::Audio, (taille <= MAX as u64).then(|| (String::new(), taille, duree, 0))),
        None => (Genre::Image, None),
    };
    let Some((choisie, octets, tl, th)) = choix else {
        return Jointe::Etiquette(match emoji {
            Some("") => "[autocollant]".into(),
            Some(e) => format!("[autocollant {}]", e.chars().take(16).collect::<String>()),
            None if genre == Genre::Audio => "[vocal]".into(),
            None if mime.starts_with("audio/") => "[audio]".into(),
            None if nom.is_empty() => "[fichier]".into(),
            None => format!("[fichier] {}", nom.chars().take(80).collect::<String>()),
        });
    };
    // Les proportions du média valent mieux que celles de sa vignette, arrondies.
    let (largeur, hauteur) = if l > 0 && h > 0 { (l, h) } else { (tl, th) };
    let r = Reference {
        document: true,
        id: d.id,
        acces: d.access_hash,
        preuve: d.file_reference.clone(),
        vignette: choisie,
        taille: octets,
        dc: d.dc_id,
        entier: taille,
    };
    Jointe::Media(Media { genre, largeur, hauteur, reference: r.ecrire(), fichier: None })
}

// ---- Téléchargement --------------------------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum Suite {
    Relire,
    Attendre(Duration),
    Abandon,
}

fn suite(x: &InvocationError, relu: bool, attentes: u32) -> Suite {
    match x {
        InvocationError::Rpc(r) if r.name.starts_with("FILE_REFERENCE_") && !relu => Suite::Relire,
        // FLOOD_WAIT, et FLOOD_PREMIUM_WAIT pour les comptes gratuits.
        InvocationError::Rpc(r) if r.code == 420 && attentes < MAX_ATTENTES => match r.value {
            Some(s) if s <= MAX_ATTENTE => Suite::Attendre(Duration::from_secs(u64::from(s) + 1)),
            _ => Suite::Abandon,
        },
        _ => Suite::Abandon,
    }
}

/// `false` si le total dépasserait `max` : la taille annoncée ne prouve rien.
fn ajouter(total: &mut Vec<u8>, morceau: &[u8], max: usize) -> bool {
    let ok = total.len() + morceau.len() <= max;
    if ok {
        total.extend_from_slice(morceau);
    }
    ok
}

/// Télécharge par morceaux. La bibliothèque suit les changements de centre de données ; après une attente, on reprend
/// au morceau suivant (`n`), avec ce qui est déjà reçu (`o`).
async fn morceaux(c: &Client, f: &Fichier, o: &mut Vec<u8>, n: &mut i32, max: usize, relu: bool) -> Result<(), Rate> {
    let mut attentes = 0;
    loop {
        let mut it = c.iter_download(f).skip_chunks(*n);
        let x = loop {
            match tokio::time::timeout(DELAI_MORCEAU, it.next()).await {
                Err(_) => return Err(Rate::Autre("délai dépassé".into())),
                Ok(Ok(None)) => return Ok(()),
                Ok(Ok(Some(b))) if ajouter(o, &b, max) => *n += 1,
                Ok(Ok(Some(_))) => return Err(Rate::Autre("trop gros".into())),
                Ok(Err(x)) => break x,
            }
        };
        match suite(&x, relu, attentes) {
            Suite::Relire => return Err(Rate::Perimee),
            Suite::Attendre(d) => tokio::time::sleep(d).await,
            Suite::Abandon => return Err(Rate::Autre(super::lisible(x))),
        }
        attentes += 1;
    }
}

enum Rate {
    Perimee,
    Autre(String),
}

/// Petit fichier sans preuve à renouveler (photo de profil).
pub async fn simple(c: &Client, f: &Fichier, max: usize) -> Result<Vec<u8>, String> {
    let (mut o, mut n) = (vec![], 0);
    match morceaux(c, f, &mut o, &mut n, max, true).await {
        Ok(()) => Ok(o),
        Err(Rate::Autre(t)) => Err(t),
        Err(Rate::Perimee) => Err("référence expirée".into()),
    }
}

/// Média d'un message ; si sa preuve a expiré, relit le message une fois.
pub async fn telecharger(c: &Client, pair: Option<PeerRef>, id: &str, reference: &str, film: bool) -> Result<Vec<u8>, String> {
    let choisir = |r: Reference| if film { r.film() } else { r };
    let mut r = choisir(Reference::lire(reference).ok_or("référence illisible")?);
    let (mut o, mut n, mut relu) = (vec![], 0, false);
    loop {
        if r.taille > MAX as u64 {
            return Err("trop gros".into());
        }
        match morceaux(c, &r.fichier(), &mut o, &mut n, MAX, relu).await {
            Ok(()) => return Ok(o),
            Err(Rate::Autre(t)) => return Err(t),
            Err(Rate::Perimee) => {}
        }
        relu = true;
        let neuve = choisir(relire(c, pair.ok_or("conversation inconnue")?, id).await?);
        if !neuve.meme_fichier(&r) {
            (o, n) = (vec![], 0);
        }
        r = neuve;
    }
}

async fn relire(c: &Client, pair: PeerRef, id: &str) -> Result<Reference, String> {
    let id = id.parse().map_err(|_| "identifiant de message invalide")?;
    let lus = tokio::time::timeout(DELAI_MORCEAU, c.get_messages_by_id(pair, &[id])).await.map_err(|_| "délai dépassé")?;
    let m = lus.map_err(super::lisible)?.pop().flatten().ok_or("message supprimé")?;
    match jointe(m.media().as_ref()) {
        Jointe::Media(m) => Reference::lire(&m.reference).ok_or_else(|| "référence illisible".into()),
        _ => Err("le message n'a plus de média".into()),
    }
}

// ---- Envoi -----------------------------------------------------------------------------------------------------

/// Nom et type d'un fichier à envoyer, d'après son contenu : Telegram se fie à l'extension.
pub fn format(octets: &[u8], genre: Genre) -> Result<(&'static str, &'static str), String> {
    if octets.is_empty() || octets.len() > MAX_ENVOI {
        return Err("Fichier vide ou trop gros.".into());
    }
    match octets {
        [0xff, 0xd8, 0xff, ..] => Ok(("photo.jpg", "image/jpeg")),
        [0x89, b'P', b'N', b'G', ..] => Ok(("photo.png", "image/png")),
        [b'G', b'I', b'F', b'8', ..] => Ok(("animation.gif", "image/gif")),
        [b'O', b'g', b'g', b'S', ..] => Ok(("vocal.ogg", "audio/ogg")),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Ok(("video.mp4", "video/mp4")),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => match genre {
            // Il arriverait figé chez l'autre.
            Genre::Gif => Err("Telegram n'anime pas les WebP. Envoyez plutôt un GIF.".into()),
            _ => Ok(("photo.webp", "image/webp")),
        },
        _ => Err("Telegram n'accepte pas ce format d'image.".into()),
    }
}

/// Courbe d'un message vocal : cent valeurs de 5 bits, à la suite.
pub fn onde(octets: &[u8]) -> Option<Vec<u8>> {
    let v = lazarus_vocal::lire(octets).ok()?.onde(100);
    let mut o = vec![0u8; (v.len() * 5).div_ceil(8)];
    for (i, x) in v.iter().enumerate() {
        let (n, bit) = ((x * 31.0) as u16, i * 5);
        let deux = n << (bit % 8);
        o[bit / 8] |= deux as u8;
        if let Some(b) = o.get_mut(bit / 8 + 1) {
            *b |= (deux >> 8) as u8;
        }
    }
    Some(o)
}

/// Décrit le fichier déjà téléversé : photo, animation muette en boucle, vidéo, ou message vocal et sa courbe.
pub fn piece(file: tl::enums::InputFile, (nom, mime): (&str, &str), m: &Media, octets: usize, onde: Option<Vec<u8>>) -> InputMedia {
    let dim = |n: u32| n.min(16_384) as i32;
    let (w, h) = (dim(m.largeur), dim(m.hauteur));
    let mut attributes: Vec<Attribut> = vec![tl::types::DocumentAttributeFilename { file_name: nom.into() }.into()];
    let anime = mime == "image/gif" || (mime == "video/mp4" && m.genre == Genre::Gif);
    if mime == "audio/ogg" {
        // Un nom en ferait un fichier.
        attributes.clear();
        let duration = m.largeur.div_ceil(1000).min(i32::MAX as u32) as i32;
        attributes.push(tl::types::DocumentAttributeAudio { voice: true, duration, title: None, performer: None, waveform: onde }.into());
    } else if mime == "video/mp4" {
        attributes.push(
            tl::types::DocumentAttributeVideo {
                round_message: false,
                supports_streaming: !anime,
                nosound: anime,
                duration: 0.0,
                w,
                h,
                preload_prefix_size: None,
                video_start_ts: None,
                video_codec: None,
            }
            .into(),
        );
    } else if !anime && octets <= MAX_PHOTO && m.largeur.saturating_add(m.hauteur) <= COTES_PHOTO {
        return tl::types::InputMediaUploadedPhoto {
            spoiler: false,
            live_photo: false,
            file,
            stickers: None,
            ttl_seconds: None,
            video: None,
        }
        .into();
    } else if w > 0 && h > 0 {
        attributes.push(tl::types::DocumentAttributeImageSize { w, h }.into());
    }
    if anime {
        attributes.push(Attribut::Animated);
    }
    tl::types::InputMediaUploadedDocument {
        // Vrai demanderait de garder une vidéo muette en vidéo, donc sans boucle.
        nosound_video: false,
        force_file: false,
        spoiler: false,
        file,
        thumb: None,
        mime_type: mime.into(),
        attributes,
        stickers: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    }
    .into()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use grammers_mtsender::RpcError;

    fn taille(t: &str, w: i32, h: i32, size: i32) -> PhotoSize {
        tl::types::PhotoSize { r#type: t.into(), w, h, size }.into()
    }

    fn msg_photo(sizes: Vec<PhotoSize>, ttl_seconds: Option<i32>) -> MediaTg {
        let photo = tl::types::Photo {
            has_stickers: false,
            id: 11,
            access_hash: -22,
            file_reference: vec![0, 1, 255],
            date: 0,
            sizes,
            video_sizes: None,
            dc_id: 4,
        };
        let m = tl::types::MessageMediaPhoto { spoiler: false, live_photo: false, photo: Some(photo.into()), ttl_seconds, video: None };
        MediaTg::from_raw(m.into()).unwrap()
    }

    fn msg_doc(mime: &str, size: i64, attributes: Vec<Attribut>, thumbs: Option<Vec<PhotoSize>>) -> MediaTg {
        let d = tl::types::Document {
            id: 33,
            access_hash: 44,
            file_reference: vec![9; 25],
            date: 0,
            mime_type: mime.into(),
            size,
            thumbs,
            video_thumbs: None,
            dc_id: 2,
            attributes,
        };
        let m = tl::types::MessageMediaDocument {
            nopremium: false,
            spoiler: false,
            video: false,
            round: false,
            voice: false,
            document: Some(d.into()),
            alt_documents: None,
            video_cover: None,
            video_timestamp: None,
            ttl_seconds: None,
        };
        MediaTg::from_raw(m.into()).unwrap()
    }

    fn video(w: i32, h: i32) -> Attribut {
        tl::types::DocumentAttributeVideo {
            round_message: false,
            supports_streaming: false,
            nosound: false,
            duration: 2.0,
            w,
            h,
            preload_prefix_size: None,
            video_start_ts: None,
            video_codec: None,
        }
        .into()
    }

    fn image(w: i32, h: i32) -> Attribut {
        tl::types::DocumentAttributeImageSize { w, h }.into()
    }

    fn autocollant(alt: &str) -> Attribut {
        tl::types::DocumentAttributeSticker {
            mask: false,
            alt: alt.into(),
            stickerset: tl::enums::InputStickerSet::Empty,
            mask_coords: None,
        }
        .into()
    }

    fn media(m: &MediaTg) -> (Media, Reference) {
        match jointe(Some(m)) {
            Jointe::Media(m) => {
                let r = Reference::lire(&m.reference).unwrap();
                (m, r)
            }
            j => panic!("{j:?}"),
        }
    }

    fn etiquette(m: &MediaTg) -> String {
        match jointe(Some(m)) {
            Jointe::Etiquette(t) => t,
            j => panic!("{j:?}"),
        }
    }

    #[test]
    fn photo_de_taille_raisonnable() {
        let progressive =
            tl::types::PhotoSizeProgressive { r#type: "y".into(), w: 1280, h: 960, sizes: vec![10_000, 90_000, 50_000] }.into();
        let apercu = tl::types::PhotoStrippedSize { r#type: "i".into(), bytes: vec![1, 2, 3] }.into();
        let (m, r) = media(&msg_photo(vec![apercu, taille("m", 320, 240, 9_000), progressive, taille("w", 2560, 1920, 900_000)], None));
        assert_eq!((m.genre, m.largeur, m.hauteur, m.fichier), (Genre::Image, 1280, 960, None));
        assert_eq!((r.vignette.as_str(), r.taille, r.dc, r.document), ("y", 90_000, 4, false));
        // Rien sous 1280 px : la plus petite.
        let (_, r) = media(&msg_photo(vec![taille("w", 2560, 1920, 9), taille("z", 5000, 4000, 9)], None));
        assert_eq!(r.vignette, "w");
    }

    #[test]
    fn photo_inutilisable_ou_ephemere() {
        assert_eq!(etiquette(&msg_photo(vec![], None)), "[photo]");
        assert_eq!(etiquette(&msg_photo(vec![taille("y", 10, 10, -5)], None)), "[photo]");
        assert_eq!(etiquette(&msg_photo(vec![taille("y", 10, 10, 5)], Some(10))), "[photo éphémère]");
    }

    #[test]
    fn genres_des_documents() {
        let vignette = || Some(vec![taille("m", 320, 180, 5_000)]);
        let (m, r) = media(&msg_doc("video/mp4", 500_000, vec![video(640, 360), Attribut::Animated], vignette()));
        assert_eq!((m.genre, m.largeur, m.hauteur), (Genre::Gif, 640, 360));
        assert_eq!((r.vignette.as_str(), r.taille), ("", 500_000));
        let (m, _) = media(&msg_doc("image/gif", 5, vec![image(9, 8)], None));
        assert_eq!((m.genre, m.largeur, m.hauteur), (Genre::Gif, 9, 8));
        // Une vidéo : sa vignette, mais ses propres proportions.
        let (m, r) = media(&msg_doc("video/mp4", 900_000_000, vec![video(1920, 1080)], vignette()));
        assert_eq!((m.genre, m.largeur, m.hauteur), (Genre::Video, 1920, 1080));
        assert_eq!((r.vignette.as_str(), r.taille), ("m", 5_000));
        let (m, r) = media(&msg_doc("image/png", 700, vec![image(-4, 2_000_000)], None));
        assert_eq!((m.genre, m.largeur, m.hauteur, r.vignette.as_str()), (Genre::Image, 0, 16_384, ""));
        // Trop gros pour être pris entier.
        let (m, r) = media(&msg_doc("image/png", MAX as i64 + 1, vec![image(400, 200)], vignette()));
        assert_eq!((m.genre, m.largeur, r.vignette.as_str()), (Genre::Image, 400, "m"));
    }

    #[test]
    fn autocollants() {
        let (m, r) = media(&msg_doc("image/webp", 20_000, vec![image(512, 512), autocollant("😀")], None));
        assert_eq!((m.genre, m.largeur, r.vignette.as_str()), (Genre::Image, 512, ""));
        let tgs = |v| msg_doc("application/x-tgsticker", 20_000, vec![image(512, 512), autocollant("😀")], v);
        let (m, r) = media(&tgs(Some(vec![taille("m", 128, 128, 4_000)])));
        assert_eq!((m.genre, r.vignette.as_str()), (Genre::Image, "m"));
        assert_eq!(etiquette(&tgs(None)), "[autocollant 😀]");
    }

    #[test]
    fn vocaux() {
        let audio =
            |voice| Attribut::Audio(tl::types::DocumentAttributeAudio { voice, duration: 7, title: None, performer: None, waveform: None });
        let (m, r) = media(&msg_doc("audio/ogg", 9_000, vec![audio(true)], None));
        assert_eq!((m.genre, m.largeur, m.hauteur, r.vignette.as_str(), r.taille), (Genre::Audio, 7000, 0, "", 9_000));
        assert_eq!(etiquette(&msg_doc("audio/ogg", MAX as i64 + 1, vec![audio(true)], None)), "[vocal]");

        let o = lazarus_vocal::coder(&vec![0.5; 48_000]).unwrap();
        let f = format(&o, Genre::Audio).unwrap();
        let k = Media { genre: Genre::Audio, largeur: 1001, hauteur: 0, reference: String::new(), fichier: None };
        let courbe = onde(&o).unwrap();
        let depose = tl::types::InputFile { id: 1, parts: 1, name: "a".into(), md5_checksum: String::new() }.into();
        assert_eq!(courbe.len(), 63);
        let InputMedia::UploadedDocument(d) = piece(depose, f, &k, o.len(), Some(courbe)) else { panic!() };
        let [Attribut::Audio(x)] = &d.attributes[..] else { panic!("un nom en ferait un fichier") };
        assert!(x.voice && x.duration == 2 && x.waveform.is_some() && d.mime_type == "audio/ogg");
    }

    #[test]
    fn autres_types_en_toutes_lettres() {
        let nom = tl::types::DocumentAttributeFilename { file_name: "bail.pdf".into() }.into();
        assert_eq!(etiquette(&msg_doc("application/pdf", 5, vec![nom], None)), "[fichier] bail.pdf");
        assert_eq!(etiquette(&msg_doc("audio/mpeg", 5, vec![], None)), "[audio]");
        assert_eq!(jointe(None), Jointe::Rien);
    }

    #[test]
    fn reference_relue_a_l_identique() {
        let (_, r) = media(&msg_photo(vec![taille("x", 800, 600, 70_000)], None));
        assert_eq!(Reference::lire(&r.ecrire()).unwrap(), r);
        assert_eq!((r.id, r.acces, r.preuve.as_slice()), (11, -22, &[0u8, 1, 255][..]));
        let attendu =
            tl::types::InputPhotoFileLocation { id: 11, access_hash: -22, file_reference: vec![0, 1, 255], thumb_size: "x".into() };
        assert_eq!(r.fichier().lieu, attendu.into());
        assert!(Reference::lire("").is_none() && Reference::lire("{}").is_none());
    }

    #[test]
    fn suites_d_un_echec() {
        let rpc = |code, nom: &str, value| InvocationError::Rpc(RpcError { code, name: nom.into(), value, caused_by: None });
        let perimee = rpc(400, "FILE_REFERENCE_EXPIRED", None);
        assert_eq!(suite(&perimee, false, 0), Suite::Relire);
        assert_eq!(suite(&perimee, true, 0), Suite::Abandon);
        assert_eq!(suite(&rpc(420, "FLOOD_WAIT", Some(3)), false, 0), Suite::Attendre(Duration::from_secs(4)));
        assert_eq!(suite(&rpc(420, "FLOOD_WAIT", Some(3)), false, MAX_ATTENTES), Suite::Abandon);
        assert_eq!(suite(&rpc(420, "FLOOD_WAIT", Some(9_000)), false, 0), Suite::Abandon);
        assert_eq!(suite(&rpc(400, "LOCATION_INVALID", None), false, 0), Suite::Abandon);
    }

    /// Client sans réseau : le `runner` n'est jamais lancé.
    pub fn hors_ligne() -> Client {
        let s = super::super::SessionFichier::ouvrir(std::path::Path::new("/inexistant/lazarus-tg.json")).unwrap();
        Client::new(grammers_mtsender::SenderPool::new(std::sync::Arc::new(s), 1).handle)
    }

    #[tokio::test]
    async fn media_trop_gros_refuse() {
        // Avant : la taille annoncée suffit, sans aucune requête.
        let (m, _) = media(&msg_doc("video/mp4", MAX as i64 + 1, vec![video(1, 1), Attribut::Animated], None));
        assert_eq!(telecharger(&hors_ligne(), None, "1", &m.reference, false).await, Err("trop gros".into()));
        // Pendant : la taille annoncée mentait.
        let mut o = vec![];
        assert!(ajouter(&mut o, &[0; 6], 10));
        assert!(!ajouter(&mut o, &[0; 5], 10));
        assert_eq!(o.len(), 6);
        assert!(format(&vec![0xff; MAX_ENVOI + 1], Genre::Image).is_err());
    }

    #[test]
    fn mise_en_forme_des_envois() {
        let fichier = || tl::types::InputFile { id: 1, parts: 1, name: "a".into(), md5_checksum: String::new() }.into();
        let m = |genre, largeur, hauteur| Media { genre, largeur, hauteur, reference: String::new(), fichier: None };
        let jpeg = format(&[0xff, 0xd8, 0xff, 0xe0], Genre::Image).unwrap();
        assert!(matches!(piece(fichier(), jpeg, &m(Genre::Image, 800, 600), 4, None), InputMedia::UploadedPhoto(_)));
        // Hors des limites d'une photo : document, avec ses dimensions.
        let doc = |p| match p {
            InputMedia::UploadedDocument(d) => d,
            _ => panic!("document attendu"),
        };
        let d = doc(piece(fichier(), jpeg, &m(Genre::Image, 9_000, 9_000), 4, None));
        assert!(d.attributes.contains(&image(9_000, 9_000)) && !d.attributes.contains(&Attribut::Animated));
        doc(piece(fichier(), jpeg, &m(Genre::Image, 800, 600), MAX_PHOTO + 1, None));

        let d = doc(piece(fichier(), format(b"GIF89a", Genre::Gif).unwrap(), &m(Genre::Gif, 9, 8), 6, None));
        assert_eq!(d.mime_type, "image/gif");
        assert!(d.attributes.contains(&Attribut::Animated) && !d.force_file);
        let mp4 = format(b"\0\0\0\x18ftypmp42", Genre::Gif).unwrap();
        let d = doc(piece(fichier(), mp4, &m(Genre::Gif, 9, 8), 12, None));
        assert!(d.attributes.contains(&Attribut::Animated) && !d.nosound_video);
        assert!(d.attributes.iter().any(|a| matches!(a, Attribut::Video(v) if v.nosound && (v.w, v.h) == (9, 8))));
        let d = doc(piece(fichier(), mp4, &m(Genre::Video, 9, 8), 12, None));
        assert!(!d.attributes.contains(&Attribut::Animated));

        assert!(format(b"RIFF\0\0\0\0WEBPVP8X", Genre::Gif).is_err());
        assert!(format(b"<svg/>", Genre::Image).is_err() && format(b"", Genre::Image).is_err());
    }
}
