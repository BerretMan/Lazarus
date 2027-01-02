//! What a WhatsApp message shows: text or caption, and media to download.
use super::register::Gesture;
use lazarus_core::medias::MAX;
use lazarus_core::model::{Media, MediaKind};
use serde::{Deserialize, Serialize};
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::waproto::whatsapp::message::protocol_message::Type;
use whatsapp_rust::waproto::whatsapp::message_association::AssociationType;

/// Beyond that, the announced dimensions are wrong or hostile.
const MAX_SIDE: u32 = 20_000;

/// What it takes to download a media again: content of `Media::reference`. No `Debug`: it carries the key.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Reference {
    #[serde(rename = "chemin")]
    pub path: String,
    #[serde(rename = "cle")]
    pub key: [u8; 32],
    /// SHA-256 fingerprints of the plain file, then of the encrypted one.
    #[serde(rename = "clair")]
    pub plain: [u8; 32],
    #[serde(rename = "chiffre")]
    pub encrypted: [u8; 32],
    #[serde(rename = "taille")]
    pub size: u64,
    /// Video or GIF; otherwise image or sticker. The key is derived differently.
    pub video: bool,
    /// Voice message. Absent from references written before 0.5.
    #[serde(default)]
    pub audio: bool,
    /// Me and the author: required to ask the phone again for an expired media.
    #[serde(rename = "moi")]
    pub mine: bool,
    #[serde(rename = "auteur")]
    pub author: String,
}

impl Reference {
    /// `None`: unreadable, or media too big to be asked for.
    pub fn read(s: &str) -> Option<Self> {
        serde_json::from_str::<Self>(s).ok().filter(|r| r.size <= MAX as u64)
    }
}

#[derive(Debug, PartialEq)]
pub struct Content {
    pub text: String,
    pub media: Option<Media>,
}

fn label(m: &wa::Message) -> Option<&'static str> {
    Some(if m.image_message.is_set() {
        "[photo]"
    } else if m.video_message.is_set() || m.ptv_message.is_set() {
        "[video]"
    } else if m.audio_message.is_set() {
        if m.audio_message.as_option().is_some_and(|a| a.ptt == Some(true)) { "[voice message]" } else { "[audio]" }
    } else if m.document_message.is_set() {
        "[file]"
    } else if m.sticker_message.is_set() {
        "[sticker]"
    } else if m.contact_message.is_set() || m.contacts_array_message.is_set() {
        "[contact]"
    } else if m.location_message.is_set() || m.live_location_message.is_set() {
        "[location]"
    } else {
        return None;
    })
}

/// Second copy (high definition, video of a live photo) of a media already received: showing it would make a duplicate.
fn copy(m: &wa::Message) -> bool {
    [m, m.get_base_message()].iter().any(|m| {
        let a = m.message_context_info.as_option().and_then(|c| c.message_association.as_option());
        matches!(
            a.and_then(|a| a.association_type),
            Some(
                AssociationType::HD_IMAGE_DUAL_UPLOAD
                    | AssociationType::HD_VIDEO_DUAL_UPLOAD
                    | AssociationType::HEVC_VIDEO_DUAL_UPLOAD
                    | AssociationType::AV1_VIDEO_DUAL_UPLOAD
                    | AssociationType::STREAMED_HD_VIDEO_DUAL_UPLOAD
                    | AssociationType::ORIGINAL_VIDEO_DUAL_UPLOAD
                    | AssociationType::ORIGINAL_IMAGE_DUAL_UPLOAD
                    | AssociationType::MOTION_PHOTO
            )
        )
    })
}

/// Image, video, sound and sticker have the same fields in different types.
macro_rules! reference {
    ($m:expr, $video:expr, $audio:expr, $mine:expr, $author:expr) => {{
        let m = $m;
        let bytes32 = |b: &Option<Vec<u8>>| b.as_deref().and_then(|b| <[u8; 32]>::try_from(b).ok());
        // An address, a key or a fingerprint is missing: the media can't be got back, we keep the label.
        let reference = (|| {
            Some(Reference {
                path: m.direct_path.clone().filter(|c| !c.is_empty())?,
                key: bytes32(&m.media_key)?,
                plain: bytes32(&m.file_sha256)?,
                encrypted: bytes32(&m.file_enc_sha256)?,
                size: m.file_length.unwrap_or(0),
                video: $video,
                audio: $audio,
                mine: $mine,
                author: $author.to_string(),
            })
        })();
        reference.and_then(|r| serde_json::to_string(&r).ok())
    }};
}

