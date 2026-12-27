//! Requêtes de la messagerie du site. L'ancienne interface (`/api/v1/direct_v2/…`) n'existe plus pour un navigateur :
//! 404 sur `www`, refus sur `i`. Le site passe par des requêtes GraphQL enregistrées d'avance, désignées par un numéro.
//! Les réponses sont ramenées ici à la forme que lit le reste du connecteur.
use super::texte;
use serde_json::{Value, json};
use std::collections::HashMap;

/// Requête enregistrée chez Instagram. Le numéro peut changer avec une nouvelle version du site.
pub struct Operation {
    pub nom: &'static str,
    pub numero: &'static str,
    /// Champ attendu dans `data` : son absence est un échec.
    pub champ: &'static str,
}

pub const BOITE: Operation =
    Operation { nom: "PolarisDirectInboxQuery", numero: "30563328429957804", champ: "get_slide_mailbox_for_iris_subscription" };
pub const FIL: Operation = Operation { nom: "IGDThreadDetailQuery", numero: "29373939912287140", champ: "get_slide_thread_nullable" };
pub const SUITE: Operation = Operation { nom: "IGDMessageListOffMsysQuery", numero: "40498074069838002", champ: "fetch__SlideThread" };
pub const ENVOI: Operation =
    Operation { nom: "IGDirectTextSendMutation", numero: "28737274835943013", champ: "xig_direct_text_send_with_slide_messaging_response" };
pub const LU: Operation = Operation {
    nom: "useIGDMarkThreadAsReadMutation",
    numero: "27399783383056109",
    champ: "xig_direct_item_seen_mutation_with_slide_messaging_response",
};

pub const IMAGE: Operation = Operation {
    nom: "IGDirectMediaSendMutation",
    numero: "28887524104237595",
    champ: "xig_direct_media_send_with_slide_messaging_response",
};
pub const REACTION: Operation = Operation {
    nom: "IGDirectReactionSendMutation",
    numero: "28788023287533800",
    champ: "xig_direct_reaction_send_with_slide_messaging_response",
};

pub const PUBLICATION: Operation =
    Operation { nom: "PolarisPostRootQuery", numero: "29641731862165017", champ: "xdt_api__v1__media__shortcode__web_info" };

/// Réglages que le site joint à ses requêtes.
fn reglages(mut v: Value, l: &[(&str, Value)]) -> Value {
    for (n, x) in l {
        v[format!("__relay_internal__pv__{n}relayprovider")] = x.clone();
    }
    v
}

pub fn boite(appareil: &str) -> Value {
    let r = [
        ("IGDIsProfessionalAccountGK", json!(false)),
        ("IGDPinnedThreadsRenderEnabledGK", json!(false)),
        ("IGDMaxUnreadMessagesCount", json!(5)),
        ("IGDThreadListActionsEnabledGK", json!(true)),
    ];
    reglages(json!({"device_id_for_iris_subscription": appareil}), &r)
}

pub fn fil(conv: &str) -> Value {
    let r = [
        ("IGDEnableOffMsysChatThemesQE", json!(false)),
        ("IGDInitialMessagePageCount", json!(20)),
        ("IGDStoryReplyGroupingEnabled", json!(false)),
        ("IGDHideSeenWhenReadReceiptsOffGK", json!(false)),
        ("IGDSafetyNoticesWebEnabled", json!(false)),
    ];
    reglages(json!({"min_uq_seq_id": null, "thread_fbid": conv}), &r)
}

pub fn publication(code: &str) -> Value {
    let non = |n: &'static str| (n, json!(false));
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
    .map(non);
    reglages(json!({"shortcode": code}), &r)
}

/// Page plus ancienne d'une conversation.
pub fn suite(conv: &str, curseur: &str) -> Value {
    let v = json!({"id": conv, "after": curseur, "first": 20, "before": null, "last": null,
        "newer_than_message_id": null, "older_than_message_id": null});
    reglages(v, &[("IGDInitialMessagePageCount", json!(20)), ("IGDStoryReplyGroupingEnabled", json!(false))])
}

pub fn envoi(conv: &str, t: &str, contexte: &str) -> Value {
    json!({"commands": null, "forwarded_from_thread_id": null, "ig_thread_igid": conv, "is_forwarded_from_own_message": null,
        "mentioned_user_ids": null, "mentions": null, "offline_threading_id": contexte, "recipient_igids": null,
        "replied_to_item_id": null, "reply_to_message_id": null, "send_attribution": null, "text": {"sensitive_string_value": t}})
}

