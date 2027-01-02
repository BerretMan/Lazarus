//! Connection without a number: a token, shown as a QR code or passed on to another of my devices, which a session
//! already open approves. Telegram then opens a session in its own right here.
use super::{SessionFile, password, readable};
use grammers_client::client::PasswordToken;
use grammers_client::{Client, tl};
use grammers_mtsender::InvocationError;
use grammers_session::Session as SessionTg;
use grammers_session::types::{PeerInfo, UpdateState, UpdatesState};
use grammers_session::updates::UpdatesLike;
use lazarus_core::connector::{Command, ConnectionState, Emitter, HubEvent};
use lazarus_core::driver::{End, Orders, failure};
use std::sync::Arc;
use std::time::Duration;
use tl::enums::auth::{Authorization, LoginToken};
use tokio::sync::mpsc;
use tokio::time::Instant;

/// The other device answers in an instant, or not at all.
const PATIENCE: Duration = Duration::from_secs(45);

pub enum Issue {
    Done,
    /// Two-step verification.
    Password,
    /// The user prefers their number.
    OtherWay,
    GivesUp,
    /// Telegram refuses the application keys.
    Keys,
}

enum Stage {
    Show { token: Vec<u8>, duration: Duration },
    Finished(Issue),
}

pub struct Wait<'a> {
    pub client: &'a Client,
    pub session: &'a Arc<SessionFile>,
    pub news_list: &'a mut mpsc::Receiver<UpdatesLike>,
    /// Identifier and secret of the application.
    pub keys: (i32, &'a str),
}

