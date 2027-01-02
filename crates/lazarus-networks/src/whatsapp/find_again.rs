//! Asks the phone again for old messages of which only the label was kept (“[photo]”), to get their media back.
//! WhatsApp only sends its history once, when pairing: without this, those images would stay lost.
use super::medias::{CONNECTION_DELAY, Medias, lock_guard};
use lazarus_core::hub::PAGE;
use lazarus_core::model::Landmark;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use whatsapp_rust::Jid;
use whatsapp_rust::waproto::whatsapp::history_sync::HistorySyncType;

pub const ON_DEMAND: i32 = HistorySyncType::ON_DEMAND as i32;

/// Openings of a conversation that ask for the same messages again, per session: the phone may have been off.
const ATTEMPTS: usize = 3;
/// Between the two addresses of a person.
const GAP: Duration = Duration::from_secs(2);

/// Requests sent during this session, by (conversation, landmark).
pub type Prompts = Mutex<HashMap<(String, String), usize>>;

pub async fn ask_for(m: Arc<Medias>, d: Arc<Prompts>, conv: String, before: Vec<Landmark>) {
    let Ok(chat) = conv.parse::<Jid>() else { return };
    if m.brakes() || m.client.wait_for_session_ready(CONNECTION_DELAY).await.is_err() {
        return;
    }
    // The phone files a person under their “LID”, or under their number if it is old, with no way to know which: both
    // are tried.
    let mut l = vec![];
    if chat.is_pn()
        && let Ok(Some(x)) = m.client.get_lid_pn_entry(&chat).await
    {
        l.push(Jid::lid(&*x.lid));
    }
    l.push(chat);
    for r in before {
        let key = (conv.clone(), r.id.clone());
        {
            let mut d = lock_guard(&d);
            let n = d.entry(key.clone()).or_default();
            // Beyond that, it probably no longer has the message.
            if *n >= ATTEMPTS {
                continue;
            }
            *n += 1;
        }
        for (i, j) in l.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(GAP).await;
            }
            // The answer comes as a piece of history (`Event::HistorySync`).
            if m.client.fetch_message_history(j, &r.id, r.mine, r.date, PAGE as i32).await.is_err() {
                log::warn!("whatsapp: old media not requested again");
                // The attempt was left incomplete: it doesn't count.
                if let Some(n) = lock_guard(&d).get_mut(&key) {
                    *n = n.saturating_sub(1);
                }
                return;
            }
        }
    }
}
