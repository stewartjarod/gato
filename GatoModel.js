.pragma library

// Pure logic for Gato: status normalising and aggregation, icon state, tab mapping, payload parsing.
// No QML, no Quickshell, no I/O, so `node --test tests/gato.test.js` can load it (see tests/gato.test.js).
// Contract for the sub-services: docs/INTERFACES.md.

var DEVICES = ["lights", "camera", "prompter", "deck"]
var DEVICE_LABELS = { lights: "Key Lights", camera: "Facecam", prompter: "Prompter", deck: "Stream Deck" }

// ok: working. degraded: something is wrong and `fix` says what to do (the only state that tints the bar icon).
// missing: the device is not there (not a fault). unavailable: not built yet, or the backend cannot answer.
// off: the user switched it off on purpose.
var STATES = ["ok", "degraded", "missing", "unavailable", "off"]
var STATE_LABELS = { ok: "Ready", degraded: "Needs attention", missing: "Not connected", unavailable: "Unavailable", off: "Off" }
var SEVERITY = { ok: 0, off: 1, unavailable: 2, missing: 3, degraded: 4 }

// Tab keys are the device keys, plus "overview". Order is the sidebar order and the 1-5 key order.
var TABS = [
  { key: "overview", label: "Overview", file: "OverviewTab.qml" },
  { key: "lights", label: "Lights", file: "LightsTab.qml" },
  { key: "camera", label: "Camera", file: "CameraTab.qml" },
  { key: "prompter", label: "Prompter", file: "PrompterTab.qml" },
  { key: "deck", label: "Stream Deck", file: "DeckTab.qml" }
]
var TAB_ALIASES = { "stream deck": "deck", "stream-deck": "deck", streamdeck: "deck", facecam: "camera", light: "lights", lamp: "lights", lamps: "lights" }

var APP_LEGEND = "1-5 tabs · Tab / Shift+Tab next · Esc close"
var DRAWER_LEGEND = "j/k move · h/l adjust · Enter toggle · o open app · Esc close"

function str(v) { return v === undefined || v === null ? "" : String(v) }

// Milliseconds since the epoch; 0 means never seen.
function num(v) {
  var n = Number(v)
  return isFinite(n) && n > 0 ? Math.floor(n) : 0
}

function normalizeState(state) { return STATES.indexOf(state) >= 0 ? state : "unavailable" }

// Any input becomes a complete status object, so QML never reads undefined.
function normalizeStatus(status) {
  var o = status && typeof status === "object" ? status : {}
  return {
    state: normalizeState(o.state),
    summary: str(o.summary),
    problem: str(o.problem),
    fix: str(o.fix),
    lastSeen: num(o.lastSeen)
  }
}

// A row that drives the device is enabled in the drawer for these states.
function isUsable(state) { return state === "ok" || state === "degraded" || state === "off" }

// Colour role for the UI: "ok" foreground, "warn" urgent colour, "muted" everything else.
function tone(state) {
  var s = normalizeState(state)
  return s === "ok" ? "ok" : (s === "degraded" ? "warn" : "muted")
}

function stateLabel(state) { return STATE_LABELS[normalizeState(state)] }

// The one line that says why a device cannot be used.
function reasonFor(status) {
  var s = normalizeStatus(status)
  return s.problem || s.summary || stateLabel(s.state)
}

function worstState(states) {
  var worst = "ok"
  for (var i = 0; i < states.length; i++) {
    var s = normalizeState(states[i])
    if (SEVERITY[s] > SEVERITY[worst]) worst = s
  }
  return worst
}

// The degraded devices, each with the one-line fix. statuses: { lights, camera, prompter, deck } (raw or normalised).
function problemsOf(statuses) {
  var out = []
  var map = statuses || {}
  for (var i = 0; i < DEVICES.length; i++) {
    var d = DEVICES[i]
    var s = normalizeStatus(map[d])
    if (s.state === "degraded") {
      out.push({ device: d, label: DEVICE_LABELS[d], state: s.state, problem: s.problem || s.summary, fix: s.fix })
    }
  }
  return out
}

