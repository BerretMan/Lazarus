#!/usr/bin/env bash
# Gives the version X.Y.Z to the whole project (Cargo.toml and Cargo.lock). The release job uses it; by hand, it is
# only useful to move to a chosen number: scripts/version.sh 1.0.0, then commit and push to `main`.
set -euo pipefail
V=${1:?usage: scripts/version.sh X.Y.Z}
[[ $V =~ ^[0-9]+\.[0-9]{1,2}\.[0-9]{1,2}$ ]] || { echo "Version “$V” is invalid (expected X.Y.Z)"; exit 1; }
cd "$(dirname "$0")/.."
sed -i "0,/^version = \".*\"$/s//version = \"$V\"/" Cargo.toml
cargo update --workspace --quiet
