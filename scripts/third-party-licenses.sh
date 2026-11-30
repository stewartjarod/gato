#!/usr/bin/env bash
# Builds THIRD_PARTY_LICENSES for the gato-deck release binary, offline.
#
#   scripts/third-party-licenses.sh [OUTPUT]      (default: deck/THIRD_PARTY_LICENSES; "-" writes to stdout)
#
# The release binary statically links every crate of the Linux build in deck/Cargo.lock. MIT, Apache-2.0 and
# MPL-2.0 want their notices to travel with it, so CI attaches this file to the release next to the binary.
# It reads `cargo metadata --offline` and the license files that sit in each package's directory in the local
# cargo registry (a build or `cargo fetch` puts them there). It makes no network call.
#
# A crate with no license file fails the run, unless it is listed in NO_FILE_OK below. For those, the license
# files of another version of the same crate in the dependency set are used (same project, same terms), or, when
# there is none, the standard MIT text with a note that the crate published no copyright line. A crate whose
# expression offers neither fails.
set -euo pipefail
cd "$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"

# zune-core and zune-jpeg 0.4.x (an image-crate dependency) ship no license file in their crates.io package.
NO_FILE_OK=" zune-core zune-jpeg "
CARGO=${CARGO:-$(command -v cargo || echo "$HOME/.cargo/bin/cargo")}
out=${1:-deck/THIRD_PARTY_LICENSES}

command -v jq >/dev/null 2>&1 || { echo "third-party-licenses: jq is required" >&2; exit 1; }
meta=$("$CARGO" metadata --offline --format-version 1 --filter-platform x86_64-unknown-linux-gnu \
  --manifest-path deck/Cargo.toml) \
  || { echo "third-party-licenses: cargo metadata failed offline; run 'cargo fetch --locked' in deck/ first" >&2; exit 1; }

tmp=$(mktemp "${TMPDIR:-/tmp}/third-party-licenses.XXXXXX")
trap 'rm -f "$tmp"' EXIT

license_files() { # dir -> names of license files, one per line
  (cd "$1" && find . -maxdepth 1 -type f \( -iname 'LICENSE*' -o -iname 'LICENCE*' -o -iname 'COPYING*' -o -iname 'UNLICENSE*' -o -iname 'NOTICE*' \) | sed 's|^\./||' | LC_ALL=C sort)
}
print_files() { # dir
  local f
  while IFS= read -r f; do
    [ -n "$f" ] || continue
    echo; echo "[$f]"; cat "$1/$f"; echo
  done < <(license_files "$1")
}

mapfile -t rows < <(printf '%s' "$meta" | jq -r '
    . as $m
    | ($m.resolve.nodes | map(.id)) as $in
    | $m.packages | map(select(.id as $i | $in | index($i)) | select(.source != null))
    | sort_by(.name, .version) | .[]
    | [.name, .version, (.license // ""), (.manifest_path | sub("/Cargo.toml$"; "")), (.repository // "")] | @tsv')

missing=0
{
  echo "THIRD PARTY LICENSES"
  echo "===================="
  echo
  echo "The gato-deck binary statically links Rust crates. This file covers the crates of the locked dependency set"
  echo "(deck/Cargo.lock) for Linux, which may include build-only crates. Each is listed with its version, its"
  echo "license expression and the license text(s) shipped in its package. gato-deck itself is MIT (see LICENSE)."
  for row in "${rows[@]}"; do
    IFS=$'\t' read -r name version license dir repo <<<"$row"
    echo
    echo "--------------------------------------------------------------------------------"
    echo "$name $version"
    echo "License: ${license:-unknown}"
    [ -z "$repo" ] || echo "Source: $repo"
    echo "--------------------------------------------------------------------------------"
    if [ -n "$(license_files "$dir")" ]; then print_files "$dir"; continue; fi
    other=""
    if [[ $NO_FILE_OK == *" $name "* ]]; then
      for r2 in "${rows[@]}"; do
        IFS=$'\t' read -r n2 v2 _ d2 _ <<<"$r2"
        if [ "$n2" = "$name" ] && [ "$v2" != "$version" ] && [ -n "$(license_files "$d2")" ]; then other="$n2 $v2|$d2"; fi
      done
    fi
    if [ -n "$other" ]; then
      echo
      echo "(This version published no license file. Same terms as ${other%%|*}, whose license files follow.)"
      print_files "${other#*|}"
    elif [[ $NO_FILE_OK == *" $name "* && $license == *MIT* ]]; then
      echo
      echo "(This crate published no license file and no copyright line. It is offered under MIT; the standard text"
      echo "follows. Copyright is held by the crate's authors, see $repo.)"
      cat <<'MIT'

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and
to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of
the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO
THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF
CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
IN THE SOFTWARE.
MIT
    else
      echo "third-party-licenses: $name $version has no license file in $dir" >&2
      missing=1
    fi
  done
} > "$tmp"

[ "$missing" -eq 0 ] || exit 1
[ "${#rows[@]}" -gt 0 ] || { echo "third-party-licenses: no packages found" >&2; exit 1; }
if [ "$out" = "-" ]; then cat "$tmp"; else cat "$tmp" > "$out"; echo "third-party-licenses: ${#rows[@]} crates -> $out" >&2; fi