// JSON-ready report for IPC `status`. snapshots: { lights: {...status, ...fields}, camera, prompter, deck }.
function statusReport(snapshots) {
  var map = snapshots || {}
  var devices = {}
  var statuses = {}
  var states = []
  for (var i = 0; i < DEVICES.length; i++) {
    var d = DEVICES[i]
    var snap = map[d] && typeof map[d] === "object" ? map[d] : {}
    var copy = {}
    for (var k in snap) copy[k] = snap[k]
    copy.status = normalizeStatus(snap.status)
    devices[d] = copy
    statuses[d] = copy.status
    states.push(copy.status.state)
  }
  return {
    app: "stewartjarod.gato",
    version: 1,
    overall: { state: worstState(states), problems: problemsOf(statuses) },
    devices: devices
  }
}

// Bar icon. input: { anyOn, cameraInUse, statuses }.
//   accent  paw glyph in the accent colour (a light is on, and nothing is wrong)
//   dot     red dot (the camera is in use)
//   warning glyph tinted with the urgent colour (a device is degraded); tooltip names the problem
function iconState(input) {
  var i = input || {}
  var problems = problemsOf(i.statuses)
  var texts = []
  for (var q = 0; q < problems.length; q++) texts.push(problems[q].label + ": " + problems[q].problem)
  if (Array.isArray(i.problemTexts)) texts = texts.concat(i.problemTexts)  // from the state file (no service)
  var warning = texts.length > 0
  var parts = []
  if (warning) {
    parts = texts
  } else {
    if (i.anyOn === true) parts.push("Key Lights on")
    if (i.cameraInUse === true) parts.push("Facecam in use")
  }
  return {
    accent: !warning && i.anyOn === true,
    dot: i.cameraInUse === true,
    warning: warning,
    tooltip: "Gato" + (parts.length ? " · " + parts.join(" · ") : "")
  }
}

// State lines for the Omarchy menu's `checked:` guards ($XDG_RUNTIME_DIR/stewartjarod.gato.state). The menu
// re-runs every guard on each open, so a row checks a line with `grep -qx` instead of calling the shell.
// input: { lightsOn, cameraPresent, cameraOff, cameraInUse, prompterConnected, screenOff, mode, playing, statuses }.
// The last two lines feed the bar widget under a replacement bar (no service there): `inuse=` for the camera dot,
// and one `problem=<Device>: <text>` line per degraded device for the warning tint and tooltip.
function menuState(input) {
  var i = input || {}
  var camera = i.cameraOff === true ? "off" : (i.cameraPresent === true ? "on" : "absent")
  var screen = i.prompterConnected === true ? (i.screenOff === true ? "off" : "on") : "absent"
  var lines = [
    "lights=" + (i.lightsOn === true ? "on" : "off"),
    "camera=" + camera,
    "screen=" + screen,
    "prompter=" + (str(i.mode) || "idle"),
    "playing=" + (i.playing === true ? "yes" : "no"),
    "inuse=" + (i.cameraInUse === true ? "yes" : "no")
  ]
  var problems = problemsOf(i.statuses)
  for (var p = 0; p < problems.length; p++) {
    lines.push("problem=" + (problems[p].label + ": " + problems[p].problem).replace(/\s+/g, " "))
  }
  return lines.join("\n") + "\n"
}

// Reads the menuState text back into { lights, camera, screen, prompter, playing }. Used by the bar widget when
// the bar gives it no service (a replacement bar): the lights line is enough for the icon's accent.
function parseMenuState(text) {
  var out = { lights: "off", camera: "absent", screen: "absent", prompter: "idle", playing: "no", inuse: "no", problems: [] }
  var lines = String(text || "").split("\n")
  for (var n = 0; n < lines.length; n++) {
    var eq = lines[n].indexOf("=")
    if (eq > 0) {
      var key = lines[n].slice(0, eq)
      if (key === "problem") out.problems.push(lines[n].slice(eq + 1))
      else if (key !== "problems" && Object.prototype.hasOwnProperty.call(out, key)) out[key] = lines[n].slice(eq + 1)
    }
  }
  return out
}

function tabIndex(name) {
  var key = normalizeTabName(name)
  for (var i = 0; i < TABS.length; i++) if (TABS[i].key === key) return i
  return -1
}

function normalizeTabName(name) {
  var n = str(name).trim().toLowerCase()
  if (/^[1-9]$/.test(n)) {
    var idx = Number(n) - 1
    return idx < TABS.length ? TABS[idx].key : ""
  }
  if (Object.prototype.hasOwnProperty.call(TAB_ALIASES, n)) return TAB_ALIASES[n]
  return n
}

