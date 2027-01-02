# Lazarus

> **A 100% vibe-coded project.** All the code was written by an AI (Claude, by Anthropic), guided and tested in use by a human. No security expert has reviewed it. Read the [limits](#limits) before trusting it with anything important.

## The idea

Your conversations are scattered across several apps. Lazarus brings them together in one, on Linux and Android:

- **Everything in one place**: WhatsApp, Telegram, Instagram, and SMS and RCS (through Google Messages, with the phone on and connected). The accounts of one person can be grouped.
- **Messaging of its own**: between Lazarus users, messages and voice calls are end-to-end encrypted.
- **No middleman**: the app connects to each network itself, and your messages stay on your devices. No Lazarus server sees your WhatsApp, Telegram, Instagram or SMS conversations.
- **On all your devices**: the phone and the PC sync directly.
- **To your taste**: 18 themes, features you can switch off, and [extensions](#extensions) that add networks, themes and more.

## Installing

From the [latest release](https://github.com/BerretMan/Lazarus/releases/latest):

- **Android**: open `lazarus.apk` on the phone and accept the installation.
- **Linux**: download `lazarus-linux-x86_64.tar.gz`, then `tar xzf lazarus-linux-x86_64.tar.gz && ./lazarus-linux-x86_64/install.sh`.

Lazarus then looks for new versions by itself. On Linux it installs them for the next start; on Android it offers them, and the system asks for your agreement. This can be turned off in “Settings”.

## Encrypted messaging

Lazarus uses [libsignal](https://github.com/signalapp/libsignal), Signal's library: PQXDH, Double Ratchet and SPQR (resistance to quantum computers).
A name is enough to create an account. You add someone with their **phone number**, if WhatsApp is linked on both sides: Lazarus sends them an invitation through WhatsApp, and they only have to accept it in their Lazarus.
The invitation carries a **ticket**, which contains the fingerprint of the key. Without WhatsApp, you can exchange tickets yourselves (QR code or text). The relay never sees a number.

Messages go through a small **relay** (`server/`), which keeps them until they are received, 30 days at most.

| The relay sees | The relay doesn't see |
|---|---|
| the recipient's account | the text |
| the time and a rounded size | the sender's name and key |
| the IP address of whoever connects | the list of contacts |

Whoever runs the relay can still match IP addresses and times to guess who talks to whom.

## Calls

The handset, at the top of a Lazarus conversation, calls that contact. The invitation travels in a message encrypted by libsignal; the voice then goes straight from one device to the other, encrypted (QUIC and TLS 1.3, by [iroh](https://github.com/n0-computer/iroh)) with a key made for that call and thrown away afterwards. When both networks prevent a direct connection, a public iroh relay carries the voice without being able to listen to it. The rate is constant: the size of the packets doesn't give away what is being said.

“Distort my voice” (during the call, before answering or in “Settings”) replaces the voice with an artificial one before it leaves the device. Its pitch and melody are never sent. Words, accent, pace and background noise can still give someone away: this isn't anonymity.

## Extensions

On the “Extensions” page, each feature (GIFs, voice messages, calls, link previews) can be switched off, and extensions can be added. They can:

- **add a network**: [Matrix](extensions/matrix) comes with Lazarus, to be switched on (encrypted rooms are listed, but can't be read);
- **add themes**;
- **change the text** of messages: [LaTeX](extensions/latex), also included, sends “you are in `$\mathbb{R}$`” as “you are in ℝ”.

An extension is a small Rust program compiled to WebAssembly. The same file works on PC and Android:

```rust
impl Extension for Shout {
    const INFO: Info = Info {
        name: "Shout",
        description: "A message starting with \"!\" is sent in capitals.",
        version: "1.0",
        author: "Me",
        text: true,
        ..Info::EMPTY
    };

    fn on_send(&mut self, text: &str) -> Option<String> {
        text.strip_prefix('!').map(str::to_uppercase)
    }
}
```

To install one, drop its `.wasm` file on the window, pick it, or paste its link. Lazarus shows what it will be able to do before installing it.

**[Guide: writing and installing an extension](extensions/README.md)**, which can also be read in the app.

An extension has no access to your files or your other accounts. One that changes text reads your messages, including encrypted ones, but has no access to the Internet, and its result shows before sending. One that adds a network only reaches the servers it declares, and sees what you write and receive on that network, password included: only install it if you trust its author.

## Syncing your devices

In “Settings”, under “Devices”. The quickest way: link WhatsApp to the same number on both devices, then tap “Find my other devices”: the other one shows the request, and you type the six-digit code there. The request goes through your WhatsApp chat with yourself and is then erased from it. Without WhatsApp, it is copied by hand.

The devices then talk to each other **directly**, over an encrypted connection ([iroh](https://github.com/n0-computer/iroh)), when Lazarus is open on both sides. On the same network, no data goes through the Internet; elsewhere, a public iroh relay may carry the encrypted data, without being able to read it. It sees the IP addresses.

| | On the other device |
|---|---|
| Conversations, messages, deletions | synced |
| Grouped accounts, drafts | synced |
| Instagram | links by itself: the session is copied |
| Telegram | links by itself: the device already linked approves the other (the two-step verification password is still asked for) |
| WhatsApp, SMS | usable at once, through the device where they are linked, when Lazarus is open on it; “Link this device too” gives them a session of their own |
| Lazarus | the device that has the account keeps the keys; the other reads and writes through it |

## Limits

- **The way Lazarus uses libsignal hasn't been audited.** The protocol is Signal's, not the assurance that comes with it.
- Local files (messages, keys, sessions) aren't encrypted: they are only restricted to your session (0600 permissions, or the Android sandbox).
- WhatsApp and Instagram don't allow unofficial clients and can suspend an account. Start with a secondary account.
- SMS and RCS go through Google Messages. Linking is done through the Google account, in a separate browser window (on Android, a page inside the app, which presents itself as Chrome because Google sometimes refuses embedded pages), then with an emoji to tap in Google Messages. The cookies of that account, which open far more than SMS, go into the system's keyring (GNOME, KWallet) and never into a file; on Android, they are encrypted by a key that the Keystore never lets out. For some accounts Google requires an anti-bot check: after signing in, the window opens again, or stays open, for a few seconds so that Google's own code can do it. Google can change these rules at any time, and linking may stop working. On PC, without a compatible browser or a keyring, Lazarus offers a QR code, which Google seems to have abandoned.
- Lazarus adds no encryption to WhatsApp, Telegram, Instagram, SMS or the networks added by extensions.
- The keys of a Lazarus account live on a single device. Losing it means losing the account. A synced device only sends and receives its Lazarus messages when the one that has the keys is open. Two accounts already created on two devices stay separate.
- Removing a device stops the sync but doesn't erase what it already has. If it is lost, also close its sessions on each network.
- Instagram goes through the undocumented interface of its website: checked about every 45 s, and it may stop working without warning. You sign in on Instagram's website, in a separate Chrome or Chromium window (on Android, a page inside the app), or by pasting the `sessionid` cookie.
- The accounts of one person are grouped by hand, from the “Profile” opened at the top of a conversation. Each network keeps its own thread, in tabs.
- MP4 videos (H.264, AAC sound) play in the app: a click downloads then plays them, 25 MB at most. So do public reels, even from a link received on another network, without going through your account.
- The first link of a message gets a preview. It loads by itself for well-known sites; for the others, you have to click “Show the preview”, as visiting a site reveals your IP address to it.
- Tapping the name at the top of a conversation opens the person's profile (photo, networks, handle or number), or the list of members of a group.
- Pictures, GIFs, received stickers, profile photos and reactions work everywhere. On Android, the keyboard's GIFs and stickers are attached to the message. To WhatsApp, a GIF is sent converted to MP4, the only form it animates. Several photos or videos received at once on Instagram show one below the other. On Instagram, the text attached to a picture is sent as a second message, and editing or deleting a message isn't possible yet.
- Voice messages can be played and recorded everywhere, fifteen minutes at most. On Telegram, attached music stays a mere mention. To Instagram, they are sent the way its website does it, which may change. Over SMS, depending on the carrier and the other phone, a voice message may not get through; old AMR recordings can be saved but not played here.
- No encrypted groups yet, and no reception on Android when the app is closed: a call only rings there if it is still running.
- A call shows your IP address to your contact. It takes place on the device that holds the Lazarus account, not on one linked afterwards.

## Building

You need Rust 1.96 or later and `protoc` (`sudo apt install protobuf-compiler`), as well as the ALSA headers for sound (`sudo apt install libasound2-dev`).

```sh
rustup target add wasm32-unknown-unknown  # for the extension tests
cargo run -- --demo        # try the interface without an account
cargo run --release
apps/android/build-apk.sh  # debug APK (SDK, NDK and cargo-ndk required)
```

Telegram requires free credentials, to create on <https://my.telegram.org>: variables `TELEGRAM_API_ID` and `TELEGRAM_API_HASH`, read at start or at compile time (see `.env.example`).

GIFs come from KLIPY (Google closed access to Tenor on 30 June 2026), with a free key to create on <https://partner.klipy.com>: everyone can type their own in the “GIF” button, or it is provided to all by the `KLIPY_CLE` variable. KLIPY receives the searched words and the IP address, nothing of the conversations.

## Publishing

Each push to `main` publishes a version if the tests pass (`.github/workflows/ci.yml`): the number goes up by itself. “[skip ci]” in the commit message prevents it. Secrets of the `release` environment: `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASS`, `TELEGRAM_API_ID`, `TELEGRAM_API_HASH`, and `KLIPY_CLE` (optional).

## Relay

```sh
cd server
npm test
npm run dev -- 8788        # local relay
```

Deployment on Cloudflare is described in `server/wrangler.toml`. The address you get goes into `PUBLIC_RELAY` (`crates/lazarus-crypto/src/relay.rs`): signing up then only asks for a name. `LAZARUS_RELAIS` goes first; without either, the app asks for the address.

## Names in French

The project was first written in French. Names already stored on disk or exchanged between devices keep their original spelling (SQL tables, setting keys, relay API, `LAZARUS_*` variables), so that existing installations keep working.

## Licence

AGPL-3.0-only, like libsignal.
