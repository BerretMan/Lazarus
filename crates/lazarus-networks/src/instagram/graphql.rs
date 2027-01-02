//! Queries of the site's messaging. The former interface (`/api/v1/direct_v2/…`) no longer exists for a browser: 404 on
//! `www`, refusal on `i`. The site goes through GraphQL queries registered in advance, named by a number. The answers
//! are brought back here to the shape the rest of the connector reads.
use super::text;
use serde_json::{Value, json};
use std::collections::HashMap;

/// Query registered at Instagram. The number may change with a new version of the site.
pub struct Operation {
    pub name: &'static str,
    pub number: &'static str,
    /// Field expected in `data`: its absence is a failure.
    pub field: &'static str,
}

pub const MAILBOX: Operation =
    Operation { name: "PolarisDirectInboxQuery", number: "30563328429957804", field: "get_slide_mailbox_for_iris_subscription" };
pub const CHAT: Operation = Operation { name: "IGDThreadDetailQuery", number: "29373939912287140", field: "get_slide_thread_nullable" };
pub const REST_PART: Operation = Operation { name: "IGDMessageListOffMsysQuery", number: "40498074069838002", field: "fetch__SlideThread" };
pub const SENDING: Operation = Operation {
    name: "IGDirectTextSendMutation",
    number: "28737274835943013",
    field: "xig_direct_text_send_with_slide_messaging_response",
};
pub const READ_IT: Operation = Operation {
    name: "useIGDMarkThreadAsReadMutation",
    number: "27399783383056109",
    field: "xig_direct_item_seen_mutation_with_slide_messaging_response",
};

pub const IMAGE: Operation = Operation {
    name: "IGDirectMediaSendMutation",
    number: "28887524104237595",
    field: "xig_direct_media_send_with_slide_messaging_response",
};
pub const REACTION: Operation = Operation {
    name: "IGDirectReactionSendMutation",
    number: "28788023287533800",
    field: "xig_direct_reaction_send_with_slide_messaging_response",
};

pub const PUBLICATION: Operation =
    Operation { name: "PolarisPostRootQuery", number: "29641731862165017", field: "xdt_api__v1__media__shortcode__web_info" };

/// Settings the site attaches to its queries.
fn settings_table(mut v: Value, l: &[(&str, Value)]) -> Value {
    for (n, x) in l {
        v[format!("__relay_internal__pv__{n}relayprovider")] = x.clone();
    }
    v
}

pub fn mailbox(device: &str) -> Value {
    let r = [
        ("IGDIsProfessionalAccountGK", json!(false)),
        ("IGDPinnedThreadsRenderEnabledGK", json!(false)),
        ("IGDMaxUnreadMessagesCount", json!(5)),
        ("IGDThreadListActionsEnabledGK", json!(true)),
    ];
    settings_table(json!({"device_id_for_iris_subscription": device}), &r)
}

pub fn chat(conv: &str) -> Value {
    let r = [
        ("IGDEnableOffMsysChatThemesQE", json!(false)),
        ("IGDInitialMessagePageCount", json!(20)),
        ("IGDStoryReplyGroupingEnabled", json!(false)),
        ("IGDHideSeenWhenReadReceiptsOffGK", json!(false)),
        ("IGDSafetyNoticesWebEnabled", json!(false)),
    ];
    settings_table(json!({"min_uq_seq_id": null, "thread_fbid": conv}), &r)
}

pub fn publication(code: &str) -> Value {
    let no = |n: &'static str| (n, json!(false));
    let r = [
        "PolarisLegalReportEnabled",
        "PolarisAdDebugToolEnabled",
        "PolarisShortDramaEnabled",
        "PolarisProductTagIndicatorEnabled",
        "PolarisLinksInMediaEnabled",
        "PolarisFeaturesViewCountEnabled",
        "PolarisThreadsStyleCommentsEnabled",
        "PolarisMultiCaptionCarouselEnabled",
    ]
    .map(no);
    settings_table(json!({"shortcode": code}), &r)
}

/// Older page of a conversation.
pub fn rest_part(conv: &str, cursor: &str) -> Value {
    let v = json!({"id": conv, "after": cursor, "first": 20, "before": null, "last": null,
        "newer_than_message_id": null, "older_than_message_id": null});
    settings_table(v, &[("IGDInitialMessagePageCount", json!(20)), ("IGDStoryReplyGroupingEnabled", json!(false))])
}