// The canonical tab key for a name, or "" when unknown.
function tabKey(name) {
  var idx = tabIndex(name)
  return idx >= 0 ? TABS[idx].key : ""
}

// The tab key after `key` (direction +1 or -1), wrapping around. An unknown key starts at overview.
function cycleTab(key, direction) {
  var idx = tabIndex(key)
  if (idx < 0) idx = 0
  var n = TABS.length
  var next = (((idx + (direction < 0 ? -1 : 1)) % n) + n) % n
  return TABS[next].key
}

// Key "1".."5" to a tab key, or "" for any other text.
function digitTab(text) {
  return /^[1-9]$/.test(str(text)) && Number(text) <= TABS.length ? TABS[Number(text) - 1].key : ""
}

function tabFile(key) {
  var idx = tabIndex(key)
  return TABS[idx < 0 ? 0 : idx].file
}

// Payload from `omarchy-shell shell summon <id> '<json>'`. Returns { tab } where tab is a tab key or "".
// Never throws: bad JSON or an unknown tab gives "".
function parsePayload(json) {
  var out = { tab: "" }
  if (json === undefined || json === null || json === "") return out
  var o = json
  if (typeof json !== "object") {
    try { o = JSON.parse(String(json)) } catch (e) { return out }
  }
  if (!o || typeof o !== "object") return out
  var idx = tabIndex(o.tab)
  if (idx >= 0) out.tab = TABS[idx].key
  return out
}

// The JSON payload to summon the app on a tab ("{}" when the tab is unknown or empty).
function payloadFor(tab) {
  var idx = tabIndex(tab)
  return JSON.stringify(idx >= 0 ? { tab: TABS[idx].key } : {})
}

function pad(n) { return n < 10 ? "0" + n : String(n) }

// Absolute local time for "last seen", e.g. "2026-10-29 14:05:09". 0 gives "never".
function lastSeenText(ms) {
  var n = num(ms)
  if (!n) return "never"
  var d = new Date(n)
  return d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) + " "
    + pad(d.getHours()) + ":" + pad(d.getMinutes()) + ":" + pad(d.getSeconds())
}

// Brightness or any percentage, as an integer from 0 to 100.
function clampPct(v) {
  var n = Math.round(Number(v))
  if (!isFinite(n)) return 0
  return Math.max(0, Math.min(100, n))
}

// ---- GatoStore writers. The document never travels on argv (/proc/<pid>/cmdline is world-readable, and one
// argument is capped at 128 KiB): it goes on stdin, and argv carries only the path, the lock path, the expected
// hash and the document's UTF-8 byte count. A writer renames only when it read exactly that many bytes, so an
// empty or cut stdin (the shell died mid-write) never replaces the file. The read is bounded by `timeout 5`.

// The largest document a store writes or reads (the snapshot refuses more). A writer refuses a larger byte count
// with exit 3 before reading stdin, so the file is never replaced by one the next start would refuse.
var STORE_MAX_BYTES = 4194304

// Text for a writer's stdin and its UTF-8 byte count. Lone UTF-16 surrogates become U+FFFD: Qt drops them when
// it encodes, which would make the count wrong (and JSON.stringify in QML keeps them as they are).
function storeWireText(s) {
  var str = String(s)
  var out = ""
  var bytes = 0
  var from = 0
  for (var i = 0; i < str.length; i++) {
    var c = str.charCodeAt(i)
    if (c < 0x80) { bytes += 1; continue }
    if (c < 0x800) { bytes += 2; continue }
    if (c >= 0xD800 && c <= 0xDBFF && i + 1 < str.length) {
      var d = str.charCodeAt(i + 1)
      if (d >= 0xDC00 && d <= 0xDFFF) { bytes += 4; i++; continue }
    }
    if (c >= 0xD800 && c <= 0xDFFF) {
      out += str.slice(from, i) + "\uFFFD"
      from = i + 1
    }
    bytes += 3
  }
  return { text: from === 0 ? str : out + str.slice(from), bytes: bytes }
}

