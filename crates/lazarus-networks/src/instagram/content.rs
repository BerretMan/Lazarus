//! Translates an Instagram message into text and media. Everything comes from the network: a missing or odd field gives
//! the label.
use super::text;
use lazarus_core::links;
use lazarus_core::model::{Media, MediaKind};
use reqwest::Url;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// Beyond that, an image costs more than it brings to the screen.
const SIDE: u32 = 1080;
const MAX_ADDRESS: usize = 4096;

fn net(v: &Value) -> String {
    text(v).trim().to_string()
}

/// Giphy gives its sizes as text. An absurd value becomes “unknown”.
fn size(v: &Value) -> u32 {
    text(v).parse().ok().filter(|n| *n <= 20_000).unwrap_or(0)
}

fn media(kind: MediaKind, address: &Value, width: &Value, height: &Value) -> Option<Media> {
    let reference = net(address);
    let sure = !reference.is_empty() && reference.len() <= MAX_ADDRESS;
    sure.then(|| Media { kind, width: size(width), height: size(height), reference, file: None })
}

/// The largest reasonable version, otherwise the smallest.
pub fn image(m: &Value, kind: MediaKind) -> Option<Media> {
    let mut l: Vec<Media> = m["image_versions2"]["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| media(kind, &c["url"], &c["width"], &c["height"]))
        .collect();
    l.sort_by_key(|c| u64::from(c.width) * u64::from(c.height));
    let good = l.iter().rposition(|c| c.width.min(c.height) <= SIDE).unwrap_or(0);
    (!l.is_empty()).then(|| l.swap_remove(good))
}

/// First image of a post, even one with several photos.
fn thumb(m: &Value) -> Option<Media> {
    image(m, MediaKind::Image).or_else(|| image(&m["carousel_media"][0], MediaKind::Image))
}

/// Where to find a video.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Film {
    Address(String),
    /// Code of a post, whose page gives the address.
    Publication(String),
}

/// The reference of a video first says where its still image is, then where the video is.
const APART_FROM: char = '\n';
const CODE: &str = "code:";

pub fn still(reference: &str) -> &str {
    reference.split(APART_FROM).next().unwrap_or_default()
}

pub fn film(reference: &str) -> Option<Film> {
    let f = reference.split_once(APART_FROM)?.1;
    Some(f.strip_prefix(CODE).map_or_else(|| Film::Address(f.into()), |c| Film::Publication(c.into())))
}

/// A voice message is downloaded like a video without a still image.
fn voice_note(m: &Value) -> Option<Media> {
    let k = media(MediaKind::Audio, &m["audio_src"], &Value::Null, &Value::Null)?;
    let width = text(&m["duration"]).parse::<f64>().map_or(0, |d| d as u32);
    Some(Media { width, reference: format!("{APART_FROM}{}", k.reference), ..k })
}

/// Turns a still image into a video to play.
fn with_film(m: Media, f: Option<Film>) -> Media {
    let rest_part = match f {
        Some(Film::Address(a)) => a,
        Some(Film::Publication(c)) => format!("{CODE}{c}"),
        None => return m,
    };
    Media { kind: MediaKind::Video, reference: format!("{}{APART_FROM}{rest_part}", still(&m.reference)), ..m }
}

fn versions(m: &Value) -> Option<Film> {
    crate::web::video(&m["video_versions"]).map(Film::Address)
}

fn photo_or_video(m: &Value) -> Option<Media> {
    let video = text(&m["media_type"]) == "2" || m["video_versions"].as_array().is_some_and(|v| !v.is_empty());
    Some(with_film(image(m, if video { MediaKind::Video } else { MediaKind::Image })?, versions(m)))
}

/// A disappearing photo kept on the disk would be visible without limit. So only those the sender left in the
/// conversation (“permanent”) are taken; “once” and “replayable” stay a label.
fn ephemeral(i: &Value) -> bool {
    let v = &i["visual_media"];
    i["is_shh_mode"] == true || (i["item_type"] == "raven_media" || v.is_object()) && v["view_mode"] != "permanent"
}