pub fn link(token: &[u8]) -> String {
    use base64::Engine;
    format!("tg://login?token={}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token))
}

/// This is how Telegram signals that the token has just been approved.
fn approved(u: &UpdatesLike) -> bool {
    use tl::enums::{Update, Updates};
    let token = |u: &Update| matches!(u, Update::LoginToken);
    match u {
        UpdatesLike::Updates(Updates::UpdateShort(x)) => token(&x.update),
        UpdatesLike::Updates(Updates::Updates(x)) => x.updates.iter().any(token),
        UpdatesLike::Updates(Updates::Combined(x)) => x.updates.iter().any(token),
        _ => false,
    }
}

impl Wait<'_> {
    /// A token to show; or, if it has just been approved, the open session.
    async fn ask_for(&self) -> Result<Stage, String> {
        let q = tl::functions::auth::ExportLoginToken { api_id: self.keys.0, api_hash: self.keys.1.into(), except_ids: vec![] };
        let mut r = self.client.invoke(&q).await;
        // The account lives in another data centre: two redirects at most.
        for _ in 0..2 {
            let Ok(LoginToken::MigrateTo(m)) = &r else { break };
            self.session.set_home_dc_id(m.dc_id).await.map_err(|x| x.to_string())?;
            r = self.client.invoke(&tl::functions::auth::ImportLoginToken { token: m.token.clone() }).await;
        }
        match r {
            Ok(LoginToken::Token(t)) => {
                let here = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                // A wrong clock must neither keep it once stale, nor ask for it again endlessly.
                let duration = Duration::from_secs((i64::from(t.expires) - here).clamp(5, 30) as u64);
                Ok(Stage::Show { token: t.token, duration })
            }
            Ok(LoginToken::Success(s)) => match s.authorization {
                Authorization::Authorization(a) => {
                    self.hold_back(a.user).await?;
                    Ok(Stage::Finished(Issue::Done))
                }
                Authorization::SignUpRequired(_) => Err("No Telegram account here.".into()),
            },
            Ok(LoginToken::MigrateTo(_)) => Err("Telegram sends us from one data centre to another.".into()),
            Err(InvocationError::Rpc(x)) if x.name == "SESSION_PASSWORD_NEEDED" => Ok(Stage::Finished(Issue::Password)),
            Err(x) if x.is("API_ID_*") => Ok(Stage::Finished(Issue::Keys)),
            Err(x) => Err(readable(x)),
        }
    }

    /// As after an ordinary connection: who I am, and from where to follow what's new.
    async fn hold_back(&self, u: tl::enums::User) -> Result<(), String> {
        let tl::enums::User::User(u) = u else { return Err("Unexpected answer from Telegram.".into()) };
        let auth = u.access_hash.map(grammers_session::types::PeerAuth::from_hash);
        let mine = PeerInfo::User { id: u.id, auth, bot: Some(u.bot), is_self: Some(true) };
        self.session.cache_peer(mine).await.map_err(|x| x.to_string())?;
        if let Ok(tl::enums::updates::State::State(s)) = self.client.invoke(&tl::functions::updates::GetState {}).await {
            let s = UpdatesState { pts: s.pts, qts: s.qts, date: s.date, seq: s.seq, channels: vec![] };
            self.session.set_update_state(UpdateState::All(s)).await.map_err(|x| x.to_string())?;
        }
        Ok(())
    }

    pub async fn password(&self) -> Result<PasswordToken, String> {
        let p = self.client.invoke(&tl::functions::account::GetPassword {}).await.map_err(readable)?;
        Ok(PasswordToken::new(p.into()))
    }

    /// Shows tokens through `show`, one after another, until the approval. `end`: don't insist beyond it.
    async fn await_it(&mut self, o: &mut Orders, e: &Emitter, end: Option<Instant>, show: impl Fn(Vec<u8>)) -> Result<Issue, String> {
        loop {
            let (token, duration) = match self.ask_for().await? {
                Stage::Finished(i) => return Ok(i),
                Stage::Show { token, duration } => (token, duration),
            };
            show(token);
            let stale_one = tokio::time::sleep(duration);
            tokio::pin!(stale_one);
            loop {
                tokio::select! {
                    () = &mut stale_one => break,
                    () = tokio::time::sleep_until(end.unwrap_or_else(Instant::now)), if end.is_some() => return Ok(Issue::GivesUp),
                    u = self.news_list.recv() => match u {
                        Some(u) if approved(&u) => break,
                        Some(_) => {}
                        None => return Err("Telegram can't be reached.".into()),
                    },
                    c = o.recv() => match c {
                        None | Some(Command::Disconnect) => return Ok(Issue::GivesUp),
                        Some(Command::OtherWay) => return Ok(Issue::OtherWay),
                        Some(Command::Send { conv, local, .. }) => failure(e, conv, local),
                        Some(_) => {}
                    }
                }
            }
        }
    }

    pub async fn by_qr(&mut self, o: &mut Orders, e: &Emitter) -> Result<Issue, String> {
        let r = self.await_it(o, e, None, |j| {
            e.state(ConnectionState::Qr {
                content: link(&j),
                help: "Open Telegram on your phone\nSettings, then Devices\nTap “Link Desktop Device” and scan this code".into(),
                other: "Use my number".into(),
            })
        });
        let r = r.await;
        if !matches!(r, Ok(Issue::GivesUp)) {
            e.state(ConnectionState::InProgress);
        }
        r
    }

    /// `Some(end)`: the connection stops there, quietly; the network will go through the other device.
    pub async fn by_device(&mut self, o: &mut Orders, e: &Emitter) -> Result<Option<End>, String> {
        let end = Instant::now() + PATIENCE;
        match self.await_it(o, e, Some(end), |j| e.emit(HubEvent::Token(j))).await {
            Ok(Issue::Done) => Ok(None),
            Ok(Issue::Password) => {
                e.emit(HubEvent::Notice("enter your password in “Accounts” to finish connecting.".into()));
                password(self.client, self.password().await?, o, e).await
            }
            Ok(_) => Ok(Some(End::Disconnected)),
            Err(t) => {
                log::warn!("telegram: connection through another device: {t}");
                Ok(Some(End::Disconnected))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_of_the_qr() {
        // “url” Base64, without padding: this is the form the official app reads.
        assert_eq!(link(&[0xfb, 0xff, 0x01, 0x02]), "tg://login?token=-_8BAg");
    }

    #[test]
    fn approval_recognised() {
        use tl::enums::{Update, Updates};
        let short = |update| UpdatesLike::Updates(Updates::UpdateShort(tl::types::UpdateShort { update, date: 0 }));
        assert!(approved(&short(Update::LoginToken)));
        assert!(!approved(&short(Update::Config)));
        assert!(!approved(&UpdatesLike::Updates(Updates::TooLong)));
    }

    /// On the real servers, without an account: Telegram gives a token and we stop there.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs the Internet and the Telegram keys"]
    async fn token_from_the_real_servers() {
        let (id, hash) = super::super::keys().expect("Telegram keys");
        let f = std::env::temp_dir().join(format!("lazarus-tg-{}.json", std::process::id()));
        let session = Arc::new(SessionFile::open(&f).unwrap());
        let grammers_mtsender::SenderPool { runner, mut updates, handle } = grammers_mtsender::SenderPool::new(session.clone(), id);
        let client = Client::new(handle.clone());
        let t = tokio::spawn(runner.run());
        let a = Wait { client: &client, session: &session, news_list: &mut updates, keys: (id, &hash) };
        assert!(matches!(a.ask_for().await, Ok(Stage::Show { token, .. }) if token.len() > 8));
        handle.quit();
        let _ = t.await;
        let _ = std::fs::remove_file(f);
    }
}