pub fn sending(conv: &str, t: &str, context: &str) -> Value {
    json!({"commands": null, "forwarded_from_thread_id": null, "ig_thread_igid": conv, "is_forwarded_from_own_message": null,
        "mentioned_user_ids": null, "mentions": null, "offline_threading_id": context, "recipient_igids": null,
        "replied_to_item_id": null, "reply_to_message_id": null, "send_attribution": null, "text": {"sensitive_string_value": t}})
}

/// `file`: number returned by the upload of the image.
pub fn image_sending(conv: &str, file: &str, context: &str) -> Value {
    json!({"attachment_fbid": file, "forwarded_from_thread_id": null, "is_forwarded_from_own_message": null,
        "offline_threading_id": context, "reply_to_message_id": null, "thread_id": conv})
}

/// Places `emoji`, or withdraws the one I had put.
pub fn reaction(conv: &str, message: &str, emoji: &str, withdrawn: bool) -> Value {
    let emoji = if emoji == super::content::HEART { "❤" } else { emoji };
    json!({"input": {"emoji": emoji, "item_id": "", "message_id": message,
        "reaction_status": if withdrawn { "deleted" } else { "created" }, "thread_id": conv}})
}

/// `igid`: the other identifier of the conversation, the only one this query accepts.
pub fn read_it(igid: &str, message: &str) -> Value {
    json!({"data": {"item_id": "", "message_id": message}, "metadata": {"ig_thread_igid": igid}})
}

/// Tokens the site slips into its pages. Secret: neither `Debug` nor log.
pub struct Tokens {
    dtsg: String,
    lsd: String,
    actor: String,
    /// Name of the account, for display.
    pub name: String,
}

impl Tokens {
    pub fn read(page: &str) -> Option<Self> {
        let after = |beginning: &str| {
            let v = page.split_once(beginning)?.1.split_once('"')?.0;
            Some(v.to_string()).filter(|v| !v.is_empty() && v.len() < 500)
        };
        let name = page.split_once("\"PolarisViewer\"").and_then(|(_, s)| s.split_once("\"username\":\"")?.1.split_once('"'));
        Some(Self {
            dtsg: after("\"DTSGInitialData\",[],{\"token\":\"")?,
            lsd: after("\"LSD\",[],{\"token\":\"")?,
            actor: after("\"actorID\":\"").unwrap_or_default(),
            name: name.map(|n| n.0.to_string()).filter(|n| n.len() <= 64).unwrap_or_default(),
        })
    }

    pub fn lsd(&self) -> &str {
        &self.lsd
    }

    /// What every request of the site carries.
    pub fn base(&self) -> Vec<(&'static str, String)> {
        let sum: u32 = self.dtsg.bytes().map(u32::from).sum();
        vec![
            ("__user", "0".into()),
            ("__a", "1".into()),
            ("__comet_req", "7".into()),
            ("fb_dtsg", self.dtsg.clone()),
            ("jazoest", format!("2{sum}")),
            ("lsd", self.lsd.clone()),
        ]
    }

    pub fn shape(&self, o: &Operation, variables: &Value) -> Vec<(&'static str, String)> {
        let mut l = self.base();
        l.extend([
            ("av", self.actor.clone()),
            ("fb_api_caller_class", "RelayModern".into()),
            ("fb_api_req_friendly_name", o.name.into()),
            ("server_timestamps", "true".into()),
            ("variables", variables.to_string()),
            ("doc_id", o.number.into()),
        ]);
        l
    }
}

/// Inbox: list of conversations.
pub fn read_mailbox(v: &Value) -> Value {
    let l = v["threads_by_folder"]["edges"].as_array().into_iter().flatten();
    let chats: Vec<Value> = l.map(|e| &e["node"]["as_ig_direct_thread"]).filter(|t| t.is_object()).map(read_chat).collect();
    json!({"inbox": {"threads": chats}})
}

fn count(v: &Value) -> i64 {
    text(v).parse().unwrap_or(0)
}

