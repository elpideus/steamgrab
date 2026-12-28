#!/usr/bin/env bash
# Makes a release: sets the version, commits it, tags it and pushes both. GitHub then builds the
# programs and publishes them (.github/workflows/release.yml).
#
#   scripts/release.sh 0.2.0            a release
#   scripts/release.sh 0.3.0-beta.1     a pre-release
#
# First describe what changed in CHANGELOG.md, under "## 0.2.0 - 2027-01-31", and commit it.

set -euo pipefail
cd "$(dirname "$0")/.."

fail() {
  echo "$*" >&2
  exit 1
}

version=${1:-}
version=${version#v}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || fail "Usage: scripts/release.sh <version>, such as 0.2.0"
tag=v$version

# Everything that could go wrong, before anything changes.
[[ -z $(git status --porcelain) ]] || fail "There are uncommitted changes. Commit or stash them first."
[[ $(git branch --show-current) == main ]] || fail "Releases are made from main."
git fetch --quiet origin
[[ $(git rev-list --count HEAD..origin/main) == 0 ]] || fail "main is behind origin/main. Pull first."
[[ -z $(git ls-remote --tags origin "refs/tags/$tag") ]] || fail "$tag is already released."
scripts/notes.sh "$version" > /dev/null

scripts/version.sh "$version"
if [[ -n $(git status --porcelain) ]]; then
  git commit --quiet --all --message "Release $tag"
fi
git tag --annotate "$tag" --message "SteamGrab $version"
git push --atomic origin main "$tag"
echo "GitHub now builds $tag: https://github.com/elpideus/steamgrab/actions"
