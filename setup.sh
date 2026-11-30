#!/usr/bin/env bash
# Gato setup for the Stream Deck daemon and the menu rows. Opt-in, one step at a time: nothing
# changes until you answer y (or pass --yes). Details: docs/SPEC.md, "Setup and distribution".
#
#   ./setup.sh [--dry-run] [--yes] [--with-skill] [--only udev|daemon|gato|unit|menu|skill] [--enable-deck]
#   ./setup.sh --remove [--dry-run] [--yes] [--with-prompter-env] [--only udev|daemon|gato|unit|menu|skill|prompter-env]
#   ./setup.sh --source-hash    print the hash of the deck sources that deck/gato-deck.pin records
#
#   udev    /etc/udev/rules.d/70-omagato.rules (Stream Deck product ids only). A copy is shown, then that
#           same copy is installed by /usr/bin/pkexec /usr/bin/install; udev is then reloaded and
#           re-triggered with /usr/bin/pkexec /usr/bin/udevadm. No shell runs as root. Each pkexec
#           call can show its own password prompt (three, unless polkit caches the first).
#   daemon  ~/.local/bin/gato-deck. The release binary when deck/gato-deck.pin names a release for
#           this machine's arch and its source hash matches this checkout. Its sha256 is checked
#           before the file is installed. Otherwise `cargo build --release --locked` in deck/.
#   gato    ~/.local/bin/gato, a symlink to gato-deck (the binary runs as the `gato` command when
#           invoked under that name). A `gato` that is not our symlink is never overwritten.
#   unit    ~/.config/systemd/user/gato-deck.service. Enabled only with --enable-deck: deck support
#           starts disabled, and "Take over" in Gato starts it.
#   menu    Trigger > Elgato rows (menu-entry.sh)
#   prompter-env  --remove only: ~/.config/uwsm/env.d/50-omarchy-prompter-drm.sh, the login snippet the
#           Prompter "drm-env" fix installs. Offered only while it is byte-identical to that copy, and
#           like the skill it needs an explicit y (or --with-prompter-env): --yes alone does not cover it.
#   skill   ~/.claude/skills/gato, a symlink to skills/gato so Claude Code agents learn the gato command.
#           Opt-in: a missing answer is no, and --yes does NOT cover it (it writes outside this repo's
#           footprint): link it with an interactive y, `--yes --with-skill`, or `--only skill`.
#
# Tests only: with GATO_SETUP_TEST=1, GATO_SETUP_PKEXEC replaces /usr/bin/pkexec and GATO_SETUP_RULES_DST
# replaces the rule path that is checked (never the path root writes). Without that flag both are
# ignored, so an environment variable cannot choose what runs as root.
#
# --dry-run prints the plan and changes nothing. Without --yes each step asks y/N, and a missing
# answer (no terminal, closed stdin) means no.
set -uo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
GATO_DECK_RELEASES="https://github.com/stewartjarod/gato/releases/download"
RULES_SRC="$ROOT/packaging/70-omagato.rules"
RULES_DST=/etc/udev/rules.d/70-omagato.rules
PKEXEC=/usr/bin/pkexec
if [ "${GATO_SETUP_TEST:-}" = 1 ]; then
  PKEXEC="${GATO_SETUP_PKEXEC:-$PKEXEC}"
  RULES_CHECK="${GATO_SETUP_RULES_DST:-$RULES_DST}"
else
  RULES_CHECK=$RULES_DST
fi
RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp}"
PROMPTER_ENV_SRC="$ROOT/resources/prompter/50-omarchy-prompter-drm.sh"
PROMPTER_ENV_DST="$HOME/.config/uwsm/env.d/50-omarchy-prompter-drm.sh"
UNIT_SRC="$ROOT/packaging/gato-deck.service"
UNIT_DST="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/gato-deck.service"
BIN_DST="$HOME/.local/bin/gato-deck"
GATO_LINK="$HOME/.local/bin/gato"
SKILL_SRC="$ROOT/skills/gato"
SKILL_DST="$HOME/.claude/skills/gato"
PIN="$ROOT/deck/gato-deck.pin"
MENU_FILE="${OMARCHY_MENU_EXTENSIONS:-$HOME/.config/omarchy/extensions/omarchy-menu.jsonc}"
CARGO_TARGET="${XDG_CACHE_HOME:-$HOME/.cache}/omagato/target"