/// Shared content: (name, thumbnail, author, caption), in its former shape (the whole post) or the new one (`xma`).
fn sharing(i: &Value, kind: &str) -> Option<(&'static str, Option<Media>, String, String)> {
    let (name, m) = match kind {
        "media_share" => ("Post", &i["media_share"]),
        "direct_media_share" => ("Post", &i["direct_media_share"]["media"]),
        "felix_share" => ("Video", &i["felix_share"]["video"]),
        "clip" => ("Reel", &i["clip"]["clip"]),
        "reel_share" => ("Story", &i["reel_share"]["media"]),
        "story_share" => ("Story", &i["story_share"]["media"]),
        "xma_media_share" => ("Post", &i[kind][0]),
        "xma_clip" | "xma_reel_share" => ("Reel", &i[kind][0]),
        "xma_story_share" | "xma_reel_mention" => ("Story", &i[kind][0]),
        "generic_xma" => ("Shared item", &i[kind][0]),
        _ => return None,
    };
    if !kind.contains("xma") {
        let code = || links::instagram(&Url::parse(&format!("https://www.instagram.com/reel/{}/", net(&m["code"]))).ok()?);
        let f = versions(m).or_else(|| (kind == "clip").then(code)?.map(|c| Film::Publication(c.0)));
        let v = thumb(m).map(|v| with_film(v, f));
        return Some((name, v, net(&m["user"]["username"]), net(&m["caption"]["text"])));
    }
    let p = &m["preview_url_info"];
    let v = media(MediaKind::Image, &p["url"], &p["width"], &p["height"])
        .or_else(|| media(MediaKind::Image, &m["preview_url"], &m["preview_width"], &m["preview_height"]));
    // A “/p/” post may only be a photo: only a reel is definitely a video.
    let real = Url::parse(&net(&m["target_url"])).ok().and_then(|u| links::instagram(&u)).filter(|x| x.1);
    let v = v.map(|v| with_film(v, real.map(|x| Film::Publication(x.0))));
    let caption = [&m["caption_body_text"], &m["title_text"]].map(net).into_iter().find(|t| !t.is_empty());
    Some((name, v, net(&m["header_title_text"]), caption.unwrap_or_default()))
}

/// `None`: nothing to show (log, call…).
pub fn content(i: &Value) -> Option<(String, Option<Media>)> {
    let kind = i["item_type"].as_str().unwrap_or_default();
    let label = match kind {
        "text" => return Some((net(&i["text"]), None)).filter(|c| !c.0.is_empty()),
        "link" => return Some((net(&i["link"]["text"]), None)).filter(|c| !c.0.is_empty()),
        "like" => return Some(("❤".into(), None)),
        "action_log" | "video_call_event" | "" => return None,
        "media" | "raven_media" => "[photo or video]",
        "voice_media" => "[voice message]",
        "sticker" => "[sticker]",
        "animated_media" => "[GIF]",
        "reel_share" | "story_share" | "xma_story_share" | "xma_reel_mention" => "[story]",
        "clip" | "xma_clip" | "xma_reel_share" => "[reel]",
        "media_share" | "direct_media_share" | "xma_media_share" => "[post]",
        "profile" | "xma_profile" => "[profile]",
        "location" => "[location]",
        _ => "[content to see on Instagram]",
    };
    // What the sender wrote with it.
    let word = [&i["text"], &i["reel_share"]["text"], &i["story_share"]["text"], &i["direct_media_share"]["text"]]
        .map(net)
        .into_iter()
        .find(|t| !t.is_empty())
        .unwrap_or_default();
    if !ephemeral(i) {
        let g = &i["animated_media"]["images"]["fixed_height"];
        let direct = match kind {
            "media" => photo_or_video(&i["media"]),
            "raven_media" => photo_or_video(&i["visual_media"]["media"]),
            "sticker" => media(MediaKind::Image, &i["sticker"]["url"], &i["sticker"]["width"], &i["sticker"]["height"]),
            "voice_media" => voice_note(&i["voice_media"]["media"]["audio"]),
            "animated_media" => media(MediaKind::Gif, &g["webp"], &g["width"], &g["height"])
                .or_else(|| media(MediaKind::Gif, &g["url"], &g["width"], &g["height"])),
            _ => None,
        };
        if direct.is_some() {
            let music = net(&i["sticker"]["musique"]);
            let word = if music.is_empty() { word } else { format!("Music: {music}") };
            return Some((word, direct));
        }
        if let Some((name, Some(m), author, caption)) = sharing(i, kind) {
            // Without its origin, the thumbnail would pass for a photo taken by the sender.
            let head_part = if author.is_empty() { name.to_string() } else { format!("{name} by {author}") };
            let rest_part: String = if word.is_empty() { caption.chars().take(300).collect() } else { word };
            return Some((if rest_part.is_empty() { head_part } else { format!("{head_part}\n{rest_part}") }, Some(m)));
        }
    }
    Some((if word.is_empty() { label.into() } else { format!("{label} {word}") }, None))
}

