# Modified copy of gmessages-proto 0.1.1

Source: <https://crates.io/crates/gmessages-proto/0.1.1>, © Louis Rubet, AGPL-3.0-only.

Only addition: `AccountPairingOptions::attestation`, sent in field 39 of `SignInGaia` (`src/pairing.rs`,
`src/wire/pairing.rs`, `src/lib.rs`, marked with “Lazarus:”). Without it, Google has refused to register a device for
some accounts since December 2026 (HTTP 403, code 7). To be removed as soon as the library offers it:
<https://github.com/louisrubet/gmessages-tui/pull/1>.
