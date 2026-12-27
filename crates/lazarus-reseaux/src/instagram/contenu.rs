//! Traduit un message d'Instagram en texte et média. Tout vient du réseau : un champ absent ou bizarre donne l'étiquette.
use super::texte;
use lazarus_core::liens;
use lazarus_core::modele::{Genre, Media};
use reqwest::Url;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// Au-delà, une image coûte plus qu'elle n'apporte à l'écran.
const COTE: u32 = 1080;
const MAX_ADRESSE: usize = 4096;

fn net(v: &Value) -> String {
    texte(v).trim().to_string()
}

/// Giphy donne ses tailles en texte. Une valeur absurde devient « inconnue ».
fn taille(v: &Value) -> u32 {
    texte(v).parse().ok().filter(|n| *n <= 20_000).unwrap_or(0)
}

fn media(genre: Genre, adresse: &Value, largeur: &Value, hauteur: &Value) -> Option<Media> {
    let reference = net(adresse);
    let sure = !reference.is_empty() && reference.len() <= MAX_ADRESSE;
    sure.then(|| Media { genre, largeur: taille(largeur), hauteur: taille(hauteur), reference, fichier: None })
}

/// La plus grande version raisonnable, sinon la plus petite.
pub fn image(m: &Value, genre: Genre) -> Option<Media> {
    let mut l: Vec<Media> = m["image_versions2"]["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| media(genre, &c["url"], &c["width"], &c["height"]))
        .collect();
    l.sort_by_key(|c| u64::from(c.largeur) * u64::from(c.hauteur));
    let bon = l.iter().rposition(|c| c.largeur.min(c.hauteur) <= COTE).unwrap_or(0);
    (!l.is_empty()).then(|| l.swap_remove(bon))
}

/// Première image d'une publication, même à plusieurs photos.
fn vignette(m: &Value) -> Option<Media> {
    image(m, Genre::Image).or_else(|| image(&m["carousel_media"][0], Genre::Image))
}

/// Où trouver une vidéo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Film {
    Adresse(String),
    /// Code d'une publication, dont la page donne l'adresse.
    Publication(String),
}

/// La référence d'une vidéo dit d'abord où est son image fixe, puis où est la vidéo.
const SEPARE: char = '\n';
const CODE: &str = "code:";

pub fn fixe(reference: &str) -> &str {
    reference.split(SEPARE).next().unwrap_or_default()
}

pub fn film(reference: &str) -> Option<Film> {
    let f = reference.split_once(SEPARE)?.1;
    Some(f.strip_prefix(CODE).map_or_else(|| Film::Adresse(f.into()), |c| Film::Publication(c.into())))
}

/// Un vocal se télécharge comme une vidéo sans image fixe.
fn vocal(m: &Value) -> Option<Media> {
    let k = media(Genre::Audio, &m["audio_src"], &Value::Null, &Value::Null)?;
    let largeur = texte(&m["duration"]).parse::<f64>().map_or(0, |d| d as u32);
    Some(Media { largeur, reference: format!("{SEPARE}{}", k.reference), ..k })
}

/// Fait d'une image fixe une vidéo à lire.
fn avec_film(m: Media, f: Option<Film>) -> Media {
    let suite = match f {
        Some(Film::Adresse(a)) => a,
        Some(Film::Publication(c)) => format!("{CODE}{c}"),
        None => return m,
    };
    Media { genre: Genre::Video, reference: format!("{}{SEPARE}{suite}", fixe(&m.reference)), ..m }
}

fn versions(m: &Value) -> Option<Film> {
    crate::web::video(&m["video_versions"]).map(Film::Adresse)
}

fn photo_ou_video(m: &Value) -> Option<Media> {
    let video = texte(&m["media_type"]) == "2" || m["video_versions"].as_array().is_some_and(|v| !v.is_empty());
    Some(avec_film(image(m, if video { Genre::Video } else { Genre::Image })?, versions(m)))
}

/// Une photo éphémère gardée sur le disque serait visible sans limite. Seules celles que l'expéditeur a laissées
/// dans la conversation (« permanent ») sont donc prises ; « once » et « replayable » restent une étiquette.
fn ephemere(i: &Value) -> bool {
    let v = &i["visual_media"];
    i["is_shh_mode"] == true || (i["item_type"] == "raven_media" || v.is_object()) && v["view_mode"] != "permanent"
}

