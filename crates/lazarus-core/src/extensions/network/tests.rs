//! Matrix against a fake server, through the real hub.
use super::*;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What the server has received: method and path, token, body.
type Seen = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbytes";

fn sync_answer(since: bool) -> serde_json::Value {
    let msg = |id: &str, who: &str, body: &str| {
        serde_json::json!({"type": "m.room.message", "event_id": id, "sender": who, "origin_server_ts": 1_700_000_000_000i64 + if id == "$3" { 9_000 } else { 0 },
            "content": {"msgtype": "m.text", "body": body}})
    };
    if since {
        let edit = serde_json::json!({"type": "m.room.message", "event_id": "$e", "sender": "@bob:x.org", "content": {"msgtype": "m.text", "body": "* hi!",
            "m.new_content": {"body": "hi!"}, "m.relates_to": {"rel_type": "m.replace", "event_id": "$1"}}});
        let react = serde_json::json!({"type": "m.reaction", "event_id": "$r", "sender": "@bob:x.org",
            "content": {"m.relates_to": {"rel_type": "m.annotation", "event_id": "$1", "key": "🔥"}}});
        let l = [msg("$3", "@bob:x.org", "new one"), edit, react];
        return serde_json::json!({"next_batch": "s2", "rooms": {"join": {"!a:x.org": {"timeline": {"events": l}}}}});
    }
    let picture = serde_json::json!({"type": "m.room.message", "event_id": "$2", "sender": "@bob:x.org", "origin_server_ts": 1_700_000_001_000i64,
        "content": {"msgtype": "m.image", "body": "a.png", "url": "mxc://x.org/abc", "info": {"w": 4, "h": 3}}});
    let bob = serde_json::json!({"type": "m.room.member", "state_key": "@bob:x.org", "content": {"displayname": "Bob"}});
    serde_json::json!({"next_batch": "s1", "rooms": {"join": {
        "!a:x.org": {"summary": {"m.heroes": ["@bob:x.org"], "m.joined_member_count": 2}, "state": {"events": [bob]},
            "timeline": {"events": [msg("$1", "@bob:x.org", "hi"), picture]}},
        "!secret:x.org": {"state": {"events": [{"type": "m.room.encryption", "content": {}}, {"type": "m.room.name", "content": {"name": "Secret"}}]},
            "timeline": {"events": [{"type": "m.room.encrypted", "event_id": "$c", "sender": "@bob:x.org", "origin_server_ts": 1, "content": {}}]}},
    }}})
}

async fn server() -> (String, Seen) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (at, seen) = (l.local_addr().unwrap().to_string(), Seen::default());
    let s = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = l.accept().await {
            let s = s.clone();
            tokio::spawn(async move {
                let mut o = vec![];
                let (head, length) = loop {
                    let mut b = [0; 4096];
                    let n = c.read(&mut b).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    o.extend_from_slice(&b[..n]);
                    if let Some(i) = o.windows(4).position(|w| w == b"\r\n\r\n") {
                        let h = String::from_utf8_lossy(&o[..i]).to_string();
                        let field = |k: &str| {
                            h.lines().find_map(|l| l.split_once(": ").filter(|x| x.0.eq_ignore_ascii_case(k)).map(|x| x.1.to_string()))
                        };
                        let n: usize = field("content-length").map_or(0, |n| n.parse().unwrap());
                        if o.len() >= i + 4 + n {
                            break ((h.clone(), field("authorization").unwrap_or_default()), i + 4);
                        }
                    }
                };
                let line = head.0.lines().next().unwrap().trim_end_matches(" HTTP/1.1").to_string();
                let body = o[length..].to_vec();
                s.lock().unwrap().push((line.clone(), head.1.clone(), body.clone()));
                let signed = head.1 == "Bearer TOKEN";
                let has = |t: &str| line.contains(t);
                let (status, answer) = if has("/login") {
                    if String::from_utf8_lossy(&body).contains("\"good\"") {
                        (200, serde_json::json!({"access_token": "TOKEN", "user_id": "@me:x.org"}).to_string().into_bytes())
                    } else {
                        (403, b"{}".to_vec())
                    }
                } else if !signed {
                    (401, b"{}".to_vec())
                } else if has("since=s2") {
                    // Nothing more happens.
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    return;
                } else if has("/sync") {
                    (200, sync_answer(has("since=s1")).to_string().into_bytes())
                } else if has("/media/download/x.org/abc") {
                    (200, PNG.to_vec())
                } else if has("/upload") {
                    (200, br#"{"content_uri": "mxc://x.org/up"}"#.to_vec())
                } else if has("/send/") {
                    (200, br#"{"event_id": "$sent"}"#.to_vec())
                } else {
                    (200, br#"{"chunk": []}"#.to_vec())
                };
                let h = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", answer.len());
                let _ = c.write_all(&[h.as_bytes(), &answer].concat()).await;
            });
        }
    });
    (at, seen)
}

