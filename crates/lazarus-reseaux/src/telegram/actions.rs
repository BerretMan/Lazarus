//! Après l'envoi : réactions, suppression et modification d'un message.
use super::medias::{self, Jointe};
use super::{Filet, VoirReactions, lisible};
use grammers_client::message::{InputReactions, Message as MsgTg};
use grammers_client::{Client, tl};
use grammers_session::types::PeerRef;
use lazarus_core::connecteur::{Commande, Emetteur, Evenement};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

const DELAI: Duration = Duration::from_secs(30);
/// Un groupe actif change ses réactions sans cesse : on regroupe les relectures.
const PAUSE_REACTIONS: Duration = Duration::from_secs(2);
/// Bien au-delà de ce que Telegram affiche sous un message.
const MAX_REACTIONS: usize = 50;

/// `Reagir`, `Supprimer` ou `Modifier`, avec ce qu'il faut dire si l'ordre se perd.
pub struct Action {
    ordre: Commande,
    pair: Option<PeerRef>,
    filet: Filet,
}

impl Action {
    pub fn new(e: &Emetteur, ordre: Commande, pair: Option<PeerRef>) -> Self {
        let sinon = match &ordre {
            // L'interface montre la réaction sans attendre : un échec doit la retirer.
            Commande::Reagir { conv, id, .. } => {
                Evenement::Reaction { conv: conv.clone(), id: id.clone(), auteur: String::new(), emoji: String::new() }
            }
            _ => Evenement::Avis("Connexion coupée : l'action a pu ne pas aboutir.".into()),
        };
        Self { ordre, pair, filet: Filet::new(e, sinon) }
    }
}

/// Une action à la fois : deux modifications de suite gardent leur ordre.
pub async fn actions(c: Client, e: Emetteur, mut file: UnboundedReceiver<Action>) {
    while let Some(Action { ordre, pair, filet }) = file.recv().await {
        let reaction = matches!(ordre, Commande::Reagir { .. });
        let r = tokio::time::timeout(DELAI, agir(&c, pair, ordre)).await;
        match r.unwrap_or_else(|_| Err("Telegram ne répond pas.".into())) {
            Ok(suite) => {
                filet.fini();
                if let Some(x) = suite {
                    e.emettre(x);
                }
            }
            Err(t) => {
                e.emettre(Evenement::Avis(t));
                if !reaction {
                    filet.fini();
                }
            }
        }
    }
}

async fn agir(c: &Client, pair: Option<PeerRef>, ordre: Commande) -> Result<Option<Evenement>, String> {
    let pair = pair.ok_or("Conversation inconnue.")?;
    let numero = |id: &str| id.parse::<i32>().map_err(|_| "Ce message n'est pas encore envoyé.".to_string());
    match ordre {
        Commande::Reagir { id, emoji, .. } => {
            let r = if emoji.is_empty() { InputReactions::remove() } else { nu(&emoji).into() };
            c.send_reactions(pair, numero(&id)?, r).await.map_err(lisible)?;
            Ok(None)
        }
        Commande::Supprimer { conv, id } => match c.delete_messages(pair, &[numero(&id)?]).await.map_err(lisible)? {
            0 => Err("Telegram n'a rien supprimé : message déjà retiré ou trop ancien.".into()),
            _ => Ok(Some(Evenement::Supprime { conv: Some(conv), id })),
        },
        Commande::Modifier { conv, id, texte } => {
            let n = numero(&id)?;
            let texte = texte.trim().to_string();
            // Le texte affiché peut commencer par une étiquette (« [fichier] … ») : elle partirait dans la vraie légende.
            let m = c.get_messages_by_id(pair, &[n]).await.map_err(lisible)?.pop().flatten().ok_or("Message introuvable.")?;
            modifiable(&medias::jointe(m.media().as_ref()), m.text(), &texte)?;
            // Requête directe : `edit_message` ne sait pas vider une légende.
            let r = c
                .invoke(&tl::functions::messages::EditMessage {
                    no_webpage: true, // comme à l'envoi
                    invert_media: false,
                    peer: pair.into(),
                    id: n,
                    message: Some(texte.clone()),
                    media: None,
                    reply_markup: None,
                    entities: None,
                    schedule_date: None,
                    schedule_repeat_period: None,
                    quick_reply_shortcut_id: None,
                    rich_message: None,
                })
                .await;
            match r {
                Err(x) if !x.is("MESSAGE_NOT_MODIFIED") => Err(lisible(x)),
                _ => Ok(Some(Evenement::Modifie { conv, id, texte })),
            }
        }
        _ => Err("Action inconnue.".into()),
    }
}

