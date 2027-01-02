# Lazarus extensions

An extension adds something to Lazarus:

- **a network**: another messaging app, whose conversations join the others;
- **themes**, in the settings;
- **a change to the text** of messages: layout, notation, abbreviations, decoration.

It is a single `.wasm` file, the same on PC and Android.

> An extension is locked in a box: no files, no access to your other accounts. Lazarus acts for it, and only within what it
> declared before being installed.

## Installing an extension

1. Open **Extensions** in Lazarus.
2. Drop the `.wasm` file on the window, pick it with **Choose a file…**, or paste its link and tap **Download**. The link of a
   file on GitHub works as it is.
3. Read what it will be able to do, then tap **Install**.

It works at once. The switch turns it off without removing it. Installing an extension with the same name replaces the old
one: that is how you update it.

Two extensions come with Lazarus, switched off: **LaTeX** and **Matrix**.

## What an extension can do

| To | Declare | Write |
|---|---|---|
| Change what you send | `text: true` | `on_send` |
| Change what you read | `text: true` | `on_display` |
| Add a network | `network: Some(…)` | `on_event` |
| Add themes | `themes: &[…]` | nothing |

One extension can do several of these.

## Writing yours

You need [Rust](https://rustup.rs). Prepare the project:

```sh
rustup target add wasm32-unknown-unknown
cargo new --lib my-extension
cd my-extension
```

In `Cargo.toml`:

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
lazarus-extension = { git = "https://github.com/BerretMan/Lazarus" }
```

In `src/lib.rs`:

```rust
use lazarus_extension::{Extension, Info, export};

#[derive(Default)]
struct Shout;

impl Extension for Shout {
    const INFO: Info = Info {
        name: "Shout",
        description: "A message starting with \"!\" is sent in capitals.",
        version: "1.0",
        author: "Me",
        text: true,
        ..Info::EMPTY
    };

    // "!watch out" is sent as "WATCH OUT".
    fn on_send(&mut self, text: &str) -> Option<String> {
        text.strip_prefix('!').map(str::to_uppercase)
    }
}

export!(Shout);
```

Build:

```sh
cargo build --release --target wasm32-unknown-unknown
```

Then drop `target/wasm32-unknown-unknown/release/my_extension.wasm` on the Lazarus window.

## Changing text

`on_send` runs while you type: the result shows above the input, before it leaves. `on_display` changes what you read; the
stored message stays as it was received. Returning `None` leaves the text unchanged.

```rust
fn on_display(&mut self, text: &str) -> Option<String> {
    let t = text.replace("brb", "be right back");
    (t != text).then_some(t)
}
```

- The result must depend on the text alone: both functions are called often, and Lazarus remembers the results.
- `on_display` can receive a text that already went through `on_send`: it must not change it twice.
- An empty result is ignored.
- Several active extensions follow one another: each receives the text returned by the previous one.

## Adding themes

Two colours are enough. Lazarus derives the light and dark versions from them, and keeps the text readable.

```rust
use lazarus_extension::{Extension, Info, Theme, export};

#[derive(Default)]
struct Sunset;

impl Extension for Sunset {
    const INFO: Info = Info {
        name: "Sunset",
        description: "Two warm themes.",
        version: "1.0",
        author: "Me",
        themes: &[
            Theme { name: "Sunset", surface: 0x6B3A2E, accent: 0xE8743B },
            Theme { name: "Dusk", surface: 0x3D2F4F, accent: 0xD97BA6 },
        ],
        ..Info::EMPTY
    };
}

export!(Sunset);
```

`surface` tints the backgrounds, `accent` colours the buttons and the messages you send. The themes appear in **Settings**.

## Adding a network

A network extension never touches the Internet. It receives **events** and answers with **actions**, which Lazarus carries
out: send a request, show a message, wait, ask for a password.

This one shows the notifications of a topic on [ntfy.sh](https://ntfy.sh):

```rust
use lazarus_extension::json::{Value, from_str};
use lazarus_extension::{Action, Event, Extension, Info, Network, Request, export};

#[derive(Default)]
struct Ntfy {
    topic: String,
    since: String,
}

impl Extension for Ntfy {
    const INFO: Info = Info {
        name: "ntfy",
        description: "Receives the notifications of an ntfy.sh topic.",
        version: "1.0",
        author: "Me",
        network: Some(Network {
            name: "ntfy",
            color: 0x317F6F,
            hosts: &["ntfy.sh"],
            asks_server: false,
            can_edit: false,
            can_delete: false,
        }),
        ..Info::EMPTY
    };

    fn on_event(&mut self, event: Event) -> Vec<Action> {
        match event {
            // A new account has nothing stored yet.
            Event::Start { store, .. } if store.is_empty() => vec![Action::Ask {
                title: "Topic".into(),
                help: "The name of your topic on ntfy.sh.".into(),
                secret: false,
            }],
            Event::Start { store, .. } => self.open(store),
            Event::Answer(topic) => {
                let mut actions = vec![Action::Store(topic.clone())];
                actions.extend(self.open(topic));
                actions
            }
            Event::Timer => vec![self.poll()],
            Event::Http { status: 200, body, .. } => {
                let mut actions: Vec<Action> = body.lines().filter_map(|l| self.message(&from_str(l).ok()?)).collect();
                actions.push(Action::Timer { ms: 10_000 });
                actions
            }
            Event::Http { .. } | Event::HttpFailed { .. } => vec![Action::Retry { reason: "ntfy.sh doesn't answer.".into() }],
            Event::Send { local, .. } => vec![Action::NotSent { local }],
            _ => vec![],
        }
    }
}

impl Ntfy {
    fn open(&mut self, topic: String) -> Vec<Action> {
        self.topic = topic.clone();
        self.since = "12h".into();
        vec![
            Action::Connected { account: topic.clone() },
            Action::Chat { id: topic.clone(), title: topic, group: false, unread: None },
            self.poll(),
        ]
    }

    fn poll(&self) -> Action {
        Request::get("poll", format!("https://ntfy.sh/{}/json?poll=1&since={}", self.topic, self.since)).into()
    }

    fn message(&mut self, m: &Value) -> Option<Action> {
        let id = m["id"].as_str()?.to_string();
        // The first answer is history: nothing to notify.
        let new = self.since != "12h";
        self.since = id.clone();
        Some(Action::Message {
            chat: self.topic.clone(),
            id,
            author: String::new(),
            mine: false,
            text: m["message"].as_str()?.into(),
            date: m["time"].as_i64()? * 1000,
            media: None,
            new,
        })
    }
}

export!(Ntfy);
```

Once installed, the network shows up in **Accounts**, where the person connects it.

### Events

| Event | When | Answer with |
|---|---|---|
| `Start` | at start, and after each loss of connection | `Ask`, or the first request |
| `Answer` | the person answered `Ask` | a login request |
| `Http`, `HttpFailed` | a request is over | what it says |
| `Timer` | the delay of `Timer` has passed | the next request |
| `Send` | the person sends a message | a request, then `Sent` or `NotSent` |
| `Open`, `Read` | a conversation is opened, or read | its older messages, a read receipt |
| `React`, `Edit`, `Delete` | the person changes a message | a request |
| `Stop` | the person signs out | a sign-out request |

### Good to know

- `Store` keeps a text for the next start: token, position. `Start` gives it back. Lazarus erases it when the account is
  disconnected.
- After a failure that will pass, answer `Retry`: Lazarus starts again later, waiting longer each time. If only the person can
  solve it, such as a wrong password, answer `Fail`.
- Give `Chat` before the first message of a conversation. Repeating a known message makes no duplicate.
- `new: true` notifies and counts as unread. Keep it for what has just arrived, not for history.
- A received file is a `Media`: Lazarus downloads it when it is needed. To send one, put `Body::Attachment` in a request.
- If people choose their server, as in Matrix or Mastodon, set `asks_server: true`: `Start` gives the address.
- Requests only go to the servers in `hosts`, always over HTTPS. `*.example.org` covers the subdomains.

[`matrix/`](matrix) is a complete example: login, rooms, pictures, reactions, edits and deletions, with its tests.

## Testing

An extension is ordinary Rust and can be tested without Lazarus:

```rust
#[test]
fn shout() {
    assert_eq!(Shout.on_send("!hi"), Some("HI".into()));
    assert_eq!(Shout.on_send("hi"), None);
}
```

```sh
cargo test
```

## Limits

| Limit | Value |
|---|---|
| Size of the module | 4 MB |
| Memory | 64 MB |
| Text received or returned | 64 KB |
| Requests | 300 per minute, two minutes each |
| Answer from a server | 4 MB |
| File | 25 MB |
| Computing | counted; an extension that is too slow is stopped |

The part that reads your messages and the one that runs the network are two separate instances: they share nothing.

## Troubleshooting

| Message | Cause |
|---|---|
| “asks for an access that Lazarus gives to none” | a library uses the system: `wasm-bindgen`, WASI, the clock or random numbers |
| “was made for another version of Lazarus” | build again with the current `lazarus-extension` kit |
| “isn't a Lazarus extension” | `export!` is missing, or the module wasn't built for `wasm32-unknown-unknown` |
| “asks for a server that isn't valid” | `hosts` takes names such as `api.example.org`: no `https://`, no IP address |
| “isn't working properly” | it panicked, or took too much memory or time |

## Sharing

Publish the `.wasm` file with your code, for example in a GitHub release: its link is enough to install it.

## Complete examples

- [`latex/`](latex) changes text: “you are in `$\mathbb{R}$`” is sent as “you are in ℝ”. A formula with no text equivalent
  (matrices, `\hat{ab}`) stays in LaTeX.
- [`matrix/`](matrix) adds a network.
