//! Common life cycle: waiting, connection, resuming after a cutoff, signing out.
use crate::call::News;
use crate::connector::{Command, Commander, ConnectionState, Connector, Emitter, HubEvent, Prompt};
use crate::model::{Network, State};
use crate::supervision::{contain, delay};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OwnedMutexGuard, mpsc};
use tokio::time::Instant;

pub type Orders = OwnedMutexGuard<mpsc::UnboundedReceiver<Command>>;

/// Intended end of a session. A network cutoff is an `Err`: the driver tries again.
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    /// Asked for by the user: erase everything.
    Disconnected,
    /// No point in trying again without the user; `erase` if the stored session is no longer worth anything.
    Halt { reason_text: String, erased: bool },
}

pub trait Session: Send + Sync + 'static {
    /// A session is stored: reconnect at start.
    fn stored_one(&self) -> bool;
    fn erase(&self);
    /// Order received without a connection. `None`: the session kept it or answered it. Given back, it is refused as
    /// usual.
    fn offline(&self, c: Command, _: &Emitter) -> Option<Command> {
        Some(c)
    }
    fn live(self: Arc<Self>, orders: Orders, e: Emitter) -> impl Future<Output = Result<End, String>> + Send;
}

pub struct Driver {
    network: Network,
    tx: mpsc::UnboundedSender<Command>,
}

impl Driver {
    pub fn new<S: Session>(s: S, e: Emitter, rt: &tokio::runtime::Handle) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let network = e.network;
        rt.spawn(drive(Arc::new(s), Arc::new(Mutex::new(rx)), e));
        Self { network, tx }
    }
}

impl Connector for Driver {
    fn network(&self) -> Network {
        self.network
    }

    fn order(&self, c: Command) {
        let _ = self.tx.send(c);
    }

    fn commander(&self) -> Option<Commander> {
        let tx = self.tx.clone();
        Some(Box::new(move |c| drop(tx.send(c))))
    }
}

pub fn failure(e: &Emitter, conv: String, local: String) {
    e.emit(HubEvent::Receipt { conv, local, remote: None, state: State::Failure });
}

pub enum Answer {
    Text(String),
    Browser,
}

/// Asks a question and waits for the answer. `None`: the user gives up (or the app is closing).
pub async fn ask_for(orders: &mut Orders, e: &Emitter, title: &str, help: &str, secret: bool) -> Option<String> {
    let d = Prompt { title: title.into(), help: help.into(), secret, browser: false, trouble: String::new() };
    loop {
        if let Answer::Text(t) = ask_question(orders, e, d.clone()).await? {
            return Some(t);
        }
    }
}

/// Like `ask_for`, with the choice of the browser as well if the question offers it.
pub async fn ask_question(orders: &mut Orders, e: &Emitter, d: Prompt) -> Option<Answer> {
    e.state(ConnectionState::Awaits(d));
    loop {
        let r = match orders.recv().await? {
            Command::Reply(r) => Answer::Text(r),
            Command::ByBrowser => Answer::Browser,
            Command::Disconnect => return None,
            Command::Send { conv, local, .. } => {
                failure(e, conv, local);
                continue;
            }
            _ => continue,
        };
        e.state(ConnectionState::InProgress);
        return Some(r);
    }
}

