#!/usr/bin/env bash
# Puts Gato's rows in the Omarchy menu under Trigger > Elgato.
#
#   ./menu-entry.sh install   # default: write the rows, replacing every trigger.elgato* row
#   ./menu-entry.sh remove    # delete Gato's rows; every other line stays as it is
#
# Opt-in: `omarchy plugin add` never edits the menu, and setup.sh calls this only after you say yes.
# It edits ~/.config/omarchy/extensions/omarchy-menu.jsonc, or $OMARCHY_MENU_EXTENSIONS (for tests).
# Before a change it keeps a backup next to the file, and it restores that backup if the result does
# not parse, has a duplicate key, or changes anything outside the Elgato rows (the menu ignores the
# whole file when it does not parse).
#
# `remove` does not bring back the old trigger.elgato rows. They pointed at the retired plugins, and
# the .bak file written by `install` still holds them if you want them back.
set -uo pipefail

mode=${1:-install}
case $mode in install | remove) ;; *) echo "usage: $0 [install|remove]" >&2; exit 2 ;; esac
file="${OMARCHY_MENU_EXTENSIONS:-$HOME/.config/omarchy/extensions/omarchy-menu.jsonc}"

command -v python3 >/dev/null 2>&1 || { echo "menu-entry: python3 is needed to check the menu file" >&2; exit 1; }

# Python does the parsing and the rewrite (JSONC: full-line // comments and trailing commas are allowed).
# Exit codes: 0 = new content written to $tmp, 3 = nothing to change, 1 = refused (message on stderr).
IFS= read -r -d '' PY <<'PY' || true
import json, re, sys

PLUG = "stewartjarod.gato"
WHEN = "[[ -f ~/.config/omarchy/plugins/" + PLUG + "/manifest.json ]]"
CALL = "omarchy-shell " + PLUG + " "
SUMMON = "omarchy-shell shell summon " + PLUG
NOTE = "  // Gato's Trigger > Elgato rows (stewartjarod.gato). Managed by menu-entry.sh: edit it there."
# The marker names the plugin: files written by older versions say "OmaGato's", new ones "Gato's".
# Both are ours, so install replaces and remove deletes either.
NOTE_RE = re.compile(r"^\s*// (?:Oma)?Gato's Trigger > Elgato rows")
OLD_NOTE_RE = re.compile(r"^\s*// Elgato gear\b")
MANAGED_RE = re.compile(r'^\s*"trigger\.elgato(?:\.[^"]*)?"\s*:')
OPEN_RE = re.compile(r"^\s*\{\s*$")

ICON_ELGATO = "\U000F0335"
ICON_DISPLAY = "\U000F0379"
ICON_WINDOW = "\U000F10AC"
ICON_SCRIPT = "\U000F09A8"
ICON_PLAY = "\U000F040A"
ICON_CAMERA = "\U000F0100"
ICON_DECK = "\U000F030C"


STATE = '"$XDG_RUNTIME_DIR/' + PLUG + '.state"'


def has(line):
    """Guard: Gato's state file (kept current by the plugin) holds this exact line."""
    return "grep -qx '" + line + "' " + STATE + " 2>/dev/null"


def row(icon, label, action, checked=None, when=WHEN):
    r = {"icon": icon, "label": label, "action": action, "when": when}
    if checked:
        r["checked"] = checked  # the menu marks the row with a check while this is true
    return r


def mode_toggle(mode, start):
    """Prompter mode row: starts the mode (screen on first), or stops it (screen off) when it is running."""
    return ("if " + has("prompter=" + mode) + "; then " + CALL + "prompterStop; " + CALL + "prompterScreenOff; "
            + "else " + CALL + "prompterScreenOn; " + CALL + start + "; fi")


# One row per thing, and each row is a toggle: a check mark means it is on now.
ROWS = [
    ("trigger.elgato", {
        "icon": ICON_ELGATO, "label": "Elgato",
        "description": "Key Lights, Facecam, Prompter and Stream Deck",
        "aliases": ["elgato", "lights", "keylight", "prompter", "streamdeck", "camera"],
        "when": WHEN}),
    ("trigger.elgato.lights", row(ICON_ELGATO, "Lights", CALL + "lightsToggle", has("lights=on"))),
    ("trigger.elgato.camera", row(ICON_CAMERA, "Camera", CALL + "cameraToggle", has("camera=on"))),
    ("trigger.elgato.prompter-screen", row(ICON_DISPLAY, "Prompter Screen", CALL + "prompterScreenToggle",
        has("screen=on"))),
    ("trigger.elgato.prompter-mirror", row(ICON_DISPLAY, "Mirror Display", mode_toggle("mirror", "prompterMirror"),
        has("prompter=mirror"))),
    ("trigger.elgato.prompter-window", row(ICON_WINDOW, "Mirror Window", mode_toggle("window", "prompterMirrorWindow"),
        has("prompter=window"))),
    ("trigger.elgato.prompter-script", row(ICON_SCRIPT, "Teleprompter", mode_toggle("teleprompter", "prompterTeleprompter"),
        has("prompter=teleprompter"))),
    # Only while the teleprompter runs.
    ("trigger.elgato.prompter-playpause", row(ICON_PLAY, "Script Playing", CALL + "prompterPlayPause",
        has("playing=yes"), WHEN + " && " + has("prompter=teleprompter"))),
    ("trigger.elgato.deck-next", row(ICON_DECK, "Deck Next Page", CALL + "deckNextPage")),
    ("trigger.elgato.open", row(ICON_ELGATO, "Open Gato", SUMMON + " '{}'")),
]
OUR_KEYS = {k: v for k, v in ROWS}


