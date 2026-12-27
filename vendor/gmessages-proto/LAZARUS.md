# Copie modifiée de gmessages-proto 0.1.1

Source : <https://crates.io/crates/gmessages-proto/0.1.1>, © Louis Rubet, AGPL-3.0-only.

Seul ajout : `AccountPairingOptions::attestation`, envoyé dans le champ 39 de `SignInGaia` (`src/pairing.rs`,
`src/wire/pairing.rs`, `src/lib.rs`, repérés par « Lazarus: »). Sans lui, Google refuse d'inscrire un appareil pour
certains comptes depuis décembre 2026 (HTTP 403, code 7). À supprimer dès que la bibliothèque le propose :
<https://github.com/louisrubet/gmessages-tui/pull/1>.
