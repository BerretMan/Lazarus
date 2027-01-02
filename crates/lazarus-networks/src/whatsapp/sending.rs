//! Sendings, one by one and in order, without blocking receiving while an image goes up.
use super::medias::Medias;
use super::register::{Actor, Gesture, Profile, Sharing};
use super::{DELAY, film, remote};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage};
use lazarus_core::connector::{Emitter, HubEvent};
use lazarus_core::driver::failure;
use lazarus_core::model::{Media, MediaKind, State, now_ms};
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

const RAMP_DELAY: Duration = Duration::from_secs(180);
/// Largest side of a photo sent.
const SIDE: u32 = 2560;
const THUMB_SIDE: u32 = 100;

/// Sent later, WhatsApp refuses the edit, or the others ignore it without saying so.
const EDIT_DELAY: i64 = 15 * 60;
const DELETE_DELAY: i64 = 60 * 3600;

pub enum WhatPart {
    Message { text: String, local: String, media: Option<Media> },
    ReactTo { id: String, emoji: String },
    Delete { id: String },
    Edit { id: String, text: String },
}

/// Order to carry out. Abandoned (cutoff, stop), it is reported as failed instead of staying unanswered.
pub struct Sending {
    e: Emitter,
    conv: String,
    what_part: WhatPart,
    finished: bool,
}

impl Drop for Sending {
    fn drop(&mut self) {
        if !self.finished {
            self.fail(None);
        }
    }
}

fn seconds() -> i64 {
    now_ms() / 1000
}

/// A message sent from this session keeps its local identifier in the interface for a while.
type Locals = HashMap<String, String>;

impl Sending {
    pub fn new(e: Emitter, conv: String, what_part: WhatPart) -> Self {
        Self { e, conv, what_part, finished: false }
    }

    /// `notice`: what to say on top of the failure shown on the message.
    fn fail(&mut self, notice: Option<String>) {
        self.finished = true;
        let tell = |t: String| self.e.emit(HubEvent::Notice(t));
        let conv = self.conv.clone();
        match &self.what_part {
            WhatPart::Message { local, .. } => {
                notice.map(tell);
                failure(&self.e, conv, local.clone());
            }
            WhatPart::ReactTo { id, .. } => {
                tell(notice.unwrap_or("Reaction not sent.".into()));
                self.e.emit(HubEvent::Reaction { conv, id: id.clone(), author: String::new(), emoji: String::new() });
            }
            WhatPart::Delete { .. } => tell(notice.unwrap_or("Message not deleted.".into())),
            WhatPart::Edit { .. } => tell(notice.unwrap_or("Message not edited.".into())),
        }
    }

    async fn leave(mut self, m: &Medias, r: &Sharing, locals: &mut Locals) {
        match self.try_it(m, r, locals).await {
            Ok(rest_part) => {
                self.finished = true;
                if let Some(x) = rest_part {
                    self.e.emit(x);
                }
            }
            Err(notice) => self.fail(notice),
        }
    }

