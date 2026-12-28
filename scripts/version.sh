#!/usr/bin/env bash
# Sets SteamGrab's version, in Cargo.toml and Cargo.lock.
#
#   scripts/version.sh 0.2.0

set -euo pipefail
cd "$(dirname "$0")/.."

version=${1:-}
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
  echo "Not a version like 0.2.0 or 0.3.0-beta.1: $version" >&2
  exit 1
fi
sed -i "0,/^version = \".*\"/s//version = \"$version\"/" Cargo.toml
cargo update --quiet --workspace
