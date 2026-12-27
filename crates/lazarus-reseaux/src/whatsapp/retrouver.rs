//! Redemande au téléphone de vieux messages dont on n'a gardé que l'étiquette (« [photo] »), pour récupérer leur média.
//! WhatsApp n'envoie son historique qu'une fois, à l'appairage : sans cela, ces images resteraient perdues.
use super::medias::{DELAI_CONNEXION, Medias, verrou};
use lazarus_core::hub::PAGE;
use lazarus_core::modele::Repere;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use whatsapp_rust::Jid;
use whatsapp_rust::waproto::whatsapp::history_sync::HistorySyncType;

pub const A_LA_DEMANDE: i32 = HistorySyncType::ON_DEMAND as i32;

/// Ouvertures d'une conversation qui redemandent les mêmes messages, par session : le téléphone a pu être éteint.
const ESSAIS: usize = 3;
/// Entre les deux adresses d'une personne.
const ECART: Duration = Duration::from_secs(2);

/// Demandes parties pendant cette session, par (conversation, repère).
pub type Demandes = Mutex<HashMap<(String, String), usize>>;

pub async fn demander(m: Arc<Medias>, d: Arc<Demandes>, conv: String, avant: Vec<Repere>) {
    let Ok(chat) = conv.parse::<Jid>() else { return };
    if m.freine() || m.client.wait_for_session_ready(DELAI_CONNEXION).await.is_err() {
        return;
    }
    // Le téléphone range une personne sous son « LID », ou sous son numéro s'il est ancien, sans qu'on sache lequel : les
    // deux sont essayés.
    let mut l = vec![];
    if chat.is_pn()
        && let Ok(Some(x)) = m.client.get_lid_pn_entry(&chat).await
    {
        l.push(Jid::lid(&*x.lid));
    }
    l.push(chat);
    for r in avant {
        let cle = (conv.clone(), r.id.clone());
        {
            let mut d = verrou(&d);
            let n = d.entry(cle.clone()).or_default();
            // Au-delà, il n'a sans doute plus le message.
            if *n >= ESSAIS {
                continue;
            }
            *n += 1;
        }
        for (i, j) in l.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(ECART).await;
            }
            // La réponse arrive comme un morceau d'historique (`Event::HistorySync`).
            if m.client.fetch_message_history(j, &r.id, r.moi, r.date, PAGE as i32).await.is_err() {
                log::warn!("whatsapp : anciens médias non redemandés");
                // L'essai est resté incomplet : il ne compte pas.
                if let Some(n) = verrou(&d).get_mut(&cle) {
                    *n = n.saturating_sub(1);
                }
                return;
            }
        }
    }
}
