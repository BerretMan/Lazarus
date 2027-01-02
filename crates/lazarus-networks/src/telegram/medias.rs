//! Telegram media: what a message contains, downloading, and the formatting of a sending.
use grammers_client::media::{Downloadable, Media as MediaTg};
use grammers_client::{Client, tl};
use grammers_mtsender::InvocationError;
use grammers_session::types::PeerRef;
use lazarus_core::medias::{MAX, MAX_SENDING};
use lazarus_core::model::{Media, MediaKind};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tl::enums::{DocumentAttribute as Attribute, InputFileLocation, InputMedia, PhotoSize};

/// Sharp enough for a screen, much lighter than the original.
const SIDE: u32 = 1280;
/// Limits of a photo on Telegram; beyond them, the image leaves as a document.
const MAX_PHOTO: usize = 10 * 1024 * 1024;
const PHOTO_SIDES: u32 = 10_000;
/// The library already waits by itself for up to 60 s inside a chunk.
const CHUNK_DELAY: Duration = Duration::from_secs(90);
const MAX_WAIT: u32 = 120;
const MAX_WAITING: u32 = 4;

/// What it takes to download a file again: content of `Media::reference`. No `Debug` outside tests, `access` is a
/// secret.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(Debug))]
pub struct Reference {
    document: bool,
    id: i64,
    #[serde(rename = "acces")]
    access: i64,
    /// `file_reference`: expires after a few hours, the message must then be read again.
    #[serde(rename = "preuve")]
    proof: Vec<u8>,
    /// Chosen size of a photo, or thumbnail of a document; empty: the whole document.
    #[serde(rename = "vignette")]
    thumb: String,
    #[serde(rename = "taille")]
    size: u64,
    dc: i32,
    /// Size of the whole document when `thumb` only shows its still image.
    #[serde(default)]
    #[serde(rename = "entier")]
    whole_number: u64,
}

impl Reference {
    /// The video itself, and not its still image.
    fn film(self) -> Self {
        Self { thumb: String::new(), size: self.whole_number.max(if self.thumb.is_empty() { self.size } else { 0 }), ..self }
    }

    pub fn read(s: &str) -> Option<Self> {
        serde_json::from_str(s).ok()
    }

    fn write(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Same file, except for the proof: a download already under way can go on.
    fn same_file(&self, r: &Self) -> bool {
        (self.document, self.id, &self.thumb) == (r.document, r.id, &r.thumb)
    }

    fn file(&self) -> File {
        let (id, access_hash, file_reference, thumb_size) = (self.id, self.access, self.proof.clone(), self.thumb.clone());
        let spot = if self.document {
            tl::types::InputDocumentFileLocation { id, access_hash, file_reference, thumb_size }.into()
        } else {
            tl::types::InputPhotoFileLocation { id, access_hash, file_reference, thumb_size }.into()
        };
        File { spot, dc: self.dc }
    }
}

/// Location with its data centre: avoids a first refusal at each chunk.
pub struct File {
    pub spot: InputFileLocation,
    pub dc: i32,
}

impl File {
    pub fn portrait(pair: PeerRef, photo_id: i64, dc: i32) -> Self {
        Self { spot: tl::types::InputPeerPhotoFileLocation { big: false, peer: pair.into(), photo_id }.into(), dc }
    }
}

// `size` stays unknown: the library would stop at the announced size, even if wrong.
impl Downloadable for File {
    fn to_raw_input_location(&self) -> Option<InputFileLocation> {
        Some(self.spot.clone())
    }