def fail(msg):
    print("menu-entry: " + msg, file=sys.stderr)
    sys.exit(1)


def parse(text):
    def hook(pairs):
        keys = [k for k, _ in pairs]
        dup = sorted({k for k in keys if keys.count(k) > 1})
        if dup:
            raise ValueError("duplicate key " + ", ".join(dup))
        return dict(pairs)
    raw = re.sub(r"^\s*//[^\n]*(\n|$)", "", text, flags=re.M)
    raw = re.sub(r",(\s*[}\]])", r"\1", raw)
    data = json.loads(raw, object_pairs_hook=hook)
    if not isinstance(data, dict):
        raise ValueError("not a JSON object")
    return data


def managed(key):
    return key == "trigger.elgato" or key.startswith("trigger.elgato.")


def read(path):
    try:
        with open(path, encoding="utf-8", newline="") as f:
            return f.read()
    except FileNotFoundError:
        return None


def lines_of(text):
    return re.findall(r"[^\n]*\n|[^\n]+$", text)


def is_ours_or_old(line):
    return bool(MANAGED_RE.match(line) or OLD_NOTE_RE.match(line) or NOTE_RE.match(line))


def main():
    if sys.argv[1] == "verify":
        try:
            parse(read(sys.argv[2]) or "")
        except (ValueError, OSError) as e:
            fail("does not parse: %s" % e)
        return 0

    mode, src, out = sys.argv[2], sys.argv[3], sys.argv[4]
    old = read(src)
    try:
        old_data = parse(old) if old is not None else {}
    except (ValueError, OSError) as e:
        fail("the existing %s does not parse (%s); not touching it" % (src, e))
    base = old if old is not None else "{\n}\n"

    kept, at, removed = [], None, 0
    if mode == "install":
        for line in lines_of(base):
            if is_ours_or_old(line):
                at = len(kept) if at is None else at
                continue
            kept.append(line)
        if at is None:
            opening = [i for i, line in enumerate(kept) if OPEN_RE.match(line)]
            if not opening:
                fail("no opening brace in the menu file; not touching it")
            at = opening[0] + 1
        block = [NOTE + "\n"]
        for key, value in ROWS:
            body = json.dumps({key: value}, ensure_ascii=False, separators=(",", ":"))[1:-1]
            block.append("  " + body + ",\n")
        kept[at:at] = block
    else:
        for line in lines_of(base):
            if (MANAGED_RE.match(line) and PLUG in line) or NOTE_RE.match(line):
                removed += 1
                continue
            kept.append(line)
        if removed == 0:
            return 3

    new = "".join(kept)
    if new == base:
        return 3

    # Post-conditions: the result parses, its managed keys are exactly what we intend, and nothing
    # outside the Elgato rows changed.
    try:
        new_data = parse(new)
    except ValueError as e:
        fail("the result would not parse (%s); nothing written" % e)
    new_managed = {k: v for k, v in new_data.items() if managed(k)}
    if mode == "install" and new_managed != OUR_KEYS:
        fail("the result has unexpected trigger.elgato rows; nothing written")
    if mode == "remove" and new_managed:
        fail("some Gato rows would remain; nothing written")
    if {k: v for k, v in old_data.items() if not managed(k)} != {k: v for k, v in new_data.items() if not managed(k)}:
        fail("the change would touch rows outside Elgato; nothing written")

    with open(out, "w", encoding="utf-8", newline="") as f:
        f.write(new)
    return 0


if __name__ == "__main__":
    if len(sys.argv) < 2:
        fail("internal: no subcommand")
    sys.exit(main())
PY

tmp=$(mktemp "${XDG_RUNTIME_DIR:-/tmp}/omagato-menu.XXXXXX") || exit 1
trap 'rm -f "$tmp"' EXIT

rc=0
python3 -I -c "$PY" transform "$mode" "$file" "$tmp" || rc=$?
case $rc in
  0) ;;
  3)
    if [ "$mode" = install ]; then echo "Gato rows are already current in $file"; else echo "No Gato menu rows in $file"; fi
    exit 0 ;;
  *) exit "$rc" ;;
esac

mkdir -p "$(dirname "$file")" || exit 1
backup=""
if [ -f "$file" ]; then
  # One backup per change. Never overwrite an earlier one, even within the same second.
  stamp=$(date +%Y%m%d%H%M%S)
  backup="$file.bak.$stamp"
  n=1
  while [ -e "$backup" ]; do n=$((n + 1)); backup="$file.bak.$stamp.$n"; done
  cp -p "$file" "$backup" || exit 1
fi
cat "$tmp" >"$file" || exit 1
if ! python3 -I -c "$PY" verify "$file" 2>/dev/null; then
  if [ -n "$backup" ]; then cp -p "$backup" "$file"; else rm -f "$file"; fi
  echo "menu-entry: the written file did not check out; $file restored." >&2
  exit 1
fi

if [ "$mode" = install ]; then
  echo "Trigger > Elgato now opens Gato (old trigger.elgato rows replaced; backup: ${backup:-none})"
else
  echo "Removed the Gato rows from Trigger > Elgato (backup: ${backup:-none})"
fi