fn modifiable(j: &Jointe, avant: &str, apres: &str) -> Result<(), String> {
    match j {
        Jointe::Media(_) => Ok(()),
        Jointe::Rien if avant.is_empty() => Err("Ce message ne se modifie pas.".into()),
        Jointe::Rien if apres.is_empty() => Err("Un message ne peut pas être vide.".into()),
        Jointe::Rien => Ok(()),
        Jointe::Etiquette(_) => Err("Ce type de message se modifie seulement dans l'appli Telegram.".into()),
    }
}

// ---- Réactions -------------------------------------------------------------------------------------------------

/// Telegram nomme ses réactions sans sélecteur de variante (« ❤ ») et refuse la forme complète (« ❤️ »).
fn nu(emoji: &str) -> String {
    emoji.replace('\u{fe0f}', "")
}

/// L'inverse, pour l'affichage : sans sélecteur, ces signes sortent en noir et blanc et ne sont pas ceux du sélecteur d'emojis.
fn complet(emoji: &str) -> String {
    let mut s = String::new();
    let mut l = emoji.chars().peekable();
    while let Some(c) = l.next() {
        s.push(c);
        if matches!(c, '❤' | '✍' | '☃' | '🕊' | '♂' | '♀') && l.peek() != Some(&'\u{fe0f}') {
            s.push('\u{fe0f}');
        }
    }
    s
}

/// Emoji, nombre, et si la mienne en est : la forme d'`Evenement::Reactions`.
type Totaux = Vec<(String, u32, bool)>;

/// Totaux d'un message. `None` : version « min », la même pour tous, qui ne dit pas si j'ai réagi.
pub fn totaux(r: Option<&tl::enums::MessageReactions>) -> Option<Totaux> {
    let Some(tl::enums::MessageReactions::Reactions(r)) = r else { return Some(vec![]) };
    if r.min {
        return None;
    }
    let l = r.results.iter().filter_map(|x| {
        let tl::enums::ReactionCount::Count(x) = x;
        // Les emojis personnalisés et les étoiles payantes n'ont pas d'équivalent en texte.
        let tl::enums::Reaction::Emoji(k) = &x.reaction else { return None };
        let n = u32::try_from(x.count).ok().filter(|n| *n > 0)?;
        (!k.emoticon.is_empty() && k.emoticon.len() <= 40).then(|| (complet(&k.emoticon), n, x.chosen_order.is_some()))
    });
    Some(l.take(MAX_REACTIONS).collect())
}

pub fn reactions(m: &MsgTg) -> Option<&tl::enums::MessageReactions> {
    match &m.raw {
        tl::enums::Message::Message(m) => m.reactions.as_ref(),
        tl::enums::Message::Service(m) => m.reactions.as_ref(),
        tl::enums::Message::Empty(_) => None,
    }
}

/// Modifié aux yeux de tous : Telegram date aussi les changements invisibles (réactions, boutons), mais les marque.
pub fn retouche(m: &tl::enums::Message) -> bool {
    matches!(m, tl::enums::Message::Message(m) if m.edit_date.is_some() && !m.edit_hide)
}

/// Relit les totaux annoncés en version « min », groupés par conversation.
pub async fn relire(c: Client, e: Emetteur, mut file: UnboundedReceiver<VoirReactions>) {
    while let Some(v) = file.recv().await {
        tokio::time::sleep(PAUSE_REACTIONS).await;
        let mut lots: HashMap<String, (PeerRef, Vec<i32>)> = HashMap::new();
        for v in std::iter::once(v).chain(std::iter::from_fn(|| file.try_recv().ok())) {
            let ids = &mut lots.entry(v.conv).or_insert((v.pair, vec![])).1;
            if !ids.contains(&v.id) {
                ids.push(v.id);
            }
        }
        for (conv, (pair, ids)) in lots {
            for id in ids.chunks(100) {
                let q = tl::functions::messages::GetMessagesReactions { peer: pair.into(), id: id.to_vec() };
                match tokio::time::timeout(DELAI * 3, c.invoke(&q)).await {
                    Ok(Ok(u)) => relues(u).into_iter().for_each(|(id, liste)| {
                        e.emettre(Evenement::Reactions { conv: conv.clone(), id: id.to_string(), liste });
                    }),
                    Ok(Err(x)) => log::warn!("telegram : réactions : {}", lisible(x)),
                    Err(_) => log::warn!("telegram : réactions : délai dépassé"),
                }
            }
        }
    }
}