/// `fichier` : numéro rendu par le dépôt de l'image.
pub fn envoi_image(conv: &str, fichier: &str, contexte: &str) -> Value {
    json!({"attachment_fbid": fichier, "forwarded_from_thread_id": null, "is_forwarded_from_own_message": null,
        "offline_threading_id": contexte, "reply_to_message_id": null, "thread_id": conv})
}

/// Pose `emoji`, ou retire celui que j'avais mis.
pub fn reaction(conv: &str, message: &str, emoji: &str, retire: bool) -> Value {
    let emoji = if emoji == super::contenu::COEUR { "❤" } else { emoji };
    json!({"input": {"emoji": emoji, "item_id": "", "message_id": message,
        "reaction_status": if retire { "deleted" } else { "created" }, "thread_id": conv}})
}

/// `igid` : l'autre identifiant de la conversation, le seul que cette requête accepte.
pub fn lu(igid: &str, message: &str) -> Value {
    json!({"data": {"item_id": "", "message_id": message}, "metadata": {"ig_thread_igid": igid}})
}

/// Jetons que le site glisse dans ses pages. Secrets : ni `Debug`, ni journal.
pub struct Jetons {
    dtsg: String,
    lsd: String,
    acteur: String,
    /// Nom du compte, pour l'affichage.
    pub nom: String,
}

impl Jetons {
    pub fn lire(page: &str) -> Option<Self> {
        let apres = |debut: &str| {
            let v = page.split_once(debut)?.1.split_once('"')?.0;
            Some(v.to_string()).filter(|v| !v.is_empty() && v.len() < 500)
        };
        let nom = page.split_once("\"PolarisViewer\"").and_then(|(_, s)| s.split_once("\"username\":\"")?.1.split_once('"'));
        Some(Self {
            dtsg: apres("\"DTSGInitialData\",[],{\"token\":\"")?,
            lsd: apres("\"LSD\",[],{\"token\":\"")?,
            acteur: apres("\"actorID\":\"").unwrap_or_default(),
            nom: nom.map(|n| n.0.to_string()).filter(|n| n.len() <= 64).unwrap_or_default(),
        })
    }

    pub fn lsd(&self) -> &str {
        &self.lsd
    }

    /// Ce que porte toute requête du site.
    pub fn base(&self) -> Vec<(&'static str, String)> {
        let somme: u32 = self.dtsg.bytes().map(u32::from).sum();
        vec![
            ("__user", "0".into()),
            ("__a", "1".into()),
            ("__comet_req", "7".into()),
            ("fb_dtsg", self.dtsg.clone()),
            ("jazoest", format!("2{somme}")),
            ("lsd", self.lsd.clone()),
        ]
    }

    pub fn forme(&self, o: &Operation, variables: &Value) -> Vec<(&'static str, String)> {
        let mut l = self.base();
        l.extend([
            ("av", self.acteur.clone()),
            ("fb_api_caller_class", "RelayModern".into()),
            ("fb_api_req_friendly_name", o.nom.into()),
            ("server_timestamps", "true".into()),
            ("variables", variables.to_string()),
            ("doc_id", o.numero.into()),
        ]);
        l
    }
}

/// Boîte de réception : liste de conversations.
pub fn lire_boite(v: &Value) -> Value {
    let l = v["threads_by_folder"]["edges"].as_array().into_iter().flatten();
    let fils: Vec<Value> = l.map(|e| &e["node"]["as_ig_direct_thread"]).filter(|t| t.is_object()).map(lire_fil).collect();
    json!({"inbox": {"threads": fils}})
}

fn nombre(v: &Value) -> i64 {
    texte(v).parse().unwrap_or(0)
}