    async fn try_it(&self, m: &Medias, r: &Sharing, locals: &mut Locals) -> Result<Option<HubEvent>, Option<String>> {
        let chat: Jid = self.conv.parse().map_err(|_| None)?;
        let conv = self.conv.clone();
        let refusal = |t: &str| Err(Some(t.to_string()));
        let aims = |id: &String| locals.get(id).unwrap_or(id).clone();
        match &self.what_part {
            WhatPart::Message { text, local, media } => {
                let msg = match media {
                    None => wa::Message::text(text.clone()),
                    Some(k) => self.attach(m, k, text).await?,
                };
                let s = await_it(m.client.send_message(chat, msg), "Message not sent").await?;
                let id = remote(&s);
                let mut r = r.take();
                r.note_down(&conv, &id, Profile { joint: media.is_some(), date: seconds(), ..Default::default() });
                if media.is_some() {
                    r.keep_media(&id, (*s.message).clone());
                }
                locals.insert(local.clone(), id.clone());
                Ok(Some(HubEvent::Receipt { conv, local: local.clone(), remote: Some(id), state: State::Sent }))
            }
            WhatPart::ReactTo { id, emoji } => {
                let id = aims(id);
                let Some(f) = r.take().profile(&conv, &id).cloned() else {
                    return refusal("Reaction not sent: this message is too old, use the phone.");
                };
                let author: Option<Jid> = f.author.parse().ok();
                let target_one = reference(&chat, &id, author.as_ref(), f.author.is_empty())?;
                await_it(m.client.send_reaction(&target_one, emoji), "Reaction not sent").await?;
                Ok(None)
            }
            WhatPart::Delete { id } => {
                let id = aims(id);
                my_own(r.take().profile(&conv, &id), seconds(), DELETE_DELAY).map_err(|x| Some(format!("Message not deleted: {x}")))?;
                await_it(m.client.revoke_message(&reference(&chat, &id, None, true)?), "Message not deleted").await?;
                Ok(r.take().act(&conv, &id, Actor::Safe, Gesture::Withdrawal))
            }
            WhatPart::Edit { id, text } => {
                let id = aims(id);
                let msg = {
                    let r = r.take();
                    let f = my_own(r.profile(&conv, &id), seconds(), EDIT_DELAY);
                    let f = f.map_err(|x| Some(format!("Message not edited: {x}")))?;
                    match (f.joint, text.trim().is_empty()) {
                        (true, _) => r.media(&id).and_then(|m| m.media_with_caption(text)),
                        (false, true) => return refusal("Message not edited: it would be empty."),
                        (false, false) => Some(wa::Message::text(text.clone())),
                    }
                };
                let Some(msg) = msg else { return refusal("Caption not edited: use the phone.") };
                let prompt = EditRequest::new(reference(&chat, &id, None, true)?, msg);
                await_it(m.client.edit_message(prompt), "Message not edited").await?;
                Ok(r.take().act(&conv, &id, Actor::Safe, Gesture::Text(text.clone())))
            }
        }
    }

    async fn attach(&self, m: &Medias, k: &Media, text: &str) -> Result<wa::Message, Option<String>> {
        let said = |t: &str| Some(t.to_string());
        let unreadable = || said("File not sent: WhatsApp only accepts JPEG, PNG, WebP, GIF and MP4 here.");
        if m.brakes() {
            return Err(said("WhatsApp asks to slow down: sending files is paused for an hour."));
        }
        let (medias, name) = (self.e.medias().clone(), k.file.clone().ok_or_else(unreadable)?);
        let kind = k.kind;
        let ready = tokio::task::spawn_blocking(move || prepare(medias.read(&name).ok()?, kind)).await;
        let ready = ready.ok().flatten().ok_or_else(unreadable)?;
        let goes_up = m.client.upload(ready.bytes, ready.shape.type_media(), Default::default());
        let r = match tokio::time::timeout(RAMP_DELAY, goes_up).await {
            Ok(Ok(r)) => r,
            Ok(Err(x)) => {
                m.note_down(&x);
                return Err(said("File not sent: WhatsApp didn't accept it."));
            }
            Err(_) => return Err(said("File not sent: the connection is too slow.")),
        };
        Ok(message(r, ready.shape, ready.thumb, text, (k.width, k.height)))
    }
}

async fn await_it(f: impl Future<Output = Result<SendResult, SendError>>, what_part: &str) -> Result<SendResult, Option<String>> {
    match tokio::time::timeout(DELAY, f).await {
        Ok(r) => r.map_err(|x| Some(format!("{what_part}: {x}"))),
        Err(_) => Err(Some(format!("{what_part}: WhatsApp isn't answering."))),
    }
}

fn reference<'a>(chat: &'a Jid, id: &str, author: Option<&'a Jid>, mine: bool) -> Result<MessageRef<'a>, Option<String>> {
    MessageId::new(id).and_then(|id| MessageRef::new(chat, id, author, mine)).map_err(|_| None)
}

/// Refuses here what WhatsApp would let through without effect for the others.
fn my_own(f: Option<&Profile>, t: i64, delay: i64) -> Result<&Profile, &'static str> {
    match f {
        Some(f) if !f.author.is_empty() => Err("it isn't yours."),
        Some(f) if t - f.date <= delay => Ok(f),
        _ => Err("it is too old for WhatsApp."),
    }
}