/// Contenu partagé : (nom, vignette, auteur, légende), sous l'ancienne forme (la publication entière) ou la nouvelle (`xma`).
fn partage(i: &Value, genre: &str) -> Option<(&'static str, Option<Media>, String, String)> {
    let (nom, m) = match genre {
        "media_share" => ("Publication", &i["media_share"]),
        "direct_media_share" => ("Publication", &i["direct_media_share"]["media"]),
        "felix_share" => ("Vidéo", &i["felix_share"]["video"]),
        "clip" => ("Reel", &i["clip"]["clip"]),
        "reel_share" => ("Story", &i["reel_share"]["media"]),
        "story_share" => ("Story", &i["story_share"]["media"]),
        "xma_media_share" => ("Publication", &i[genre][0]),
        "xma_clip" | "xma_reel_share" => ("Reel", &i[genre][0]),
        "xma_story_share" | "xma_reel_mention" => ("Story", &i[genre][0]),
        "generic_xma" => ("Partage", &i[genre][0]),
        _ => return None,
    };
    if !genre.contains("xma") {
        let code = || liens::instagram(&Url::parse(&format!("https://www.instagram.com/reel/{}/", net(&m["code"]))).ok()?);
        let f = versions(m).or_else(|| (genre == "clip").then(code)?.map(|c| Film::Publication(c.0)));
        let v = vignette(m).map(|v| avec_film(v, f));
        return Some((nom, v, net(&m["user"]["username"]), net(&m["caption"]["text"])));
    }
    let p = &m["preview_url_info"];
    let v = media(Genre::Image, &p["url"], &p["width"], &p["height"])
        .or_else(|| media(Genre::Image, &m["preview_url"], &m["preview_width"], &m["preview_height"]));
    // Une publication « /p/ » peut n'être qu'une photo : seul un reel est une vidéo à coup sûr.
    let reel = Url::parse(&net(&m["target_url"])).ok().and_then(|u| liens::instagram(&u)).filter(|x| x.1);
    let v = v.map(|v| avec_film(v, reel.map(|x| Film::Publication(x.0))));
    let legende = [&m["caption_body_text"], &m["title_text"]].map(net).into_iter().find(|t| !t.is_empty());
    Some((nom, v, net(&m["header_title_text"]), legende.unwrap_or_default()))
}

/// `None` : rien à montrer (journal, appel…).
pub fn contenu(i: &Value) -> Option<(String, Option<Media>)> {
    let genre = i["item_type"].as_str().unwrap_or_default();
    let etiquette = match genre {
        "text" => return Some((net(&i["text"]), None)).filter(|c| !c.0.is_empty()),
        "link" => return Some((net(&i["link"]["text"]), None)).filter(|c| !c.0.is_empty()),
        "like" => return Some(("❤".into(), None)),
        "action_log" | "video_call_event" | "" => return None,
        "media" | "raven_media" => "[photo ou vidéo]",
        "voice_media" => "[vocal]",
        "sticker" => "[autocollant]",
        "animated_media" => "[GIF]",
        "reel_share" | "story_share" | "xma_story_share" | "xma_reel_mention" => "[story]",
        "clip" | "xma_clip" | "xma_reel_share" => "[reel]",
        "media_share" | "direct_media_share" | "xma_media_share" => "[publication]",
        "profile" | "xma_profile" => "[profil]",
        "location" => "[position]",
        _ => "[contenu à voir sur Instagram]",
    };
    // Ce que l'expéditeur a écrit avec.
    let mot = [&i["text"], &i["reel_share"]["text"], &i["story_share"]["text"], &i["direct_media_share"]["text"]]
        .map(net)
        .into_iter()
        .find(|t| !t.is_empty())
        .unwrap_or_default();
    if !ephemere(i) {
        let g = &i["animated_media"]["images"]["fixed_height"];
        let direct = match genre {
            "media" => photo_ou_video(&i["media"]),
            "raven_media" => photo_ou_video(&i["visual_media"]["media"]),
            "sticker" => media(Genre::Image, &i["sticker"]["url"], &i["sticker"]["width"], &i["sticker"]["height"]),
            "voice_media" => vocal(&i["voice_media"]["media"]["audio"]),
            "animated_media" => {
                media(Genre::Gif, &g["webp"], &g["width"], &g["height"]).or_else(|| media(Genre::Gif, &g["url"], &g["width"], &g["height"]))
            }
            _ => None,
        };
        if direct.is_some() {
            let musique = net(&i["sticker"]["musique"]);
            let mot = if musique.is_empty() { mot } else { format!("Musique : {musique}") };
            return Some((mot, direct));
        }
        if let Some((nom, Some(m), auteur, legende)) = partage(i, genre) {
            // Sans la provenance, la vignette passerait pour une photo prise par l'expéditeur.
            let tete = if auteur.is_empty() { nom.to_string() } else { format!("{nom} de {auteur}") };
            let suite: String = if mot.is_empty() { legende.chars().take(300).collect() } else { mot };
            return Some((if suite.is_empty() { tete } else { format!("{tete}\n{suite}") }, Some(m)));
        }
    }
    Some((if mot.is_empty() { etiquette.into() } else { format!("{etiquette} {mot}") }, None))
}

