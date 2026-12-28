#!/usr/bin/env bash
# Prints a version's section of CHANGELOG.md, which becomes the notes of its release.
# Keep every paragraph there on one line: GitHub shows line breaks in release notes.
#
#   scripts/notes.sh 0.2.0

set -euo pipefail
cd "$(dirname "$0")/.."

notes=$(awk -v v="${1:?which version?}" '/^## / { on = ($2 == v); next } on' CHANGELOG.md | sed '/./,$!d')
if [[ -z $notes ]]; then
  echo "CHANGELOG.md has no section for $1" >&2
  exit 1
fi
echo "$notes"
