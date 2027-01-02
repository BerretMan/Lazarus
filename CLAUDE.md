# Lazarus

Brings messaging apps together (WhatsApp, Telegram, Instagram, SMS and RCS through Google Messages, others through extensions) and adds its own encrypted messaging, based on libsignal.
Rust 2024, egui/eframe, tokio; PC (Linux) and Android (`NativeActivity`). Code, comments, interface and documentation in English. AGPL-3.0-only.

## Map
- `crates/lazarus-core`: model, SQLite database (`base.rs`), `Hub`, `Command` / `HubEvent` contract (`connector.rs`), `driver` (reconnecting, typing, signing out).
- `crates/lazarus-networks`: `telegram.rs` (grammers; `telegram/token.rs`: sign-in by QR code or approved by another device), `whatsapp.rs` (whatsapp-rust), `instagram.rs` (website, `sessionid` cookie, fake site in the tests), `google.rs` (gmessages-proto, SMS and RCS; account cookies in `keyring.rs`, never in plain text in a file: desktop keyring, Keystore on Android), `browser.rs` (sign-in window, Instagram and Google; on Android `browser_android.rs` and `WebPage.java`), `web.rs` (link previews and public reels, without an account); `plug_in()` adds them to the hub.
- `crates/lazarus-crypto`: `vault.rs` (libsignal, one transaction per operation), `key_store.rs` (key storage), `relay.rs` (HTTP), `service.rs` (connector), `piece.rs` (attached files). The contact ticket is in `lazarus-core/src/ticket.rs`.
- `crates/lazarus-call`: voice calls. `lib.rs` (`Phone`, its own thread, independent of the window), `line.rs` (iroh, one key per call), `motor.rs` (Opus, echo cancelling), `voice.rs` (distortion), `sound.rs` (cpal), `dictation.rs` (recording a voice message). Invitations go through the vault (`lazarus-core/src/call.rs`).
- `crates/lazarus-voice`: voice message files, no hardware or network (writes Ogg Opus, also reads AAC, MP3, WAV; curve).
- `crates/lazarus-extension`: kit for extensions (`Extension` trait, `export!`, `network.rs`: events and actions of a network). `extensions/latex` (text) and `extensions/matrix` (network) come with the app; guide in `extensions/README.md`. Host: `lazarus-core/src/extensions.rs` and its folder (`sandbox.rs`: wasmi, `manifest.rs`: what an extension declares, `network.rs`: carries out its actions), page `lazarus-ui/src/ui/extensions.rs`. A feature that can be switched off is added to `Feature`.
- `crates/lazarus-sync`: direct connection between one person's devices (iroh) and pairing; what travels is decided by `lazarus-core/src/sync.rs` (journal by SQL triggers, tested with two hubs).
- `crates/lazarus-ui`: shared interface; `player.rs` plays videos and voice messages, `ui/voice_note.rs` their bubble and the recording bar, `ui/gifs.rs` searches GIFs (KLIPY, `lazarus-core/src/gifs.rs`), `ui/theme.rs` holds the themes, `ui/tint.rs` derives a theme from two colours. `ui/profile.rs`: a person's profile or the members of a group. `ui/pictograms.rs`: icons and navigation; `ui/markdown.rs`: rendering of the extensions guide (`extensions/README.md`, included in the app). `notify.rs` and `notify/face.rs`: notifications with a photo, shown by `apps/desktop/src/notifications.rs` and `Notif.java`. `ui/fonts.rs`: decorated letters and non-Latin scripts. `apps/desktop`, `apps/android`: entry points.
- `.github/workflows/ci.yml`: a push to `main` publishes a version that the apps install (`lazarus-core/src/upgrade.rs`, `lazarus-ui/src/upgrade.rs`).
- `vendor/gmessages-proto`: copy of the library with one addition, see its `LAZARUS.md`. Don't reformat it.
- `server/`: relay, Cloudflare Worker + D1.

## Commands
- `protoc` is required (libsignal): `sudo apt install protobuf-compiler`, or `PROTOC=/path/protoc`. Sound needs `libasound2-dev`.
- `rustup target add wasm32-unknown-unknown`: a test compiles the LaTeX extension as a module.
- `cargo test --workspace --exclude lazarus-android`; `cargo clippy --workspace --exclude lazarus-android --all-targets -- -D warnings`; `cargo fmt --all`.
- `cd server && npm test`; `npm run dev -- 8788` starts a local relay.
- `cargo run -- --demo`: interface with fake conversations. `--dump`: list without an interface.
- Two instances: `LAZARUS_DOSSIER=/tmp/a LAZARUS_RELAIS=http://127.0.0.1:8788 cargo run`.
- `apps/android/build-apk.sh debug` (`LAZARUS_ABIS=x86_64` for the emulator).

## Rules
- No hand-written cryptography: everything goes through libsignal, at the pinned git tag.
- The state of a session and its message are written in the same transaction, before sending and before the acknowledgement to the relay.
- A contact's address is the fingerprint of their identity key. Never accept a key that doesn't match.
- The `SEAL` colour and the padlock are reserved for conversations encrypted by Lazarus.
- Calls: the offer (public key and one-time secret) only travels in a libsignal message, never in a directory. The distortion applies before encoding. Constant rate.
- Extensions: no host function is given to a module, its fuel and memory are bounded, and what it changes shows before sending. A network extension only returns actions: the host carries them out, over HTTPS, and only towards the servers declared before installing. Its text and network parts are two instances. Changing the contract (`lz_*`, events, actions) requires raising `CONTRACT`.
- Sync: `forget_network` (signing out) never spreads, `withdraw` always does. A network is only exchanged if the same account is linked on both sides, or if one device goes through the other (`Hub::relayed`, table `relayes`): its sendings are then `gestes` that the other carries out. WhatsApp and Google sessions, and Lazarus keys, don't leave their device (`Hub::is_guest` for Lazarus).
- Never log text, numbers, tokens or tickets. `Command` doesn't show its content in `Debug`.
- `rusqlite` stays at 0.43: whatsapp-rust imposes `libsqlite3-sys` 0.40, and there can only be one.
- Telegram keys, `.env` and Android signing keys are never committed.
- Names already stored or exchanged stay in French, whatever the code calls them: SQL tables and columns, setting keys and values (`"oui"`/`"non"`), fields marked `#[serde(rename = …)]`, server paths and JSON, `LAZARUS_*` variables, `KLIPY_CLE`, `Fenetre` and `fr.lazarus.app`. Renaming one loses data or cuts off devices that aren't up to date.