/// Photos and videos sent in the same message, after the first one: Lazarus turns them into as many messages.
pub fn rest_part(i: &Value) -> Vec<(String, Option<Media>)> {
    // Their rank is written with two digits.
    const MAX: usize = 99;
    if i["item_type"] != "media" || ephemeral(i) {
        return vec![];
    }
    let l = i["suite"].as_array().into_iter().flatten().take(MAX);
    l.map(|p| photo_or_video(p).map_or(("[photo or video]".into(), None), |m| (String::new(), Some(m)))).collect()
}

/// Identifier of one of these pieces; it sorts right after the message's.
pub fn piece_id(id: &str, rank: usize) -> String {
    format!("{id}#{rank:02}")
}

/// The message a piece belongs to, the only one Instagram knows.
pub fn id_message(id: &str) -> &str {
    id.split_once('#').map_or(id, |x| x.0)
}

pub const HEART: &str = "❤\u{fe0f}";

/// Totals by emoji: (emoji, count, whether mine is among them). A person only has one reaction per message.
pub fn reactions(i: &Value, mine: &str) -> Vec<(String, u32, bool)> {
    let mut people_list = HashSet::new();
    let mut l: BTreeMap<String, (u32, bool)> = BTreeMap::new();
    // Old “likes” have their own list, without an emoji; a heart may be in both.
    for (list, fallback_value) in [("emojis", ""), ("likes", "❤")] {
        for r in i["reactions"][list].as_array().into_iter().flatten() {
            let who_is = text(&r["sender_id"]);
            let emoji = Some(net(&r["emoji"])).filter(|e| !e.is_empty()).unwrap_or(fallback_value.into());
            // Instagram writes the heart without a variation selector; everywhere else in Lazarus, it is complete.
            let emoji = if emoji == "❤" { HEART.into() } else { emoji };
            let safe = !emoji.is_empty() && emoji.len() <= 64 && !emoji.chars().any(char::is_control);
            if safe && !who_is.is_empty() && people_list.insert(who_is.clone()) {
                let e = l.entry(emoji).or_default();
                *e = (e.0 + 1, e.1 || who_is == mine);
            }
        }
    }
    l.into_iter().map(|(e, (n, m))| (e, n, m)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn c(v: Value) -> (String, Option<Media>) {
        content(&v).unwrap()
    }

    #[test]
    fn texts_and_labels() {
        for (v, t) in [
            (json!({"item_type": "text", "text": "yo"}), "yo"),
            (json!({"item_type": "voice_media"}), "[voice message]"),
            (json!({"item_type": "media", "media": {"id": "1"}}), "[photo or video]"),
            (json!({"item_type": "animated_media"}), "[GIF]"),
            // Expired story: no media left in the answer.
            (json!({"item_type": "reel_share", "reel_share": {"text": "joli", "media": {}}}), "[story] joli"),
            (json!({"item_type": "nouveauté"}), "[content to see on Instagram]"),
        ] {
            assert_eq!(c(v), (t.to_string(), None));
        }
        assert_eq!(content(&json!({"item_type": "action_log"})), None);
    }

    fn versions() -> Value {
        json!({"candidates": [
            {"url": "https://a.fbcdn.net/geante", "width": 3000, "height": 4000}, {"url": "https://a.fbcdn.net/bonne", "width": 1080, "height": 1440},
            {"url": "https://a.fbcdn.net/petite", "width": 320, "height": 426}, {"width": 500, "height": 500}]})
    }

    #[test]
    fn photos_and_videos() {
        let (t, m) = c(json!({"item_type": "media", "media": {"media_type": 1, "image_versions2": versions()}}));
        let m = m.unwrap();
        assert_eq!((t.as_str(), m.kind, m.width, m.height), ("", MediaKind::Image, 1080, 1440));
        assert_eq!(m.reference, "https://a.fbcdn.net/bonne");
        let v = c(json!({"item_type": "media", "media": {"media_type": 2, "image_versions2": versions()}})).1.unwrap();
        assert_eq!((v.kind, still(&v.reference), film(&v.reference)), (MediaKind::Video, m.reference.as_str(), None));
        let v = json!({"media_type": 2, "image_versions2": versions(), "video_versions": [{"url": "https://a.fbcdn.net/v.mp4"}]});
        let v = c(json!({"item_type": "media", "media": v})).1.unwrap();
        assert_eq!((still(&v.reference), v.kind), (m.reference.as_str(), MediaKind::Video));
        assert_eq!(film(&v.reference), Some(Film::Address("https://a.fbcdn.net/v.mp4".into())));
        let g = json!({"item_type": "animated_media", "animated_media": {"images": {"fixed_height":
            {"url": "https://media1.giphy.com/a.gif", "webp": "https://media1.giphy.com/a.webp", "width": "356", "height": "200"}}}});
        let g = c(g).1.unwrap();
        assert_eq!((g.kind, g.width, g.reference.as_str()), (MediaKind::Gif, 356, "https://media1.giphy.com/a.webp"));
    }

    #[test]
    fn voice_notes() {
        let v = |mode: Value| json!({"item_type": "voice_media", "is_shh_mode": mode, "voice_media": {"media": {"audio": {"audio_src": "https://a.fbcdn.net/v.mp4", "duration": 2500}}}});
        let (t, m) = c(v(json!(false)));
        let m = m.unwrap();
        assert_eq!((t.as_str(), m.kind, m.width, m.height), ("", MediaKind::Audio, 2500, 0));
        assert_eq!(film(&m.reference), Some(Film::Address("https://a.fbcdn.net/v.mp4".into())));
        assert_eq!(c(v(json!(true))), ("[voice message]".into(), None));
    }

    #[test]
    fn ephemeral_photo_never_kept() {
        let r = |mode: Value| json!({"item_type": "raven_media", "visual_media": {"view_mode": mode, "media": {"media_type": 1, "image_versions2": versions()}}});
        for mode in [json!("once"), json!("replayable"), json!(null), json!("nouveau")] {
            assert_eq!(c(r(mode)), ("[photo or video]".into(), None));
        }
        assert!(c(r(json!("permanent"))).1.is_some());
        let shh = json!({"item_type": "media", "is_shh_mode": true, "media": {"image_versions2": versions()}});
        assert_eq!(c(shh).1, None);
    }

    #[test]
    fn shares() {
        let post =
            json!({"user": {"username": "zoe"}, "caption": {"text": "à la mer"}, "carousel_media": [{"image_versions2": versions()}]});
        let (t, m) = c(json!({"item_type": "media_share", "media_share": post}));
        assert_eq!((t.as_str(), m.unwrap().kind), ("Post by zoe\nà la mer", MediaKind::Image));
        let x = json!([{"preview_url_info": {"url": "https://a.cdninstagram.com/x", "width": 640, "height": 1136}, "header_title_text": "zoe",
            "target_url": "https://www.instagram.com/reel/CDUMkliABpa/?id=1"}]);
        let (t, m) = c(json!({"item_type": "xma_clip", "xma_clip": x}));
        let m = m.unwrap();
        assert_eq!((t.as_str(), m.height, m.kind), ("Reel by zoe", 1136, MediaKind::Video));
        assert_eq!(film(&m.reference), Some(Film::Publication("CDUMkliABpa".into())));
        let story = json!({"item_type": "reel_share", "reel_share": {"text": "joli", "media": {"id": "1", "image_versions2": versions()}}});
        assert_eq!(c(story).0, "Story\njoli");
    }

    #[test]
    fn reactions_counted_once_per_person() {
        let r = json!({"reactions": {"likes": [{"sender_id": 1}, {"sender_id": 3}],
            "emojis": [{"sender_id": 1, "emoji": "❤"}, {"sender_id": "2", "emoji": "😂"}, {"sender_id": 4, "emoji": "a\nb"}, {"emoji": "😂"}]}});
        assert_eq!(reactions(&r, "2"), [(HEART.to_string(), 2, false), ("😂".to_string(), 1, true)]);
        assert!(reactions(&json!({"reactions": null}), "2").is_empty());
    }
}