usage() {
  sed -n '2,33p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

# sha256 over the deck sources the pin describes: deck/src, Cargo.toml and Cargo.lock, in a fixed order.
# release.sh uses this same script (--source-hash) on the tag's tree, so the two always agree.
source_hash() {
  (cd "$1" && find deck/src deck/Cargo.toml deck/Cargo.lock -type f -print0 | LC_ALL=C sort -z \
    | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)
}

pin_get() {
  [ -f "$PIN" ] || return 0
  sed -n "s/^$1=//p" "$PIN" | head -n1
}

find_cargo() {
  local c
  for c in "$HOME/.cargo/bin/cargo" "$(command -v cargo 2>/dev/null || true)"; do
    # The cargo on PATH can be a broken mise shim: only accept one that runs.
    if [ -n "$c" ] && [ -x "$c" ] && "$c" --version >/dev/null 2>&1; then
      echo "$c"
      return 0
    fi
  done
  return 1
}

# Asks y/N. --yes answers yes. Anything but y/yes (including no input) is no.
ask() {
  if [ "$ASSUME_YES" -eq 1 ]; then
    echo "   $1 [y/N] yes (--yes)"
    return 0
  fi
  local ans=""
  read -r -p "   $1 [y/N] " ans || true
  [[ $ans =~ ^[Yy]([Ee][Ss])?$ ]]
}

note() { echo "   $*"; }
would() { echo "   would: $*"; }

# Downloads $1 into a temp file, checks its sha256 against $2, and only then installs it to $3.
# Nothing is executed here; the file is only made executable by install after the check.
fetch_release() {
  local url=$1 want=$2 dest=$3 tmp got
  tmp=$(mktemp -d "$RUNTIME_DIR/omagato-setup.XXXXXX") || return 1
  # https only, also across redirects (GitHub redirects to its object store); bounded in time, size and hops.
  if ! curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 --connect-timeout 10 --max-time 120 \
    --max-filesize 67108864 --max-redirs 3 -o "$tmp/gato-deck" "$url"; then
    rm -rf "$tmp"
    note "download failed: $url"
    return 1
  fi
  got=$(sha256sum "$tmp/gato-deck" | cut -d' ' -f1)
  if [ "$got" != "$want" ]; then
    rm -rf "$tmp"
    note "sha256 mismatch (got $got, pinned $want): not installed"
    return 2
  fi
  install -Dm755 "$tmp/gato-deck" "$dest" || { rm -rf "$tmp"; return 1; }
  rm -rf "$tmp"
  return 0
}

build_cargo() {
  local cargo=$1
  mkdir -p "$CARGO_TARGET" || return 1
  (cd "$ROOT/deck" && CARGO_TARGET_DIR="$CARGO_TARGET" "$cargo" build --release --locked) || return 1
  install -Dm755 "$CARGO_TARGET/release/gato-deck" "$BIN_DST"
}

# udev reload and re-trigger of the Elgato vendor, each through its own fixed pkexec call (no shell).
udev_reload() {
  "$PKEXEC" /usr/bin/udevadm control --reload || return 1
  "$PKEXEC" /usr/bin/udevadm trigger --attr-match=idVendor=0fd9
}

step_udev() {
  echo "== udev rule: $RULES_DST"
  if [ "$REMOVE" -eq 1 ]; then
    if [ ! -e "$RULES_CHECK" ]; then note "not installed"; return 0; fi
    note "removes the rule; without it the deck needs root or streamdeck-ui's own rule"
    note "runs as root through pkexec: /usr/bin/rm -f -- $RULES_DST, then /usr/bin/udevadm control --reload and trigger"
    [ "$DRY" -eq 1 ] && { would "$PKEXEC /usr/bin/rm -f -- $RULES_DST; reload udev"; return 0; }
    if ask "Remove $RULES_DST?"; then
      "$PKEXEC" /usr/bin/rm -f -- "$RULES_DST" && udev_reload || return 1
    fi
    return 0
  fi
  [ "$DRY" -eq 1 ] && note "privilege helper: $PKEXEC"
  if cmp -s "$RULES_SRC" "$RULES_CHECK" 2>/dev/null; then note "already installed, identical to packaging/70-omagato.rules"; return 0; fi
  note "runs as root through pkexec, no shell: $PKEXEC /usr/bin/install -Dm644 -- <copy shown below> $RULES_DST"
  note "then $PKEXEC /usr/bin/udevadm control --reload and trigger --attr-match=idVendor=0fd9 (replug a deck that is already attached)"
  if [ "$DRY" -eq 1 ]; then
    note "the file that would be installed (packaging/70-omagato.rules):"
    sed 's/^/     | /' "$RULES_SRC"
    would "pkexec install the rule, reload udev, trigger 0fd9"
    return 0
  fi
  # Root installs the copy that was shown: a private file in $XDG_RUNTIME_DIR, hashed when shown and hashed
  # again right before the install. The re-hash is best effort and same-user only: another process of this
  # user could still swap the file between the check and pkexec's read, but that process can already edit
  # this checkout and the user's own files.
  local tmp sum rc=0
  tmp=$(mktemp "$RUNTIME_DIR/omagato-udev.XXXXXX") || return 1
  cp -- "$RULES_SRC" "$tmp" || { rm -f -- "$tmp"; return 1; }
  sum=$(sha256sum "$tmp" | cut -d' ' -f1)
  note "the file that will be installed:"
  sed 's/^/     | /' "$tmp"
  if ask "Install it with pkexec?"; then
    if [ "$(sha256sum "$tmp" | cut -d' ' -f1)" != "$sum" ]; then
      note "the copy changed after it was shown: not installed"
      rc=1
    else
      "$PKEXEC" /usr/bin/install -Dm644 -- "$tmp" "$RULES_DST" && udev_reload || rc=1
    fi
  fi
  rm -f -- "$tmp"
  return "$rc"
}

step_daemon() {
  echo "== daemon: $BIN_DST"
  if [ "$REMOVE" -eq 1 ]; then
    if [ ! -e "$BIN_DST" ]; then note "not installed"; return 0; fi
    [ "$DRY" -eq 1 ] && { would "remove $BIN_DST"; return 0; }
    ask "Remove $BIN_DST?" && rm -f "$BIN_DST"
    return 0
  fi

  local arch tag want pinned_source current cargo method
  arch=$(uname -m)
  tag=$(pin_get tag)
  want=$(pin_get "$arch")
  pinned_source=$(pin_get source)
  current=$(source_hash "$ROOT" 2>/dev/null || true)
  cargo=$(find_cargo || true)

  if [ -n "$tag" ] && [ -n "$want" ] && [ "$pinned_source" = "$current" ]; then
    method=release
  elif [ -n "$cargo" ]; then
    method=cargo
  else
    method=none
  fi

  case $method in
    release)
      local url="$GATO_DECK_RELEASES/$tag/gato-deck-$arch"
      note "pinned release $tag for $arch, sha256 $want (deck/gato-deck.pin matches these sources)"
      if [ "$DRY" -eq 1 ]; then
        would "download $url, check its sha256 against the pin, then install $BIN_DST"
        [ -n "$cargo" ] && note "if the download fails, falls back to: $cargo build --release --locked"
        return 0
      fi
      ask "Download gato-deck $tag and install it?" || { note "skipped"; return 0; }
      if fetch_release "$url" "$want" "$BIN_DST"; then
        note "installed $BIN_DST (sha256 verified)"
        return 0
      fi
      if [ -n "$cargo" ]; then
        note "falling back to a local build"
        ask "Run $cargo build --release --locked in deck/?" || { note "skipped"; return 0; }
        build_cargo "$cargo" && { note "installed $BIN_DST (local build)"; return 0; }
        return 1
      fi
      return 1
      ;;
    cargo)
      if [ -n "$tag" ]; then
        note "the pin is for $tag, but deck/ sources changed since: no verified binary matches"
      else
        note "no release pin yet (deck/gato-deck.pin has no tag)"
      fi
      if [ "$DRY" -eq 1 ]; then
        would "$cargo build --release --locked in deck/ (CARGO_TARGET_DIR=$CARGO_TARGET), then install $BIN_DST"
        return 0
      fi
      ask "Build gato-deck locally with $cargo (needs hidapi and libudev)?" || { note "skipped"; return 0; }
      if build_cargo "$cargo"; then note "installed $BIN_DST (local build)"; return 0; fi
      note "the build failed; see the cargo output above"
      return 1
      ;;
    none)
      note "no verified release binary matches these sources, and no working cargo was found"
      note "install Rust (pacman -S rust) and run this again, or wait for a release pin"
      return 0
      ;;
  esac
}