pub fn lire_fil(t: &Value) -> Value {
    // Deux numérotations se croisent : les messages citent l'une, les profils portent l'autre.
    let mut gens: HashMap<String, String> = HashMap::new();
    for u in t["users"].as_array().into_iter().flatten().chain([&t["viewer"]]) {
        gens.insert(texte(&u["interop_messaging_user_fbid"]), texte(&u["id"]));
    }
    let noeuds: Vec<&Value> = t["slide_messages"]["edges"].as_array().into_iter().flatten().map(|e| &e["node"]).collect();
    for n in &noeuds {
        gens.entry(texte(&n["sender_fbid"])).or_insert_with(|| texte(&n["sender"]["igid"]));
    }
    gens.retain(|a, b| !a.is_empty() && !b.is_empty());
    let qui = |v: &Value| gens.get(&texte(v)).cloned().unwrap_or(texte(v));
    let moi = texte(&t["viewer_id"]);

    let mut vus = json!({});
    for r in t["slide_read_receipts"].as_array().into_iter().flatten() {
        vus[qui(&r["participant_fbid"])] = json!({"timestamp": nombre(&r["watermark_timestamp_ms"]).saturating_mul(1000)});
    }
    let recu = noeuds.iter().filter(|n| qui(&n["sender_fbid"]) != moi).map(|n| nombre(&n["timestamp_ms"])).max().unwrap_or(0);
    let non_lu = t["marked_as_unread"] == true || vus[&moi].is_object() && nombre(&vus[&moi]["timestamp"]) < recu.saturating_mul(1000);
    let users: Vec<Value> = t["users"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|u| texte(&u["id"]) != moi)
        .map(|u| json!({"pk": u["id"], "username": u["username"], "full_name": u["full_name"], "profile_pic_url": u["profile_pic_url"]}))
        .collect();
    let page = &t["slide_messages"]["page_info"];
    json!({
        "thread_id": if t["thread_fbid"].is_null() { &t["id"] } else { &t["thread_fbid"] },
        "igid": t["thread_id"],
        "viewer_id": moi,
        "thread_title": t["thread_title"],
        "is_group": t["is_group"],
        "read_state": i32::from(non_lu),
        "users": users,
        "thread_image": image(&t["thread_image_url"], &Value::Null, &Value::Null),
        "last_seen_at": vus,
        "items": noeuds.iter().map(|n| message(n, &qui)).collect::<Vec<_>>(),
        "has_older": page["has_next_page"],
        "oldest_cursor": page["end_cursor"],
    })
}

fn image(adresse: &Value, l: &Value, h: &Value) -> Value {
    json!({"image_versions2": {"candidates": [{"url": adresse, "width": l, "height": h}]}})
}

/// Pièce jointe : pour une vidéo, son image fixe et la vidéo elle-même.
fn piece(p: &Value, video: bool) -> Value {
    let adresse = if video || p["attachment_cdn_url"].is_null() { &p["preview_cdn_url"] } else { &p["attachment_cdn_url"] };
    let mut m = image(adresse, &p["preview_width"], &p["preview_height"]);
    m["media_type"] = json!(if video { 2 } else { 1 });
    if video && p["attachment_cdn_url"].is_string() {
        m["video_versions"] = json!([{"url": p["attachment_cdn_url"]}]);
    }
    m
}