/// Reads the hub until `f` gives something.
async fn until<T>(h: &mut Hub, notices: &mut Vec<String>, what: &str, mut f: impl FnMut(&Hub) -> Option<T>) -> T {
    for _ in 0..1500 {
        notices.extend(h.poll().notice.into_iter().map(|a| a.1));
        if let Some(t) = f(h) {
            return t;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what}: nothing came");
}

fn asked(h: &Hub, r: Network, title: &str) -> Option<String> {
    match h.state(r) {
        ConnectionState::Awaits(d) if d.title == title => Some(d.help),
        _ => None,
    }
}

async fn whole_life(starter: Starter, info: NetworkInfo, k: &str) {
    let dir = std::env::temp_dir().join(model::id_local().replace(':', "-"));
    let (at, seen) = server().await;
    let mut h = Hub::new(Base::in_memory().unwrap(), Arc::new(|| {})).unwrap();
    let r = model::add_network(k, &info.name, info.color, info.can_edit, info.can_delete);
    let f = file(&dir, k);
    let new = || Module { starter: starter.clone(), info: info.clone(), file: f.clone(), insecure: true };
    h.add(Box::new(Driver::new(new(), h.emitter(r), &tokio::runtime::Handle::current())));
    let (mut n, answer) = (vec![], |h: &Hub, t: &str| h.order(r, Command::Reply(t.into())));
    h.order(r, Command::Connect);
    until(&mut h, &mut n, "server", |h| asked(h, r, "Server")).await;
    answer(&h, &format!("https://{at}/"));
    until(&mut h, &mut n, "user", |h| asked(h, r, "Username")).await;
    answer(&h, "me");
    until(&mut h, &mut n, "password", |h| asked(h, r, "Password")).await;
    answer(&h, "bad");
    let help = until(&mut h, &mut n, "again", |h| asked(h, r, "Username")).await;
    assert!(help.contains("Wrong"));
    answer(&h, "me");
    until(&mut h, &mut n, "password", |h| asked(h, r, "Password")).await;
    answer(&h, "good");
    // Everything arrives: names, edit, reaction, encrypted room.
    let (a, secret) = (ConvId::new(r, "!a:x.org"), ConvId::new(r, "!secret:x.org"));
    let l = until(&mut h, &mut n, "messages", |h| h.base().messages(&a, 50).ok().filter(|l| l.len() == 3)).await;
    assert_eq!(h.state(r), ConnectionState::Connected { account: "@me:x.org".into() });
    assert_eq!((l[0].text.as_str(), l[0].author.as_str(), l[2].text.as_str()), ("hi!", "Bob", "new one"));
    let convs = h.conversations().unwrap();
    let c = convs.iter().find(|c| c.key == a).unwrap();
    assert_eq!((c.title.as_str(), c.is_group, c.unread), ("Bob", false, 1), "only what is new counts as unread");
    assert!(convs.iter().any(|c| c.key == secret && c.title == "Secret"));
    // The token travels in the headers, and isn't written with the message.
    let m = l[1].media.clone().unwrap();
    assert!(!m.reference.contains("TOKEN"));
    h.order(r, Command::LoadMedia { conv: a.id.clone(), id: l[1].id.clone(), media: m });
    let bytes = until(&mut h, &mut n, "picture", |h| h.base().message(&a, "$2").ok()??.media?.file).await;
    assert_eq!(h.medias().read(&bytes).unwrap(), PNG);
    // Sending: text, picture, and nothing in clear to an encrypted room.
    h.send(&a, "hello").unwrap();
    until(&mut h, &mut n, "sent", |h| h.base().message(&a, "$sent").ok()?.filter(|m| m.state == State::Sent)).await;
    let file = h.medias().put_away(r, PNG).unwrap();
    let m = Media { kind: MediaKind::Image, width: 4, height: 3, reference: String::new(), file: Some(file) };
    h.send_media(&a, "look", Some(m)).unwrap();
    until(&mut h, &mut n, "upload", |_| {
        seen.lock().unwrap().iter().any(|s| String::from_utf8_lossy(&s.2).contains("mxc://x.org/up")).then_some(())
    })
    .await;
    assert!(seen.lock().unwrap().iter().any(|s| s.0.contains("/upload") && s.2 == PNG));
    h.send(&secret, "in clear").unwrap();
    until(&mut h, &mut n, "refusal", |h| h.base().messages(&secret, 9).ok()?.into_iter().find(|m| m.state == State::Failure)).await;
    assert!(seen.lock().unwrap().iter().all(|s| !String::from_utf8_lossy(&s.2).contains("in clear")));
    assert!(n.iter().any(|t| t.contains("encrypted")), "{n:?}");
    // Switched off then on again: the account is still there, and starts from where it was.
    h.remove(r);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(f.exists() && h.poll().notice.is_empty());
    let before = seen.lock().unwrap().len();
    h.add(Box::new(Driver::new(new(), h.emitter(r), &tokio::runtime::Handle::current())));
    until(&mut h, &mut n, "return", |_| seen.lock().unwrap()[before..].iter().any(|s| s.0.contains("since=s2")).then_some(())).await;
    // Signing out closes the session there, and erases it here.
    h.disconnect(r).unwrap();
    until(&mut h, &mut n, "sign out", |h| (h.state(r) == ConnectionState::Absent && !f.exists()).then_some(())).await;
    assert!(seen.lock().unwrap().iter().any(|s| s.0.contains("/logout")));
    model::remove_network(k);
    assert!(Network::from_key(k).is_none());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn matrix_bundled() {
    let info = manifest::Manifest::of(&<extension_matrix::Matrix as lazarus_extension::Extension>::INFO).unwrap().network.unwrap();
    whole_life(Arc::new(|| Ok(Box::new(super::super::Native(extension_matrix::Matrix::default())))), info, "ext-test-native").await;
}

#[tokio::test]
async fn matrix_as_a_module() {
    let m = super::super::tests::compiled("extension-matrix");
    let info = super::super::Sandbox::open(&m).unwrap().0.network.unwrap();
    whole_life(Arc::new(move || Ok(Box::new(super::super::Sandbox::open(&m)?.1))), info, "ext-test-module").await;
}

#[test]
fn only_declared_servers() {
    let hosts = ["api.x.org".to_string(), "*.y.org".into()];
    let ok = |u: &str| Url::parse(u).is_ok_and(|u| allowed(&u, &hosts, "z.org:8448"));
    for u in ["https://api.x.org/a", "https://a.y.org/", "https://a.b.y.org/", "https://z.org:8448/_m"] {
        assert!(ok(u), "{u}");
    }
    for u in [
        "http://api.x.org/a",
        "https://x.org/",
        "https://y.org/",
        "https://evily.org/",
        "https://api.x.org.evil.com/",
        "https://api.x.org@evil.com/",
        "https://u:p@api.x.org/",
        "https://api.x.org:8080/",
        "https://z.org/",
        "https://127.0.0.1/",
        "file:///etc/passwd",
    ] {
        assert!(!ok(u), "{u}");
    }
}