pub fn read_chat(t: &Value) -> Value {
    // Two numberings cross: messages quote one, profiles carry the other.
    let mut people_list: HashMap<String, String> = HashMap::new();
    for u in t["users"].as_array().into_iter().flatten().chain([&t["viewer"]]) {
        people_list.insert(text(&u["interop_messaging_user_fbid"]), text(&u["id"]));
    }
    let nodes: Vec<&Value> = t["slide_messages"]["edges"].as_array().into_iter().flatten().map(|e| &e["node"]).collect();
    for n in &nodes {
        people_list.entry(text(&n["sender_fbid"])).or_insert_with(|| text(&n["sender"]["igid"]));
    }
    people_list.retain(|a, b| !a.is_empty() && !b.is_empty());
    let who_is = |v: &Value| people_list.get(&text(v)).cloned().unwrap_or(text(v));
    let mine = text(&t["viewer_id"]);

    let mut seen_ones = json!({});
    for r in t["slide_read_receipts"].as_array().into_iter().flatten() {
        seen_ones[who_is(&r["participant_fbid"])] = json!({"timestamp": count(&r["watermark_timestamp_ms"]).saturating_mul(1000)});
    }
    let got = nodes.iter().filter(|n| who_is(&n["sender_fbid"]) != mine).map(|n| count(&n["timestamp_ms"])).max().unwrap_or(0);
    let unread_one =
        t["marked_as_unread"] == true || seen_ones[&mine].is_object() && count(&seen_ones[&mine]["timestamp"]) < got.saturating_mul(1000);
    let users: Vec<Value> = t["users"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|u| text(&u["id"]) != mine)
        .map(|u| json!({"pk": u["id"], "username": u["username"], "full_name": u["full_name"], "profile_pic_url": u["profile_pic_url"]}))
        .collect();
    let page = &t["slide_messages"]["page_info"];
    json!({
        "thread_id": if t["thread_fbid"].is_null() { &t["id"] } else { &t["thread_fbid"] },
        "igid": t["thread_id"],
        "viewer_id": mine,
        "thread_title": t["thread_title"],
        "is_group": t["is_group"],
        "read_state": i32::from(unread_one),
        "users": users,
        "thread_image": image(&t["thread_image_url"], &Value::Null, &Value::Null),
        "last_seen_at": seen_ones,
        "items": nodes.iter().map(|n| message(n, &who_is)).collect::<Vec<_>>(),
        "has_older": page["has_next_page"],
        "oldest_cursor": page["end_cursor"],
    })
}

fn image(address: &Value, l: &Value, h: &Value) -> Value {
    json!({"image_versions2": {"candidates": [{"url": address, "width": l, "height": h}]}})
}

/// Attachment: for a video, its still image and the video itself.
fn piece(p: &Value, video: bool) -> Value {
    let address = if video || p["attachment_cdn_url"].is_null() { &p["preview_cdn_url"] } else { &p["attachment_cdn_url"] };
    let mut m = image(address, &p["preview_width"], &p["preview_height"]);
    m["media_type"] = json!(if video { 2 } else { 1 });
    if video && p["attachment_cdn_url"].is_string() {
        m["video_versions"] = json!([{"url": p["attachment_cdn_url"]}]);
    }
    m
}