step_unit() {
  echo "== user unit: $UNIT_DST"
  if [ "$REMOVE" -eq 1 ]; then
    if [ ! -e "$UNIT_DST" ]; then note "not installed"; return 0; fi
    [ "$DRY" -eq 1 ] && { would "systemctl --user disable --now gato-deck.service; remove the unit; daemon-reload"; return 0; }
    ask "Stop, disable and remove gato-deck.service?" || return 0
    systemctl --user disable --now gato-deck.service || note "systemctl disable failed (is the user session up?)"
    rm -f "$UNIT_DST"
    systemctl --user daemon-reload || note "daemon-reload failed"
    return 0
  fi
  note "copies packaging/gato-deck.service and reloads the user manager"
  if [ "$ENABLE_DECK" -eq 1 ]; then
    note "--enable-deck: also enables and starts it (needs $BIN_DST)"
  else
    note "not enabled: deck support stays off until \"Take over\" in Gato, or --enable-deck"
  fi
  [ "$DRY" -eq 1 ] && { would "install $UNIT_DST; systemctl --user daemon-reload"; return 0; }
  ask "Install the user unit?" || { note "skipped"; return 0; }
  install -Dm644 "$UNIT_SRC" "$UNIT_DST" || return 1
  systemctl --user daemon-reload || note "daemon-reload failed"
  if [ "$ENABLE_DECK" -eq 1 ]; then
    if [ -x "$BIN_DST" ]; then
      systemctl --user enable --now gato-deck.service || note "enable failed; see systemctl --user status gato-deck"
    else
      note "not enabling: $BIN_DST is missing (run the daemon step first)"
    fi
  fi
}