// The plain writer: `sh -c SCRIPT sh <path> <bytes>`, the document on stdin. Temp file beside the target, mode
// 0600, renamed over it (a symlinked path is replaced by a file, as before); folder 0700.
var STORE_WRITE_SCRIPT =
  'case $2 in ""|*[!0-9]*) exit 2;; esac\n' +
  '[ "$2" -le ' + STORE_MAX_BYTES + ' ] || exit 3\n' +
  'umask 077 && d="${1%/*}" && mkdir -p -m 700 -- "$d" && chmod 700 -- "$d" && t="$1.tmp.$$" || exit 1\n' +
  'if timeout 5 cat > "$t" && [ "$(wc -c < "$t")" -eq "$2" ] && chmod 600 -- "$t" && mv -f -- "$t" "$1"; then exit 0; fi\n' +
  'rm -f -- "$t"; exit 1'

// Compare-and-swap writes (only stores with `casWrites`, i.e. deck.json): `sh -c SCRIPT sh <path> <lockPath>
// <expectedHash> <bytes>`, the document on stdin.
// Under an exclusive flock on <lockPath> (the lock `gato` takes, waited for at most 5 s) it hashes the file
// (sha256, empty when missing) and writes only when that equals <expectedHash>: temp file beside the real file
// (a symlinked path is resolved and stays a link), mode 0600, renamed over it. Prints `ok <new hash>` or
// `conflict <found hash>` (nothing written, stdin not read). A lock timeout, a short read, a path that is not
// a regular file (a FIFO is never opened), a hash that takes over 5 s or any other failure exits non-zero.
var STORE_CAS_SCRIPT =
  'case $4 in ""|*[!0-9]*) exit 2;; esac\n' +
  '[ "$4" -le ' + STORE_MAX_BYTES + ' ] || exit 3\n' +
  'umask 077 && d="${1%/*}" && mkdir -p -m 700 -- "$d" && chmod 700 -- "$d" || exit 1\n' +
  'exec flock -w 5 "$2" sh -c \'' +
    'r=$(readlink -f -- "$1") || exit 1; ' +
    'f=""; if [ -e "$r" ]; then [ -f "$r" ] || exit 1; f=$(timeout 5 sha256sum -- "$r") || exit 1; f=${f%% *}; fi; ' +
    'if [ "$f" != "$2" ]; then printf "conflict %s\\n" "$f"; exit 0; fi; ' +
    't="${r%/*}/.${r##*/}.tmp.$$"; ' +
    'if timeout 5 cat > "$t" && [ "$(wc -c < "$t")" -eq "$3" ] && chmod 600 -- "$t" && h=$(sha256sum -- "$t") && mv -f -- "$t" "$r"; then ' +
    'printf "ok %s\\n" "${h%% *}"; else rm -f -- "$t"; exit 1; fi' +
  '\' sh "$1" "$3" "$4"'

// The load step: `sh -c SCRIPT sh <path>` reads the file once and prints `<sha256>\n<the same bytes>`, or nothing
// when it is missing. Data and hash come from that one read, so a write can never pass with a hash of newer bytes
// than the data it was based on. The `x` sentinel keeps trailing newlines, so the hash is the file's own.
// Bounded: anything but a regular file (a FIFO, a device; links are followed) is never opened, the read stops
// after cap + 1 bytes and 5 s, and a file over the cap is refused. Both print STORE_REFUSED, which planStoreLoad
// treats like a broken file (keep the last good copy, writes refused). Every store loads through it: deck.json
// with STORE_MAX_BYTES, the others (lights, camera, prompter, state) with STORE_SMALL_MAX_BYTES and the hash unused.
var STORE_REFUSED = "refused"
var STORE_SMALL_MAX_BYTES = 1048576
function storeSnapshotScript(cap) {
  var max = Math.min(Math.max(1, cap | 0), STORE_MAX_BYTES)
  return 'export LC_ALL=C; [ -e "$1" ] || exit 0; [ -f "$1" ] || { echo ' + STORE_REFUSED + '; exit 0; }; ' +
    'c=$(timeout 5 head -c ' + (max + 1) + ' -- "$1" && printf x) || exit 1; c=${c%x}; ' +
    '[ ${#c} -le ' + max + ' ] || { echo ' + STORE_REFUSED + '; exit 0; }; ' +
    'h=$(printf "%s" "$c" | sha256sum) || exit 1; printf "%s\\n%s" "${h%% *}" "$c"'
}
var STORE_SNAPSHOT_SCRIPT = storeSnapshotScript(STORE_MAX_BYTES)

