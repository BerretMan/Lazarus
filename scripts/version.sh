#!/usr/bin/env bash
# Donne la version X.Y.Z à tout le projet (Cargo.toml et Cargo.lock). La publication s'en sert ; à la main, ce n'est
# utile que pour passer à un numéro choisi : scripts/version.sh 1.0.0, puis commit et envoi sur `main`.
set -euo pipefail
V=${1:?usage : scripts/version.sh X.Y.Z}
[[ $V =~ ^[0-9]+\.[0-9]{1,2}\.[0-9]{1,2}$ ]] || { echo "Version « $V » invalide (attendu X.Y.Z)"; exit 1; }
cd "$(dirname "$0")/.."
sed -i "0,/^version = \".*\"$/s//version = \"$V\"/" Cargo.toml
cargo update --workspace --quiet