step_menu() {
  echo "== menu rows: $MENU_FILE"
  if [ "$REMOVE" -eq 1 ]; then
    [ "$DRY" -eq 1 ] && { would "menu-entry.sh remove"; return 0; }
    if ask "Remove the Gato rows from Trigger > Elgato?"; then bash "$ROOT/menu-entry.sh" remove; fi
    return 0
  fi
  note "replaces every trigger.elgato* row with Gato's Elgato submenu (backup kept next to the menu)"
  [ "$DRY" -eq 1 ] && { would "menu-entry.sh install"; return 0; }
  if ask "Replace the Trigger > Elgato rows?"; then bash "$ROOT/menu-entry.sh" install; fi
  return 0
}

# Both links share this check: 0 = absent, 1 = ours (already right), 2 = leave alone (message printed).
link_state() {
  local dst=$1 want=$2 cur
  if [ ! -e "$dst" ] && [ ! -L "$dst" ]; then return 0; fi
  if [ ! -L "$dst" ]; then note "$dst exists and is not a symlink: leaving it alone"; return 2; fi
  cur=$(readlink "$dst")
  if [ "$cur" = "$want" ]; then note "already linked: $dst -> $want"; return 1; fi
  note "$dst points elsewhere ($cur): leaving it alone"
  return 2
}

# Removes $1 only when it is a symlink to $2.
unlink_ours() {
  if [ -L "$1" ] && [ "$(readlink "$1")" = "$2" ]; then
    [ "$DRY" -eq 1 ] && { would "remove $1"; return 0; }
    ask "Remove $1?" && rm -f "$1"
  elif [ -e "$1" ] || [ -L "$1" ]; then
    note "$1 is not our link: leaving it alone"
  else
    note "not installed"
  fi
  return 0
}

step_gato() {
  echo "== gato command: $GATO_LINK"
  if [ "$REMOVE" -eq 1 ]; then unlink_ours "$GATO_LINK" gato-deck; return 0; fi
  note "links gato -> gato-deck: the binary acts as the gato command when run under that name"
  if [ "$DRY" -eq 1 ]; then would "link $GATO_LINK -> gato-deck"; return 0; fi
  if [ ! -e "$BIN_DST" ]; then note "$BIN_DST is missing: run the daemon step first"; return 0; fi
  link_state "$GATO_LINK" gato-deck; case $? in 1 | 2) return 0 ;; esac
  ask "Link $GATO_LINK to gato-deck?" || { note "skipped"; return 0; }
  ln -s gato-deck "$GATO_LINK" && note "linked $GATO_LINK -> gato-deck" || return 1
}

