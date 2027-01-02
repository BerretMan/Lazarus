//! Two engines on the same machine, without the Internet.
use lazarus_core::sync::{DeviceTicket, Directive, LinkUp, News};
use lazarus_sync::Motor;
use std::time::Duration;
use tokio::sync::mpsc;

struct Station(Motor, mpsc::UnboundedReceiver<News>);

fn station(name: &str) -> Station {
    lazarus_core::net::crypto_init();
    let (tx, rx) = mpsc::unbounded_channel();
    let toward = move |n| drop(tx.send(n));
    Station(Motor::attempt(name, &tokio::runtime::Handle::current(), toward), rx)
}

impl Station {
    async fn await_it<T>(&mut self, f: impl Fn(&News) -> Option<T>) -> T {
        let rest_part = async {
            loop {
                if let Some(x) = f(&self.1.recv().await.expect("engine stopped")) {
                    return x;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(30), rest_part).await.expect("nothing received in time")
    }

    async fn propose(&mut self) -> (DeviceTicket, String) {
        self.0.put_in_order(Directive::Propose);
        self.await_it(|n| if let News::Ticket(t, c) = n { Some((t.clone(), c.clone())) } else { None }).await
    }

    async fn reply(&mut self, t: &DeviceTicket, code: &str) -> Result<String, String> {
        self.0.put_in_order(Directive::BindTo(t.clone(), code.into()));
        self.await_it(|n| match n {
            News::Lie(name) => Some(Ok(name.clone())),
            News::Failure(e) => Some(Err(e.clone())),
            _ => None,
        })
        .await
    }

    async fn opened(&mut self) -> String {
        self.await_it(|n| if let News::Opened(i) = n { Some(i.clone()) } else { None }).await
    }
}

fn fake(code: &str) -> String {
    format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000)
}

#[tokio::test(flavor = "multi_thread")]
async fn link_exchange_then_forget() {
    let (mut pc, mut tel) = (station("pc"), station("tel"));
    let (t, code) = tel.propose().await;
    assert_eq!((t.name.as_str(), code.len()), ("tel", 6));
    assert!(pc.reply(&t, &fake(&code)).await.unwrap_err().contains("right code"));
    assert_eq!(pc.reply(&t, &code).await, Ok("tel".into()));
    let (phone_id, id_pc) = (pc.opened().await, tel.opened().await);
    assert_ne!(phone_id, id_pc);

    // In both directions, with a big file.
    let big_one = vec![7u8; 5_000_000];
    pc.0.put_in_order(Directive::Send { pair: phone_id.clone(), text: "é".into(), blob: big_one.clone() });
    tel.0.put_in_order(Directive::Send { pair: id_pc.clone(), text: "back".into(), blob: vec![] });
    let got = |n: &News| if let News::Got { pair, text, blob } = n { Some((pair.clone(), text.clone(), blob.clone())) } else { None };
    assert_eq!(tel.await_it(got).await, (id_pc.clone(), "é".into(), big_one));
    assert_eq!(pc.await_it(got).await, (phone_id.clone(), "back".into(), vec![]));

    // The ticket is only used once.
    let mut intruder = station("intruder");
    assert!(intruder.reply(&t, &code).await.is_err());

    // Forgotten on one side: the connection drops and doesn't come back.
    tel.0.put_in_order(Directive::Forget(id_pc));
    pc.await_it(|n| matches!(n, News::Closed(_)).then_some(())).await;
    while tel.1.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_secs(3)).await;
    while let Ok(n) = tel.1.try_recv() {
        assert!(!matches!(n, News::Opened(_)));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn three_attempts_then_nothing() {
    let (mut pc, mut tel) = (station("pc"), station("tel"));
    let (t, code) = tel.propose().await;
    for _ in 0..3 {
        assert!(pc.reply(&t, &fake(&code)).await.is_err());
    }
    assert!(pc.reply(&t, &code).await.is_err());
    // A cancelled request is no longer worth anything.
    let (t, code) = tel.propose().await;
    tel.0.put_in_order(Directive::Cancel);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(pc.reply(&t, &code).await.is_err());
}