fn message(n: &Value, who_is: &impl Fn(&Value) -> String) -> Value {
    let c = &n["content"];
    let mut m = json!({
        "item_id": n["id"],
        "user_id": who_is(&n["sender_fbid"]),
        "timestamp": count(&n["timestamp_ms"]).saturating_mul(1000),
        "client_context": n["offline_threading_id"],
        "text": n["text_body"],
        "edit_count": n["slide_edit_history"].as_array().map_or(0, Vec::len),
    });
    let reactions: Vec<Value> = n["reactions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| json!({"sender_id": who_is(&r["sender_fbid"]), "emoji": r["reaction"]}))
        .collect();
    m["reactions"] = json!({"emojis": reactions});
    let kind = match c["__typename"].as_str().unwrap_or_default() {
        "SlideMessageText" => {
            m["text"] = if n["text_body"].is_null() { c["text_body"].clone() } else { n["text_body"].clone() };
            "text"
        }
        "SlideMessageAdminText" => "action_log",
        x @ ("SlideMessageImageContent" | "SlideMessageVideosContent" | "SlideMessageMultiMediaContent") => {
            let list = ["attachments", "videos", "ordered_photo_video_attachments"].iter().find_map(|k| c[*k].as_array());
            let mut pieces = list.into_iter().flatten().map(|p| {
                let video = x == "SlideMessageVideosContent" || p["__typename"] == "XFBSlideVideoAttachment";
                piece(p, video)
            });
            if let Some(p) = pieces.next() {
                m["media"] = p;
            }
            m["suite"] = pieces.collect();
            "media"
        }
        // Always a label: a disappearing photo isn't kept.
        x if x.starts_with("SlideMessageRaven") => "raven_media",
        "SlideMessageAnimatedMediaContent" => {
            let a = &c["animated_media"][0];
            m["animated_media"]["images"]["fixed_height"] =
                json!({"webp": a["attachment_webp_url"], "width": a["preview_width"], "height": a["preview_height"]});
            "animated_media"
        }
        "SlideMessageAudiosContent" => {
            let a = &c["audio_attachments"][0];
            // The shape this message has in the former inbox.
            m["voice_media"]["media"]["audio"] = json!({"audio_src": a["attachment_cdn_url"], "duration": a["playable_duration_ms"]});
            "voice_media"
        }
        // Shop, avatar, cut-out, AI: all have the same shape.
        x if x.contains("Sticker") => {
            m["sticker"] = json!({"url": c["preview_url"], "width": c["preview_width"], "height": c["preview_height"]});
            let track = &c["audio_track"];
            m["sticker"]["musique"] = json!(
                [&track["title"], &track["display_artist"]].map(text).into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ")
            );
            "sticker"
        }
        "SlideMessageXMAContent" => {
            let x = &c["xma"];
            let link = text(&x["target_url"]);
            let kind = match () {
                () if link.contains("/reel/") => "xma_clip",
                () if link.contains("/stories/") => "xma_story_share",
                () if link.contains("/p/") => "xma_media_share",
                () => "generic_xma",
            };
            m[kind] = json!([{"preview_url_info": x["preview_image"], "header_title_text": x["header_title_text"], "title_text": x["title_text"], "target_url": x["target_url"]}]);
            // Often the shared link itself: unreadable, and already represented by the thumbnail.
            if text(&m["text"]).starts_with("https://") {
                m["text"] = Value::Null;
            }
            kind
        }
        _ if !text(&n["text_body"]).trim().is_empty() => "text",
        // Without content: the inbox only gives it for texts. The site's announcements have this suffix.
        _ if text(&n["content_type"]).ends_with("_XMAT") => "action_log",
        _ => "inconnu",
    };
    m["item_type"] = json!(kind);
    m
}

#[cfg(test)]
mod tests {
    use super::super::content::{content, reactions};
    use super::*;
    use lazarus_core::model::MediaKind;

    #[test]
    fn tokens_of_the_page() {
        let page = r#"["DTSGInitialData",[],{"token":"abc:1"},258],["LSD",[],{"token":"xyz"},323],["PolarisViewer",[],{"data":{"username":"moi"}}] "actorID":"178""#;
        let j = Tokens::read(page).unwrap();
        assert_eq!(j.name, "moi");
        let f: HashMap<_, _> = j.shape(&MAILBOX, &json!({"a": 1})).into_iter().collect();
        // Sum of the codes of “abc:1”, preceded by 2.
        assert_eq!((f["jazoest"].as_str(), f["av"].as_str(), f["variables"].as_str()), ("2401", "178", r#"{"a":1}"#));
        assert!(Tokens::read("<html>").is_none());
        assert!(Tokens::read(r#""DTSGInitialData",[],{"token":""},"LSD",[],{"token":"x"}"#).is_none());
    }

    fn chat_of(nodes: Value) -> Value {
        let l: Vec<Value> = nodes.as_array().unwrap().iter().map(|n| json!({"node": n})).collect();
        read_chat(&json!({"id": "77", "thread_fbid": "77", "thread_id": "3402", "viewer_id": "1000", "is_group": false,
            "viewer": {"id": "1000", "interop_messaging_user_fbid": "91"},
            "users": [{"id": "2000", "interop_messaging_user_fbid": "92", "username": "noor", "full_name": "Noor"}],
            "slide_read_receipts": [{"participant_fbid": "91", "watermark_timestamp_ms": "5"}, {"participant_fbid": "92", "watermark_timestamp_ms": "7"}],
            "slide_messages": {"edges": l, "page_info": {"end_cursor": "c", "has_next_page": true}}}))
    }

    #[test]
    fn contents_of_the_site() {
        let xma = |link: &str| {
            json!({"__typename": "SlideMessageXMAContent", "xma": {"header_title_text": "zoe", "title_text": "à la mer",
            "target_url": link, "preview_image": {"url": "https://a.cdninstagram.com/x", "width": 640, "height": 1136}}})
        };
        let image = |t: &str| {
            json!({"__typename": t, "preview_cdn_url": "https://a.fbcdn.net/petite", "attachment_cdn_url": "https://a.fbcdn.net/grande",
            "preview_width": 432, "preview_height": 960})
        };
        let photo = image("XFBSlideAttachment");
        for (c, t, kind, address) in [
            (json!({"__typename": "SlideMessageImageContent", "attachments": [photo]}), "", MediaKind::Image, "https://a.fbcdn.net/grande"),
            (
                json!({"__typename": "SlideMessageVideosContent", "videos": [image("XFBSlideVideoAttachment")]}),
                "",
                MediaKind::Video,
                "https://a.fbcdn.net/petite\nhttps://a.fbcdn.net/grande",
            ),
            (
                json!({"__typename": "SlideMessageMultiMediaContent", "ordered_photo_video_attachments": [photo, photo, photo]}),
                "",
                MediaKind::Image,
                "https://a.fbcdn.net/grande",
            ),
            (
                json!({"__typename": "SlideMessageAnimatedMediaContent", "animated_media": [{"attachment_webp_url": "https://a.fbcdn.net/g", "preview_width": 338, "preview_height": 200}]}),
                "",
                MediaKind::Gif,
                "https://a.fbcdn.net/g",
            ),
            (
                json!({"__typename": "SlideMessageAudiosContent", "audio_attachments": [{"attachment_cdn_url": "https://a.fbcdn.net/v", "playable_duration_ms": 900}]}),
                "",
                MediaKind::Audio,
                "\nhttps://a.fbcdn.net/v",
            ),
            (
                json!({"__typename": "SlideMessageStoreStickerContent", "alt_text": "x", "preview_url": "https://a.fbcdn.net/s.webp", "preview_width": 200, "preview_height": 180}),
                "",
                MediaKind::Image,
                "https://a.fbcdn.net/s.webp",
            ),
            (
                json!({"__typename": "SlideMessageMusicStickerXMAContent", "preview_url": "https://a.fbcdn.net/p",
                    "audio_track": {"title": "Azur", "display_artist": "Zoé"}}),
                "Music: Azur, Zoé",
                MediaKind::Image,
                "https://a.fbcdn.net/p",
            ),
            (xma("https://www.instagram.com/reel/a/"), "Reel by zoe\nà la mer", MediaKind::Image, "https://a.cdninstagram.com/x"),
            (
                xma("https://www.instagram.com/reel/CDUMkliABpa/"),
                "Reel by zoe\nà la mer",
                MediaKind::Video,
                "https://a.cdninstagram.com/x\ncode:CDUMkliABpa",
            ),
            (xma("https://www.instagram.com/p/a/"), "Post by zoe\nà la mer", MediaKind::Image, "https://a.cdninstagram.com/x"),
        ] {
            let f = chat_of(json!([{"id": "mid.1", "sender_fbid": "92", "timestamp_ms": "6", "text_body": "", "content": c}]));
            let (text, m) = content(&f["items"][0]).unwrap();
            let m = m.unwrap();
            assert_eq!((text.as_str(), m.kind, m.reference.as_str()), (t, kind, address));
        }
        for (c, expected) in [
            (json!({"__typename": "SlideMessageRavenImageContent", "view_mode": 0, "attachment": photo}), Some("[photo or video]")),
            (json!({"__typename": "SlideMessageAudiosContent"}), Some("[voice message]")),
            (json!({"__typename": "SlideMessageAvatarStickerXMAContent"}), Some("[sticker]")),
            (json!({"__typename": "SlideMessageAdminText"}), None),
            (json!({"__typename": "Nouveau"}), Some("[content to see on Instagram]")),
        ] {
            let f = chat_of(json!([{"id": "mid.1", "sender_fbid": "92", "timestamp_ms": "6", "content": c}]));
            assert_eq!(content(&f["items"][0]), expected.map(|t| (t.to_string(), None)));
        }
    }

    #[test]
    fn persons_and_reading() {
        let text = |who_is: &str, date: &str| {
            json!({"id": "mid.1", "sender_fbid": who_is, "timestamp_ms": date, "text_body": "yo",
            "content": {"__typename": "SlideMessageText"}, "reactions": [{"sender_fbid": "91", "reaction": "❤"}]})
        };
        let f = chat_of(json!([text("92", "6")]));
        assert_eq!((f["items"][0]["user_id"].as_str(), f["read_state"].as_i64()), (Some("2000"), Some(1)));
        assert_eq!(reactions(&f["items"][0], "1000"), [(super::super::content::HEART.to_string(), 1, true)]);
        assert_eq!((f["last_seen_at"]["2000"]["timestamp"].as_i64(), f["igid"].as_str()), (Some(7000), Some("3402")));
        // Read, or last message from me: nothing to report.
        assert_eq!(chat_of(json!([text("92", "5")]))["read_state"], 0);
        assert_eq!(chat_of(json!([text("91", "9")]))["read_state"], 0);
    }
}
