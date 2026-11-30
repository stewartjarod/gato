#!/usr/bin/env bash
# Cut a release from Conventional Commits.
#
#   scripts/release.sh [--dry-run] [--as X.Y.Z]
#   scripts/release.sh --pin vX.Y.Z [--dry-run]     (after CI has published the tag's binary)
#
# 1. Reads the commits since the last v* tag.
# 2. Picks the bump:  breaking -> major (minor while 0.x) · feat -> minor · fix/perf/refactor -> patch.
#    The very first release (version 0.0.0, no tag) is 0.1.0. Only docs/test/ci/chore/style/build
#    since the last tag means nothing to release.
# 3. Writes the new version into manifest.json (the only copy) and a dated section into CHANGELOG.md.
#    Hand-written entries under [Unreleased] win; if it is empty, entries are generated from commits.
#    When deck/ exists (the gato-deck daemon), deck/Cargo.toml and its gato-deck entry in
#    deck/Cargo.lock get the same version.
# 4. Commits "chore(release): X.Y.Z" and tags vX.Y.Z. It never pushes.
#
# --pin vX.Y.Z is the second step of a release. CI builds the daemon binary on the tag and attaches
# gato-deck-x86_64 and its .sha256 to the GitHub release. A binary cannot be reproduced, so it can't
# be committed with its own pin: this downloads the published asset with `gh`, checks it against its
# .sha256, writes deck/gato-deck.pin (tag, the source hash of the tag's deck sources, and the sha256)
# and commits "chore(release): pin gato-deck X.Y.Z". It refuses a release that has no THIRD_PARTY_LICENSES
# asset (CI attaches it; otherwise run scripts/third-party-licenses.sh and `gh release upload <tag> deck/THIRD_PARTY_LICENSES`). setup.sh only uses a pin whose source hash matches
# the checkout. It never pushes.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

dry=0; forced=""; pin=""
while [ $# -gt 0 ]; do
  case $1 in
    --dry-run) dry=1 ;;
    --as) forced=${2:?--as needs a version}; shift ;;
    --pin) pin=${2:?--pin needs a tag, e.g. v0.1.0}; shift ;;
    *) echo "usage: scripts/release.sh [--dry-run] [--as X.Y.Z] | scripts/release.sh --pin vX.Y.Z [--dry-run]" >&2; exit 2 ;;
  esac
  shift
done

current=$(jq -r .version manifest.json)
last_tag=$(git describe --tags --abbrev=0 --match 'v*' 2>/dev/null || true)
range=${last_tag:+$last_tag..}HEAD

if [ "$dry" -eq 0 ]; then
  git diff --quiet && git diff --cached --quiet || { echo "release: the working tree has uncommitted changes" >&2; exit 1; }
  [ -z "$(git ls-files --others --exclude-standard)" ] || { echo "release: untracked files present" >&2; exit 1; }
fi

