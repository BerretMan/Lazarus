//! After sending: reactions, deletion and edit of a message.
use super::medias::{self, Attached};
use super::{Net, SeeReactions, readable};
use grammers_client::message::{InputReactions, Message as MsgTg};
use grammers_client::{Client, tl};
use grammers_session::types::PeerRef;
use lazarus_core::connector::{Command, Emitter, HubEvent};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

const DELAY: Duration = Duration::from_secs(30);
/// An active group keeps changing its reactions: second readings are grouped.
const PAUSE_REACTIONS: Duration = Duration::from_secs(2);
/// Well beyond what Telegram shows under a message.
const MAX_REACTIONS: usize = 50;

/// `ReactTo`, `Delete` or `Edit`, with what to say if the order is lost.
pub struct Action {
    directive: Command,
    pair: Option<PeerRef>,
    net: Net,
}

impl Action {
    pub fn new(e: &Emitter, directive: Command, pair: Option<PeerRef>) -> Self {
        let otherwise = match &directive {
            // The interface shows the reaction without waiting: a failure must take it off.
            Command::ReactTo { conv, id, .. } => {
                HubEvent::Reaction { conv: conv.clone(), id: id.clone(), author: String::new(), emoji: String::new() }
            }
            _ => HubEvent::Notice("The connection was cut: the action may not have gone through.".into()),
        };
        Self { directive, pair, net: Net::new(e, otherwise) }
    }
}

/// One action at a time: two edits in a row keep their order.
pub async fn actions(c: Client, e: Emitter, mut file: UnboundedReceiver<Action>) {
    while let Some(Action { directive, pair, net }) = file.recv().await {
        let reaction = matches!(directive, Command::ReactTo { .. });
        let r = tokio::time::timeout(DELAY, act(&c, pair, directive)).await;
        match r.unwrap_or_else(|_| Err("Telegram isn't answering.".into())) {
            Ok(rest_part) => {
                net.finished();
                if let Some(x) = rest_part {
                    e.emit(x);
                }
            }
            Err(t) => {
                e.emit(HubEvent::Notice(t));
                if !reaction {
                    net.finished();
                }
            }
        }
    }
}