pub async fn dispatch(m: Arc<Medias>, r: Sharing, mut file: mpsc::UnboundedReceiver<Sending>) {
    let mut locals = Locals::new();
    while let Some(x) = file.recv().await {
        x.leave(&m, &r, &mut locals).await;
    }
}

#[derive(Debug, PartialEq)]
pub enum Shape {
    Photo {
        width: u32,
        height: u32,
    },
    Video {
        gif: bool,
    },
    VoiceNote {
        seconds: u32,
        wave: Vec<u8>,
    },
    /// Animation that couldn't be converted to MP4: attached as it is, it stays animated.
    File {
        mime: &'static str,
        name: &'static str,
    },
}

impl Shape {
    fn type_media(&self) -> MediaType {
        match self {
            Shape::Photo { .. } => MediaType::Image,
            Shape::Video { gif: true } => MediaType::Gif,
            Shape::Video { gif: false } => MediaType::Video,
            Shape::VoiceNote { .. } => MediaType::Audio,
            Shape::File { .. } => MediaType::Document,
        }
    }
}

pub struct Ready {
    pub bytes: Vec<u8>,
    pub shape: Shape,
    pub thumb: Option<Vec<u8>>,
}

/// The content decides the type, not what is announced. `None`: unsupported format.
pub fn prepare(bytes: Vec<u8>, kind: MediaKind) -> Option<Ready> {
    if kind == MediaKind::Audio {
        let sound = lazarus_voice::read(&bytes).ok().filter(|_| lazarus_voice::is_ogg(&bytes))?;
        // WhatsApp expects 64 points, from 0 to 100.
        let wave = sound.wave(64).into_iter().map(|x| (x * 100.0) as u8).collect();
        let seconds = sound.milliseconds().div_ceil(1000);
        return Some(Ready { bytes, shape: Shape::VoiceNote { seconds, wave }, thumb: None });
    }
    if bytes.get(4..8) == Some(b"ftyp") {
        let quicktime = bytes.get(8..12) == Some(b"qt  ");
        return (!quicktime).then_some(Ready { bytes, shape: Shape::Video { gif: kind == MediaKind::Gif }, thumb: None });
    }
    let (image, format) = decoder(&bytes)?;
    let thumb = jpeg(&image.thumbnail(THUMB_SIDE, THUMB_SIDE), 60);
    if matches!(format, ImageFormat::Gif | ImageFormat::WebP)
        && (format != ImageFormat::Gif || animated_gif(&bytes))
        && let Some(bytes) = film::convert(&bytes)
    {
        return Some(Ready { bytes, shape: Shape::Video { gif: true }, thumb });
    }
    let file = match format {
        ImageFormat::Gif if animated_gif(&bytes) => Some(Shape::File { mime: "image/gif", name: "animation.gif" }),
        ImageFormat::WebP if webp::is_animated(&bytes) => Some(Shape::File { mime: "image/webp", name: "animation.webp" }),
        _ => None,
    };
    if let Some(shape) = file {
        return Some(Ready { bytes, shape, thumb });
    }
    // Always encoded again, even if already a JPEG: the GPS position and the device model don't leave.
    let image = if image.width().max(image.height()) > SIDE { image.thumbnail(SIDE, SIDE) } else { image };
    let shape = Shape::Photo { width: image.width(), height: image.height() };
    Some(Ready { bytes: jpeg(&image, 88)?, shape, thumb })
}

pub(super) fn limits() -> Limits {
    let mut l = Limits::default();
    (l.max_image_width, l.max_image_height) = (Some(16_384), Some(16_384));
    l
}

fn decoder(bytes: &[u8]) -> Option<(DynamicImage, ImageFormat)> {
    let mut l = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    l.limits(limits());
    let format = l.format()?;
    let mut d = l.into_decoder().ok()?;
    let direction = d.orientation().ok();
    let mut image = DynamicImage::from_decoder(d).ok()?;
    if let Some(s) = direction {
        image.apply_orientation(s);
    }
    Some((image, format))
}

fn animated_gif(bytes: &[u8]) -> bool {
    use image::AnimationDecoder;
    let Ok(mut d) = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)) else { return false };
    d.set_limits(limits()).is_ok() && d.into_frames().take(2).filter(Result::is_ok).count() == 2
}