    fn dc_id(&self) -> Option<i32> {
        Some(self.dc)
    }
}

// ---- Receiving ---------------------------------------------------------------------------------------------------

/// What a message carries besides its text.
#[cfg_attr(test, derive(Debug, PartialEq))]
pub enum Attached {
    Nothing,
    Media(Media),
    /// Type the app doesn't show: said in words.
    Label(String),
}

pub fn attached(m: Option<&MediaTg>) -> Attached {
    let label = |t: &str| Attached::Label(t.into());
    match m {
        None | Some(MediaTg::WebPage(_)) => Attached::Nothing,
        // A disappearing media must not stay on the disk: the sender counts on it disappearing.
        Some(MediaTg::Photo(p)) if p.raw.ttl_seconds.is_some() => label("[disappearing photo]"),
        Some(MediaTg::Document(d)) if d.raw.ttl_seconds.is_some() => label("[disappearing media]"),
        Some(MediaTg::Photo(p)) => match &p.raw.photo {
            Some(tl::enums::Photo::Photo(p)) => photo(p).map_or_else(|| label("[photo]"), Attached::Media),
            _ => label("[photo]"),
        },
        Some(MediaTg::Document(d)) => document(d.raw.document.as_ref()),
        Some(MediaTg::Sticker(s)) => document(s.document.raw.document.as_ref()),
        Some(MediaTg::Contact(_)) => label("[contact]"),
        Some(MediaTg::Poll(_)) => label("[poll]"),
        Some(MediaTg::Dice(d)) => Attached::Label(format!("{} {}", d.emoji(), d.value())),
        Some(MediaTg::Geo(_) | MediaTg::GeoLive(_) | MediaTg::Venue(_)) => label("[location]"),
        Some(_) => label("[attachment]"),
    }
}

/// A dimension announced by the network may be absurd.
fn side(n: i32) -> u32 {
    n.clamp(0, 16_384) as u32
}

struct Size {
    name: String,
    l: u32,
    h: u32,
    bytes: u64,
}

/// The largest size that fits in `SIDE`, otherwise the smallest. Tiny previews (`stripped`, outline) are ignored.
fn pick(sizes_of: &[PhotoSize]) -> Option<Size> {
    let l = sizes_of.iter().filter_map(|t| {
        let (name, l, h, bytes) = match t {
            PhotoSize::Size(t) => (&t.r#type, t.w, t.h, t.size),
            PhotoSize::Progressive(t) => (&t.r#type, t.w, t.h, t.sizes.iter().copied().max()?),
            PhotoSize::PhotoCachedSize(t) => (&t.r#type, t.w, t.h, t.bytes.len() as i32),
            _ => return None,
        };
        let bytes = u64::try_from(bytes).ok().filter(|n| (1..=MAX as u64).contains(n))?;
        Some(Size { name: name.clone(), l: side(l), h: side(h), bytes })
    });
    let (small_ones, large_ones): (Vec<_>, Vec<_>) = l.partition(|t| t.l.max(t.h) <= SIDE);
    small_ones.into_iter().max_by_key(|t| (t.l * t.h, t.bytes)).or_else(|| large_ones.into_iter().min_by_key(|t| t.l * t.h))
}

fn photo(p: &tl::types::Photo) -> Option<Media> {
    let t = pick(&p.sizes)?;
    let r = Reference {
        document: false,
        id: p.id,
        access: p.access_hash,
        proof: p.file_reference.clone(),
        thumb: t.name,
        size: t.bytes,
        dc: p.dc_id,
        whole_number: 0,
    };
    Some(Media { kind: MediaKind::Image, width: t.l, height: t.h, reference: r.write(), file: None })
}

fn document(d: Option<&tl::enums::Document>) -> Attached {
    let Some(tl::enums::Document::Document(d)) = d else { return Attached::Label("[file]".into()) };
    let (mut l, mut h) = (0, 0);
    let (mut animated, mut video, mut voice_note) = (false, false, false);
    let (mut emoji, mut name, mut duration) = (None, "", 0);
    for a in &d.attributes {
        match a {
            Attribute::ImageSize(t) => (l, h) = (side(t.w), side(t.h)),
            Attribute::Video(t) => (video, l, h) = (true, side(t.w), side(t.h)),
            Attribute::Animated => animated = true,
            Attribute::Audio(t) => (voice_note, duration) = (t.voice, u32::try_from(t.duration).unwrap_or(0).saturating_mul(1000)),
            Attribute::Sticker(t) => emoji = Some(t.alt.as_str()),
            Attribute::Filename(t) => name = &t.file_name,
            _ => {}
        }
    }
    let size = u64::try_from(d.size).unwrap_or(u64::MAX);
    let whole_number = || Some((String::new(), size, l, h));
    let thumb = || pick(d.thumbs.as_deref().unwrap_or_default()).map(|t| (t.name, t.bytes, t.l, t.h));
    let mime = d.mime_type.as_str();
    let image = matches!(mime, "image/jpeg" | "image/png" | "image/webp");
    let (kind, choice) = match emoji {
        // Animated stickers (TGS, WebM): the app can't play them, their still thumbnail is enough.
        Some(_) => (MediaKind::Image, if mime == "image/webp" { whole_number() } else { thumb() }),
        None if mime == "image/gif" || (animated && mime == "video/mp4") => (MediaKind::Gif, whole_number()),
        // The still image first: the video only comes on request.
        None if video || mime.starts_with("video/") => (MediaKind::Video, thumb().or_else(whole_number)),
        None if image && size <= MAX as u64 => (MediaKind::Image, whole_number()),
        None if mime.starts_with("image/") => (MediaKind::Image, thumb()),
        None if voice_note || mime == "audio/ogg" => (MediaKind::Audio, (size <= MAX as u64).then(|| (String::new(), size, duration, 0))),
        None => (MediaKind::Image, None),
    };
    let Some((chosen, bytes, tl, th)) = choice else {
        return Attached::Label(match emoji {
            Some("") => "[sticker]".into(),
            Some(e) => format!("[sticker {}]", e.chars().take(16).collect::<String>()),
            None if kind == MediaKind::Audio => "[voice message]".into(),
            None if mime.starts_with("audio/") => "[audio]".into(),
            None if name.is_empty() => "[file]".into(),
            None => format!("[file] {}", name.chars().take(80).collect::<String>()),
        });
    };
    // The proportions of the media are better than those of its thumbnail, which are rounded.
    let (width, height) = if l > 0 && h > 0 { (l, h) } else { (tl, th) };
    let r = Reference {
        document: true,
        id: d.id,
        access: d.access_hash,
        proof: d.file_reference.clone(),
        thumb: chosen,
        size: bytes,
        dc: d.dc_id,
        whole_number: size,
    };
    Attached::Media(Media { kind, width, height, reference: r.write(), file: None })
}

// ---- Downloading -------------------------------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum RestPart {
    ReadAgain,
    AwaitIt(Duration),
    Abandon,
}

fn rest_part(x: &InvocationError, read_twice: bool, waits: u32) -> RestPart {
    match x {
        InvocationError::Rpc(r) if r.name.starts_with("FILE_REFERENCE_") && !read_twice => RestPart::ReadAgain,
        // FLOOD_WAIT, and FLOOD_PREMIUM_WAIT for free accounts.
        InvocationError::Rpc(r) if r.code == 420 && waits < MAX_WAITING => match r.value {
            Some(s) if s <= MAX_WAIT => RestPart::AwaitIt(Duration::from_secs(u64::from(s) + 1)),
            _ => RestPart::Abandon,
        },
        _ => RestPart::Abandon,
    }
}

/// `false` if the total would exceed `max`: the announced size proves nothing.
fn add(total: &mut Vec<u8>, chunk: &[u8], max: usize) -> bool {
    let ok = total.len() + chunk.len() <= max;
    if ok {
        total.extend_from_slice(chunk);
    }
    ok
}

/// Downloads in chunks. The library follows data centre changes; after a wait, we resume at the next chunk (`n`), with
/// what was already received (`o`).
async fn chunks(c: &Client, f: &File, o: &mut Vec<u8>, n: &mut i32, max: usize, read_twice: bool) -> Result<(), Rate> {
    let mut waits = 0;
    loop {
        let mut it = c.iter_download(f).skip_chunks(*n);
        let x = loop {
            match tokio::time::timeout(CHUNK_DELAY, it.next()).await {
                Err(_) => return Err(Rate::Other("timed out".into())),
                Ok(Ok(None)) => return Ok(()),
                Ok(Ok(Some(b))) if add(o, &b, max) => *n += 1,
                Ok(Ok(Some(_))) => return Err(Rate::Other("too big".into())),
                Ok(Err(x)) => break x,
            }
        };
        match rest_part(&x, read_twice, waits) {
            RestPart::ReadAgain => return Err(Rate::Stale),
            RestPart::AwaitIt(d) => tokio::time::sleep(d).await,
            RestPart::Abandon => return Err(Rate::Other(super::readable(x))),
        }
        waits += 1;
    }
}

enum Rate {
    Stale,
    Other(String),
}

/// Small file without a proof to renew (profile photo).
pub async fn simple(c: &Client, f: &File, max: usize) -> Result<Vec<u8>, String> {
    let (mut o, mut n) = (vec![], 0);
    match chunks(c, f, &mut o, &mut n, max, true).await {
        Ok(()) => Ok(o),
        Err(Rate::Other(t)) => Err(t),
        Err(Rate::Stale) => Err("reference expired".into()),
    }
}

/// Media of a message; if its proof has expired, reads the message again once.
pub async fn download_file(c: &Client, pair: Option<PeerRef>, id: &str, reference: &str, film: bool) -> Result<Vec<u8>, String> {
    let pick = |r: Reference| if film { r.film() } else { r };
    let mut r = pick(Reference::read(reference).ok_or("unreadable reference")?);
    let (mut o, mut n, mut read_twice) = (vec![], 0, false);
    loop {
        if r.size > MAX as u64 {
            return Err("too big".into());
        }
        match chunks(c, &r.file(), &mut o, &mut n, MAX, read_twice).await {
            Ok(()) => return Ok(o),
            Err(Rate::Other(t)) => return Err(t),
            Err(Rate::Stale) => {}
        }
        read_twice = true;
        let brand_new_one = pick(read_again(c, pair.ok_or("unknown conversation")?, id).await?);
        if !brand_new_one.same_file(&r) {
            (o, n) = (vec![], 0);
        }
        r = brand_new_one;
    }
}

async fn read_again(c: &Client, pair: PeerRef, id: &str) -> Result<Reference, String> {
    let id = id.parse().map_err(|_| "invalid message identifier")?;
    let reads = tokio::time::timeout(CHUNK_DELAY, c.get_messages_by_id(pair, &[id])).await.map_err(|_| "timed out")?;
    let m = reads.map_err(super::readable)?.pop().flatten().ok_or("message deleted")?;
    match attached(m.media().as_ref()) {
        Attached::Media(m) => Reference::read(&m.reference).ok_or_else(|| "unreadable reference".into()),
        _ => Err("the message no longer has media".into()),
    }
}

// ---- Sending -----------------------------------------------------------------------------------------------------

/// Name and type of a file to send, from its content: Telegram trusts the extension.
pub fn format(bytes: &[u8], kind: MediaKind) -> Result<(&'static str, &'static str), String> {
    if bytes.is_empty() || bytes.len() > MAX_SENDING {
        return Err("The file is empty or too big.".into());
    }
    match bytes {
        [0xff, 0xd8, 0xff, ..] => Ok(("photo.jpg", "image/jpeg")),
        [0x89, b'P', b'N', b'G', ..] => Ok(("photo.png", "image/png")),
        [b'G', b'I', b'F', b'8', ..] => Ok(("animation.gif", "image/gif")),
        [b'O', b'g', b'g', b'S', ..] => Ok(("vocal.ogg", "audio/ogg")),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Ok(("video.mp4", "video/mp4")),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => match kind {
            // It would arrive frozen at the other end.
            MediaKind::Gif => Err("Telegram doesn't animate WebP images. Send a GIF instead.".into()),
            _ => Ok(("photo.webp", "image/webp")),
        },
        _ => Err("Telegram doesn't accept this image format.".into()),
    }
}

/// Curve of a voice message: a hundred 5-bit values, one after another.
pub fn wave(bytes: &[u8]) -> Option<Vec<u8>> {
    let v = lazarus_voice::read(bytes).ok()?.wave(100);
    let mut o = vec![0u8; (v.len() * 5).div_ceil(8)];
    for (i, x) in v.iter().enumerate() {
        let (n, bit) = ((x * 31.0) as u16, i * 5);
        let two = n << (bit % 8);
        o[bit / 8] |= two as u8;
        if let Some(b) = o.get_mut(bit / 8 + 1) {
            *b |= (two >> 8) as u8;
        }
    }
    Some(o)
}

/// Describes the file already uploaded: photo, silent looping animation, video, or voice message and its curve.
pub fn piece(file: tl::enums::InputFile, (name, mime): (&str, &str), m: &Media, bytes: usize, wave: Option<Vec<u8>>) -> InputMedia {
    let dim = |n: u32| n.min(16_384) as i32;
    let (w, h) = (dim(m.width), dim(m.height));
    let mut attributes: Vec<Attribute> = vec![tl::types::DocumentAttributeFilename { file_name: name.into() }.into()];
    let animated = mime == "image/gif" || (mime == "video/mp4" && m.kind == MediaKind::Gif);
    if mime == "audio/ogg" {
        // A name would turn it into a file.
        attributes.clear();
        let duration = m.width.div_ceil(1000).min(i32::MAX as u32) as i32;
        attributes.push(tl::types::DocumentAttributeAudio { voice: true, duration, title: None, performer: None, waveform: wave }.into());
    } else if mime == "video/mp4" {
        attributes.push(
            tl::types::DocumentAttributeVideo {
                round_message: false,
                supports_streaming: !animated,
                nosound: animated,
                duration: 0.0,
                w,
                h,
                preload_prefix_size: None,
                video_start_ts: None,
                video_codec: None,
            }
            .into(),
        );
    } else if !animated && bytes <= MAX_PHOTO && m.width.saturating_add(m.height) <= PHOTO_SIDES {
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
    if animated {
        attributes.push(Attribute::Animated);
    }
    tl::types::InputMediaUploadedDocument {
        // True would ask to keep a silent video as a video, hence without looping.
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

    fn size(t: &str, w: i32, h: i32, size: i32) -> PhotoSize {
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

    fn msg_doc(mime: &str, size: i64, attributes: Vec<Attribute>, thumbs: Option<Vec<PhotoSize>>) -> MediaTg {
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

    fn video(w: i32, h: i32) -> Attribute {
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

    fn image(w: i32, h: i32) -> Attribute {
        tl::types::DocumentAttributeImageSize { w, h }.into()
    }

    fn sticker(alt: &str) -> Attribute {
        tl::types::DocumentAttributeSticker {
            mask: false,
            alt: alt.into(),
            stickerset: tl::enums::InputStickerSet::Empty,
            mask_coords: None,
        }
        .into()
    }

    fn media(m: &MediaTg) -> (Media, Reference) {
        match attached(Some(m)) {
            Attached::Media(m) => {
                let r = Reference::read(&m.reference).unwrap();
                (m, r)
            }
            j => panic!("{j:?}"),
        }
    }

    fn label(m: &MediaTg) -> String {
        match attached(Some(m)) {
            Attached::Label(t) => t,
            j => panic!("{j:?}"),
        }
    }

    #[test]
    fn photo_of_reasonable_size() {
        let progressive =
            tl::types::PhotoSizeProgressive { r#type: "y".into(), w: 1280, h: 960, sizes: vec![10_000, 90_000, 50_000] }.into();
        let preview = tl::types::PhotoStrippedSize { r#type: "i".into(), bytes: vec![1, 2, 3] }.into();
        let (m, r) = media(&msg_photo(vec![preview, size("m", 320, 240, 9_000), progressive, size("w", 2560, 1920, 900_000)], None));
        assert_eq!((m.kind, m.width, m.height, m.file), (MediaKind::Image, 1280, 960, None));
        assert_eq!((r.thumb.as_str(), r.size, r.dc, r.document), ("y", 90_000, 4, false));
        // Nothing under 1280 px: the smallest one.
        let (_, r) = media(&msg_photo(vec![size("w", 2560, 1920, 9), size("z", 5000, 4000, 9)], None));
        assert_eq!(r.thumb, "w");
    }

    #[test]
    fn unusable_or_ephemeral_photo() {
        assert_eq!(label(&msg_photo(vec![], None)), "[photo]");
        assert_eq!(label(&msg_photo(vec![size("y", 10, 10, -5)], None)), "[photo]");
        assert_eq!(label(&msg_photo(vec![size("y", 10, 10, 5)], Some(10))), "[disappearing photo]");
    }

    #[test]
    fn kinds_of_documents() {
        let thumb = || Some(vec![size("m", 320, 180, 5_000)]);
        let (m, r) = media(&msg_doc("video/mp4", 500_000, vec![video(640, 360), Attribute::Animated], thumb()));
        assert_eq!((m.kind, m.width, m.height), (MediaKind::Gif, 640, 360));
        assert_eq!((r.thumb.as_str(), r.size), ("", 500_000));
        let (m, _) = media(&msg_doc("image/gif", 5, vec![image(9, 8)], None));
        assert_eq!((m.kind, m.width, m.height), (MediaKind::Gif, 9, 8));
        // A video: its thumbnail, but its own proportions.
        let (m, r) = media(&msg_doc("video/mp4", 900_000_000, vec![video(1920, 1080)], thumb()));
        assert_eq!((m.kind, m.width, m.height), (MediaKind::Video, 1920, 1080));
        assert_eq!((r.thumb.as_str(), r.size), ("m", 5_000));
        let (m, r) = media(&msg_doc("image/png", 700, vec![image(-4, 2_000_000)], None));
        assert_eq!((m.kind, m.width, m.height, r.thumb.as_str()), (MediaKind::Image, 0, 16_384, ""));
        // Too big to be taken whole.
        let (m, r) = media(&msg_doc("image/png", MAX as i64 + 1, vec![image(400, 200)], thumb()));
        assert_eq!((m.kind, m.width, r.thumb.as_str()), (MediaKind::Image, 400, "m"));
    }

    #[test]
    fn stickers() {
        let (m, r) = media(&msg_doc("image/webp", 20_000, vec![image(512, 512), sticker("😀")], None));
        assert_eq!((m.kind, m.width, r.thumb.as_str()), (MediaKind::Image, 512, ""));
        let tgs = |v| msg_doc("application/x-tgsticker", 20_000, vec![image(512, 512), sticker("😀")], v);
        let (m, r) = media(&tgs(Some(vec![size("m", 128, 128, 4_000)])));
        assert_eq!((m.kind, r.thumb.as_str()), (MediaKind::Image, "m"));
        assert_eq!(label(&tgs(None)), "[sticker 😀]");
    }

    #[test]
    fn voice_notes() {
        let audio = |voice| {
            Attribute::Audio(tl::types::DocumentAttributeAudio { voice, duration: 7, title: None, performer: None, waveform: None })
        };
        let (m, r) = media(&msg_doc("audio/ogg", 9_000, vec![audio(true)], None));
        assert_eq!((m.kind, m.width, m.height, r.thumb.as_str(), r.size), (MediaKind::Audio, 7000, 0, "", 9_000));
        assert_eq!(label(&msg_doc("audio/ogg", MAX as i64 + 1, vec![audio(true)], None)), "[voice message]");

        let o = lazarus_voice::encode(&vec![0.5; 48_000]).unwrap();
        let f = format(&o, MediaKind::Audio).unwrap();
        let k = Media { kind: MediaKind::Audio, width: 1001, height: 0, reference: String::new(), file: None };
        let curve = wave(&o).unwrap();
        let dropped = tl::types::InputFile { id: 1, parts: 1, name: "a".into(), md5_checksum: String::new() }.into();
        assert_eq!(curve.len(), 63);
        let InputMedia::UploadedDocument(d) = piece(dropped, f, &k, o.len(), Some(curve)) else { panic!() };
        let [Attribute::Audio(x)] = &d.attributes[..] else { panic!("a name would turn it into a file") };
        assert!(x.voice && x.duration == 2 && x.waveform.is_some() && d.mime_type == "audio/ogg");
    }

    #[test]
    fn other_types_spelled_out() {
        let name = tl::types::DocumentAttributeFilename { file_name: "lease.pdf".into() }.into();
        assert_eq!(label(&msg_doc("application/pdf", 5, vec![name], None)), "[file] lease.pdf");
        assert_eq!(label(&msg_doc("audio/mpeg", 5, vec![], None)), "[audio]");
        assert_eq!(attached(None), Attached::Nothing);
    }

    #[test]
    fn reference_read_back_identical() {
        let (_, r) = media(&msg_photo(vec![size("x", 800, 600, 70_000)], None));
        assert_eq!(Reference::read(&r.write()).unwrap(), r);
        assert_eq!((r.id, r.access, r.proof.as_slice()), (11, -22, &[0u8, 1, 255][..]));
        let expected =
            tl::types::InputPhotoFileLocation { id: 11, access_hash: -22, file_reference: vec![0, 1, 255], thumb_size: "x".into() };
        assert_eq!(r.file().spot, expected.into());
        assert!(Reference::read("").is_none() && Reference::read("{}").is_none());
    }

    #[test]
    fn aftermath_of_a_failure() {
        let rpc = |code, name: &str, value| InvocationError::Rpc(RpcError { code, name: name.into(), value, caused_by: None });
        let stale = rpc(400, "FILE_REFERENCE_EXPIRED", None);
        assert_eq!(rest_part(&stale, false, 0), RestPart::ReadAgain);
        assert_eq!(rest_part(&stale, true, 0), RestPart::Abandon);
        assert_eq!(rest_part(&rpc(420, "FLOOD_WAIT", Some(3)), false, 0), RestPart::AwaitIt(Duration::from_secs(4)));
        assert_eq!(rest_part(&rpc(420, "FLOOD_WAIT", Some(3)), false, MAX_WAITING), RestPart::Abandon);
        assert_eq!(rest_part(&rpc(420, "FLOOD_WAIT", Some(9_000)), false, 0), RestPart::Abandon);
        assert_eq!(rest_part(&rpc(400, "LOCATION_INVALID", None), false, 0), RestPart::Abandon);
    }

    /// Client without a network: the `runner` is never started.
    pub fn offline() -> Client {
        let s = super::super::SessionFile::open(std::path::Path::new("/nonexistent/lazarus-tg.json")).unwrap();
        Client::new(grammers_mtsender::SenderPool::new(std::sync::Arc::new(s), 1).handle)
    }

    #[tokio::test]
    async fn too_big_media_refused() {
        // Before: the announced size is enough, without any request.
        let (m, _) = media(&msg_doc("video/mp4", MAX as i64 + 1, vec![video(1, 1), Attribute::Animated], None));
        assert_eq!(download_file(&offline(), None, "1", &m.reference, false).await, Err("too big".into()));
        // During: the announced size was lying.
        let mut o = vec![];
        assert!(add(&mut o, &[0; 6], 10));
        assert!(!add(&mut o, &[0; 5], 10));
        assert_eq!(o.len(), 6);
        assert!(format(&vec![0xff; MAX_SENDING + 1], MediaKind::Image).is_err());
    }

    #[test]
    fn formatting_of_sendings() {
        let file = || tl::types::InputFile { id: 1, parts: 1, name: "a".into(), md5_checksum: String::new() }.into();
        let m = |kind, width, height| Media { kind, width, height, reference: String::new(), file: None };
        let jpeg = format(&[0xff, 0xd8, 0xff, 0xe0], MediaKind::Image).unwrap();
        assert!(matches!(piece(file(), jpeg, &m(MediaKind::Image, 800, 600), 4, None), InputMedia::UploadedPhoto(_)));
        // Outside the limits of a photo: document, with its dimensions.
        let doc = |p| match p {
            InputMedia::UploadedDocument(d) => d,
            _ => panic!("document expected"),
        };
        let d = doc(piece(file(), jpeg, &m(MediaKind::Image, 9_000, 9_000), 4, None));
        assert!(d.attributes.contains(&image(9_000, 9_000)) && !d.attributes.contains(&Attribute::Animated));
        doc(piece(file(), jpeg, &m(MediaKind::Image, 800, 600), MAX_PHOTO + 1, None));

        let d = doc(piece(file(), format(b"GIF89a", MediaKind::Gif).unwrap(), &m(MediaKind::Gif, 9, 8), 6, None));
        assert_eq!(d.mime_type, "image/gif");
        assert!(d.attributes.contains(&Attribute::Animated) && !d.force_file);
        let mp4 = format(b"\0\0\0\x18ftypmp42", MediaKind::Gif).unwrap();
        let d = doc(piece(file(), mp4, &m(MediaKind::Gif, 9, 8), 12, None));
        assert!(d.attributes.contains(&Attribute::Animated) && !d.nosound_video);
        assert!(d.attributes.iter().any(|a| matches!(a, Attribute::Video(v) if v.nosound && (v.w, v.h) == (9, 8))));
        let d = doc(piece(file(), mp4, &m(MediaKind::Video, 9, 8), 12, None));
        assert!(!d.attributes.contains(&Attribute::Animated));

        assert!(format(b"RIFF\0\0\0\0WEBPVP8X", MediaKind::Gif).is_err());
        assert!(format(b"<svg/>", MediaKind::Image).is_err() && format(b"", MediaKind::Image).is_err());
    }
}