async fn act(c: &Client, pair: Option<PeerRef>, directive: Command) -> Result<Option<HubEvent>, String> {
    let pair = pair.ok_or("Unknown conversation.")?;
    let number = |id: &str| id.parse::<i32>().map_err(|_| "This message hasn't been sent yet.".to_string());
    match directive {
        Command::ReactTo { id, emoji, .. } => {
            let r = if emoji.is_empty() { InputReactions::remove() } else { nu(&emoji).into() };
            c.send_reactions(pair, number(&id)?, r).await.map_err(readable)?;
            Ok(None)
        }
        Command::Delete { conv, id } => match c.delete_messages(pair, &[number(&id)?]).await.map_err(readable)? {
            0 => Err("Telegram deleted nothing: the message is already gone or too old.".into()),
            _ => Ok(Some(HubEvent::Deleted { conv: Some(conv), id })),
        },
        Command::Edit { conv, id, text } => {
            let n = number(&id)?;
            let text = text.trim().to_string();
            // The displayed text may start with a label (“[file] …”): it would end up in the real caption.
            let m = c.get_messages_by_id(pair, &[n]).await.map_err(readable)?.pop().flatten().ok_or("Message not found.")?;
            modifiable(&medias::attached(m.media().as_ref()), m.text(), &text)?;
            // Direct request: `edit_message` can't empty a caption.
            let r = c
                .invoke(&tl::functions::messages::EditMessage {
                    no_webpage: true, // as when sending
                    invert_media: false,
                    peer: pair.into(),
                    id: n,
                    message: Some(text.clone()),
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
                Err(x) if !x.is("MESSAGE_NOT_MODIFIED") => Err(readable(x)),
                _ => Ok(Some(HubEvent::Edited { conv, id, text })),
            }
        }
        _ => Err("Unknown action.".into()),
    }
}

fn modifiable(j: &Attached, before: &str, after: &str) -> Result<(), String> {
    match j {
        Attached::Media(_) => Ok(()),
        Attached::Nothing if before.is_empty() => Err("This message can't be edited.".into()),
        Attached::Nothing if after.is_empty() => Err("A message can't be empty.".into()),
        Attached::Nothing => Ok(()),
        Attached::Label(_) => Err("This kind of message can only be edited in the Telegram app.".into()),
    }
}

// ---- Reactions ---------------------------------------------------------------------------------------------------

/// Telegram names its reactions without a variation selector (“❤”) and refuses the complete form (“❤️”).
fn nu(emoji: &str) -> String {
    emoji.replace('\u{fe0f}', "")
}

/// The reverse, for display: without a selector, these signs come out in black and white and aren't those of the emoji
/// picker.
fn full(emoji: &str) -> String {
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

/// Emoji, count, and whether mine is among them: the shape of `HubEvent::Reactions`.
type Totals = Vec<(String, u32, bool)>;

/// Totals of a message. `None`: “min” version, the same for everyone, which doesn't say whether I reacted.
pub fn totals(r: Option<&tl::enums::MessageReactions>) -> Option<Totals> {
    let Some(tl::enums::MessageReactions::Reactions(r)) = r else { return Some(vec![]) };
    if r.min {
        return None;
    }
    let l = r.results.iter().filter_map(|x| {
        let tl::enums::ReactionCount::Count(x) = x;
        // Custom emojis and paid stars have no text equivalent.
        let tl::enums::Reaction::Emoji(k) = &x.reaction else { return None };
        let n = u32::try_from(x.count).ok().filter(|n| *n > 0)?;
        (!k.emoticon.is_empty() && k.emoticon.len() <= 40).then(|| (full(&k.emoticon), n, x.chosen_order.is_some()))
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

/// Edited in everyone's eyes: Telegram also dates invisible changes (reactions, buttons), but marks them.
pub fn touch_up(m: &tl::enums::Message) -> bool {
    matches!(m, tl::enums::Message::Message(m) if m.edit_date.is_some() && !m.edit_hide)
}

/// Reads again the totals announced in their “min” version, grouped by conversation.
pub async fn read_again(c: Client, e: Emitter, mut file: UnboundedReceiver<SeeReactions>) {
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
                match tokio::time::timeout(DELAY * 3, c.invoke(&q)).await {
                    Ok(Ok(u)) => read_back_ones(u).into_iter().for_each(|(id, list)| {
                        e.emit(HubEvent::Reactions { conv: conv.clone(), id: id.to_string(), list });
                    }),
                    Ok(Err(x)) => log::warn!("telegram: reactions: {}", readable(x)),
                    Err(_) => log::warn!("telegram: reactions: timed out"),
                }
            }
        }
    }
}

fn read_back_ones(u: tl::enums::Updates) -> Vec<(i32, Totals)> {
    let l = match u {
        tl::enums::Updates::Updates(u) => u.updates,
        tl::enums::Updates::Combined(u) => u.updates,
        tl::enums::Updates::UpdateShort(u) => vec![u.update],
        _ => vec![],
    };
    l.iter()
        .filter_map(|u| match u {
            tl::enums::Update::MessageReactions(x) => Some((x.msg_id, totals(Some(&x.reactions))?)),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lazarus_core::model::Network;
    use std::sync::Arc;

    fn emoji(s: &str) -> tl::enums::Reaction {
        tl::types::ReactionEmoji { emoticon: s.into() }.into()
    }

    fn account(reaction: tl::enums::Reaction, count: i32, chosen_order: Option<i32>) -> tl::enums::ReactionCount {
        tl::types::ReactionCount { chosen_order, reaction, count }.into()
    }

    fn batch(min: bool, results: Vec<tl::enums::ReactionCount>) -> tl::enums::MessageReactions {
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
    fn totals_of_the_reactions() {
        let personal = tl::types::ReactionCustomEmoji { document_id: 5 }.into();
        let l = vec![
            account(emoji("👍"), 3, None),
            account(emoji("❤"), 1, Some(0)),
            account(personal, 9, None),
            account(tl::enums::Reaction::Paid, 9, None),
            account(emoji("🔥"), -1, None),
            account(emoji(&"x".repeat(500)), 1, None),
        ];
        assert_eq!(totals(Some(&batch(false, l.clone()))), Some(vec![("👍".into(), 3, false), ("❤️".into(), 1, true)]));
        assert_eq!(totals(Some(&batch(true, l))), None);
        // No reactions left: the empty list erases the former ones.
        assert_eq!(totals(None), Some(vec![]));
    }

    #[test]
    fn shapes_of_emojis() {
        for s in ["❤️", "❤️‍🔥", "🤷‍♂️", "👍", "🕊️"] {
            assert!(!nu(s).contains('\u{fe0f}'));
            assert_eq!(full(&nu(s)), s);
            assert_eq!(full(s), s);
        }
    }

    #[test]
    fn totals_read_back() {
        let u = tl::types::UpdateMessageReactions {
            peer: tl::types::PeerUser { user_id: 5 }.into(),
            msg_id: 7,
            top_msg_id: None,
            saved_peer_id: None,
            reactions: batch(false, vec![account(emoji("👍"), 2, Some(0))]),
        };
        let u = tl::types::UpdateShort { update: u.into(), date: 0 }.into();
        assert_eq!(read_back_ones(u), [(7, vec![("👍".to_string(), 2, true)])]);
    }

    #[test]
    fn what_can_be_edited() {
        let label = Attached::Label("[file] lease.pdf".into());
        assert!(modifiable(&label, "légende", "autre").is_err());
        assert!(modifiable(&Attached::Nothing, "before", "after").is_ok());
        assert!(modifiable(&Attached::Nothing, "before", "").is_err());
        assert!(modifiable(&Attached::Nothing, "", "after").is_err());
        let media = lazarus_core::model::Media {
            kind: lazarus_core::model::MediaKind::Image,
            width: 1,
            height: 1,
            reference: String::new(),
            file: None,
        };
        assert!(modifiable(&Attached::Media(media), "légende", "").is_ok());
    }

    /// Unknown conversation: each order gets its answer, without asking Telegram anything.
    #[tokio::test]
    async fn announced_failures() {
        let c = medias::tests::offline();
        let (tx, rx) = std::sync::mpsc::channel();
        let e = Emitter::new(Network::Telegram, tx, Arc::new(|| {}));
        let (file, remainder) = tokio::sync::mpsc::unbounded_channel();
        let (conv, id) = (|| "5".to_string(), || "7".to_string());
        let orders = [
            Command::ReactTo { conv: conv(), id: id(), emoji: "👍".into() },
            Command::Delete { conv: conv(), id: id() },
            Command::Edit { conv: conv(), id: id(), text: "t".into() },
        ];
        for o in orders.clone() {
            file.send(Action::new(&e, o, None)).ok().unwrap();
        }
        drop(file);
        actions(c, e.clone(), remainder).await;
        let notice = || HubEvent::Notice("Unknown conversation.".into());
        let withdrawn_one = || HubEvent::Reaction { conv: conv(), id: id(), author: String::new(), emoji: String::new() };
        assert_eq!(rx.try_iter().map(|(_, x)| x).collect::<Vec<_>>(), [notice(), withdrawn_one(), notice(), notice()]);
        // Order lost with the connection: same thing, the reaction shown is withdrawn.
        drop(Action::new(&e, orders[0].clone(), None));
        assert_eq!(rx.try_recv().unwrap().1, withdrawn_one());
    }
}