async fn drive<S: Session>(s: Arc<S>, rx: Arc<Mutex<mpsc::UnboundedReceiver<Command>>>, e: Emitter) {
    let mut active = s.stored_one();
    let mut attempts = 0;
    // When the next attempt is due; `None` = right away.
    let mut wait: Option<Instant> = None;
    loop {
        if !active || wait.is_some() {
            let mut r = rx.lock().await;
            let end = wait;
            let c = tokio::select! {
                c = r.recv() => match c { Some(c) => c, None => return },
                _ = tokio::time::sleep_until(end.unwrap_or_else(Instant::now)), if end.is_some() => { wait = None; continue }
            };
            let Some(c) = s.offline(c, &e) else { continue };
            match c {
                Command::Connect => (active, wait) = (true, None),
                Command::Send { conv, local, .. } => failure(&e, conv, local),
                Command::Disconnect => {
                    s.erase();
                    e.state(ConnectionState::Absent);
                    (active, wait) = (false, None);
                }
                Command::LoadMedia { conv, id, .. } | Command::LoadFilm { conv, id, .. } => e.emit(HubEvent::MediaFailed { conv, id }),
                Command::ReactTo { conv, id, .. } => {
                    e.emit(HubEvent::Reaction { conv, id, author: String::new(), emoji: String::new() });
                    e.emit(HubEvent::Notice("Offline. Try again once the connection is back.".into()));
                }
                Command::SignalCall { signal, .. } if signal.offer.is_some() => {
                    e.emit(HubEvent::Call(News::NotGone { id: signal.id }));
                    e.emit(HubEvent::Notice("Offline. Try again once the connection is back.".into()));
                }
                // A click without effect or explanation would be worse than a refusal.
                Command::AddContact(..)
                | Command::AcceptContact { .. }
                | Command::BlockContact { .. }
                | Command::Delete { .. }
                | Command::Edit { .. } => {
                    e.emit(HubEvent::Notice("Offline. Try again once the connection is back.".into()));
                }
                _ => {}
            }
            continue;
        }
        e.state(ConnectionState::InProgress);
        let beginning = Instant::now();
        let orders = rx.clone().lock_owned().await;
        let end = contain(s.clone().live(orders, e.clone())).await;
        // The connector has been removed: nobody is listening any more, and its session must stay.
        if rx.lock().await.is_closed() {
            return;
        }
        match end {
            Ok(End::Disconnected) => {
                s.erase();
                e.state(ConnectionState::Absent);
                active = false;
            }
            Ok(End::Halt { reason_text, erased }) => {
                if erased {
                    s.erase();
                }
                e.state(ConnectionState::Error(reason_text));
                active = false;
            }
            Err(t) => {
                log::warn!("{} : {t}", e.network.key());
                if beginning.elapsed() > Duration::from_secs(60) {
                    attempts = 0;
                }
                wait = Some(Instant::now() + delay(attempts));
                attempts += 1;
                e.state(ConnectionState::Offline(t));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc as std_mpsc;

    /// 1st attempt: panic; 2nd: cutoff; then: asks for a code, and obeys.
    struct Fake {
        attempts: AtomicU32,
        erased_ones: AtomicU32,
    }

    impl Session for Arc<Fake> {
        fn stored_one(&self) -> bool {
            false
        }
        fn erase(&self) {
            self.erased_ones.fetch_add(1, Ordering::SeqCst);
        }
        fn offline(&self, c: Command, e: &Emitter) -> Option<Command> {
            let Command::MyPhoto(_) = c else { return Some(c) };
            e.emit(HubEvent::Refresh);
            None
        }
        async fn live(self: Arc<Self>, mut orders: Orders, e: Emitter) -> Result<End, String> {
            match self.attempts.fetch_add(1, Ordering::SeqCst) {
                0 => panic!("on purpose"),
                1 => return Err("cutoff".into()),
                _ => {}
            }
            let Some(r) = ask_for(&mut orders, &e, "Code", "", false).await else { return Ok(End::Disconnected) };
            e.state(ConnectionState::Connected { account: r });
            while let Some(c) = orders.recv().await {
                if c == Command::Disconnect {
                    break;
                }
            }
            Ok(End::Disconnected)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn panic_cutoff_input_sign_out() {
        let (tx, rx) = std_mpsc::channel();
        let f = Arc::new(Fake { attempts: 0.into(), erased_ones: 0.into() });
        let p = Driver::new(f.clone(), Emitter::new(Network::Telegram, tx, Arc::new(|| {})), &tokio::runtime::Handle::current());
        let states = async |n: usize| {
            let mut l = vec![];
            while l.len() < n {
                tokio::time::sleep(Duration::from_millis(50)).await;
                l.extend(rx.try_iter().map(|(_, e)| e));
            }
            l
        };
        // Offline, a sending fails at once instead of getting lost.
        p.order(Command::Send { conv: "a".into(), text: "t".into(), local: "l".into(), media: None });
        assert!(matches!(&states(1).await[0], HubEvent::Receipt { state: State::Failure, .. }));
        // The session can keep an order; the others are refused as before.
        p.order(Command::MyPhoto(None));
        assert_eq!(states(1).await[0], HubEvent::Refresh);
        p.order(Command::Delete { conv: "a".into(), id: "1".into() });
        assert!(matches!(&states(1).await[0], HubEvent::Notice(_)));
        p.order(Command::Connect);
        let l = states(6).await;
        assert_eq!(l.iter().filter(|e| matches!(e, HubEvent::State(ConnectionState::Offline(_)))).count(), 2);
        assert!(matches!(l.last(), Some(HubEvent::State(ConnectionState::Awaits(_)))));
        p.order(Command::Reply("123".into()));
        assert_eq!(states(2).await[1], HubEvent::State(ConnectionState::Connected { account: "123".into() }));
        p.order(Command::Disconnect);
        assert_eq!(states(1).await[0], HubEvent::State(ConnectionState::Absent));
        assert_eq!(f.erased_ones.load(Ordering::SeqCst), 1);
    }
}
