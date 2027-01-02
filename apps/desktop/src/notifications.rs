//! Desktop notifications through `notify-send`: photo, one per conversation, and a click opens it.
use lazarus_ui::notify::{self, Shown};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

/// Per conversation: number of the notification shown, and the `notify-send` waiting for a click.
static IN_PROGRESS: LazyLock<Mutex<HashMap<String, (String, Child)>>> = LazyLock::new(Mutex::default);

fn in_progress() -> MutexGuard<'static, HashMap<String, (String, Child)>> {
    IN_PROGRESS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The body of a notification is markup: nothing that comes from the network may be interpreted in it.
fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Called by a single thread, one notification after another.
pub fn show(n: Shown) {
    let former_one = in_progress().remove(&n.conv);
    let mut c = Command::new("notify-send");
    c.arg("--app-name=Lazarus").args(["--action=default=Open", "--print-id"]);
    if let Some(i) = &n.image {
        c.arg(format!("--hint=string:image-path:{}", i.display()));
    }
    if n.rings {
        c.arg("--urgency=critical");
    } else {
        c.arg("--hint=string:category:im.received");
    }
    if let Some((id, _)) = &former_one {
        c.arg(format!("--replace-id={id}"));
    }
    c.arg("--").arg(&n.title).arg(esc(&n.text)).stdin(Stdio::null()).stderr(Stdio::null()).stdout(Stdio::piped());
    let launched = c.spawn().ok().and_then(|mut e| {
        let mut exit = BufReader::new(e.stdout.take()?);
        let mut id = String::new();
        let _ = exit.read_line(&mut id);
        let id = id.trim().to_string();
        if id.parse::<u32>().is_ok() {
            return Some((id, e, exit));
        }
        let _ = (e.kill(), e.wait());
        None
    });
    // Replaced: the old process would wait for a click in vain, or open it twice.
    if let Some((_, mut e)) = former_one {
        let _ = (e.kill(), e.wait());
    }
    let Some((id, child, mut exit)) = launched else {
        // Version too old for actions: at least show it.
        let mut c = Command::new("notify-send");
        if let Some(i) = &n.image {
            c.arg("--icon").arg(i);
        }
        let _ = c.args(["--app-name=Lazarus", "--"]).arg(&n.title).arg(esc(&n.text)).stderr(Stdio::null()).status();
        return;
    };
    let pid = child.id();
    in_progress().insert(n.conv.clone(), (id, child));
    std::thread::spawn(move || {
        let mut choice = String::new();
        let _ = exit.read_to_string(&mut choice);
        let mut l = in_progress();
        if l.get(&n.conv).is_some_and(|x| x.1.id() == pid)
            && let Some((_, mut e)) = l.remove(&n.conv)
        {
            let _ = e.wait();
        }
        drop(l);
        if choice.trim() == "default" {
            notify::touch(&n.conv);
        }
    });
}