macro_rules! joint {
    ($m:expr, $video:expr, $kind:expr, $mine:expr, $author:expr) => {{
        let (m, kind) = ($m, $kind);
        reference!(m, $video, false, $mine, $author).map(|reference| {
            let (l, h) = (m.width.unwrap_or(0), m.height.unwrap_or(0));
            let ok = (1..=MAX_SIDE).contains(&l) && (1..=MAX_SIDE).contains(&h);
            Media { kind, width: if ok { l } else { 0 }, height: if ok { h } else { 0 }, reference, file: None }
        })
    }};
}

/// `author`: address of the sender, as WhatsApp gave it. `None`: nothing to show (reaction, group key…).
pub fn content(m: &wa::Message, mine: bool, author: &str) -> Option<Content> {
    let b = m.get_base_message();
    if copy(m) {
        return None;
    }
    if let Some(t) = m.text_content().filter(|t| !t.is_empty()) {
        return Some(Content { text: t.into(), media: None });
    }
    let label = label(b)?;
    // “View once”: storing it would betray the person who sent it. WhatsApp keeps it for the phone.
    if m.is_view_once() {
        return Some(Content { text: format!("{label} view once, to open on the phone"), media: None });
    }
    let (image, video, sticker) = (b.image_message.as_option(), b.video_message.as_option(), b.sticker_message.as_option());
    let media = if let Some(image) = image {
        joint!(image, false, MediaKind::Image, mine, author)
    } else if let Some(video) = video.or(b.ptv_message.as_option()) {
        joint!(video, true, if video.gif_playback == Some(true) { MediaKind::Gif } else { MediaKind::Video }, mine, author)
    // A Lottie sticker is an archive of vector animation, not an image.
    } else if let Some(sticker) = sticker.filter(|s| s.is_lottie != Some(true) && s.mimetype.as_deref() != Some("application/was")) {
        joint!(sticker, false, if sticker.is_animated == Some(true) { MediaKind::Gif } else { MediaKind::Image }, mine, author)
    } else if let Some(sound) = b.audio_message.as_option() {
        let width = sound.seconds.unwrap_or(0).saturating_mul(1000);
        reference!(sound, false, true, mine, author).map(|reference| Media {
            kind: MediaKind::Audio,
            width,
            height: 0,
            reference,
            file: None,
        })
    } else {
        None
    };
    let caption = [
        image.and_then(|i| i.caption.as_deref()),
        video.and_then(|i| i.caption.as_deref()),
        b.document_message.as_option().and_then(|i| i.caption.as_deref().or(i.file_name.as_deref())),
    ];
    let caption = caption.into_iter().flatten().find(|t| !t.is_empty()).unwrap_or_default();
    let text = match &media {
        // A piece of music isn't a voice message: say so.
        Some(k) if k.kind == MediaKind::Audio && label == "[audio]" => label.into(),
        Some(_) => caption.into(),
        None if caption.is_empty() => label.into(),
        None => format!("{label} {caption}"),
    };
    Some(Content { text, media })
}

/// Something other than text alone.
pub fn joint(m: &wa::Message) -> bool {
    m.text_content().is_none_or(str::is_empty)
}

/// What a message does to another, named by its identifier.
#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Empty emoji: reaction withdrawn.
    Reaction(String),
    Gesture(Gesture),
}

pub fn effect(m: &wa::Message) -> Option<(String, Effect)> {
    let b = m.get_base_message();
    let (key, effect) = if let Some(r) = b.reaction_message.as_option() {
        (&r.key, Effect::Reaction(emoji(r.text.as_deref())?))
    } else {
        let p = b.protocol_message.as_option()?;
        let gesture = match p.r#type {
            Some(Type::REVOKE) => Gesture::Withdrawal,
            Some(Type::MESSAGE_EDIT) => Gesture::Text(new_text(p.edited_message.as_option()?)?),
            _ => return None,
        };
        (&p.key, Effect::Gesture(gesture))
    };
    Some((key.as_option()?.id.clone().filter(|i| !i.is_empty())?, effect))
}