// What a store without casWrites does with a snapshot; the same as its old FileView load. `parsed` null: defaults.
//   missing -> defaults; empty -> {}; broken JSON -> defaults, invalid; refused (not regular, over the cap) ->
//   defaults, invalid and refused. { action: "fail" }: not a snapshot (the read failed): defaults as well.
function planPlainLoad(out) {
  if (typeof out !== "string") return { action: "fail" }
  if (out === "") return { action: "apply", parsed: null, invalid: false, refused: false }
  if (out === STORE_REFUSED + "\n") return { action: "apply", parsed: null, invalid: true, refused: true }
  var nl = out.indexOf("\n")
  if (nl < 0 || !/^[0-9a-f]{64}$/.test(out.slice(0, nl))) return { action: "fail" }
  var text = out.slice(nl + 1)
  try {
    return { action: "apply", parsed: JSON.parse(text || "{}"), invalid: false, refused: false }
  } catch (e) {
    return { action: "apply", parsed: null, invalid: true, refused: false }
  }
}

// What a casWrites store does with a snapshot. `loaded`: a load already happened.
//   { action: "apply", parsed, hash }  use `parsed` (null: defaults); hash null = keep the old hash (never adopt
//                                      the hash of a broken file, so a write over it is refused)
//   { action: "keep" }                 broken, partial or empty file after the first load (an editor mid-save):
//                                      keep data and the old hash; a write then conflicts and is reported
//                                      (also a refused file: not regular, or over STORE_MAX_BYTES)
//   { action: "fail" }                 not a snapshot
function planStoreLoad(out, loaded) {
  if (typeof out !== "string") return { action: "fail" }
  if (out === "") return { action: "apply", parsed: null, hash: "" }
  if (out === STORE_REFUSED + "\n") return loaded ? { action: "keep" } : { action: "apply", parsed: null, hash: null }
  var nl = out.indexOf("\n")
  var hash = nl < 0 ? out : out.slice(0, nl)
  if (!/^[0-9a-f]{64}$/.test(hash)) return { action: "fail" }
  var text = nl < 0 ? "" : out.slice(nl + 1)
  if (text.trim() === "") return loaded ? { action: "keep" } : { action: "apply", parsed: null, hash: hash }
  var parsed = null
  try { parsed = JSON.parse(text) } catch (e) { parsed = null }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return loaded ? { action: "keep" } : { action: "apply", parsed: null, hash: null }
  }
  return { action: "apply", parsed: parsed, hash: hash }
}

// The CAS writer's output -> { ok, hash }. `hash` is the new hash (ok), the found one (conflict, "" when the file
// is gone), or null when the output is not a writer verdict (treated as a conflict with an unknown hash).
function parseCasResult(text) {
  var lines = String(text || "").split("\n").filter(function (l) { return l !== "" })
  var m = /^(ok|conflict) ?([0-9a-f]{64})?$/.exec(lines.length ? lines[lines.length - 1] : "")
  if (!m) return { ok: false, hash: null }
  if (m[1] === "ok") return m[2] ? { ok: true, hash: m[2] } : { ok: false, hash: null }
  return { ok: false, hash: m[2] || "" }
}

// Path of a file in the runtime dir, or "" when XDG_RUNTIME_DIR is unset or not absolute. Without the guard
// the path becomes "undefined/<name>", relative to the shell's working directory.
function runtimeFile(dir, name) {
  if (typeof dir !== "string" || dir.charAt(0) !== "/") return ""
  return dir.replace(/\/+$/, "") + "/" + name
}

if (typeof module !== "undefined") {
  module.exports = {
    runtimeFile,
    DEVICES, DEVICE_LABELS, STATES, STATE_LABELS, TABS, APP_LEGEND, DRAWER_LEGEND,
    normalizeState, normalizeStatus, isUsable, tone, stateLabel, reasonFor, worstState, problemsOf,
    statusReport, iconState, menuState, parseMenuState, tabIndex, tabKey, cycleTab, digitTab, tabFile, parsePayload, payloadFor,
    lastSeenText, clampPct, storeWireText, STORE_WRITE_SCRIPT, STORE_CAS_SCRIPT, STORE_SNAPSHOT_SCRIPT, STORE_MAX_BYTES,
    STORE_REFUSED, planStoreLoad, parseCasResult, STORE_SMALL_MAX_BYTES, storeSnapshotScript, planPlainLoad
  }
}