fn message(n: &Value, qui: &impl Fn(&Value) -> String) -> Value {
    let c = &n["content"];
    let mut m = json!({
        "item_id": n["id"],
        "user_id": qui(&n["sender_fbid"]),
        "timestamp": nombre(&n["timestamp_ms"]).saturating_mul(1000),
        "client_context": n["offline_threading_id"],
        "text": n["text_body"],
        "edit_count": n["slide_edit_history"].as_array().map_or(0, Vec::len),
    });
    let reactions: Vec<Value> = n["reactions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| json!({"sender_id": qui(&r["sender_fbid"]), "emoji": r["reaction"]}))
        .collect();
    m["reactions"] = json!({"emojis": reactions});
    let genre = match c["__typename"].as_str().unwrap_or_default() {
        "SlideMessageText" => {
            m["text"] = if n["text_body"].is_null() { c["text_body"].clone() } else { n["text_body"].clone() };
            "text"
        }
        "SlideMessageAdminText" => "action_log",
        x @ ("SlideMessageImageContent" | "SlideMessageVideosContent" | "SlideMessageMultiMediaContent") => {
            let liste = ["attachments", "videos", "ordered_photo_video_attachments"].iter().find_map(|k| c[*k].as_array());
            let mut pieces = liste.into_iter().flatten().map(|p| {
                let video = x == "SlideMessageVideosContent" || p["__typename"] == "XFBSlideVideoAttachment";
                piece(p, video)
            });
            if let Some(p) = pieces.next() {
                m["media"] = p;
            }
            m["suite"] = pieces.collect();
            "media"
        }
        // Toujours une étiquette : une photo éphémère ne se garde pas.
        x if x.starts_with("SlideMessageRaven") => "raven_media",
        "SlideMessageAnimatedMediaContent" => {
            let a = &c["animated_media"][0];
            m["animated_media"]["images"]["fixed_height"] =
                json!({"webp": a["attachment_webp_url"], "width": a["preview_width"], "height": a["preview_height"]});
            "animated_media"
        }
        "SlideMessageAudiosContent" => {
            let a = &c["audio_attachments"][0];
            // La forme qu'a ce message dans l'ancienne boîte de réception.
            m["voice_media"]["media"]["audio"] = json!({"audio_src": a["attachment_cdn_url"], "duration": a["playable_duration_ms"]});
            "voice_media"
        }
        // Boutique, avatar, découpage, IA : tous ont la même forme.
        x if x.contains("Sticker") => {
            m["sticker"] = json!({"url": c["preview_url"], "width": c["preview_width"], "height": c["preview_height"]});
            let piste = &c["audio_track"];
            m["sticker"]["musique"] = json!(
                [&piste["title"], &piste["display_artist"]].map(texte).into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ")
            );
            "sticker"
        }
        "SlideMessageXMAContent" => {
            let x = &c["xma"];
            let lien = texte(&x["target_url"]);
            let genre = match () {
                () if lien.contains("/reel/") => "xma_clip",
                () if lien.contains("/stories/") => "xma_story_share",
                () if lien.contains("/p/") => "xma_media_share",
                () => "generic_xma",
            };
            m[genre] = json!([{"preview_url_info": x["preview_image"], "header_title_text": x["header_title_text"], "title_text": x["title_text"], "target_url": x["target_url"]}]);
            // Souvent le lien partagé lui-même : illisible, et déjà représenté par la vignette.
            if texte(&m["text"]).starts_with("https://") {
                m["text"] = Value::Null;
            }
            genre
        }
        _ if !texte(&n["text_body"]).trim().is_empty() => "text",
        // Sans contenu : la boîte de réception n'en donne que pour les textes. Les annonces du site ont ce suffixe.
        _ if texte(&n["content_type"]).ends_with("_XMAT") => "action_log",
        _ => "inconnu",
    };
    m["item_type"] = json!(genre);
    m
}

#[cfg(test)]
mod tests {
    use super::super::contenu::{contenu, reactions};
    use super::*;
    use lazarus_core::modele::Genre;

    #[test]
    fn jetons_de_la_page() {
        let page = r#"["DTSGInitialData",[],{"token":"abc:1"},258],["LSD",[],{"token":"xyz"},323],["PolarisViewer",[],{"data":{"username":"moi"}}] "actorID":"178""#;
        let j = Jetons::lire(page).unwrap();
        assert_eq!(j.nom, "moi");
        let f: HashMap<_, _> = j.forme(&BOITE, &json!({"a": 1})).into_iter().collect();
        // Somme des codes de « abc:1 », précédée de 2.
        assert_eq!((f["jazoest"].as_str(), f["av"].as_str(), f["variables"].as_str()), ("2401", "178", r#"{"a":1}"#));
        assert!(Jetons::lire("<html>").is_none());
        assert!(Jetons::lire(r#""DTSGInitialData",[],{"token":""},"LSD",[],{"token":"x"}"#).is_none());
    }

    fn fil_de(noeuds: Value) -> Value {
        let l: Vec<Value> = noeuds.as_array().unwrap().iter().map(|n| json!({"node": n})).collect();
        lire_fil(&json!({"id": "77", "thread_fbid": "77", "thread_id": "3402", "viewer_id": "1000", "is_group": false,
            "viewer": {"id": "1000", "interop_messaging_user_fbid": "91"},
            "users": [{"id": "2000", "interop_messaging_user_fbid": "92", "username": "noor", "full_name": "Noor"}],
            "slide_read_receipts": [{"participant_fbid": "91", "watermark_timestamp_ms": "5"}, {"participant_fbid": "92", "watermark_timestamp_ms": "7"}],
            "slide_messages": {"edges": l, "page_info": {"end_cursor": "c", "has_next_page": true}}}))
    }

    #[test]
    fn contenus_du_site() {
        let xma = |lien: &str| {
            json!({"__typename": "SlideMessageXMAContent", "xma": {"header_title_text": "zoe", "title_text": "à la mer",
            "target_url": lien, "preview_image": {"url": "https://a.cdninstagram.com/x", "width": 640, "height": 1136}}})
        };
        let image = |t: &str| {
            json!({"__typename": t, "preview_cdn_url": "https://a.fbcdn.net/petite", "attachment_cdn_url": "https://a.fbcdn.net/grande",
            "preview_width": 432, "preview_height": 960})
        };
        let photo = image("XFBSlideAttachment");
        for (c, t, genre, adresse) in [
            (json!({"__typename": "SlideMessageImageContent", "attachments": [photo]}), "", Genre::Image, "https://a.fbcdn.net/grande"),
            (
                json!({"__typename": "SlideMessageVideosContent", "videos": [image("XFBSlideVideoAttachment")]}),
                "",
                Genre::Video,
                "https://a.fbcdn.net/petite\nhttps://a.fbcdn.net/grande",
            ),
            (
                json!({"__typename": "SlideMessageMultiMediaContent", "ordered_photo_video_attachments": [photo, photo, photo]}),
                "",
                Genre::Image,
                "https://a.fbcdn.net/grande",
            ),
            (
                json!({"__typename": "SlideMessageAnimatedMediaContent", "animated_media": [{"attachment_webp_url": "https://a.fbcdn.net/g", "preview_width": 338, "preview_height": 200}]}),
                "",
                Genre::Gif,
                "https://a.fbcdn.net/g",
            ),
            (
                json!({"__typename": "SlideMessageAudiosContent", "audio_attachments": [{"attachment_cdn_url": "https://a.fbcdn.net/v", "playable_duration_ms": 900}]}),
                "",
                Genre::Audio,
                "\nhttps://a.fbcdn.net/v",
            ),
            (
                json!({"__typename": "SlideMessageStoreStickerContent", "alt_text": "x", "preview_url": "https://a.fbcdn.net/s.webp", "preview_width": 200, "preview_height": 180}),
                "",
                Genre::Image,
                "https://a.fbcdn.net/s.webp",
            ),
            (
                json!({"__typename": "SlideMessageMusicStickerXMAContent", "preview_url": "https://a.fbcdn.net/p",
                    "audio_track": {"title": "Azur", "display_artist": "Zoé"}}),
                "Musique : Azur, Zoé",
                Genre::Image,
                "https://a.fbcdn.net/p",
            ),
            (xma("https://www.instagram.com/reel/a/"), "Reel de zoe\nà la mer", Genre::Image, "https://a.cdninstagram.com/x"),
            (
                xma("https://www.instagram.com/reel/CDUMkliABpa/"),
                "Reel de zoe\nà la mer",
                Genre::Video,
                "https://a.cdninstagram.com/x\ncode:CDUMkliABpa",
            ),
            (xma("https://www.instagram.com/p/a/"), "Publication de zoe\nà la mer", Genre::Image, "https://a.cdninstagram.com/x"),
        ] {
            let f = fil_de(json!([{"id": "mid.1", "sender_fbid": "92", "timestamp_ms": "6", "text_body": "", "content": c}]));
            let (texte, m) = contenu(&f["items"][0]).unwrap();
            let m = m.unwrap();
            assert_eq!((texte.as_str(), m.genre, m.reference.as_str()), (t, genre, adresse));
        }
        for (c, attendu) in [
            (json!({"__typename": "SlideMessageRavenImageContent", "view_mode": 0, "attachment": photo}), Some("[photo ou vidéo]")),
            (json!({"__typename": "SlideMessageAudiosContent"}), Some("[vocal]")),
            (json!({"__typename": "SlideMessageAvatarStickerXMAContent"}), Some("[autocollant]")),
            (json!({"__typename": "SlideMessageAdminText"}), None),
            (json!({"__typename": "Nouveau"}), Some("[contenu à voir sur Instagram]")),
        ] {
            let f = fil_de(json!([{"id": "mid.1", "sender_fbid": "92", "timestamp_ms": "6", "content": c}]));
            assert_eq!(contenu(&f["items"][0]), attendu.map(|t| (t.to_string(), None)));
        }
    }

    #[test]
    fn personnes_et_lecture() {
        let texte = |qui: &str, date: &str| {
            json!({"id": "mid.1", "sender_fbid": qui, "timestamp_ms": date, "text_body": "yo",
            "content": {"__typename": "SlideMessageText"}, "reactions": [{"sender_fbid": "91", "reaction": "❤"}]})
        };
        let f = fil_de(json!([texte("92", "6")]));
        assert_eq!((f["items"][0]["user_id"].as_str(), f["read_state"].as_i64()), (Some("2000"), Some(1)));
        assert_eq!(reactions(&f["items"][0], "1000"), [(super::super::contenu::COEUR.to_string(), 1, true)]);
        assert_eq!((f["last_seen_at"]["2000"]["timestamp"].as_i64(), f["igid"].as_str()), (Some(7000), Some("3402")));
        // Lu, ou dernier message de moi : rien à signaler.
        assert_eq!(fil_de(json!([texte("92", "5")]))["read_state"], 0);
        assert_eq!(fil_de(json!([texte("91", "9")]))["read_state"], 0);
    }
}