/// Photos et vidéos envoyées dans le même message, après la première : Lazarus en fait autant de messages.
pub fn suite(i: &Value) -> Vec<(String, Option<Media>)> {
    // Leur rang s'écrit sur deux chiffres.
    const MAX: usize = 99;
    if i["item_type"] != "media" || ephemere(i) {
        return vec![];
    }
    let l = i["suite"].as_array().into_iter().flatten().take(MAX);
    l.map(|p| photo_ou_video(p).map_or(("[photo ou vidéo]".into(), None), |m| (String::new(), Some(m)))).collect()
}

/// Identifiant d'une de ces pièces ; il se range juste après celui du message.
pub fn id_piece(id: &str, rang: usize) -> String {
    format!("{id}#{rang:02}")
}

/// Le message auquel une pièce appartient, seul connu d'Instagram.
pub fn id_message(id: &str) -> &str {
    id.split_once('#').map_or(id, |x| x.0)
}

pub const COEUR: &str = "❤\u{fe0f}";

/// Totaux par emoji : (emoji, nombre, la mienne en est). Une personne n'a qu'une réaction par message.
pub fn reactions(i: &Value, moi: &str) -> Vec<(String, u32, bool)> {
    let mut gens = HashSet::new();
    let mut l: BTreeMap<String, (u32, bool)> = BTreeMap::new();
    // Les vieux « j'aime » ont leur propre liste, sans emoji ; un cœur peut figurer dans les deux.
    for (liste, defaut) in [("emojis", ""), ("likes", "❤")] {
        for r in i["reactions"][liste].as_array().into_iter().flatten() {
            let qui = texte(&r["sender_id"]);
            let emoji = Some(net(&r["emoji"])).filter(|e| !e.is_empty()).unwrap_or(defaut.into());
            // Instagram écrit le cœur sans sélecteur de variante ; partout ailleurs dans Lazarus, il est complet.
            let emoji = if emoji == "❤" { COEUR.into() } else { emoji };
            let sur = !emoji.is_empty() && emoji.len() <= 64 && !emoji.chars().any(char::is_control);
            if sur && !qui.is_empty() && gens.insert(qui.clone()) {
                let e = l.entry(emoji).or_default();
                *e = (e.0 + 1, e.1 || qui == moi);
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
        contenu(&v).unwrap()
    }

    #[test]
    fn textes_et_etiquettes() {
        for (v, t) in [
            (json!({"item_type": "text", "text": "yo"}), "yo"),
            (json!({"item_type": "voice_media"}), "[vocal]"),
            (json!({"item_type": "media", "media": {"id": "1"}}), "[photo ou vidéo]"),
            (json!({"item_type": "animated_media"}), "[GIF]"),
            // Story expirée : plus de média dans la réponse.
            (json!({"item_type": "reel_share", "reel_share": {"text": "joli", "media": {}}}), "[story] joli"),
            (json!({"item_type": "nouveauté"}), "[contenu à voir sur Instagram]"),
        ] {
            assert_eq!(c(v), (t.to_string(), None));
        }
        assert_eq!(contenu(&json!({"item_type": "action_log"})), None);
    }

    fn versions() -> Value {
        json!({"candidates": [
            {"url": "https://a.fbcdn.net/geante", "width": 3000, "height": 4000}, {"url": "https://a.fbcdn.net/bonne", "width": 1080, "height": 1440},
            {"url": "https://a.fbcdn.net/petite", "width": 320, "height": 426}, {"width": 500, "height": 500}]})
    }

    #[test]
    fn photos_et_videos() {
        let (t, m) = c(json!({"item_type": "media", "media": {"media_type": 1, "image_versions2": versions()}}));
        let m = m.unwrap();
        assert_eq!((t.as_str(), m.genre, m.largeur, m.hauteur), ("", Genre::Image, 1080, 1440));
        assert_eq!(m.reference, "https://a.fbcdn.net/bonne");
        let v = c(json!({"item_type": "media", "media": {"media_type": 2, "image_versions2": versions()}})).1.unwrap();
        assert_eq!((v.genre, fixe(&v.reference), film(&v.reference)), (Genre::Video, m.reference.as_str(), None));
        let v = json!({"media_type": 2, "image_versions2": versions(), "video_versions": [{"url": "https://a.fbcdn.net/v.mp4"}]});
        let v = c(json!({"item_type": "media", "media": v})).1.unwrap();
        assert_eq!((fixe(&v.reference), v.genre), (m.reference.as_str(), Genre::Video));
        assert_eq!(film(&v.reference), Some(Film::Adresse("https://a.fbcdn.net/v.mp4".into())));
        let g = json!({"item_type": "animated_media", "animated_media": {"images": {"fixed_height":
            {"url": "https://media1.giphy.com/a.gif", "webp": "https://media1.giphy.com/a.webp", "width": "356", "height": "200"}}}});
        let g = c(g).1.unwrap();
        assert_eq!((g.genre, g.largeur, g.reference.as_str()), (Genre::Gif, 356, "https://media1.giphy.com/a.webp"));
    }

    #[test]
    fn vocaux() {
        let v = |mode: Value| json!({"item_type": "voice_media", "is_shh_mode": mode, "voice_media": {"media": {"audio": {"audio_src": "https://a.fbcdn.net/v.mp4", "duration": 2500}}}});
        let (t, m) = c(v(json!(false)));
        let m = m.unwrap();
        assert_eq!((t.as_str(), m.genre, m.largeur, m.hauteur), ("", Genre::Audio, 2500, 0));
        assert_eq!(film(&m.reference), Some(Film::Adresse("https://a.fbcdn.net/v.mp4".into())));
        assert_eq!(c(v(json!(true))), ("[vocal]".into(), None));
    }

    #[test]
    fn photo_ephemere_jamais_gardee() {
        let r = |mode: Value| json!({"item_type": "raven_media", "visual_media": {"view_mode": mode, "media": {"media_type": 1, "image_versions2": versions()}}});
        for mode in [json!("once"), json!("replayable"), json!(null), json!("nouveau")] {
            assert_eq!(c(r(mode)), ("[photo ou vidéo]".into(), None));
        }
        assert!(c(r(json!("permanent"))).1.is_some());
        let shh = json!({"item_type": "media", "is_shh_mode": true, "media": {"image_versions2": versions()}});
        assert_eq!(c(shh).1, None);
    }

    #[test]
    fn partages() {
        let post =
            json!({"user": {"username": "zoe"}, "caption": {"text": "à la mer"}, "carousel_media": [{"image_versions2": versions()}]});
        let (t, m) = c(json!({"item_type": "media_share", "media_share": post}));
        assert_eq!((t.as_str(), m.unwrap().genre), ("Publication de zoe\nà la mer", Genre::Image));
        let x = json!([{"preview_url_info": {"url": "https://a.cdninstagram.com/x", "width": 640, "height": 1136}, "header_title_text": "zoe",
            "target_url": "https://www.instagram.com/reel/CDUMkliABpa/?id=1"}]);
        let (t, m) = c(json!({"item_type": "xma_clip", "xma_clip": x}));
        let m = m.unwrap();
        assert_eq!((t.as_str(), m.hauteur, m.genre), ("Reel de zoe", 1136, Genre::Video));
        assert_eq!(film(&m.reference), Some(Film::Publication("CDUMkliABpa".into())));
        let story = json!({"item_type": "reel_share", "reel_share": {"text": "joli", "media": {"id": "1", "image_versions2": versions()}}});
        assert_eq!(c(story).0, "Story\njoli");
    }

    #[test]
    fn reactions_comptees_une_fois_par_personne() {
        let r = json!({"reactions": {"likes": [{"sender_id": 1}, {"sender_id": 3}],
            "emojis": [{"sender_id": 1, "emoji": "❤"}, {"sender_id": "2", "emoji": "😂"}, {"sender_id": 4, "emoji": "a\nb"}, {"emoji": "😂"}]}});
        assert_eq!(reactions(&r, "2"), [(COEUR.to_string(), 2, false), ("😂".to_string(), 1, true)]);
        assert!(reactions(&json!({"reactions": null}), "2").is_empty());
    }
}