/// Content of a message that the history gives already edited.
pub fn edited(m: &wa::Message) -> Option<&wa::Message> {
    m.get_base_message().protocol_message.as_option()?.edited_message.as_option()
}

/// An emoji, even a composite one, easily fits in there: the rest isn't a reaction.
pub fn emoji(t: Option<&str>) -> Option<String> {
    Some(t.unwrap_or_default().to_string()).filter(|t| t.len() <= 64)
}

/// The caption sometimes comes alone, without what it takes to download the media: don't take it for a lost media.
fn new_text(m: &wa::Message) -> Option<String> {
    let b = m.get_base_message();
    let caption = match (b.image_message.as_option(), b.video_message.as_option()) {
        (Some(i), _) => &i.caption,
        (_, Some(v)) => &v.caption,
        _ => return content(m, false, "").map(|c| c.text),
    };
    Some(caption.clone().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{done, photo};
    use super::*;

    fn image(f: impl FnOnce(&mut wa::message::ImageMessage)) -> wa::Message {
        let mut i = photo();
        f(&mut i);
        done(|m: &mut wa::Message| m.image_message = i.into())
    }

    fn video(gif: Option<bool>) -> wa::Message {
        let v = done(|v: &mut wa::message::VideoMessage| {
            let p = photo();
            (v.direct_path, v.media_key, v.file_sha256, v.file_enc_sha256) = (p.direct_path, p.media_key, p.file_sha256, p.file_enc_sha256);
            (v.file_length, v.width, v.height, v.caption) = (p.file_length, p.width, p.height, p.caption);
            v.gif_playback = gif;
        });
        done(|m: &mut wa::Message| m.video_message = v.into())
    }

    fn sticker(animated: bool, lottie: bool) -> wa::Message {
        let s = done(|s: &mut wa::message::StickerMessage| {
            let p = photo();
            (s.direct_path, s.media_key, s.file_sha256, s.file_enc_sha256) = (p.direct_path, p.media_key, p.file_sha256, p.file_enc_sha256);
            (s.is_animated, s.is_lottie) = (Some(animated), Some(lottie));
        });
        done(|m: &mut wa::Message| m.sticker_message = s.into())
    }

    fn media(m: &wa::Message) -> Option<Media> {
        content(m, false, "").and_then(|c| c.media)
    }

    #[test]
    fn effects_read() {
        let key = || done(|k: &mut wa::MessageKey| k.id = Some("A".into()));
        let reaction = |t: &str| {
            let r = done(|r: &mut wa::message::ReactionMessage| (r.key, r.text) = (key().into(), Some(t.into())));
            done(|m: &mut wa::Message| m.reaction_message = r.into())
        };
        assert_eq!(effect(&reaction("👍")), Some(("A".into(), Effect::Reaction("👍".into()))));
        assert_eq!(effect(&reaction("")), Some(("A".into(), Effect::Reaction(String::new()))));
        assert_eq!(effect(&reaction(&"x".repeat(65))), None);
        let protocol = |t, is_new: Option<wa::Message>| {
            let p = done(|p: &mut wa::message::ProtocolMessage| {
                (p.key, p.r#type) = (key().into(), Some(t));
                if let Some(n) = is_new {
                    p.edited_message = n.into();
                }
            });
            done(|m: &mut wa::Message| m.protocol_message = p.into())
        };
        assert_eq!(effect(&protocol(Type::REVOKE, None)), Some(("A".into(), Effect::Gesture(Gesture::Withdrawal))));
        let text = |t: &str| Some(("A".to_string(), Effect::Gesture(Gesture::Text(t.into()))));
        let word = done(|m: &mut wa::Message| m.conversation = Some("corrected".into()));
        assert_eq!(effect(&protocol(Type::MESSAGE_EDIT, Some(word))), text("corrected"));
        // Caption without a key or an address: no “[photo]” label.
        assert_eq!(effect(&protocol(Type::MESSAGE_EDIT, Some(image(|i| i.media_key = None)))), text("la mer"));
        assert_eq!(effect(&protocol(Type::MESSAGE_EDIT, None)), None);
        assert_eq!(effect(&protocol(Type::EPHEMERAL_SETTING, None)), None);
        assert_eq!(effect(&image(|_| {})), None);
    }

    #[test]
    fn kinds_caption_and_dimensions() {
        let c = content(&image(|_| {}), false, "").unwrap();
        let m = c.media.unwrap();
        assert_eq!((c.text.as_str(), m.kind, m.width, m.height, m.file), ("la mer", MediaKind::Image, 1600, 1200, None));
        assert_eq!(content(&image(|i| i.caption = None), false, "").unwrap().text, "");
        assert_eq!(media(&video(None)).unwrap().kind, MediaKind::Video);
        assert_eq!(media(&video(Some(true))).unwrap().kind, MediaKind::Gif);
        assert_eq!(media(&sticker(false, false)).unwrap().kind, MediaKind::Image);
        assert_eq!(media(&sticker(true, false)).unwrap().kind, MediaKind::Gif);
        assert_eq!(content(&sticker(true, true), false, "").unwrap(), Content { text: "[sticker]".into(), media: None });
    }

    #[test]
    fn voice_notes() {
        let sound = |ptt, key: usize| {
            let a = done(|a: &mut wa::message::AudioMessage| {
                (a.direct_path, a.media_key) = (Some("/v/a.enc".into()), Some(vec![1; key]));
                (a.file_sha256, a.file_enc_sha256) = (Some(vec![2; 32]), Some(vec![3; 32]));
                (a.ptt, a.seconds) = (Some(ptt), Some(4));
            });
            content(&done(|m: &mut wa::Message| m.audio_message = a.into()), false, "").unwrap()
        };
        let c = sound(true, 32);
        let m = c.media.unwrap();
        assert_eq!((c.text.as_str(), m.kind, m.width, m.height), ("", MediaKind::Audio, 4000, 0));
        let r = Reference::read(&m.reference).unwrap();
        assert!(r.audio && !r.video);
        // Written by a version that didn't know voice messages.
        assert!(!Reference::read(&m.reference.replace(r#""audio":true,"#, "")).unwrap().audio);
        assert_eq!((sound(false, 32).text.as_str(), sound(true, 5)), ("[audio]", Content { text: "[voice message]".into(), media: None }));
    }

    #[test]
    fn absurd_dimensions_ignored() {
        for (l, h) in [(None, Some(10)), (Some(0), Some(10)), (Some(u32::MAX), Some(10))] {
            let m = media(&image(|i| (i.width, i.height) = (l, h))).unwrap();
            assert_eq!((m.width, m.height), (0, 0));
        }
    }

    #[test]
    fn reference_read_back_identical() {
        for (m, is_video) in [(image(|_| {}), false), (video(Some(true)), true)] {
            let m = content(&m, true, "1@lid").unwrap().media.unwrap();
            let r = Reference::read(&m.reference).unwrap();
            let wanted_one = Reference {
                path: "/v/t62/a.enc?oh=1".into(),
                key: [1; 32],
                plain: [2; 32],
                encrypted: [3; 32],
                size: 1234,
                video: is_video,
                audio: false,
                mine: true,
                author: "1@lid".into(),
            };
            assert!(r == wanted_one);
        }
    }

    #[test]
    fn reference_refused() {
        let too_much = media(&image(|i| i.file_length = Some(MAX as u64 + 1))).unwrap();
        assert!(Reference::read(&too_much.reference).is_none());
        assert!(Reference::read(&media(&image(|i| i.file_length = Some(MAX as u64))).unwrap().reference).is_some());
        assert!(Reference::read("").is_none());
        // Truncated key: no media, but the message stays visible.
        let c = content(&image(|i| i.media_key = Some(vec![1; 31])), false, "").unwrap();
        assert_eq!(c, Content { text: "[photo] la mer".into(), media: None });
    }

    #[test]
    fn view_once_and_double_hd_left_out() {
        let c = content(&image(|i| i.view_once = Some(true)), false, "").unwrap();
        assert!(c.media.is_none() && c.text.starts_with("[photo]") && !c.text.contains("la mer"));
        let associated = |t| {
            let mut m = image(|_| {});
            let a = done(|a: &mut wa::MessageAssociation| a.association_type = Some(t));
            m.message_context_info = done(|c: &mut wa::MessageContextInfo| c.message_association = a.into()).into();
            m
        };
        assert!(content(&associated(AssociationType::HD_IMAGE_DUAL_UPLOAD), false, "").is_none());
        assert!(media(&associated(AssociationType::MEDIA_ALBUM)).is_some());
    }
}