# ------------------------------------------------------------------ --pin
# The source hash is setup.sh's own (--source-hash), run on the tag's tree so both agree by construction.
pin_release() {
  local tag=$1 version=${1#v} tmp asset_sha source
  [[ $tag == v* ]] && git rev-parse -q --verify "refs/tags/$tag" >/dev/null || { echo "release: no tag $tag" >&2; exit 1; }
  command -v gh >/dev/null 2>&1 || { echo "release: --pin needs the gh CLI" >&2; exit 1; }
  git merge-base --is-ancestor "$tag" HEAD || { echo "release: $tag is not in the history of HEAD" >&2; exit 1; }
  if ! git diff --quiet "$tag" HEAD -- deck/src deck/Cargo.toml deck/Cargo.lock; then
    echo "release: deck sources changed after $tag, so its binary would not match HEAD. Release a new tag first." >&2
    exit 1
  fi
  # NOTICE promises THIRD_PARTY_LICENSES next to the binary, so a release without it is not pinned.
  gh release view "$tag" --json assets --jq '.assets[].name' 2>/dev/null | grep -qx THIRD_PARTY_LICENSES \
    || { echo "release: $tag has no THIRD_PARTY_LICENSES asset. Run scripts/third-party-licenses.sh, then: gh release upload $tag deck/THIRD_PARTY_LICENSES" >&2; exit 1; }
  tmp=$(mktemp -d) || exit 1
  trap 'rm -rf "$tmp"' EXIT
  gh release download "$tag" --pattern gato-deck-x86_64 --pattern gato-deck-x86_64.sha256 --dir "$tmp/assets" \
    || { echo "release: could not download the $tag assets (CI publishes them after the tag)" >&2; exit 1; }
  (cd "$tmp/assets" && sha256sum -c gato-deck-x86_64.sha256 >/dev/null) \
    || { echo "release: the $tag binary does not match its .sha256; not pinning" >&2; exit 1; }
  asset_sha=$(sha256sum "$tmp/assets/gato-deck-x86_64" | cut -d' ' -f1)
  mkdir -p "$tmp/src" && git archive "$tag" setup.sh deck/src deck/Cargo.toml deck/Cargo.lock | tar -x -C "$tmp/src" \
    || { echo "release: could not read $tag's tree" >&2; exit 1; }
  source=$(bash "$tmp/src/setup.sh" --source-hash) || { echo "release: could not hash $tag's deck sources" >&2; exit 1; }

  local text
  text=$(printf '%s\n' \
    "# gato-deck release pin, written by scripts/release.sh --pin. Do not edit by hand." \
    "# x86_64 is the release asset CI built for tag. setup.sh uses it only when source matches the deck sources." \
    "tag=$tag" "source=$source" "x86_64=$asset_sha")
  if [ "$dry" -eq 1 ]; then
    printf '%s\n' "$text"
    echo "release: dry run, deck/gato-deck.pin not written"
    exit 0
  fi
  if [ -f deck/gato-deck.pin ] && [ "$(cat deck/gato-deck.pin)" = "$text" ]; then
    echo "release: deck/gato-deck.pin already pins $tag"
    exit 0
  fi
  git diff --quiet && git diff --cached --quiet || { echo "release: the working tree has uncommitted changes" >&2; exit 1; }
  printf '%s\n' "$text" > deck/gato-deck.pin
  git add deck/gato-deck.pin
  git commit -q -m "chore(release): pin gato-deck $version"
  echo "release: pinned $tag (sha256 $asset_sha) in deck/gato-deck.pin and committed. Push with:  git push origin HEAD"
  exit 0
}
[ -n "$pin" ] && pin_release "$pin"

cc_re='^([a-z]+)(\(([^)]+)\))?(!)?: (.+)$'
semver_re='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?$'
level=none
added=""; changed=""; fixed=""
while IFS= read -r sha; do
  subject=$(git log -1 --format=%s "$sha")
  body=$(git log -1 --format=%b "$sha")
  [[ $subject == "chore(release):"* ]] && continue
  if [[ $subject =~ $cc_re ]]; then
    type=${BASH_REMATCH[1]}; scope=${BASH_REMATCH[3]}; bang=${BASH_REMATCH[4]}; text=${BASH_REMATCH[5]}
  else
    continue
  fi
  breaking=0
  [ -n "$bang" ] && breaking=1
  grep -qE '^BREAKING[ -]CHANGE:' <<<"$body" && breaking=1
  entry="- ${scope:+**$scope:** }$text"
  [ "$breaking" -eq 1 ] && entry="$entry (**breaking**)"
  case $type in
    feat) added+="$entry"$'\n'; rank=minor ;;
    fix) fixed+="$entry"$'\n'; rank=patch ;;
    perf|refactor|revert) changed+="$entry"$'\n'; rank=patch ;;
    *) rank=none ;;
  esac
  [ "$breaking" -eq 1 ] && rank=major
  case "$level:$rank" in
    major:*|*:none) ;;
    *:major) level=major ;;
    minor:*) ;;
    *:minor) level=minor ;;
    none:patch) level=patch ;;
  esac
done < <(git rev-list --reverse --no-merges "$range")

IFS=. read -r maj min pat <<<"${current%%[-+]*}"
if [ -n "$forced" ]; then
  next=$forced
elif [ "$current" = "0.0.0" ] && [ -z "$last_tag" ]; then
  next=0.1.0
elif [ "$level" = none ]; then
  echo "release: nothing to release since ${last_tag:-the start} (no feat/fix/perf/refactor commits)"
  exit 0
else
  # While 0.x a breaking change bumps the minor number; from 1.0.0 it bumps the major.
  [ "$level" = major ] && [ "$maj" -eq 0 ] && level=minor
  case $level in
    major) next="$((maj + 1)).0.0" ;;
    minor) next="$maj.$((min + 1)).0" ;;
    patch) next="$maj.$min.$((pat + 1))" ;;
  esac
fi
[[ $next =~ $semver_re ]] || { echo "release: '$next' is not SemVer" >&2; exit 1; }
if [ "$(printf '%s\n%s\n' "$current" "$next" | sort -V | tail -n1)" != "$next" ] || [ "$current" = "$next" ]; then
  [ "$current" = "0.0.0" ] || { echo "release: $next is not newer than $current" >&2; exit 1; }
fi
git rev-parse -q --verify "refs/tags/v$next" >/dev/null && { echo "release: tag v$next already exists" >&2; exit 1; }