/// Neither JPEG nor video has transparency: white background, otherwise it would turn black.
pub(super) fn on_white(image: &DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let i = image.to_rgba8();
    RgbImage::from_fn(i.width(), i.height(), |x, y| {
        let [r, v, b, a] = i.get_pixel(x, y).0;
        let mixed = |c: u8| ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a))) / 255) as u8;
        image::Rgb([mixed(r), mixed(v), mixed(b)])
    })
}

fn jpeg(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let opaque = on_white(image);
    let mut s = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut s, quality).encode_image(&opaque).ok()?;
    Some(s)
}

fn message(
    r: whatsapp_rust::upload::UploadResponse,
    shape: Shape,
    thumb: Option<Vec<u8>>,
    caption: &str,
    announcement: (u32, u32),
) -> wa::Message {
    let caption = Some(caption.to_string()).filter(|t| !t.is_empty());
    match shape {
        Shape::Photo { width, height } => {
            let mut o = ImageOptions::default();
            (o.caption, o.jpeg_thumbnail) = (caption, thumb);
            let mut m = media::image_message(r, o);
            m.image_message.modify(|i| (i.width, i.height) = (Some(width), Some(height)));
            m
        }
        Shape::Video { gif } => {
            let mut o = VideoOptions::default();
            (o.caption, o.gif_playback) = (caption, gif.then_some(true));
            o.jpeg_thumbnail = thumb;
            let mut m = media::video_message(r, o);
            if announcement.0 > 0 && announcement.1 > 0 {
                m.video_message.modify(|v| (v.width, v.height) = (Some(announcement.0), Some(announcement.1)));
            }
            m
        }
        Shape::VoiceNote { seconds, wave } => {
            let mut o = AudioOptions::default();
            (o.mimetype, o.ptt) = (Some(lazarus_voice::MIME.into()), Some(true));
            (o.duration_seconds, o.waveform) = (Some(seconds), Some(wave));
            media::audio_message(r, o)
        }
        Shape::File { mime, name } => {
            let mut o = DocumentOptions::default();
            (o.caption, o.jpeg_thumbnail) = (caption, thumb);
            (o.mimetype, o.file_name) = (Some(mime.into()), Some(name.into()));
            media::document_message(r, o)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Frame, Rgba, RgbaImage};
    use lazarus_core::model::Network;

    #[test]
    fn voice_note() {
        let sound: Vec<f32> = (0..72_000).map(|i| (i as f32 * 0.03).sin() * i as f32 / 72_000.0).collect();
        let o = lazarus_voice::encode(&sound).unwrap();
        let p = prepare(o.clone(), MediaKind::Audio).unwrap();
        assert!(p.bytes == o && p.shape.type_media() == MediaType::Audio, "goes as it is");
        let Shape::VoiceNote { seconds, wave } = p.shape else { panic!() };
        assert_eq!((seconds, wave.len(), wave.iter().max()), (2, 64, Some(&100)));
        assert!(wave[5] < wave[60]);
        // A sound WhatsApp wouldn't read.
        assert!(prepare(b"RIFF....WAVEfmt ".to_vec(), MediaKind::Audio).is_none());
    }

    fn uni(l: u32, h: u32, p: [u8; 4]) -> DynamicImage {
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(l, h, Rgba(p)))
    }

    fn encode(i: &DynamicImage, f: ImageFormat) -> Vec<u8> {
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
    fn photo_reencoded_as_opaque_jpeg() {
        for f in [ImageFormat::Png, ImageFormat::WebP] {
            let p = prepare(encode(&uni(300, 200, [0, 0, 0, 0]), f), MediaKind::Image).unwrap();
            assert_eq!(p.shape, Shape::Photo { width: 300, height: 200 });
            assert_eq!(image::guess_format(&p.bytes).unwrap(), ImageFormat::Jpeg);
            // Transparent becomes white.
            assert!(image::load_from_memory(&p.bytes).unwrap().to_rgb8().get_pixel(5, 5).0.iter().all(|c| *c > 250));
            let v = image::load_from_memory(&p.thumb.unwrap()).unwrap();
            assert_eq!(v.width(), THUMB_SIDE);
        }
    }

    #[test]
    fn exif_applied_then_removed() {
        // 40x20 JPEG with an EXIF block “rotate by 90°”: it must leave upright and without metadata.
        let nu = jpeg(&uni(40, 20, [9, 9, 9, 255]), 80).unwrap();
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
        let mut o = vec![0xFF, 0xD8, 0xFF, 0xE1];
        o.extend(((exif.len() + 2) as u16).to_be_bytes());
        o.append(&mut exif);
        o.extend(&nu[2..]);
        let p = prepare(o, MediaKind::Image).unwrap();
        assert_eq!(p.shape, Shape::Photo { width: 20, height: 40 });
        assert!(!p.bytes.windows(4).any(|w| w == b"Exif"));
    }

    #[test]
    fn too_large_photo_reduced() {
        let p = prepare(encode(&uni(SIDE * 2, 100, [1, 2, 3, 255]), ImageFormat::Png), MediaKind::Image).unwrap();
        assert_eq!(p.shape, Shape::Photo { width: SIDE, height: 50 });
    }

    #[test]
    fn gif_and_video() {
        let p = prepare(gif(3), MediaKind::Gif).unwrap();
        assert_eq!(p.shape, Shape::Video { gif: true });
        assert!(p.bytes.get(4..8) == Some(b"ftyp") && p.thumb.is_some());
        assert!(matches!(prepare(gif(1), MediaKind::Gif).unwrap().shape, Shape::Photo { .. }));
        let mp4 = b"\0\0\0\x18ftypmp42....".to_vec();
        assert_eq!(prepare(mp4.clone(), MediaKind::Gif).unwrap().shape, Shape::Video { gif: true });
        assert_eq!(prepare(mp4, MediaKind::Video).unwrap().shape, Shape::Video { gif: false });
        assert!(prepare(b"\0\0\0\x18ftypqt  ....".to_vec(), MediaKind::Video).is_none());
        assert!(prepare(b"not an image".to_vec(), MediaKind::Image).is_none());
        // Cut on the way: refused, not half sent.
        assert!(prepare(encode(&uni(90, 90, [1, 2, 3, 255]), ImageFormat::Png)[..60].to_vec(), MediaKind::Image).is_none());
    }

    #[test]
    fn abandonment_reported() {
        let (tx, rx) = std::sync::mpsc::channel();
        let e = Emitter::new(Network::WhatsApp, tx, Arc::new(|| {}));
        let id = || "A".to_string();
        let give_up = |q| {
            drop(Sending::new(e.clone(), "c".into(), q));
            rx.try_iter().map(|(_, e)| e).collect::<Vec<_>>()
        };
        let l = give_up(WhatPart::Message { text: "t".into(), local: "l".into(), media: None });
        assert_eq!(l, [HubEvent::Receipt { conv: "c".into(), local: "l".into(), remote: None, state: State::Failure }]);
        // The notice, then the reaction taken off the screen.
        let l = give_up(WhatPart::ReactTo { id: id(), emoji: "👍".into() });
        let withdrawn_one = HubEvent::Reaction { conv: "c".into(), id: id(), author: String::new(), emoji: String::new() };
        assert!(matches!(&l[..], [HubEvent::Notice(_), r] if *r == withdrawn_one));
        assert!(matches!(&give_up(WhatPart::Delete { id: id() })[..], [HubEvent::Notice(_)]));
        assert!(matches!(&give_up(WhatPart::Edit { id: id(), text: "t".into() })[..], [HubEvent::Notice(_)]));
    }

    #[test]
    fn only_mine_and_in_time() {
        let f = |a: &str| Profile { author: a.into(), date: 1000, ..Default::default() };
        assert!(my_own(Some(&f("")), 1000 + EDIT_DELAY, EDIT_DELAY).is_ok());
        assert!(my_own(Some(&f("")), 1001 + EDIT_DELAY, EDIT_DELAY).is_err());
        assert!(my_own(Some(&f("7@lid")), 1000, EDIT_DELAY).is_err());
        assert!(my_own(None, 1000, EDIT_DELAY).is_err());
    }
}
