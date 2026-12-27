//! Ce qu'un message WhatsApp donne à voir : texte ou légende, et média à télécharger.
use super::registre::Geste;
use lazarus_core::medias::MAX;
use lazarus_core::modele::{Genre, Media};
use serde::{Deserialize, Serialize};
use whatsapp_rust::wacore::proto_helpers::MessageExt;
use whatsapp_rust::waproto::whatsapp as wa;
use whatsapp_rust::waproto::whatsapp::message::protocol_message::Type;
use whatsapp_rust::waproto::whatsapp::message_association::AssociationType;

/// Au-delà, les dimensions annoncées sont fausses ou hostiles.
const COTE_MAX: u32 = 20_000;

/// De quoi retélécharger un média : contenu de `Media::reference`. Pas de `Debug` : elle porte la clé.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Reference {
    pub chemin: String,
    pub cle: [u8; 32],
    /// Empreintes SHA-256 du fichier en clair, puis chiffré.
    pub clair: [u8; 32],
    pub chiffre: [u8; 32],
    pub taille: u64,
    /// Vidéo ou GIF ; sinon image ou autocollant. La clé se dérive autrement.
    pub video: bool,
    /// Message vocal. Absent des références écrites avant la 0.5.
    #[serde(default)]
    pub audio: bool,
    /// Moi et l'auteur : exigés pour redemander au téléphone un média expiré.
    pub moi: bool,
    pub auteur: String,
}

impl Reference {
    /// `None` : illisible, ou média trop gros pour être demandé.
    pub fn lire(s: &str) -> Option<Self> {
        serde_json::from_str::<Self>(s).ok().filter(|r| r.taille <= MAX as u64)
    }
}

#[derive(Debug, PartialEq)]
pub struct Contenu {
    pub texte: String,
    pub media: Option<Media>,
}

fn etiquette(m: &wa::Message) -> Option<&'static str> {
    Some(if m.image_message.is_set() {
        "[photo]"
    } else if m.video_message.is_set() || m.ptv_message.is_set() {
        "[vidéo]"
    } else if m.audio_message.is_set() {
        if m.audio_message.as_option().is_some_and(|a| a.ptt == Some(true)) { "[vocal]" } else { "[audio]" }
    } else if m.document_message.is_set() {
        "[fichier]"
    } else if m.sticker_message.is_set() {
        "[autocollant]"
    } else if m.contact_message.is_set() || m.contacts_array_message.is_set() {
        "[contact]"
    } else if m.location_message.is_set() || m.live_location_message.is_set() {
        "[position]"
    } else {
        return None;
    })
}