fn relues(u: tl::enums::Updates) -> Vec<(i32, Totaux)> {
    let l = match u {
        tl::enums::Updates::Updates(u) => u.updates,
        tl::enums::Updates::Combined(u) => u.updates,
        tl::enums::Updates::UpdateShort(u) => vec![u.update],
        _ => vec![],
    };
    l.iter()
        .filter_map(|u| match u {
            tl::enums::Update::MessageReactions(x) => Some((x.msg_id, totaux(Some(&x.reactions))?)),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lazarus_core::modele::Reseau;
    use std::sync::Arc;

    fn emoji(s: &str) -> tl::enums::Reaction {
        tl::types::ReactionEmoji { emoticon: s.into() }.into()
    }

    fn compte(reaction: tl::enums::Reaction, count: i32, chosen_order: Option<i32>) -> tl::enums::ReactionCount {
        tl::types::ReactionCount { chosen_order, reaction, count }.into()
    }

    fn lot(min: bool, results: Vec<tl::enums::ReactionCount>) -> tl::enums::MessageReactions {
        tl::types::MessageReactions {
            min,
            can_see_list: false,
            reactions_as_tags: false,
            results,
            recent_reactions: None,
            top_reactors: None,
        }
        .into()
    }

    #[test]
    fn totaux_des_reactions() {
        let perso = tl::types::ReactionCustomEmoji { document_id: 5 }.into();
        let l = vec![
            compte(emoji("👍"), 3, None),
            compte(emoji("❤"), 1, Some(0)),
            compte(perso, 9, None),
            compte(tl::enums::Reaction::Paid, 9, None),
            compte(emoji("🔥"), -1, None),
            compte(emoji(&"x".repeat(500)), 1, None),
        ];
        assert_eq!(totaux(Some(&lot(false, l.clone()))), Some(vec![("👍".into(), 3, false), ("❤️".into(), 1, true)]));
        assert_eq!(totaux(Some(&lot(true, l))), None);
        // Plus aucune réaction : la liste vide efface les anciennes.
        assert_eq!(totaux(None), Some(vec![]));
    }

    #[test]
    fn formes_des_emojis() {
        for s in ["❤️", "❤️‍🔥", "🤷‍♂️", "👍", "🕊️"] {
            assert!(!nu(s).contains('\u{fe0f}'));
            assert_eq!(complet(&nu(s)), s);
            assert_eq!(complet(s), s);
        }
    }

    #[test]
    fn totaux_relus() {
        let u = tl::types::UpdateMessageReactions {
            peer: tl::types::PeerUser { user_id: 5 }.into(),
            msg_id: 7,
            top_msg_id: None,
            saved_peer_id: None,
            reactions: lot(false, vec![compte(emoji("👍"), 2, Some(0))]),
        };
        let u = tl::types::UpdateShort { update: u.into(), date: 0 }.into();
        assert_eq!(relues(u), [(7, vec![("👍".to_string(), 2, true)])]);
    }

    #[test]
    fn ce_qui_se_modifie() {
        let etiquette = Jointe::Etiquette("[fichier] bail.pdf".into());
        assert!(modifiable(&etiquette, "légende", "autre").is_err());
        assert!(modifiable(&Jointe::Rien, "avant", "après").is_ok());
        assert!(modifiable(&Jointe::Rien, "avant", "").is_err());
        assert!(modifiable(&Jointe::Rien, "", "après").is_err());
        let media = lazarus_core::modele::Media {
            genre: lazarus_core::modele::Genre::Image,
            largeur: 1,
            hauteur: 1,
            reference: String::new(),
            fichier: None,
        };
        assert!(modifiable(&Jointe::Media(media), "légende", "").is_ok());
    }

    /// Conversation inconnue : chaque ordre a sa réponse, sans rien demander à Telegram.
    #[tokio::test]
    async fn echecs_annonces() {
        let c = medias::tests::hors_ligne();
        let (tx, rx) = std::sync::mpsc::channel();
        let e = Emetteur::new(Reseau::Telegram, tx, Arc::new(|| {}));
        let (file, reste) = tokio::sync::mpsc::unbounded_channel();
        let (conv, id) = (|| "5".to_string(), || "7".to_string());
        let ordres = [
            Commande::Reagir { conv: conv(), id: id(), emoji: "👍".into() },
            Commande::Supprimer { conv: conv(), id: id() },
            Commande::Modifier { conv: conv(), id: id(), texte: "t".into() },
        ];
        for o in ordres.clone() {
            file.send(Action::new(&e, o, None)).ok().unwrap();
        }
        drop(file);
        actions(c, e.clone(), reste).await;
        let avis = || Evenement::Avis("Conversation inconnue.".into());
        let retiree = || Evenement::Reaction { conv: conv(), id: id(), auteur: String::new(), emoji: String::new() };
        assert_eq!(rx.try_iter().map(|(_, x)| x).collect::<Vec<_>>(), [avis(), retiree(), avis(), avis()]);
        // Ordre perdu avec la connexion : même chose, la réaction affichée est retirée.
        drop(Action::new(&e, ordres[0].clone(), None));
        assert_eq!(rx.try_recv().unwrap().1, retiree());
    }
}