# --remove only. The login snippet the Prompter "drm-env" fix installs: deleted only when it is the
# copy that fix writes, and never on a blanket --yes (it sits outside this repo's footprint).
step_prompter_env() {
  echo "== prompter login snippet: $PROMPTER_ENV_DST"
  [ "$REMOVE" -eq 1 ] || { note "installed only by the Prompter tab's drm-env fix"; return 0; }
  if [ ! -e "$PROMPTER_ENV_DST" ]; then note "not installed"; return 0; fi
  if ! cmp -s "$PROMPTER_ENV_SRC" "$PROMPTER_ENV_DST"; then
    note "$PROMPTER_ENV_DST differs from the copy Gato installs: leaving it alone"
    return 0
  fi
  if [ "$ASSUME_YES" -eq 1 ] && [ "$WITH_PROMPTER_ENV" -eq 0 ] && [ "$ONLY" != prompter-env ]; then
    note "skipped: --yes does not cover it; add --with-prompter-env (or use --only prompter-env) to remove it"
    return 0
  fi
  [ "$DRY" -eq 1 ] && { would "remove $PROMPTER_ENV_DST"; return 0; }
  note "identical to Gato's copy; the Hyprland session reads it at login (AQ_DRM_DEVICES)"
  if ask "Remove $PROMPTER_ENV_DST?"; then rm -f -- "$PROMPTER_ENV_DST"; fi
  return 0
}

step_skill() {
  echo "== agent skill: $SKILL_DST"
  if [ "$REMOVE" -eq 1 ]; then unlink_ours "$SKILL_DST" "$SKILL_SRC"; return 0; fi
  note "lets Claude Code agents find and use the gato command (skills/gato/SKILL.md); opt-in, answer y to link it"
  link_state "$SKILL_DST" "$SKILL_SRC"; case $? in 1 | 2) return 0 ;; esac
  if [ "$ASSUME_YES" -eq 1 ] && [ "$WITH_SKILL" -eq 0 ] && [ "$ONLY" != skill ]; then
    note "skipped: --yes does not cover the skill; add --with-skill (or use --only skill) to link it"
    return 0
  fi
  if [ "$DRY" -eq 1 ]; then would "link $SKILL_DST -> $SKILL_SRC"; return 0; fi
  ask "Link the gato skill into ~/.claude/skills?" || { note "skipped"; return 0; }
  mkdir -p "$(dirname "$SKILL_DST")" && ln -s "$SKILL_SRC" "$SKILL_DST" && note "linked $SKILL_DST -> $SKILL_SRC" || return 1
}

MODE=install
DRY=0
ASSUME_YES=0
WITH_SKILL=0
WITH_PROMPTER_ENV=0
ENABLE_DECK=0
ONLY=""
while [ $# -gt 0 ]; do
  case $1 in
    --remove) MODE=remove ;;
    --dry-run) DRY=1 ;;
    --yes | -y) ASSUME_YES=1 ;;
    --with-skill) WITH_SKILL=1 ;;
    --with-prompter-env) WITH_PROMPTER_ENV=1 ;;
    --enable-deck) ENABLE_DECK=1 ;;
    --only)
      ONLY=${2:-}
      case $ONLY in udev | daemon | gato | unit | menu | skill | prompter-env) ;; *) echo "setup: --only takes udev, daemon, gato, unit, menu, skill or prompter-env" >&2; exit 2 ;; esac
      shift ;;
    --source-hash) source_hash "$ROOT"; exit $? ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
  shift
done
REMOVE=$([ "$MODE" = remove ] && echo 1 || echo 0)

if [ -n "$ONLY" ]; then steps=("$ONLY")
elif [ "$REMOVE" -eq 1 ]; then steps=(skill prompter-env menu unit gato daemon udev)
else steps=(udev daemon gato unit menu skill); fi

echo "Gato setup: $MODE$([ "$DRY" -eq 1 ] && echo ' (dry run)')"
fail=0
for s in "${steps[@]}"; do
  "step_${s//-/_}" || { fail=1; note "step $s failed"; }
done
[ "$DRY" -eq 1 ] && echo "dry run: nothing was changed"
exit "$fail"