/// Seconde copie (haute définition, vidéo d'une photo animée) d'un média déjà reçu : la montrer ferait un doublon.
fn copie(m: &wa::Message) -> bool {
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

/// Image, vidéo, son et autocollant ont les mêmes champs dans des types différents.
macro_rules! reference {
    ($m:expr, $video:expr, $audio:expr, $moi:expr, $auteur:expr) => {{
        let m = $m;
        let octets32 = |b: &Option<Vec<u8>>| b.as_deref().and_then(|b| <[u8; 32]>::try_from(b).ok());
        // Une adresse, une clé ou une empreinte manque : le média est impossible à récupérer, on garde l'étiquette.
        let reference = (|| {
            Some(Reference {
                chemin: m.direct_path.clone().filter(|c| !c.is_empty())?,
                cle: octets32(&m.media_key)?,
                clair: octets32(&m.file_sha256)?,
                chiffre: octets32(&m.file_enc_sha256)?,
                taille: m.file_length.unwrap_or(0),
                video: $video,
                audio: $audio,
                moi: $moi,
                auteur: $auteur.to_string(),
            })
        })();
        reference.and_then(|r| serde_json::to_string(&r).ok())
    }};
}

macro_rules! joint {
    ($m:expr, $video:expr, $genre:expr, $moi:expr, $auteur:expr) => {{
        let (m, genre) = ($m, $genre);
        reference!(m, $video, false, $moi, $auteur).map(|reference| {
            let (l, h) = (m.width.unwrap_or(0), m.height.unwrap_or(0));
            let ok = (1..=COTE_MAX).contains(&l) && (1..=COTE_MAX).contains(&h);
            Media { genre, largeur: if ok { l } else { 0 }, hauteur: if ok { h } else { 0 }, reference, fichier: None }
        })
    }};
}

/// `auteur` : adresse de l'expéditeur, telle que WhatsApp l'a donnée. `None` : rien à montrer (réaction, clé de groupe…).
pub fn contenu(m: &wa::Message, moi: bool, auteur: &str) -> Option<Contenu> {
    let b = m.get_base_message();
    if copie(m) {
        return None;
    }
    if let Some(t) = m.text_content().filter(|t| !t.is_empty()) {
        return Some(Contenu { texte: t.into(), media: None });
    }
    let etiquette = etiquette(b)?;
    // « Vue unique » : l'enregistrer trahirait celui qui l'a envoyée. WhatsApp la réserve au téléphone.
    if m.is_view_once() {
        return Some(Contenu { texte: format!("{etiquette} à vue unique, à ouvrir sur le téléphone"), media: None });
    }
    let (image, video, sticker) = (b.image_message.as_option(), b.video_message.as_option(), b.sticker_message.as_option());
    let media = if let Some(image) = image {
        joint!(image, false, Genre::Image, moi, auteur)
    } else if let Some(video) = video.or(b.ptv_message.as_option()) {
        joint!(video, true, if video.gif_playback == Some(true) { Genre::Gif } else { Genre::Video }, moi, auteur)
    // Un autocollant Lottie est une archive d'animation vectorielle, pas une image.
    } else if let Some(sticker) = sticker.filter(|s| s.is_lottie != Some(true) && s.mimetype.as_deref() != Some("application/was")) {
        joint!(sticker, false, if sticker.is_animated == Some(true) { Genre::Gif } else { Genre::Image }, moi, auteur)
    } else if let Some(son) = b.audio_message.as_option() {
        let largeur = son.seconds.unwrap_or(0).saturating_mul(1000);
        reference!(son, false, true, moi, auteur).map(|reference| Media {
            genre: Genre::Audio,
            largeur,
            hauteur: 0,
            reference,
            fichier: None,
        })
    } else {
        None
    };
    let legende = [
        image.and_then(|i| i.caption.as_deref()),
        video.and_then(|i| i.caption.as_deref()),
        b.document_message.as_option().and_then(|i| i.caption.as_deref().or(i.file_name.as_deref())),
    ];
    let legende = legende.into_iter().flatten().find(|t| !t.is_empty()).unwrap_or_default();
    let texte = match &media {
        // Une musique n'est pas un message vocal : le dire.
        Some(k) if k.genre == Genre::Audio && etiquette == "[audio]" => etiquette.into(),
        Some(_) => legende.into(),
        None if legende.is_empty() => etiquette.into(),
        None => format!("{etiquette} {legende}"),
    };
    Some(Contenu { texte, media })
}

/// Autre chose que du texte seul.
pub fn joint(m: &wa::Message) -> bool {
    m.text_content().is_none_or(str::is_empty)
}

/// Ce qu'un message fait à un autre, désigné par son identifiant.
#[derive(Debug, PartialEq)]
pub enum Effet {
    /// Emoji vide : réaction retirée.
    Reaction(String),
    Geste(Geste),
}

pub fn effet(m: &wa::Message) -> Option<(String, Effet)> {
    let b = m.get_base_message();
    let (cle, effet) = if let Some(r) = b.reaction_message.as_option() {
        (&r.key, Effet::Reaction(emoji(r.text.as_deref())?))
    } else {
        let p = b.protocol_message.as_option()?;
        let geste = match p.r#type {
            Some(Type::REVOKE) => Geste::Retrait,
            Some(Type::MESSAGE_EDIT) => Geste::Texte(nouveau_texte(p.edited_message.as_option()?)?),
            _ => return None,
        };
        (&p.key, Effet::Geste(geste))
    };
    Some((cle.as_option()?.id.clone().filter(|i| !i.is_empty())?, effet))
}

/// Contenu d'un message que l'historique donne déjà modifié.
pub fn modifie(m: &wa::Message) -> Option<&wa::Message> {
    m.get_base_message().protocol_message.as_option()?.edited_message.as_option()
}

/// Un emoji, même composé, tient largement là-dedans : le reste n'est pas une réaction.
pub fn emoji(t: Option<&str>) -> Option<String> {
    Some(t.unwrap_or_default().to_string()).filter(|t| t.len() <= 64)
}

