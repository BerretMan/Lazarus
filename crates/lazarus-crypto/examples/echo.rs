//! Automatic correspondent for trials: accepts everyone and sends back what it receives, images included.
//! `cargo run -p lazarus-crypto --example echo -- <relay> <name> <folder> [ticket to add]`
use lazarus_core::base::{Base, ContactState};
use lazarus_core::connector::{Command, ConnectionState};
use lazarus_core::driver::Driver;
use lazarus_core::hub::Hub;
use lazarus_core::model::{ConvId, Media, Network};
use lazarus_crypto::service::Lazarus;
use std::sync::Arc;
use std::time::Duration;

const L: Network = Network::Lazarus;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [relay, name, folder, remainder @ ..] = a.as_slice() else { return Err("usage: echo <relay> <name> <folder> [ticket]".into()) };
    std::fs::create_dir_all(folder)?;
    let f = std::path::Path::new(folder).join("lazarus.db");
    let rt = tokio::runtime::Runtime::new()?;
    let mut hub = Hub::new(Base::open(&f)?, Arc::new(|| {}))?;
    hub.add(Box::new(Driver::new(Lazarus::with_relay(&f, None)?, hub.emitter(L), rt.handle())));
    hub.order(L, Command::Connect);
    let (mut before, mut ready) = (ConnectionState::Absent, false);
    // Images asked for, to send back once downloaded.
    let mut expected_ones: Vec<(ConvId, String)> = vec![];
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let r = hub.poll();
        let e = hub.state(L);
        if e != before {
            if let ConnectionState::Awaits(d) = &e {
                hub.order(L, Command::Reply(if d.title == "Your name" { name } else { relay }.clone()));
            }
            before = e;
        }
        if !ready && let (ConnectionState::Connected { .. }, Some(t)) = (&before, hub.ticket()) {
            println!("{t}");
            ready = true;
            if let Some(t) = remainder.first() {
                hub.order(L, Command::AddContact(t.clone(), None));
            }
        }
        for c in hub.conversations()? {
            if hub.base().contact(&c.key.id)?.is_some_and(|k| k.state == ContactState::Prompt) {
                hub.order(L, Command::AcceptContact { conv: c.key.id });
            }
        }
        for m in r.new_ones {
            hub.read(&m.conv)?;
            match m.media {
                Some(media) => {
                    hub.order(L, Command::LoadMedia { conv: m.conv.id.clone(), id: m.id.clone(), media });
                    expected_ones.push((m.conv, m.id));
                }
                None => hub.send(&m.conv, &format!("Received: {}", m.text))?,
            }
        }
        expected_ones.retain(|x| !r.medias_failed.contains(x));
        for (conv, id) in std::mem::take(&mut expected_ones) {
            let Some(m) = hub.base().message(&conv, &id)? else { continue };
            match m.media {
                Some(Media { file: Some(f), kind, width, height, .. }) => {
                    let file = Some(hub.medias().put_away(L, &hub.medias().read(&f)?)?);
                    let media = Media { kind, width, height, reference: String::new(), file };
                    hub.send_media(&conv, &format!("Received: {}", m.text), Some(media))?;
                }
                _ => expected_ones.push((conv, id)),
            }
        }
    }
}