repo_url=$(sed -nE 's|^\[Unreleased\]: (https://[^/]+/[^/]+/[^/]+).*|\1|p' CHANGELOG.md | head -n1)
[ -n "$repo_url" ] || { echo "release: CHANGELOG.md has no [Unreleased]: link line" >&2; exit 1; }

# [Unreleased] body (up to the next `## ` heading): hand-written wins.
unreleased=$(awk '/^## \[Unreleased\]/{f=1; next} /^## /{f=0} /^\[[^]]+\]: https:/{f=0} f' CHANGELOG.md | sed -e :a -e '/^\n*$/{$d;N;ba' -e '}')
if [ -n "$(printf '%s' "$unreleased" | tr -d '[:space:]')" ]; then
  notes=$unreleased
else
  notes=""
  [ -n "$added" ] && notes+=$'### Added\n'"$added"$'\n'
  [ -n "$changed" ] && notes+=$'### Changed\n'"$changed"$'\n'
  [ -n "$fixed" ] && notes+=$'### Fixed\n'"$fixed"$'\n'
  [ -n "$notes" ] || notes=$'### Changed\n- Initial release\n'
fi

today=$(date +%F)
why=$level; [ -n "$forced" ] && why=forced
printf 'release: %s -> %s (%s)\n\n## [%s] - %s\n\n%s\n' "$current" "$next" "$why" "$next" "$today" "$notes"
[ -f deck/Cargo.toml ] && echo "release: also deck/Cargo.toml and deck/Cargo.lock (gato-deck) -> $next"
[ "$dry" -eq 1 ] && exit 0

# Rebuild CHANGELOG.md: header, Unreleased (now empty), the new section, older sections (every `## `
# heading after Unreleased, such as "Before the public repository"), link refs.
sections=$(awk '/^## \[Unreleased\]/{f=1; next} f==1 && /^## /{f=2} /^\[[^]]+\]: https:/{f=0} f==2' CHANGELOG.md)
refs=$(grep -E '^\[[0-9][^]]*\]: https://' CHANGELOG.md || true)
header=$(awk '/^## \[Unreleased\]/{exit} {print}' CHANGELOG.md)
if [ -n "$last_tag" ]; then
  newref="[$next]: $repo_url/compare/$last_tag...v$next"
else
  newref="[$next]: $repo_url/releases/tag/v$next"
fi
{
  printf '%s\n\n' "$header"
  printf '## [Unreleased]\n\n## [%s] - %s\n\n%s\n' "$next" "$today" "$notes"
  if [ -n "$sections" ]; then printf '\n%s\n' "$sections"; fi
  printf '\n[Unreleased]: %s/compare/v%s...HEAD\n%s\n' "$repo_url" "$next" "$newref"
  if [ -n "$refs" ]; then printf '%s\n' "$refs"; fi
} | cat -s > CHANGELOG.md.new
mv CHANGELOG.md.new CHANGELOG.md

sed -i -E '0,/"version": *"[^"]*"/s//"version": "'"$next"'"/' manifest.json
[ "$(jq -r .version manifest.json)" = "$next" ] || { echo "release: failed to update manifest.json" >&2; exit 1; }

# The daemon crate shares the version: deck/Cargo.toml [package] and its gato-deck entry in Cargo.lock.
deck_files=()
if [ -f deck/Cargo.toml ]; then
  sed -i -E '0,/^version = "[^"]*"/s//version = "'"$next"'"/' deck/Cargo.toml
  [ "$(sed -nE 's/^version = "([^"]*)"/\1/p' deck/Cargo.toml | head -n1)" = "$next" ] \
    || { echo "release: failed to update deck/Cargo.toml" >&2; exit 1; }
  deck_files+=(deck/Cargo.toml)
  if [ -f deck/Cargo.lock ]; then
    awk -v v="$next" '/^name = "gato-deck"$/{f=1} f && /^version = /{sub(/"[^"]*"/, "\"" v "\""); f=0} {print}' \
      deck/Cargo.lock > deck/Cargo.lock.new && mv deck/Cargo.lock.new deck/Cargo.lock
    grep -A1 -x 'name = "gato-deck"' deck/Cargo.lock | grep -qx "version = \"$next\"" \
      || { echo "release: failed to update the gato-deck entry in deck/Cargo.lock" >&2; exit 1; }
    deck_files+=(deck/Cargo.lock)
  fi
fi

git add manifest.json CHANGELOG.md "${deck_files[@]}"
git commit -q -m "chore(release): $next"
git tag -a "v$next" -m "v$next"
echo "release: committed and tagged v$next. Push with:  git push origin HEAD v$next"