/// La légende seule arrive parfois sans de quoi télécharger le média : ne pas la prendre pour un média perdu.
fn nouveau_texte(m: &wa::Message) -> Option<String> {
    let b = m.get_base_message();
    let legende = match (b.image_message.as_option(), b.video_message.as_option()) {
        (Some(i), _) => &i.caption,
        (_, Some(v)) => &v.caption,
        _ => return contenu(m, false, "").map(|c| c.texte),
    };
    Some(legende.clone().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fait, photo};
    use super::*;

    fn image(f: impl FnOnce(&mut wa::message::ImageMessage)) -> wa::Message {
        let mut i = photo();
        f(&mut i);
        fait(|m: &mut wa::Message| m.image_message = i.into())
    }

    fn video(gif: Option<bool>) -> wa::Message {
        let v = fait(|v: &mut wa::message::VideoMessage| {
            let p = photo();
            (v.direct_path, v.media_key, v.file_sha256, v.file_enc_sha256) = (p.direct_path, p.media_key, p.file_sha256, p.file_enc_sha256);
            (v.file_length, v.width, v.height, v.caption) = (p.file_length, p.width, p.height, p.caption);
            v.gif_playback = gif;
        });
        fait(|m: &mut wa::Message| m.video_message = v.into())
    }

    fn sticker(anime: bool, lottie: bool) -> wa::Message {
        let s = fait(|s: &mut wa::message::StickerMessage| {
            let p = photo();
            (s.direct_path, s.media_key, s.file_sha256, s.file_enc_sha256) = (p.direct_path, p.media_key, p.file_sha256, p.file_enc_sha256);
            (s.is_animated, s.is_lottie) = (Some(anime), Some(lottie));
        });
        fait(|m: &mut wa::Message| m.sticker_message = s.into())
    }

    fn media(m: &wa::Message) -> Option<Media> {
        contenu(m, false, "").and_then(|c| c.media)
    }

    #[test]
    fn effets_lus() {
        let cle = || fait(|k: &mut wa::MessageKey| k.id = Some("A".into()));
        let reaction = |t: &str| {
            let r = fait(|r: &mut wa::message::ReactionMessage| (r.key, r.text) = (cle().into(), Some(t.into())));
            fait(|m: &mut wa::Message| m.reaction_message = r.into())
        };
        assert_eq!(effet(&reaction("👍")), Some(("A".into(), Effet::Reaction("👍".into()))));
        assert_eq!(effet(&reaction("")), Some(("A".into(), Effet::Reaction(String::new()))));
        assert_eq!(effet(&reaction(&"x".repeat(65))), None);
        let protocole = |t, nouveau: Option<wa::Message>| {
            let p = fait(|p: &mut wa::message::ProtocolMessage| {
                (p.key, p.r#type) = (cle().into(), Some(t));
                if let Some(n) = nouveau {
                    p.edited_message = n.into();
                }
            });
            fait(|m: &mut wa::Message| m.protocol_message = p.into())
        };
        assert_eq!(effet(&protocole(Type::REVOKE, None)), Some(("A".into(), Effet::Geste(Geste::Retrait))));
        let texte = |t: &str| Some(("A".to_string(), Effet::Geste(Geste::Texte(t.into()))));
        let mot = fait(|m: &mut wa::Message| m.conversation = Some("corrigé".into()));
        assert_eq!(effet(&protocole(Type::MESSAGE_EDIT, Some(mot))), texte("corrigé"));
        // Légende sans clé ni adresse : pas d'étiquette « [photo] ».
        assert_eq!(effet(&protocole(Type::MESSAGE_EDIT, Some(image(|i| i.media_key = None)))), texte("la mer"));
        assert_eq!(effet(&protocole(Type::MESSAGE_EDIT, None)), None);
        assert_eq!(effet(&protocole(Type::EPHEMERAL_SETTING, None)), None);
        assert_eq!(effet(&image(|_| {})), None);
    }

    #[test]
    fn genres_legende_et_dimensions() {
        let c = contenu(&image(|_| {}), false, "").unwrap();
        let m = c.media.unwrap();
        assert_eq!((c.texte.as_str(), m.genre, m.largeur, m.hauteur, m.fichier), ("la mer", Genre::Image, 1600, 1200, None));
        assert_eq!(contenu(&image(|i| i.caption = None), false, "").unwrap().texte, "");
        assert_eq!(media(&video(None)).unwrap().genre, Genre::Video);
        assert_eq!(media(&video(Some(true))).unwrap().genre, Genre::Gif);
        assert_eq!(media(&sticker(false, false)).unwrap().genre, Genre::Image);
        assert_eq!(media(&sticker(true, false)).unwrap().genre, Genre::Gif);
        assert_eq!(contenu(&sticker(true, true), false, "").unwrap(), Contenu { texte: "[autocollant]".into(), media: None });
    }

    #[test]
    fn vocaux() {
        let son = |ptt, cle: usize| {
            let a = fait(|a: &mut wa::message::AudioMessage| {
                (a.direct_path, a.media_key) = (Some("/v/a.enc".into()), Some(vec![1; cle]));
                (a.file_sha256, a.file_enc_sha256) = (Some(vec![2; 32]), Some(vec![3; 32]));
                (a.ptt, a.seconds) = (Some(ptt), Some(4));
            });
            contenu(&fait(|m: &mut wa::Message| m.audio_message = a.into()), false, "").unwrap()
        };
        let c = son(true, 32);
        let m = c.media.unwrap();
        assert_eq!((c.texte.as_str(), m.genre, m.largeur, m.hauteur), ("", Genre::Audio, 4000, 0));
        let r = Reference::lire(&m.reference).unwrap();
        assert!(r.audio && !r.video);
        // Écrite par une version qui ne connaissait pas les vocaux.
        assert!(!Reference::lire(&m.reference.replace(r#""audio":true,"#, "")).unwrap().audio);
        assert_eq!((son(false, 32).texte.as_str(), son(true, 5)), ("[audio]", Contenu { texte: "[vocal]".into(), media: None }));
    }

    #[test]
    fn dimensions_absurdes_ignorees() {
        for (l, h) in [(None, Some(10)), (Some(0), Some(10)), (Some(u32::MAX), Some(10))] {
            let m = media(&image(|i| (i.width, i.height) = (l, h))).unwrap();
            assert_eq!((m.largeur, m.hauteur), (0, 0));
        }
    }

    #[test]
    fn reference_relue_a_l_identique() {
        for (m, est_video) in [(image(|_| {}), false), (video(Some(true)), true)] {
            let m = contenu(&m, true, "1@lid").unwrap().media.unwrap();
            let r = Reference::lire(&m.reference).unwrap();
            let voulu = Reference {
                chemin: "/v/t62/a.enc?oh=1".into(),
                cle: [1; 32],
                clair: [2; 32],
                chiffre: [3; 32],
                taille: 1234,
                video: est_video,
                audio: false,
                moi: true,
                auteur: "1@lid".into(),
            };
            assert!(r == voulu);
        }
    }

    #[test]
    fn reference_refusee() {
        let trop = media(&image(|i| i.file_length = Some(MAX as u64 + 1))).unwrap();
        assert!(Reference::lire(&trop.reference).is_none());
        assert!(Reference::lire(&media(&image(|i| i.file_length = Some(MAX as u64))).unwrap().reference).is_some());
        assert!(Reference::lire("").is_none());
        // Clé tronquée : pas de média, mais le message reste visible.
        let c = contenu(&image(|i| i.media_key = Some(vec![1; 31])), false, "").unwrap();
        assert_eq!(c, Contenu { texte: "[photo] la mer".into(), media: None });
    }

    #[test]
    fn vue_unique_et_double_hd_ecartees() {
        let c = contenu(&image(|i| i.view_once = Some(true)), false, "").unwrap();
        assert!(c.media.is_none() && c.texte.starts_with("[photo]") && !c.texte.contains("la mer"));
        let associe = |t| {
            let mut m = image(|_| {});
            let a = fait(|a: &mut wa::MessageAssociation| a.association_type = Some(t));
            m.message_context_info = fait(|c: &mut wa::MessageContextInfo| c.message_association = a.into()).into();
            m
        };
        assert!(contenu(&associe(AssociationType::HD_IMAGE_DUAL_UPLOAD), false, "").is_none());
        assert!(media(&associe(AssociationType::MEDIA_ALBUM)).is_some());
    }
}
