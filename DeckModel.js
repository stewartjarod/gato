.pragma library

// Pure logic for the Stream Deck sub-service and editor: the deck.json schema (mirrors deck/src/config.rs),
// the model layouts (mirrors deck/src/model.rs), immutable page/slot operations, the streamdeck-ui and
// Gato-layout importers, the daemon socket messages, the native-state mapping and the status rules.
// No QML, no Quickshell, no I/O, so `node --test tests/deck.test.js` can load it.
// Contract: docs/SPEC.md ("Stream Deck", "deck.json") and docs/INTERFACES.md ("Stream Deck").

// ---------------------------------------------------------------------------
// Constants

// Newest deck.json schema this editor writes and the daemon reads; MIN_SCHEMA_VERSION is the oldest it still loads.
var SCHEMA_VERSION = 2
var MIN_SCHEMA_VERSION = 1
// Same limits as deck/src/config.rs and deck/src/template.rs.
var MAX_SEQUENCE_WAIT_MS = 10000
var MAX_SEQUENCE_DEPTH = 2
var MAX_EXPR_LEN = 1024
var MAX_EXPR_DEPTH = 32
var PROTOCOL_VERSION = 1
var CLIENT_NAME = "gato"
var DEFAULT_BRIGHTNESS = 70
var DEFAULT_EVERY = 60
var DEFAULT_DECK_NAME = "Stream Deck"
var DAEMON_UNIT = "gato-deck.service"
// streamdeck-ui's own process: an anchored match, never a bare name. The anchor
// keeps it from matching the shell that runs this command. A wedged `streamdeck -n` ignores SIGTERM, so after
// 3 s it gets SIGKILL; the deck is only free once the process is gone.
var STREAMDECK_UI_PATTERN = "^/usr/bin/python /usr/bin/streamdeck( -n)?$"
var STREAMDECK_UI_STOP = "pkill -f '" + STREAMDECK_UI_PATTERN + "'; " +
    "for i in $(seq 30); do pgrep -f '" + STREAMDECK_UI_PATTERN + "' >/dev/null || exit 0; sleep 0.1; done; " +
    "pkill -KILL -f '" + STREAMDECK_UI_PATTERN + "'; sleep 0.5"
// Default for "Hand back": start streamdeck-ui again. Overridable with the top-level `handBack` key in deck.json.
var DEFAULT_HAND_BACK = "streamdeck -n"
var ACTION_TYPES = ["none", "command", "page", "gato", "hotkey"]
// Every action type a schema v2 document may hold. ACTION_TYPES stays the list the inspector cycles through
// (each of those has a default value); toggle, sequence, wait, back, block, set and add are edited as JSON for now.
var ACTION_TYPES_V2 = ACTION_TYPES.concat(["toggle", "sequence", "wait", "back", "block", "set", "add", "http", "obs"])
// Daemon variables (deck/src/vars.rs): name charset and the longest text value, in UTF-8 bytes.
var VAR_NAME = /^[a-z0-9_.-]{1,64}$/
var MAX_VAR_VALUE_BYTES = 256
// The largest `http` action body, as written (MAX_REQUEST_BODY in deck/src/sources/http.rs).
var MAX_HTTP_BODY_BYTES = 64 * 1024
// Native state keys the deck can bind to (`stateFrom`, dial/strip `valueFrom`). Pushed with the `state` op.
var STATE_KEYS = [
  "lights.on", "lights.brightness", "lights.temperature",
  "camera.present", "camera.inUse", "camera.off",
  "prompter.connected", "prompter.mode", "prompter.screenOff", "prompter.playing", "prompter.autopilot"
]

// ---------------------------------------------------------------------------
// Model layouts (deck/src/model.rs; key counts from elgato-streamdeck 0.14)

function layout(keys, cols, rows, keyPx, extra) {
  var out = { keys: keys, cols: cols, rows: rows, keyPx: keyPx, dials: 0, pedals: 0, strip: null, infoBar: null }
  for (var k in (extra || {})) out[k] = extra[k]
  return out
}

var ORIGINAL = layout(15, 5, 3, 72)
var MINI = layout(6, 3, 2, 80)
var XL = layout(32, 8, 4, 96)
var LAYOUTS = {
  Original: ORIGINAL, OriginalV2: ORIGINAL, Mk2: ORIGINAL, Mk2Scissor: ORIGINAL, Mk2Module: ORIGINAL,
  Mini: MINI, MiniMk2: MINI, MiniDiscord: MINI, MiniMk2Module: MINI,
  Xl: XL, XlV2: XL, XlV2Module: XL,
  Neo: layout(8, 4, 2, 96, { infoBar: { w: 248, h: 58 } }),
  Plus: layout(8, 4, 2, 120, { dials: 4, strip: { segments: 4, w: 800, h: 100 } }),
  PlusXl: layout(36, 9, 4, 120, { dials: 6, strip: { segments: 6, w: 1200, h: 100 } }),
  Pedal: layout(0, 0, 0, 0, { pedals: 3 })
}

function kinds() {
  return Object.keys(LAYOUTS)
}

function layoutFor(kind) {
  var l = LAYOUTS.hasOwnProperty(kind) ? LAYOUTS[kind] : null
  return l ? cloneJson(l) : null
}

// A deck entry has no kind in streamdeck-ui or in deck.json unless the editor wrote one (`model`). Unplugged
// decks without one are inferred from the highest slot used, so the picture still shows something sensible.
function inferKind(deck) {
  if (deck && LAYOUTS.hasOwnProperty(deck.model)) return deck.model
  var maxKey = -1, dials = 0, pedals = 0, dialIdx = -1
  var pages = (deck && deck.pages) || []
  for (var p = 0; p < pages.length; p++) {
    var page = pages[p] || {}
    for (var k in (page.keys || {})) maxKey = Math.max(maxKey, Number(k))
    for (var d in (page.dials || {})) { dials = 1; dialIdx = Math.max(dialIdx, Number(d)) }
    for (var s in (page.strip || {})) { dials = 1; dialIdx = Math.max(dialIdx, Number(s)) }
    for (var q in (page.pedals || {})) pedals = 1
  }
  if (dials) return dialIdx >= 4 ? "PlusXl" : "Plus"
  if (pedals && maxKey < 0) return "Pedal"
  if (maxKey >= 15) return "Xl"
  return "Mk2"
}

// Slots of one layout as a grid for the cursor. Keys are row-major; dials, strip segments and pedals sit in
// their own rows under the keys. Each slot: { control, index, row, col }.
function slotsFor(l) {
  var out = []
  if (!l) return out
  var r
  for (var i = 0; i < l.keys; i++) out.push({ control: "keys", index: i, row: Math.floor(i / l.cols), col: i % l.cols })
  r = l.rows
  if (l.dials) {
    for (var d = 0; d < l.dials; d++) out.push({ control: "dials", index: d, row: r, col: d })
    r++
  }
  if (l.strip) {
    for (var s = 0; s < l.strip.segments; s++) out.push({ control: "strip", index: s, row: r, col: s })
    r++
  }
  if (l.pedals) {
    for (var p = 0; p < l.pedals; p++) out.push({ control: "pedals", index: p, row: r, col: p })
  }
  return out
}

// Move the cursor one step. dx/dy are -1, 0 or 1. Horizontal moves stay in the row; vertical moves go to the
// nearest column in the next row that has slots. Returns the target slot, or the current one at an edge.
function cursorMove(slots, cur, dx, dy) {
  if (!slots.length) return null
  var here = null
  for (var i = 0; i < slots.length; i++) {
    if (cur && slots[i].control === cur.control && slots[i].index === cur.index) here = slots[i]
  }
  if (!here) return slots[0]
  if (dx) {
    var best = null
    for (var j = 0; j < slots.length; j++) {
      var s = slots[j]
      if (s.row !== here.row) continue
      if (dx > 0 && s.col > here.col && (!best || s.col < best.col)) best = s
      if (dx < 0 && s.col < here.col && (!best || s.col > best.col)) best = s
    }
    return best || here
  }
  if (dy) {
    var maxRow = 0
    for (var m = 0; m < slots.length; m++) maxRow = Math.max(maxRow, slots[m].row)
    for (var row = here.row + dy; row >= 0 && row <= maxRow; row += dy) {
      var pick = null
      for (var n = 0; n < slots.length; n++) {
        var t = slots[n]
        if (t.row !== row) continue
        if (!pick || Math.abs(t.col - here.col) < Math.abs(pick.col - here.col)) pick = t
      }
      if (pick) return pick
    }
    return here
  }
  return here
}

// ---------------------------------------------------------------------------
// Small helpers

function cloneJson(v) {
  return v === undefined ? undefined : JSON.parse(JSON.stringify(v))
}

function isInt(v) {
  return typeof v === "number" && isFinite(v) && Math.floor(v) === v
}

function isObject(v) {
  return v !== null && typeof v === "object" && !Array.isArray(v)
}

function isHexColour(s) {
  return typeof s === "string" && /^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6})$/.test(s)
}

function isIndex(s) {
  return typeof s === "string" && /^[0-9]{1,3}$/.test(s) && Number(s) <= 255
}

function cycle(list, current, dir) {
  var i = list.indexOf(current)
  if (i < 0) i = 0
  var n = list.length
  return list[(i + (dir < 0 ? n - 1 : 1)) % n]
}

// ---------------------------------------------------------------------------
// Validation (mirrors deck/src/config.rs; the editor adds a few stricter checks: slots must be objects and
// the key index must fit the model)

var WORD = /^[A-Za-z0-9_]+$/

function hotkeyError(spec) {
  if (typeof spec !== "string") return "hotkey keys must be text"
  var cut = spec.indexOf(",")
  var modsPart = cut >= 0 ? spec.slice(0, cut) : ""
  var key = (cut >= 0 ? spec.slice(cut + 1) : spec).trim()
  if (!WORD.test(key)) return "hotkey '" + spec + "': key '" + key + "' must be a key name such as Return or T"
  var mods = modsPart.split(/[\s+]+/).filter(Boolean)
  for (var i = 0; i < mods.length; i++) {
    if (!WORD.test(mods[i])) return "hotkey '" + spec + "': modifier '" + mods[i] + "' is not a name"
  }
  return null
}

// A hotkey's keys (check_hotkey_keys in deck/src/config.rs): in v2 a template, validated once rendered when it has a placeholder.
function hotkeyKeysError(keys, v2) {
  if (v2 && typeof keys === "string") {
    var inner = templateError(keys)
    if (inner) return "hotkey 'keys': " + inner
    if (keys.indexOf("{") >= 0) return null
  }
  return hotkeyError(keys)
}

// A hotkey's window class (WINDOW_CLASS and check_window_class in deck/src/actions.rs): the launch block's class rule.
var WINDOW_CLASS = "hotkey 'window' must be a window class: letters, digits, . _ and -, no leading . or -, no .., at most 128 characters"
var MAX_WINDOW_CLASS = 128

function windowClassOk(c) {
  return /^[A-Za-z0-9._-]+$/.test(c) && c.length <= MAX_WINDOW_CLASS && !/^[-.]/.test(c) && c.indexOf("..") < 0
}

// The keys a hotkey action may have (HOTKEY_KEYS in deck/src/config.rs).
var HOTKEY_KEYS = ["type", "keys", "window"]

// Levenshtein distance (edit_distance in deck/src/config.rs).
function editDistance(a, b) {
  a = Array.from(a); b = Array.from(b)
  var row = []
  for (var j = 0; j <= b.length; j++) row.push(j)
  for (var i = 0; i < a.length; i++) {
    var prev = row[0]
    row[0] = i + 1
    for (j = 0; j < b.length; j++) {
      var cur = row[j + 1]
      row[j + 1] = Math.min(prev + (a[i] !== b[j] ? 1 : 0), row[j] + 1, cur + 1)
      prev = cur
    }
  }
  return row[b.length]
}

// Warnings for a hotkey action's keys the daemon ignores (hotkey_warnings in deck/src/config.rs): 0.3.0 took any
// extra key, so they never refuse the deck. [] for anything that is not a hotkey.
function hotkeyWarnings(a) {
  if (!isObject(a) || a.type !== "hotkey") return []
  return Object.keys(a).filter(function (k) { return HOTKEY_KEYS.indexOf(k) < 0 }).map(function (k) {
    return "hotkey: unknown key '" + k + "' (ignored" + (editDistance(k, "window") <= 2 ? " — did you mean 'window'?)" : ")")
  })
}

// The warning for a toggle with both shapes: it is a classic toggle and `var` is ignored (TOGGLE_STRAY_VAR).
var TOGGLE_STRAY_VAR = "toggle: 'var' next to 'if', 'then' and 'else' is ignored (a classic toggle)"

// Warnings for an action about keys the daemon ignores (action_warnings in deck/src/config.rs): a hotkey's unknown
// keys and a classic toggle's stray `var`.
function actionWarnings(a) {
  var out = hotkeyWarnings(a)
  if (isObject(a) && a.type === "toggle" && a.var != null &&
      (a.if !== undefined || a.then !== undefined || a.else !== undefined)) out.push(TOGGLE_STRAY_VAR)
  return out
}

// Why a v1 deck ignores a key of an inline source (V1_SOURCE_IGNORED in deck/src/config.rs; v2 refuses it).
var V1_SOURCE_IGNORED = [
  ["per_control", "live source: 'per_control' is ignored in version 1 (it only works in a block's program state)"],
  ["background", "live source: 'background' is ignored in version 1 (it only works in a block's state)"]
]

function sourceWarnings(src, v2) {
  if (v2 === true || !isObject(src)) return []
  return V1_SOURCE_IGNORED.filter(function (f) { return src[f[0]] != null }).map(function (f) { return f[1] })
}

// What gato check warns about in a deck.json document, with JSON pointers (deck_warnings in deck/src/config.rs):
// every action's warnings, then (version 1) inline-source keys 0.3.0 ignored.
function documentWarnings(doc) {
  var out = []
  var esc = function (k) { return String(k).split("~").join("~0").split("/").join("~1") }
  var walk = function (v, at) {
    actionWarnings(v).forEach(function (w) { out.push(at + ": " + w) })
    if (Array.isArray(v)) v.forEach(function (c, i) { walk(c, at + "/" + i) })
    else if (isObject(v)) Object.keys(v).forEach(function (k) { walk(v[k], at + "/" + esc(k)) })
  }
  walk(doc, "")
  if (!isObject(doc) || (isInt(doc.version) && doc.version >= 2) || !isObject(doc.decks)) return out
  Object.keys(doc.decks).forEach(function (serial) {
    var deck = doc.decks[serial]
    if (!isObject(deck) || !Array.isArray(deck.pages)) return
    deck.pages.forEach(function (page, pi) {
      if (!isObject(page) || !isObject(page.keys)) return
      Object.keys(page.keys).forEach(function (idx) {
        var key = page.keys[idx]
        if (!isObject(key)) return
        sourceWarnings(key.source, false).forEach(function (w) {
          out.push("/decks/" + esc(serial) + "/pages/" + pi + "/keys/" + esc(idx) + "/source: " + w)
        })
      })
    })
  })
  return out
}

// A hotkey's `window` in deck.json (check_action_in in deck/src/config.rs): written out, no placeholders
// (a block's `window` may use {input.…} values, checked by the daemon); a literal must be a class.
function hotkeyWindowError(w) {
  var atoms
  try { atoms = templateAtoms(w) } catch (e) { return "hotkey 'window': " + e.message }
  if (atoms.some(function (x) { return x.field === true })) return "hotkey 'window' in deck.json must be written out"
  return windowClassOk(w) ? null : WINDOW_CLASS
}

// ---- templates (deck/src/template.rs). Schema v2 strings are templates: {path|filter}, {{ is a literal {.

function utf8Length(s) {
  var n = 0
  for (var i = 0; i < s.length; i++) {
    var c = s.charCodeAt(i)
    if (c < 0x80) n += 1
    else if (c < 0x800) n += 2
    else if (c >= 0xd800 && c <= 0xdbff) { n += 4; i++ }
    else n += 3
  }
  return n
}

var FILTERS = ["basename", "upper", "lower", "round", "pct", "default"]

// Split on `sep` outside single quotes (split_unquoted).
function splitUnquoted(s, sep) {
  var out = [""]
  var quoted = false
  Array.from(s).forEach(function (c) {
    if (c === "'") quoted = !quoted
    if (c === sep && !quoted) out.push("")
    else out[out.length - 1] += c
  })
  return out
}

// Port of check_field: a placeholder reads state.… or input.… and uses only known filters.
function fieldError(inner, at) {
  var segs = splitUnquoted(inner, "|")
  var path = segs[0].trim().split(".")
  var rest = path.slice(1).every(function (p) { return p !== "" })
  var known = (path[0] === "state" && rest) || (path[0] === "input" && path.length > 1 && rest)
  if (!known) {
    return "unknown placeholder '{" + inner + "}' at position " + at + ": placeholders read state.… or input.…; use {{ for a literal brace"
  }
  for (var k = 1; k < segs.length; k++) {
    var f = segs[k].trim()
    var cut = f.indexOf(":")
    var name = (cut >= 0 ? f.slice(0, cut) : f).trim()
    if (FILTERS.indexOf(name) < 0) {
      return "unknown filter '" + name + "' at position " + at + " (use " + FILTERS.join(", ") + "); use {{ for a literal brace"
    }
  }
  return null
}

// Index of the '}' closing the placeholder that opens at i (span_end); -1 when unterminated.
function spanEnd(chars, i) {
  var j = i + 1
  var quoted = false
  while (j < chars.length && (quoted || chars[j] !== "}")) {
    if (chars[j] === "'") quoted = !quoted
    j++
  }
  return j < chars.length ? j : -1
}

// Port of atoms in deck/src/template.rs: characters ({ c, brace } where brace marks a `{{`) and placeholders
// ({ field: true }), each with its position. Throws the strict template error.
function templateAtoms(tpl) {
  var chars = Array.from(tpl)
  var out = []
  var i = 0
  while (i < chars.length) {
    if (chars[i] !== "{") { out.push({ at: i, c: chars[i], brace: false }); i++ }
    else if (chars[i + 1] === "{") { out.push({ at: i, c: "{", brace: true }); i += 2 }
    else {
      var j = spanEnd(chars, i)
      if (j < 0) throw new Error("unterminated '{' at position " + i)
      var inner = chars.slice(i + 1, j).join("")
      var err = fieldError(inner, i)
      if (err) throw new Error(err)
      out.push({ at: i, field: true, path: splitUnquoted(inner, "|")[0].trim() })
      i = j + 1
    }
  }
  return out
}

// Port of parse_template(tpl, strict = true): an unterminated '{', an unknown placeholder root or filter.
function templateError(tpl) {
  try { templateAtoms(tpl) } catch (e) { return e.message }
  return null
}

function hasPlaceholder(tpl) {
  return templateAtoms(tpl).some(function (a) { return a.field === true })
}

var SHELL_LINE = "a line run by a shell cannot use {…} values: run a script and pass the values as arguments (write {{ for a literal brace)"
var NO_SHELL = "commands that use {…} values run without a shell: move pipes, redirects and variables into a script and pass values as arguments"
var VALUE_PROGRAM = "a {…} value cannot choose the program"
var METACHARS = "|&;<>()$`*?[]{}~#"
var NUL_BYTE = "a command cannot contain a NUL byte"
var BLANK_PROGRAM = "the program name can't be blank"
// Blank program name: only these characters (the same set as is_blank in deck/src/template.rs).
var BLANK_RE = /^[ \t\n\r\v\f\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]*$/

// Port of check_shell_line: a string run by `sh -c` may use {{ but no placeholder.
function shellLineError(tpl) {
  if (tpl.indexOf("\0") >= 0) return NUL_BYTE
  try { return hasPlaceholder(tpl) ? SHELL_LINE : null } catch (e) { return e.message }
}

// Port of parse_argv (validation only): shell-words rules over the atoms. Words are lists of
// { lit } / { field } parts, as in the daemon.
function argvError(tpl) {
  if (tpl.indexOf("\0") >= 0) throw new Error(NUL_BYTE)
  var atoms = templateAtoms(tpl)
  var words = []
  var word = null
  var quote = null
  var push = function (part) { if (word === null) word = []; word.push(part) }
  var lineBreak = function (a) {
    if (a.c === "\n" || a.c === "\r") throw new Error("line break at position " + a.at + ": " + NO_SHELL)
  }
  var k = 0
  while (k < atoms.length) {
    var a = atoms[k]
    k++
    if (a.field) { push({ field: true }); continue }
    lineBreak(a)
    if (a.brace) { push({ lit: "{" }); continue }
    var c = a.c
    if (quote && quote.q === "'") {
      if (c === "'") quote = null
      else push({ lit: c })
    } else if (quote) {
      if (c === '"') quote = null
      else if (c === "\\") {
        var n = atoms[k]
        if (n && !n.field && !n.brace && (n.c === '"' || n.c === "\\")) { push({ lit: n.c }); k++ }
        else push({ lit: "\\" })
      } else if (c === "$" || c === "`") {
        throw new Error("'" + c + "' inside double quotes at position " + a.at + ": nothing expands without a shell; use single quotes for a literal '" + c + "'")
      } else push({ lit: c })
    } else if (c === " " || c === "\t") {
      if (word !== null) { words.push(word); word = null }
    } else if (c === "'" || c === '"') {
      quote = { q: c, at: a.at }
      if (word === null) word = []
    } else if (c === "\\") {
      var next = atoms[k]
      if (!next) throw new Error("trailing backslash at position " + a.at)
      if (next.field) push({ field: true })
      else { lineBreak(next); push({ lit: next.c }) }
      k++
    } else if (METACHARS.indexOf(c) >= 0) {
      throw new Error("'" + c + "' at position " + a.at + ": " + NO_SHELL)
    } else push({ lit: c })
  }
  if (quote) throw new Error("unterminated " + (quote.q === "'" ? "single" : "double") + " quote at position " + quote.at)
  if (word !== null) words.push(word)
  var program = words.length ? words[0] : []
  if (program.some(function (p) { return p.field })) throw new Error(VALUE_PROGRAM)
  var name = program.map(function (p) { return p.lit || "" }).join("")
  if (BLANK_RE.test(name)) throw new Error(BLANK_PROGRAM)
  return null
}

// Port of check_command: a v2 command.run with a placeholder is an argv command (no shell); without one it is a
// shell line and only needs well-formed braces.
function commandError(run) {
  if (run.indexOf("\0") >= 0) return NUL_BYTE
  try { return hasPlaceholder(run) ? argvError(run) : null } catch (e) { return e.message }
}

// ---- `when` / `if` expressions: a parse-only port of tokenize + Parser in deck/src/template.rs.

function exprTokens(s) {
  var chars = Array.from(s)
  var toks = []
  var i = 0
  while (i < chars.length) {
    var c = chars[i]
    var start = i
    var next = chars[i + 1]
    if (/\s/.test(c)) i++
    else if (c === "(") { toks.push({ at: start, t: "(" }); i++ }
    else if (c === ")") { toks.push({ at: start, t: ")" }); i++ }
    else if (c === "=" && next === "=") { toks.push({ at: start, t: "op" }); i += 2 }
    else if (c === "!" && next === "=") { toks.push({ at: start, t: "op" }); i += 2 }
    else if (c === "<" || c === ">") { toks.push({ at: start, t: "op" }); i += next === "=" ? 2 : 1 }
    else if (c === "'") {
      var j = i + 1
      while (j < chars.length && chars[j] !== "'") j++
      if (j >= chars.length) return { error: "unterminated string at position " + start }
      toks.push({ at: start, t: "str" })
      i = j + 1
    } else if (/[0-9]/.test(c) || (c === "-" && next !== undefined && /[0-9]/.test(next))) {
      var k = i + 1
      while (k < chars.length && (/[0-9]/.test(chars[k]) || chars[k] === ".")) k++
      var text = chars.slice(i, k).join("")
      if (!/^-?[0-9]+(\.[0-9]*)?$/.test(text)) return { error: "bad number '" + text + "' at position " + start }
      toks.push({ at: start, t: "num" })
      i = k
    } else if (/[A-Za-z_]/.test(c)) {
      var m = i + 1
      while (m < chars.length && /[A-Za-z0-9_.\-]/.test(chars[m])) m++
      toks.push({ at: start, t: "id", w: chars.slice(i, m).join("") })
      i = m
    } else return { error: "unexpected '" + c + "' at position " + start }
  }
  return { toks: toks, end: chars.length }
}

// Returns an error message, or null when the expression parses.
function exprError(s) {
  if (typeof s !== "string") return "must be text"
  if (utf8Length(s) > MAX_EXPR_LEN) return "expression longer than " + MAX_EXPR_LEN + " bytes"
  var tk = exprTokens(s)
  if (tk.error) return tk.error
  var toks = tk.toks
  var pos = 0
  var depth = 0
  var here = function () { return pos < toks.length ? toks[pos].at : tk.end }
  var keyword = function (kw) { return pos < toks.length && toks[pos].t === "id" && toks[pos].w === kw }
  var enter = function () {
    depth++
    if (depth > MAX_EXPR_DEPTH) return "nested too deeply at position " + here()
    return null
  }
  var isLit = function (t) { return t && (t.t === "num" || t.t === "str" || (t.t === "id" && (t.w === "true" || t.w === "false" || t.w === "null"))) }
  var literal = function () {
    if (!isLit(toks[pos])) return "expected a literal or field at position " + here()
    pos++
    return null
  }
  var orE, andE, notE, cmpE
  orE = function () {
    var e = andE()
    if (e) return e
    while (keyword("or")) { pos++; e = andE(); if (e) return e }
    return null
  }
  andE = function () {
    var e = notE()
    if (e) return e
    while (keyword("and")) { pos++; e = notE(); if (e) return e }
    return null
  }
  notE = function () {
    if (keyword("not")) {
      pos++
      var d = enter()
      if (d) return d
      var e = notE()
      if (e) return e
      depth--
      return null
    }
    return cmpE()
  }
  cmpE = function () {
    var at = here()
    var t = toks[pos]
    if (t && t.t === "(") {
      pos++
      var d = enter()
      if (d) return d
      var e = orE()
      if (e) return e
      depth--
      if (!(toks[pos] && toks[pos].t === ")")) return "expected ')' at position " + here()
      pos++
      return null
    }
    if (t && t.t === "id" && (t.w === "true" || t.w === "false" || t.w === "null")) return literal()
    if (t && t.t === "id" && t.w !== "and" && t.w !== "or" && t.w !== "not") {
      pos++
      if (toks[pos] && toks[pos].t === "op") {
        pos++
        // The right side may be another field (`state.a == input.b`), only `state.*` / `input.*`: a bare word there
        // is an unquoted string (a typo), refused as before.
        var r = toks[pos]
        if (r && r.t === "id" && (r.w.indexOf("state.") === 0 || r.w.indexOf("input.") === 0)) { pos++; return null }
        return literal()
      }
      return null
    }
    if (t && (t.t === "num" || t.t === "str")) return literal()
    return "expected a field or value at position " + at
  }
  var err = orE()
  if (err) return err
  if (pos < toks.length) return "unexpected input at position " + here()
  return null
}

// ---- actions

// `v2` is true for schema v2 documents. `seqDepth` counts enclosing sequences; `step` marks a direct step.
// `skipWindow` leaves a hotkey's `window` unchecked: in deck.json a window problem refuses only its control
// (slotWindowError), never the document (check_deck_action in deck/src/config.rs).
function actionErrorIn(a, v2, seqDepth, step, skipWindow) {
  if (!isObject(a)) return "action must be an object"
  var needsV2 = function (name) { return v2 ? null : name + " action needs version 2" }
  var inner
  if (a.type === "command") {
    if (typeof a.run !== "string" || !a.run.trim()) return "command action has an empty 'run'"
    if (v2) {
      inner = commandError(a.run)
      if (inner) return "command 'run': " + inner
    }
    return null
  }
  if (a.type === "page") {
    return (isInt(a.to) && a.to >= 0) || a.to === "next" || a.to === "prev" ? null
      : "page action 'to' must be N, \"next\" or \"prev\", got " + JSON.stringify(a.to)
  }
  if (a.type === "gato") {
    if (typeof a.method !== "string" || !WORD.test(a.method)) return "gato method '" + a.method + "' must be a plain identifier"
    if (a.args !== undefined && !Array.isArray(a.args)) return "gato args must be a list"
    return null
  }
  if (a.type === "hotkey") {
    // Unknown keys are ignored, as in 0.3.0 (hotkeyWarnings reports them).
    // `"window": null` counts as absent, as in the daemon.
    if (a.window != null && typeof a.window !== "string" && !skipWindow) return "hotkey 'window' must be text"
    inner = hotkeyKeysError(a.keys, v2)
    if (inner) return inner
    if (a.window == null || skipWindow) return null
    if (!v2) return "hotkey 'window' needs version 2"
    return hotkeyWindowError(a.window)
  }
  // `"var": null` counts as absent (a classic toggle), as in the daemon, and so does a `var` next to
  // `if`/`then`/`else` (ignored, with a warning: actionWarnings).
  var classic = a.if !== undefined || a.then !== undefined || a.else !== undefined
  if (a.type === "set" || a.type === "add" || (a.type === "toggle" && a.var != null && !classic)) return varActionError(a, needsV2)
  if (a.type === "http") return httpActionError(a, v2)
  if (a.type === "obs") return obsActionError(a, v2)
  if (a.type === "toggle") {
    if (a.if === undefined) return "toggle needs 'if' with 'then' and 'else', or 'var'"
    inner = needsV2("toggle")
    if (inner) return inner
    inner = exprError(a.if)
    if (inner) return "toggle 'if': " + inner
    inner = actionErrorIn(a.then, v2, seqDepth, false, skipWindow)
    if (inner) return "toggle 'then': " + inner
    inner = actionErrorIn(a.else, v2, seqDepth, false, skipWindow)
    return inner ? "toggle 'else': " + inner : null
  }
  if (a.type === "sequence") {
    inner = needsV2("sequence")
    if (inner) return inner
    if (!Array.isArray(a.steps)) return "sequence 'steps' must be a list"
    if (seqDepth + 1 > MAX_SEQUENCE_DEPTH) return "sequences nest at most " + MAX_SEQUENCE_DEPTH + " deep"
    for (var i = 0; i < a.steps.length; i++) {
      inner = actionErrorIn(a.steps[i], v2, seqDepth + 1, true, skipWindow)
      if (inner) return inner
    }
    if (seqDepth === 0) {
      var total = totalWait(a)
      if (total > MAX_SEQUENCE_WAIT_MS) return "sequence waits " + total + " ms in total, above " + MAX_SEQUENCE_WAIT_MS
    }
    return null
  }
  if (a.type === "wait") {
    inner = needsV2("wait")
    if (inner) return inner
    if (!(isInt(a.ms) && a.ms >= 0)) return "wait 'ms' must be a whole number of milliseconds"
    return step ? null : "wait is only valid inside a sequence's steps"
  }
  if (a.type === "back") return needsV2("back")
  if (a.type === "block") {
    inner = needsV2("block")
    if (inner) return inner
    return a.input === undefined || a.input === null || typeof a.input === "string" ? null : "block 'input' must be text"
  }
  return "unknown action type '" + a.type + "'"
}

// Mirrors var_action + check_action in deck/src/config.rs: shape first, then version 2, then the name and value.
function varActionError(a, needsV2) {
  var kind = a.type
  if (kind === "toggle") {
    if (typeof a.var !== "string") return "toggle 'var' must be text"
  } else if (typeof a.var !== "string") {
    return kind + " needs a text 'var'"
  }
  if (kind === "set" && a.value === undefined) return "set needs a 'value'"
  if (kind === "add" && !(typeof a.by === "number" && isFinite(a.by))) return "add 'by' must be a number"
  var inner = needsV2(kind)
  if (inner) return inner
  inner = varNameTemplateError(a.var)
  if (inner) return kind + " 'var': " + inner
  if (kind === "set") {
    inner = varValueError(a.value)
    if (inner) return "set 'value': " + inner
  }
  return null
}

// A variable action's `var` is a template of {input.…} values only; without a placeholder it must already be a
// name (check_name_template in deck/src/vars.rs).
function varNameTemplateError(tpl) {
  var atoms
  try { atoms = templateAtoms(tpl) } catch (e) { return e.message }
  var fields = atoms.filter(function (a) { return a.field === true })
  if (!fields.length) return varNameError(tpl)
  if (fields.some(function (f) { return f.path.indexOf("input.") !== 0 })) return "var name '" + tpl + "' may only use {input.…} values"
  return null
}

function varNameError(name) {
  return VAR_NAME.test(name) ? null : "var name '" + name + "' must match [a-z0-9_.-]{1,64}"
}

function varValueError(v) {
  if (typeof v === "boolean" || (typeof v === "number" && isFinite(v))) return null
  if (typeof v === "string") return utf8Length(v) <= MAX_VAR_VALUE_BYTES ? null : "var value is longer than " + MAX_VAR_VALUE_BYTES + " bytes"
  return "var value must be true, false, a number or text"
}

// Mirrors http_action + check_http in deck/src/config.rs for deck.json (the url must be written out in full):
// shape first, then version 2, then the url, headers and body.
var HTTP_KEYS = ["type", "method", "url", "headers", "body"]
var HTTP_HEADER_NAME = /^[A-Za-z0-9!#$%&'*+.^_`|~-]+$/
// Headers an http action may not set (HTTP_RESERVED_HEADERS in deck/src/config.rs), lower case.
var HTTP_RESERVED_HEADERS = ["host", "content-length", "transfer-encoding"]

// Code point ranges Rust's `{:?}` writes as \u{…}: controls, invisible spaces and format characters,
// combining marks, surrogates, private use and noncharacters. The shell's JavaScript engine has no \p{…}
// classes, so this is a table of the ones people paste by accident; rarer ones (combining marks of other
// scripts, unassigned code points) show raw here and escaped in the daemon.
var RUST_CHAR_ESCAPED = [
  [0x00, 0x1f], [0x7f, 0xa0], [0xad, 0xad], [0x300, 0x36f], [0x1680, 0x1680], [0x1ab0, 0x1aff], [0x1dc0, 0x1dff],
  [0x2000, 0x200f], [0x2028, 0x202f], [0x205f, 0x206f], [0x20d0, 0x20ff], [0x3000, 0x3000], [0xd800, 0xf8ff],
  [0xfe00, 0xfe0f], [0xfe20, 0xfe2f], [0xfeff, 0xfeff], [0xfff0, 0xfffb], [0xfffe, 0xffff], [0xe0000, 0xe0fff],
  [0xf0000, 0x10ffff]
]

// Rust's `{:?}` of one char (one code point), for the characters a URL check can name.
function rustCharDebug(c) {
  var esc = { "\t": "\\t", "\r": "\\r", "\n": "\\n", "\0": "\\0", "'": "\\'", "\\": "\\\\" }
  if (esc[c] !== undefined) return "'" + esc[c] + "'"
  var code = c.codePointAt(0)
  if (RUST_CHAR_ESCAPED.some(function (r) { return code >= r[0] && code <= r[1] })) return "'\\u{" + code.toString(16) + "}'"
  return "'" + c + "'"
}

// A private or loopback dotted-quad IPv4 address, strictly written (Ipv4Addr::from_str + private_v4 in deck/src/lan.rs).
function privateV4(host) {
  var m = /^(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})$/.exec(host)
  if (!m) return false
  var o = m.slice(1).map(Number)
  if (o.some(function (x) { return x > 255 })) return false
  return o[0] === 127 || o[0] === 10 || (o[0] === 172 && o[1] >= 16 && o[1] <= 31) || (o[0] === 192 && o[1] === 168) ||
    (o[0] === 169 && o[1] === 254)
}

function validV6(host) {
  try { new URL("http://[" + host + "]/"); return true } catch (e) { return false }
}

// is_lan_host in deck/src/lan.rs: localhost, a private IPv4 literal other than the cloud metadata address,
// IPv6 loopback or a <labels>.local name.
function lanHost(host) {
  if (host === "localhost" || (privateV4(host) && host !== "169.254.169.254")) return true
  if (host.indexOf(":") >= 0) {
    try { return new URL("http://[" + host + "]/").hostname === "[::1]" } catch (e) { return false }
  }
  if (host.length > 253 || host.slice(-6) !== ".local") return false
  var stem = host.slice(0, -6)
  return stem.length > 0 && stem.split(".").every(function (l) {
    return /^[a-z0-9-]{1,63}$/.test(l) && l[0] !== "-" && l[l.length - 1] !== "-"
  })
}

// parse_url in deck/src/scope.rs, as the reason only (the daemon cuts the url off its errors).
function urlError(url) {
  var chars = Array.from(url)
  for (var i = 0; i < chars.length; i++) {
    var c = chars[i], code = c.codePointAt(0)
    if (code <= 0x20 || code >= 0x7f || "\\\"<>{}|^`".indexOf(c) >= 0) return "character " + rustCharDebug(c) + " is not allowed"
  }
  var at = url.indexOf("://")
  if (at < 0) return "not a URL"
  var scheme = url.slice(0, at).toLowerCase()
  if (scheme !== "https" && scheme !== "http") return "only https URLs are allowed"
  var rest = url.slice(at + 3)
  var cut = rest.search(/[\/?#]/)
  var authority = cut < 0 ? rest : rest.slice(0, cut)
  if (authority.indexOf("@") >= 0) return "user names in URLs are not allowed"
  var host, port = null
  if (authority[0] === "[") {
    var close = authority.indexOf("]")
    if (close < 0) return "bad IPv6 host"
    host = authority.slice(1, close)
    if (!validV6(host)) return "bad IPv6 host"
    var after = authority.slice(close + 1)
    if (after !== "") {
      if (after[0] !== ":") return "bad port"
      port = after.slice(1)
    }
  } else {
    var colon = authority.indexOf(":")
    host = colon < 0 ? authority : authority.slice(0, colon)
    if (colon >= 0) port = authority.slice(colon + 1)
  }
  host = host.toLowerCase()
  if (!host) return "no host"
  if (host.indexOf(":") < 0 && !/^[a-z0-9.-]+$/.test(host)) return "bad host"
  if (port !== null && !(/^\+?[0-9]+$/.test(port) && Number(port) >= 1 && Number(port) <= 65535)) return "bad port"
  if (scheme === "http" && !lanHost(host)) return "plain http is only allowed to hosts on your network"
  return null
}
function httpActionError(a, v2) {
  var keys = Object.keys(a)
  for (var i = 0; i < keys.length; i++) if (HTTP_KEYS.indexOf(keys[i]) < 0) return "http: unknown key '" + keys[i] + "'"
  if (a.method !== "POST" && a.method !== "PUT") return "http 'method' must be POST or PUT"
  if (typeof a.url !== "string") return "http needs a text 'url'"
  var headers = []
  if (a.headers !== undefined && a.headers !== null) {
    if (!isObject(a.headers)) return "http 'headers' must be an object of text values"
    var names = Object.keys(a.headers)
    for (i = 0; i < names.length; i++) {
      if (typeof a.headers[names[i]] !== "string") return "http 'headers' must be an object of text values"
      headers.push([names[i], a.headers[names[i]]])
    }
  }
  if (!v2) return "http action needs version 2"
  if (/[\r\n\0]/.test(a.url)) return "http 'url' must be one line"
  var atoms
  try { atoms = templateAtoms(a.url) } catch (e) { return "http 'url': " + e.message }
  if (atoms.some(function (x) { return x.field === true })) return "http 'url' in deck.json must be written out in full (no placeholders)"
  var lower = a.url.trimStart().toLowerCase()
  if (lower.indexOf("https://") !== 0 && lower.indexOf("http://") !== 0) return "http 'url' must start with https:// or http://"
  var inner = urlError(atoms.map(function (x) { return x.c }).join(""))
  if (inner) return "http 'url': " + inner
  for (i = 0; i < headers.length; i++) {
    var name = headers[i][0], value = headers[i][1]
    if (!HTTP_HEADER_NAME.test(name)) return "http: bad header name '" + name + "'"
    if (HTTP_RESERVED_HEADERS.indexOf(name.toLowerCase()) >= 0) return "http: header '" + name + "' is set by the request itself"
    if (/[\r\n\0]/.test(value)) return "http: header '" + name + "' must be one line"
    inner = httpTemplateError("http header '" + name + "'", value)
    if (inner) return inner
  }
  if (a.body !== undefined && a.body !== null) {
    var strings = []
    var collect = function (v) {
      if (typeof v === "string") strings.push(v)
      else if (Array.isArray(v)) v.forEach(collect)
      else if (isObject(v)) Object.keys(v).forEach(function (k) { collect(v[k]) })
    }
    collect(a.body)
    for (i = 0; i < strings.length; i++) {
      inner = httpTemplateError("http 'body'", strings[i])
      if (inner) return inner
    }
    var written = typeof a.body === "string" ? a.body : JSON.stringify(a.body)
    if (utf8Length(written) > MAX_HTTP_BODY_BYTES) return "http 'body' is over " + (MAX_HTTP_BODY_BYTES / 1024) + " KiB"
  }
  return null
}

// The requests an obs action may send, with the data fields each needs (REQUESTS in deck/src/obs/mod.rs).
var OBS_REQUESTS = [
  ["SetCurrentProgramScene", [["sceneName", "text"]]],
  ["ToggleStream", []], ["ToggleRecord", []], ["StartStream", []], ["StopStream", []], ["StartRecord", []], ["StopRecord", []],
  ["ToggleInputMute", [["inputName", "text"]]],
  ["SetStudioModeEnabled", [["studioModeEnabled", "bool"]]]
]
var OBS_KEYS = ["type", "request", "data"]
var MAX_OBS_DATA_TEXT = 256

// Mirrors obs_action + check_obs in deck/src/config.rs: shape first, then version 2, then the request's data.
function obsActionError(a, v2) {
  var keys = Object.keys(a)
  for (var i = 0; i < keys.length; i++) if (OBS_KEYS.indexOf(keys[i]) < 0) return "obs: unknown key '" + keys[i] + "'"
  var entry = null
  for (i = 0; i < OBS_REQUESTS.length; i++) if (OBS_REQUESTS[i][0] === a.request) entry = OBS_REQUESTS[i]
  if (!entry) return "obs 'request' must be one of " + OBS_REQUESTS.map(function (r) { return r[0] }).join(", ")
  var data = a.data === undefined || a.data === null ? {} : a.data
  if (!isObject(data)) return "obs 'data' must be an object"
  if (!v2) return "obs action needs version 2"
  var fields = entry[1]
  var names = Object.keys(data)
  for (i = 0; i < names.length; i++) {
    if (!fields.some(function (f) { return f[0] === names[i] })) return "obs " + entry[0] + ": unknown 'data." + names[i] + "'"
  }
  for (i = 0; i < fields.length; i++) {
    var name = fields[i][0], kind = fields[i][1], what = "obs 'data." + name + "'"
    if (!(name in data)) return "obs " + entry[0] + " needs 'data." + name + "'"
    var v = data[name], tpl
    if (kind === "text") {
      if (typeof v !== "string" || !v.trim()) return what + " must be non-empty text"
      tpl = v
    } else {
      if (typeof v === "boolean") continue
      if (typeof v !== "string" || v.indexOf("{") < 0) return what + " must be true, false or an {input.…} value"
      tpl = v
    }
    var atoms
    try { atoms = templateAtoms(tpl) } catch (e) { return what + ": " + e.message }
    if (atoms.some(function (x) { return x.field === true && x.path.indexOf("input.") !== 0 })) return what + " may only use {input.…} values"
    if (utf8Length(tpl) > MAX_OBS_DATA_TEXT) return what + " is longer than " + MAX_OBS_DATA_TEXT + " bytes"
  }
  return null
}

// local_name in deck/src/lan.rs: <labels>.local, lower case.
function localName(host) {
  if (host.length > 253 || host.slice(-6) !== ".local") return false
  var stem = host.slice(0, -6)
  return stem.length > 0 && stem.split(".").every(function (l) {
    return /^[a-z0-9-]{1,63}$/.test(l) && l[0] !== "-" && l[l.length - 1] !== "-"
  })
}

// check_host_value in deck/src/lan.rs: a LAN host written as a bare host. The reason, or null.
function hostValueError(value) {
  var host = value.trim().toLowerCase()
  if (!host) return "is empty"
  if (host.indexOf("@") >= 0) return "'" + value + "' must not have a user name"
  if (host.indexOf(":") >= 0 || host.indexOf("[") >= 0) {
    return "'" + value + "' must be a bare host: no port, no IPv6 address (the URL carries the port)"
  }
  if (!/^[A-Za-z0-9.-]+$/.test(host)) return "'" + value + "' is not a host name"
  if (host === "169.254.169.254") return "'" + value + "' is the cloud metadata address, which is never allowed"
  if (host === "localhost" || privateV4(host) || localName(host)) return null
  return "'" + value + "' must be on your network: localhost, a private IPv4 address " +
    "(10.x, 172.16-31.x, 192.168.x, 169.254.x, 127.x) or a .local name"
}

var OBS_PARAMS = ["host", "port", "password", "input"]
var OBS_INPUT_TEXT = "obs 'input' must be non-empty text"
var OBS_PORT_RANGE = "obs 'port' must be a whole number from 1 to 65535"
var OBS_PASSWORD_FORM = "obs 'password' must be {input.<name>}, an input set to secret:<name>"

function obsPortError(text) {
  var t = String(text).trim()
  return /^\+?[0-9]+$/.test(t) && Number(t) >= 1 && Number(t) <= 65535 ? null : OBS_PORT_RANGE
}

// Mirrors validate_params("obs") in deck/src/sources/mod.rs and deck/src/obs/mod.rs for a block's state params
// (`use` and `background` already taken out): every string is a valid template, then the obs rules.
function obsParamsError(params) {
  var names = Object.keys(params), i, inner
  for (i = 0; i < names.length; i++) {
    var strings = []
    var collect = function (v) {
      if (typeof v === "string") { if (v.indexOf("{") >= 0) strings.push(v) }
      else if (Array.isArray(v)) v.forEach(collect)
      else if (isObject(v)) Object.keys(v).forEach(function (k) { collect(v[k]) })
    }
    collect(params[names[i]])
    for (var j = 0; j < strings.length; j++) {
      inner = templateError(strings[j])
      if (inner) return "obs '" + names[i] + "': " + inner
    }
  }
  for (i = 0; i < names.length; i++) {
    if (OBS_PARAMS.indexOf(names[i]) < 0) return "obs: unknown param '" + names[i] + "' (use " + OBS_PARAMS.join(", ") + ")"
  }
  var placeholders = function (name, tpl) {
    var fields = templateAtoms(tpl).filter(function (x) { return x.field === true })
    if (fields.some(function (x) { return x.path.indexOf("input.") !== 0 })) return { error: "obs '" + name + "' may only use {input.…} values" }
    return { any: fields.length > 0 }
  }
  var r
  if (params.host !== undefined) {
    if (typeof params.host !== "string") return "obs: 'host' must be text"
    r = placeholders("host", params.host)
    if (r.error) return r.error
    if (!r.any) {
      inner = hostValueError(params.host)
      if (inner) return "obs 'host' " + inner
    }
  }
  if (params.port !== undefined) {
    if (typeof params.port === "number") {
      if (!isInt(params.port)) return OBS_PORT_RANGE
      inner = obsPortError(params.port)
      if (inner) return inner
    } else if (typeof params.port === "string") {
      r = placeholders("port", params.port)
      if (r.error) return r.error
      if (!r.any) {
        inner = obsPortError(params.port)
        if (inner) return inner
      }
    } else {
      return OBS_PORT_RANGE
    }
  }
  if (params.input !== undefined) {
    if (typeof params.input !== "string" || !params.input.trim()) return OBS_INPUT_TEXT
    r = placeholders("input", params.input)
    if (r.error) return r.error
    if (utf8Length(params.input) > MAX_OBS_DATA_TEXT) return "obs 'input' is longer than " + MAX_OBS_DATA_TEXT + " bytes"
  }
  if (params.password !== undefined) {
    if (typeof params.password !== "string" || !/^\{input\.[A-Za-z0-9_-]+\}$/.test(params.password.trim())) return OBS_PASSWORD_FORM
  }
  return null
}

// A template in an `http` action: valid, and {input.…} values only (check_http_template in deck/src/config.rs).
function httpTemplateError(what, tpl) {
  var atoms
  try { atoms = templateAtoms(tpl) } catch (e) { return what + ": " + e.message }
  if (atoms.some(function (x) { return x.field === true && x.path.indexOf("input.") !== 0 })) return what + " may only use {input.…} values"
  return null
}

// Sum of every `wait` below an action (both toggle branches count, like the daemon).
function totalWait(a) {
  if (!isObject(a)) return 0
  if (a.type === "wait") return isInt(a.ms) ? a.ms : 0
  if (a.type === "sequence" && Array.isArray(a.steps)) return a.steps.reduce(function (n, x) { return n + totalWait(x) }, 0)
  if (a.type === "toggle") return totalWait(a.then) + totalWait(a.else)
  return 0
}

// Validate one action (null/undefined means "no action"). `v2` defaults to false: schema v1 rules.
function actionError(a, v2) {
  if (a === null || a === undefined) return null
  return actionErrorIn(a, v2 === true, 0, false, false)
}

// An action in deck.json as part of the document: a hotkey `window` problem is left out (check_deck_action).
function deckActionError(a, v2) {
  if (a === null || a === undefined) return null
  return actionErrorIn(a, v2 === true, 0, false, true)
}

// The deck.json fields of a control ("keys", "dials", "strip", "pedals") that hold actions, in the daemon's order
// (mark_window_errors in deck/src/config.rs): the named fields, then `on` by event name.
function slotActions(control, value) {
  var named = { keys: ["action"], dials: ["cw", "ccw", "press", "release"], strip: [], pedals: ["press", "release"] }[control] || []
  var out = named.filter(function (f) { return value[f] != null }).map(function (f) { return [f, value[f]] })
  if (isObject(value.on)) Object.keys(value.on).sort().forEach(function (e) { out.push(["on '" + e + "'", value.on[e]]) })
  return out
}

// The first hotkey `window` problem in a control's own actions, as "<field>: <problem>" (null: none). It makes the
// control an error (the daemon's ! face), never the document (ruling F11). Meant for a slot that validates.
function slotWindowError(control, value, v2) {
  if (!isObject(value)) return null
  var fields = slotActions(control, value)
  for (var i = 0; i < fields.length; i++) {
    var strict = actionError(fields[i][1], v2 === true)
    if (strict && !deckActionError(fields[i][1], v2 === true)) return fields[i][0] + ": " + strict
  }
  return null
}

// The `on` inputs each control fires, by deck.json map name (ControlKind::inputs in deck/src/block.rs).
var CONTROL_INPUTS = {
  keys: { word: "key", inputs: ["press", "release", "hold", "double"] },
  dials: { word: "dial", inputs: ["cw", "ccw", "press", "release"] },
  strip: { word: "strip", inputs: ["tap", "swipe-left", "swipe-right"] },
  pedals: { word: "pedal", inputs: ["press", "release"] }
}

// A control's `use` / `with` / `on` fields (schema v2; a v1 document must not have them). `control` is the
// deck.json map ("keys", "dials", "strip", "pedals"): each `on` event must be one of its inputs.
function blockUseError(value, v2, control) {
  var present = function (v) { return v !== undefined && v !== null }
  if (!v2) {
    if (present(value.use)) return "'use' needs version 2"
    if (present(value.with) && !(isObject(value.with) && !Object.keys(value.with).length)) return "'with' needs version 2"
    if (present(value.on) && !(isObject(value.on) && !Object.keys(value.on).length)) return "'on' needs version 2"
    return null
  }
  if (present(value.use) && (typeof value.use !== "string" || !/^[a-z0-9-]+$/.test(value.use))) {
    return "block name '" + value.use + "' must match [a-z0-9-]+"
  }
  if (present(value.with) && !isObject(value.with)) return "'with' must be an object"
  if (present(value.on)) {
    if (!isObject(value.on)) return "'on' must be an object"
    var events = Object.keys(value.on)
    var kind = CONTROL_INPUTS[control]
    for (var i = 0; i < events.length; i++) {
      if (kind && kind.inputs.indexOf(events[i]) < 0) {
        return "on '" + events[i] + "' is not an input of a " + kind.word + " (use " + kind.inputs.join(", ") + ")"
      }
      var e = actionErrorIn(value.on[events[i]], v2, 0, false, true)
      if (e) return "on '" + events[i] + "': " + e
    }
  }
  return null
}

// `glyph:` and `file:` candidates; v2 adds `asset:` (a file in the key's block folder) and `url:` (an https image
// through the art cache), so only a key that uses a block (`inBlock`) may name one. A deck.json icon is never
// templated, so a `url:` must be an https:// address. Mirrors check_icon in deck/src/config.rs.
function iconError(s, v2, inBlock) {
  if (typeof s !== "string") return "icon must be text"
  var parts = s.split("|")
  for (var i = 0; i < parts.length; i++) {
    var c = parts[i].trim()
    var asset = v2 === true && c.indexOf("asset:") === 0
    var url = v2 === true && c.indexOf("url:") === 0
    if (asset && inBlock !== true) return "asset: icons only work in blocks"
    if (url && inBlock !== true) return "url: icons only work in blocks"
    if (url) {
      var rest = c.slice(4).trim()
      if (rest.indexOf("https://") !== 0) return "url: icon '" + c + "' must be an https:// address"
    }
    if (!(c.indexOf("glyph:") === 0 || c.indexOf("file:") === 0 || asset || url)) {
      return "icon candidate '" + c + "' must start with " + (v2 === true ? "glyph:, file:, asset: or url:" : "glyph: or file:")
    }
  }
  return null
}

// `v2`: the run line is a shell line (`{{` only, no placeholder); a v1 one runs verbatim.
function sourceError(src, v2) {
  if (src === null || src === undefined) return null
  if (!isObject(src)) return "live source must be an object"
  // A v1 deck ignores them, as 0.3.0 did (sourceWarnings says so); null is absent, as in the daemon.
  if (v2 === true && src.per_control != null) return "live source: 'per_control' only works in a block's program state"
  if (v2 === true && src.background != null) return "live source: 'background' only works in a block's state"
  if (typeof src.run !== "string" || !src.run.trim()) return "live source has an empty 'run'"
  if (v2 === true) {
    var inner = shellLineError(src.run)
    if (inner) return "source 'run': " + inner
  }
  if (src.every !== undefined && !(isInt(src.every) && src.every >= 1)) return "live source 'every' must be a whole number of seconds, at least 1"
  return null
}

// Validate one slot object for a control ("keys", "dials", "strip", "pedals"). Returns error strings.
function slotErrors(control, value, where, v2) {
  var errs = []
  if (!isObject(value)) return [where + ": must be an object (delete the slot instead of null)"]
  var check = function (field, err) { if (err) errs.push(where + " " + field + ": " + err) }
  var act = function (a) { return deckActionError(a, v2 === true) }
  var blockErr = blockUseError(value, v2 === true, control)
  if (blockErr) errs.push(where + ": " + blockErr)
  if (control === "keys") {
    if (value.icon !== null && value.icon !== undefined) check("icon", iconError(value.icon, v2 === true, typeof value.use === "string"))
    if (value.label !== null && value.label !== undefined && typeof value.label !== "string") check("label", "must be text")
    if (value.color !== null && value.color !== undefined && !isHexColour(value.color)) check("colour", "'" + value.color + "' is not #rgb or #rrggbb")
    check("action", act(value.action))
    check("source", sourceError(value.source, v2 === true))
  } else if (control === "dials") {
    ;["cw", "ccw", "press", "release"].forEach(function (f) { check(f, act(value[f])) })
  } else if (control === "pedals") {
    ;["press", "release"].forEach(function (f) { check(f, act(value[f])) })
  }
  return errs
}

// Validate a whole document ({ version, decks, handBack? }). Returns an array of messages; [] means valid.
// A deck or page name holds at most 64 characters (code points, as the daemon counts; config.rs MAX_NAME_CHARS).
var MAX_NAME_CHARS = 64
function nameTooLong(name) {
  return typeof name === "string" && Array.from(name).length > MAX_NAME_CHARS
}

function validateDocument(doc) {
  var errs = []
  if (!isObject(doc)) return ["deck.json must be an object"]
  if (!isInt(doc.version) || doc.version < MIN_SCHEMA_VERSION || doc.version > SCHEMA_VERSION) {
    errs.push("unsupported version " + doc.version + " (expected " + MIN_SCHEMA_VERSION + " to " + SCHEMA_VERSION + ")")
  }
  var v2 = isInt(doc.version) && doc.version >= 2
  if (doc.handBack !== undefined && doc.handBack !== null && typeof doc.handBack !== "string") errs.push("handBack must be text")
  if (doc.decks !== undefined && !isObject(doc.decks)) return errs.concat(["decks must be an object"])
  var decks = doc.decks || {}
  Object.keys(decks).forEach(function (serial) {
    var deck = decks[serial]
    var who = "deck " + serial
    if (!serial) { errs.push("empty deck serial"); return }
    if (!isObject(deck)) { errs.push(who + ": must be an object"); return }
    if (deck.name !== undefined && deck.name !== null && typeof deck.name !== "string") errs.push(who + ": name must be text")
    else if (nameTooLong(deck.name)) errs.push(who + ": name is over " + MAX_NAME_CHARS + " characters")
    if (deck.brightness !== undefined && deck.brightness !== null && !(isInt(deck.brightness) && deck.brightness >= 0 && deck.brightness <= 100)) {
      errs.push(who + ": brightness must be 0 to 100")
    }
    if (deck.sleepAfterMin !== undefined && deck.sleepAfterMin !== null && !(isInt(deck.sleepAfterMin) && deck.sleepAfterMin >= 0)) {
      errs.push(who + ": sleepAfterMin must be a whole number of minutes")
    }
    if (deck.model !== undefined && deck.model !== null && !LAYOUTS.hasOwnProperty(deck.model)) errs.push(who + ": unknown model '" + deck.model + "'")
    var l = LAYOUTS.hasOwnProperty(deck.model) ? LAYOUTS[deck.model] : null
    var pages = deck.pages === undefined || deck.pages === null ? [] : deck.pages
    if (!Array.isArray(pages)) { errs.push(who + ": pages must be a list"); return }
    pages.forEach(function (page, pi) {
      var pw = who + " page " + (pi + 1)
      if (!isObject(page)) { errs.push(pw + ": must be an object"); return }
      if (page.name !== undefined && page.name !== null && typeof page.name !== "string") errs.push(pw + ": name must be text")
      else if (nameTooLong(page.name)) errs.push(pw + ": name is over " + MAX_NAME_CHARS + " characters")
      if (page.apps !== undefined && page.apps !== null) {
        if (!Array.isArray(page.apps) || page.apps.some(function (x) { return typeof x !== "string" })) errs.push(pw + ": 'apps' must be a list of window classes")
        else if (!v2 && page.apps.length) errs.push(pw + ": 'apps' needs version 2")
      }
      ;["keys", "dials", "strip", "pedals"].forEach(function (control) {
        var map = page[control]
        if (map === undefined || map === null) return
        if (!isObject(map)) { errs.push(pw + " " + control + ": must be an object"); return }
        Object.keys(map).forEach(function (idx) {
          var where = pw + " " + control + " " + idx
          if (!isIndex(idx)) { errs.push(where + ": index must be 0 to 255"); return }
          if (l) {
            var limit = control === "keys" ? l.keys : control === "dials" ? l.dials : control === "pedals" ? l.pedals : (l.strip ? l.strip.segments : 0)
            if (Number(idx) >= limit) errs.push(where + ": outside the " + deck.model + " (" + limit + " " + control + ")")
          }
          errs = errs.concat(slotErrors(control, map[idx], where, v2))
        })
      })
    })
  })
  return errs
}

// Parse text into a validated document. Returns { ok, doc, errors }.
function parseDocument(text) {
  var doc = null
  try { doc = JSON.parse(text) } catch (e) {
    return { ok: false, doc: null, errors: ["deck.json is not valid JSON: " + e.message] }
  }
  var errors = validateDocument(doc)
  return { ok: errors.length === 0, doc: doc, errors: errors }
}

function emptyDocument() {
  return { version: SCHEMA_VERSION, decks: {} }
}

// In schema v1 a command's `run`, a hotkey's `keys` and a live source's `run` are passed to the daemon verbatim.
// In v2 they are templates where `{` opens a placeholder and `{{` is a literal `{` (a lone `}` is already literal).
function escapeBraces(text) {
  return typeof text === "string" ? text.split("{").join("{{") : text
}

function escapeAction(a) {
  if (!isObject(a)) return
  if (a.type === "command") a.run = escapeBraces(a.run)
  if (a.type === "hotkey") a.keys = escapeBraces(a.keys)
  if (a.then) escapeAction(a.then)
  if (a.else) escapeAction(a.else)
  if (Array.isArray(a.steps)) a.steps.forEach(escapeAction)
}

// The document to write for `decks`: always schema v2. When the file on disk is still v1 (`fromVersion` below 2)
// every inline string is escaped so it means the same thing as before; keys stay inline (no block conversion).
// A file that is already v2 is written as it is. Returns { version, decks, handBack? }; the input is not changed.
function documentForSave(decks, fromVersion, handBack) {
  var out = { version: SCHEMA_VERSION, decks: cloneJson(decks) || {} }
  if (handBack !== undefined) out.handBack = handBack
  if (isInt(fromVersion) && fromVersion >= SCHEMA_VERSION) return out
  Object.keys(out.decks).forEach(function (serial) {
    var deck = out.decks[serial]
    if (!isObject(deck) || !Array.isArray(deck.pages)) return
    deck.pages.forEach(function (page) {
      if (!isObject(page)) return
      Object.keys(page.keys || {}).forEach(function (i) {
        var k = page.keys[i]
        if (!isObject(k)) return
        escapeAction(k.action)
        if (isObject(k.source)) {
          k.source.run = escapeBraces(k.source.run)
          // Ignored in v1, refused on an inline source in v2 (escape_v1 in deck/src/cli/deckfile.rs).
          delete k.source.per_control
          delete k.source.background
        }
      })
      ;["dials", "pedals"].forEach(function (control) {
        Object.keys(page[control] || {}).forEach(function (i) {
          var slot = page[control][i]
          if (!isObject(slot)) return
          ;["cw", "ccw", "press", "release"].forEach(function (f) { escapeAction(slot[f]) })
        })
      })
    })
  })
  return out
}

// ---------------------------------------------------------------------------
// Deck and page shapes

function emptyPage(name) {
  return { name: name || "Home", keys: {}, dials: {}, strip: {}, pedals: {} }
}

function emptyDeck(kind, name) {
  return {
    name: name || DEFAULT_DECK_NAME,
    brightness: DEFAULT_BRIGHTNESS,
    sleepAfterMin: 0,
    model: LAYOUTS.hasOwnProperty(kind) ? kind : "Mk2",
    pages: [emptyPage("Home")]
  }
}

// Fill the defaults the editor shows. Does not drop unknown fields (the daemon ignores them and so do we).
function normalizeDeck(deck, kind) {
  var d = cloneJson(deck) || {}
  d.name = typeof d.name === "string" && d.name ? d.name : DEFAULT_DECK_NAME
  d.brightness = isInt(d.brightness) ? d.brightness : DEFAULT_BRIGHTNESS
  d.sleepAfterMin = isInt(d.sleepAfterMin) ? d.sleepAfterMin : 0
  if (!LAYOUTS.hasOwnProperty(d.model)) d.model = kind || inferKind(d)
  d.pages = Array.isArray(d.pages) ? d.pages : []
  if (!d.pages.length) d.pages = [emptyPage("Home")]
  d.pages = d.pages.map(function (p, i) {
    var page = isObject(p) ? cloneJson(p) : {}
    page.name = typeof page.name === "string" && page.name ? page.name : "Page " + (i + 1)
    page.keys = isObject(page.keys) ? page.keys : {}
    page.dials = isObject(page.dials) ? page.dials : {}
    page.strip = isObject(page.strip) ? page.strip : {}
    page.pedals = isObject(page.pedals) ? page.pedals : {}
    return page
  })
  return d
}

// ---------------------------------------------------------------------------
// Immutable edits. Every function takes the decks map ({ serial: deck }) and returns a NEW map. The input is
// never changed, so GatoStore.set() (which compares JSON) sees a real change.

function withDeck(decks, serial, deck) {
  var next = cloneJson(decks) || {}
  next[serial] = deck
  return next
}

function removeDeck(decks, serial) {
  var next = cloneJson(decks) || {}
  delete next[serial]
  return next
}

function setDeckField(decks, serial, field, value) {
  var next = cloneJson(decks) || {}
  if (!next[serial]) return next
  next[serial][field] = value
  return next
}

function pagesOf(decks, serial) {
  var deck = decks && decks[serial]
  return deck && Array.isArray(deck.pages) ? deck.pages : []
}

function slotValue(decks, serial, p, control, idx) {
  var page = pagesOf(decks, serial)[p]
  var map = page && page[control]
  return map && map.hasOwnProperty(String(idx)) ? cloneJson(map[String(idx)]) : undefined
}

// Remap every integer `page` action target after a page moved or was removed. `map(oldIndex)` gives the new
// index. Like deck/src/cli/edit.rs `remap_targets`: every field of every control (top level, `on` overrides and
// nested `toggle` then/else and `sequence` steps). tests/fixtures/deck-v2/page-remove-remap.json pins both.
function remapTargets(decks, serial, map) {
  var next = cloneJson(decks) || {}
  var pages = next[serial] && next[serial].pages ? next[serial].pages : []
  var fix = function (a) {
    if (!a || typeof a !== "object" || Array.isArray(a)) return
    if (a.type === "page" && isInt(a.to)) a.to = map(a.to)
    fix(a.then)
    fix(a.else)
    if (Array.isArray(a.steps)) a.steps.forEach(fix)
  }
  pages.forEach(function (page) {
    ;["keys", "dials", "strip", "pedals"].forEach(function (control) {
      var nodes = page && page[control]
      if (!nodes || typeof nodes !== "object") return
      Object.keys(nodes).forEach(function (idx) {
        var node = nodes[idx]
        if (!node || typeof node !== "object") return
        ;["action", "cw", "ccw", "press", "release"].forEach(function (f) { fix(node[f]) })
        if (node.on && typeof node.on === "object" && !Array.isArray(node.on)) {
          Object.keys(node.on).forEach(function (k) { fix(node.on[k]) })
        }
      })
    })
  })
  return next
}

function addPage(decks, serial, name) {
  var next = cloneJson(decks) || {}
  if (!next[serial]) return next
  var n = next[serial].pages.length
  next[serial].pages.push(emptyPage(name || "Page " + (n + 1)))
  return next
}

function renamePage(decks, serial, p, name) {
  var next = cloneJson(decks) || {}
  var page = pagesOf(next, serial)[p]
  if (page) page.name = name
  return next
}

// Delete a page. The last page cannot be deleted. Page actions pointing at it move to the page before.
function deletePage(decks, serial, p) {
  var count = pagesOf(decks, serial).length
  if (count <= 1 || p < 0 || p >= count) return cloneJson(decks) || {}
  var next = remapTargets(decks, serial, function (i) {
    if (i === p) return Math.min(p, count - 2)
    return i > p ? i - 1 : i
  })
  next[serial].pages.splice(p, 1)
  return next
}

// Move a page from one position to another, remapping page actions so they keep pointing at the same page.
function movePage(decks, serial, from, to) {
  var count = pagesOf(decks, serial).length
  if (from === to || from < 0 || to < 0 || from >= count || to >= count) return cloneJson(decks) || {}
  var next = remapTargets(decks, serial, function (i) {
    if (i === from) return to
    if (from < to && i > from && i <= to) return i - 1
    if (from > to && i >= to && i < from) return i + 1
    return i
  })
  var moved = next[serial].pages.splice(from, 1)[0]
  next[serial].pages.splice(to, 0, moved)
  return next
}

function setSlot(decks, serial, p, control, idx, value) {
  var next = cloneJson(decks) || {}
  var page = pagesOf(next, serial)[p]
  if (!page) return next
  if (!page[control]) page[control] = {}
  if (value === null || value === undefined) delete page[control][String(idx)]
  else page[control][String(idx)] = value
  return next
}

function deleteSlot(decks, serial, p, control, idx) {
  return setSlot(decks, serial, p, control, idx, null)
}

// Merge `fields` into a slot (creating it when empty). A field set to null is removed from the slot.
function patchSlot(decks, serial, p, control, idx, fields) {
  var next = cloneJson(decks) || {}
  var page = pagesOf(next, serial)[p]
  if (!page) return next
  if (!page[control]) page[control] = {}
  var slot = page[control][String(idx)] || {}
  Object.keys(fields || {}).forEach(function (k) {
    if (fields[k] === null || fields[k] === undefined) delete slot[k]
    else slot[k] = fields[k]
  })
  page[control][String(idx)] = slot
  return next
}

// Move (or copy) a slot. A move into an occupied slot swaps the two. Source and target may be on other pages.
// `src` and `dst` are { page, control, index }.
function moveSlot(decks, serial, src, dst, copy) {
  var next = cloneJson(decks) || {}
  if (!sameSlot(src, dst)) {
    var from = slotValue(next, serial, src.page, src.control, src.index)
    var to = slotValue(next, serial, dst.page, dst.control, dst.index)
    if (from === undefined) return next
    if (copy) {
      next = setSlot(next, serial, dst.page, dst.control, dst.index, from)
    } else {
      next = setSlot(next, serial, dst.page, dst.control, dst.index, from)
      next = setSlot(next, serial, src.page, src.control, src.index, to)
    }
  }
  return next
}

function sameSlot(a, b) {
  return a.page === b.page && a.control === b.control && a.index === b.index
}

// Copy a slot into a clipboard object ({ control, value }), or null when the slot is empty.
function copySlot(decks, serial, p, control, idx) {
  var value = slotValue(decks, serial, p, control, idx)
  return value === undefined ? null : { control: control, value: value }
}

// Paste a clipboard object into a slot. Only the same kind of control can take a clip (keys to keys, ...).
function pasteSlot(decks, serial, p, control, idx, clip) {
  if (!clip || clip.control !== control) return cloneJson(decks) || {}
  return setSlot(decks, serial, p, control, idx, cloneJson(clip.value))
}

// ---------------------------------------------------------------------------
// Inspector rows: what the key/dial/strip/pedal editor shows, and how a row reads and writes its value.

// `slot` and `blocks` (from indexBlocks) are optional: without them a key shows only its inline rows. With them a
// key gets a Block row first, and a key that uses a block swaps the inline action/source rows for the block's inputs.
function inspectorRows(control, slot, blocks) {
  if (control === "keys" && slot !== undefined) return keyRows(slot || {}, blocks || {})
  return inlineRows(control)
}

function inlineRows(control) {
  if (control === "keys") return [
    { id: "icon", label: "Icon", kind: "text", hint: "glyph:X or file:PATH (.png .jpg .svg .gif); | tries the next" },
    { id: "label", label: "Label", kind: "text", hint: "" },
    { id: "color", label: "Colour", kind: "text", hint: "#rrggbb, empty for the theme" },
    { id: "action", label: "Press", kind: "action", hint: "h/l changes the type, Enter edits the value" },
    { id: "stateFrom", label: "State from", kind: "choice", hint: "h/l picks a native value" },
    { id: "source", label: "Live source", kind: "text", hint: "command that prints {title,value,text,icon,color,band,state}" },
    { id: "every", label: "Every (s)", kind: "text", hint: "seconds between live runs" }
  ]
  if (control === "dials") return [
    { id: "label", label: "Label", kind: "text", hint: "" },
    { id: "cw", label: "Turn right", kind: "action", hint: "" },
    { id: "ccw", label: "Turn left", kind: "action", hint: "" },
    { id: "press", label: "Press", kind: "action", hint: "" },
    { id: "release", label: "Release", kind: "action", hint: "" },
    { id: "valueFrom", label: "Value from", kind: "choice", hint: "" }
  ]
  if (control === "strip") return [
    { id: "label", label: "Label", kind: "text", hint: "" },
    { id: "valueFrom", label: "Value from", kind: "choice", hint: "" }
  ]
  if (control === "pedals") return [
    { id: "press", label: "Press", kind: "action", hint: "" },
    { id: "release", label: "Release", kind: "action", hint: "" }
  ]
  return []
}

function choicesFor(row) {
  return row.kind === "choice" ? [""].concat(STATE_KEYS) : []
}

// A row opens a text field (true) or cycles with h/l and Enter (false).
function rowEditsText(row) {
  return !!row && (row.kind === "text" || row.kind === "withText")
}

// Text shown for a row of a slot value.
function rowText(value, row) {
  var v = value || {}
  if (row.kind === "block") return typeof v.use === "string" && v.use ? v.use : "none"
  if (row.kind === "withText" || row.kind === "withChoice") {
    var own = isObject(v.with) && v.with.hasOwnProperty(row.input) ? v.with[row.input] : row.spec.default
    return own === undefined || own === null ? "" : String(own)
  }
  if (row.kind === "action") {
    var a = v[row.id]
    return actionType(a) === "none" ? "none" : actionType(a) + ": " + actionText(a)
  }
  if (row.id === "source") return v.source ? v.source.run : ""
  if (row.id === "every") return v.source && v.source.every !== undefined ? String(v.source.every) : (v.source ? String(DEFAULT_EVERY) : "")
  if (row.kind === "choice") return v[row.id] || ""
  return v[row.id] === null || v[row.id] === undefined ? "" : String(v[row.id])
}

// Apply a text entry to a row. Returns { ok, value, error }. An empty entry clears the field (null).
function writeRow(value, row, text) {
  var v = cloneJson(value) || {}
  var t = String(text === undefined || text === null ? "" : text).trim()
  if (row.kind === "action") return writeAction(value, row.id, t)
  if (row.kind === "withText" || row.kind === "withChoice") return writeWith(value, row.input, t, row.spec)
  if (row.id === "source") {
    if (!t) { v.source = null; return ok(v) }
    v.source = { run: t, every: v.source && isInt(v.source.every) ? v.source.every : DEFAULT_EVERY }
    return ok(v)
  }
  if (row.id === "every") {
    if (!v.source) return fail("set a live source first", value)
    if (!(isInt(Number(t)) && Number(t) >= 1 && /^[0-9]+$/.test(t))) return fail("every must be a whole number of seconds", value)
    v.source = { run: v.source.run, every: Number(t) }
    return ok(v)
  }
  if (row.id === "color") {
    if (!t) { v.color = null; return ok(v) }
    if (!isHexColour(t)) return fail("colour must be #rgb or #rrggbb", value)
    v.color = t
    return ok(v)
  }
  if (row.id === "icon") {
    if (!t) { v.icon = null; return ok(v) }
    // The editor saves version 2.
    var ie = iconError(t, true, typeof v.use === "string" && v.use !== "")
    if (ie) return fail(ie, value)
    v.icon = t
    return ok(v)
  }
  if (!t) { v[row.id] = null; return ok(v) }
  v[row.id] = t
  return ok(v)
}

// Cycle a choice row (state keys) or the action type of an action row. Returns the new slot value.
function cycleRow(value, row, dir) {
  var v = cloneJson(value) || {}
  if (row.kind === "block") return chooseBlock(v, cycle(row.choices, rowText(v, row), dir))
  if (row.kind === "withChoice") return writeWith(v, row.input, cycle(row.choices, rowText(v, row), dir), row.spec).value
  if (row.kind === "choice") {
    var list = choicesFor(row)
    var next = cycle(list, v[row.id] || "", dir)
    v[row.id] = next || null
    return v
  }
  if (row.kind === "action") {
    var type = cycle(ACTION_TYPES, actionType(v[row.id]), dir)
    v[row.id] = type === "none" ? null : defaultAction(type)
    return v
  }
  return v
}

// A harmless starting value for a type, so the slot stays valid until the user edits it.
function defaultAction(type) {
  if (type === "command") return { type: "command", run: "true" }
  if (type === "page") return { type: "page", to: 0 }
  if (type === "gato") return { type: "gato", method: "lightsRefresh" }
  if (type === "hotkey") return { type: "hotkey", keys: "F24" }
  return null
}

function actionType(a) {
  return a && typeof a === "object" && a.type ? a.type : "none"
}

function actionText(a) {
  if (!a || typeof a !== "object") return ""
  if (a.type === "command") return a.run || ""
  if (a.type === "page") return String(a.to)
  if (a.type === "gato") return [a.method].concat((a.args || []).map(String)).join(" ")
  if (a.type === "hotkey") return a.keys || ""
  return ""
}

// Build an action from typed text for the current type. Returns { ok, action, error }.
function actionFromText(type, text) {
  var t = String(text || "").trim()
  if (type === "none") return { ok: true, action: null }
  if (type === "command") {
    if (!t) return { ok: false, error: "command needs a shell command" }
    return { ok: true, action: { type: "command", run: t } }
  }
  if (type === "page") {
    if (t === "next" || t === "prev") return { ok: true, action: { type: "page", to: t } }
    if (/^[0-9]+$/.test(t)) return { ok: true, action: { type: "page", to: Number(t) } }
    return { ok: false, error: "page must be a number, next or prev" }
  }
  if (type === "gato") {
    var parts = t.split(/\s+/).filter(Boolean)
    if (!parts.length || !WORD.test(parts[0])) return { ok: false, error: "gato needs a method name such as lightsToggle" }
    var args = parts.slice(1).map(function (x) { return /^-?[0-9]+(\.[0-9]+)?$/.test(x) ? Number(x) : x })
    var act = { type: "gato", method: parts[0] }
    if (args.length) act.args = args
    return { ok: true, action: act }
  }
  if (type === "hotkey") {
    var he = hotkeyError(t)
    if (he) return { ok: false, error: he }
    return { ok: true, action: { type: "hotkey", keys: t } }
  }
  return { ok: false, error: "unknown action type" }
}

// Text for an action row. An empty entry clears the action. Text needs a type first (h/l on the row).
function writeAction(value, id, t) {
  var v = cloneJson(value) || {}
  var type = actionType(v[id])
  if (!t) { v[id] = null; return ok(v) }
  if (type === "none") return fail("pick a type first (h/l on this row)", value)
  var r = actionFromText(type, t)
  if (!r.ok) return fail(r.error, value)
  // The text is a hotkey's keys only: keep the window it is sent to.
  if (type === "hotkey" && isObject(v[id]) && typeof v[id].window === "string") r.action.window = v[id].window
  v[id] = r.action
  return ok(v)
}

function ok(value) {
  return { ok: true, value: value, error: "" }
}

function fail(error, previous) {
  return { ok: false, value: previous, error: error }
}


// ---------------------------------------------------------------------------
// Blocks and page apps (editor side of deck/src/block.rs). The editor reads each block.json to offer its inputs;
// the daemon stays the judge (a bad value or a missing required input is a per-control error there, not a file
// error), so everything here warns and nothing refuses a save.

var BLOCK_MAX_BYTES = 262144
var BLOCK_NAME = /^[a-z0-9-]+$/
var INPUT_TYPES = ["string", "number", "bool", "enum", "color"]
var THEME_WORDS = ["accent", "muted", "urgent", "foreground", "background"]
var BLOCK_CONTROLS = ["key", "dial", "strip", "pedal"]

function isBlockColour(s) {
  return typeof s === "string" && /^#[0-9a-fA-F]{6}$/.test(s)
}

// Why `v` is not a valid value for the input `spec` (the daemon's check_value), or null. `secret:<name>` passes
// for a string input: it is looked up when the control runs.
function inputValueError(spec, v) {
  if (typeof v === "string" && v.indexOf("secret:") === 0 && spec.type === "string") return null
  if (spec.type === "string") return typeof v === "string" ? null : "expected text"
  if (spec.type === "number") return typeof v === "number" && isFinite(v) ? null : "expected a number"
  if (spec.type === "bool") return typeof v === "boolean" ? null : "expected true or false"
  if (spec.type === "enum") return spec.values.indexOf(v) >= 0 ? null : "expected one of " + spec.values.join(", ")
  if (spec.type === "color") {
    return THEME_WORDS.indexOf(v) >= 0 || isBlockColour(v) ? null : "expected a #rrggbb colour or one of " + THEME_WORDS.join(", ")
  }
  return "unknown input type"
}

// Parse one block.json (`folder` is its directory name). Returns { ok, def, error }. `def` keeps what the editor
// shows: { name, description, controls, inputs: [{ name, type, default, required, values, description }] }.
function parseBlockDef(text, folder) {
  var root = null
  var bad = function (msg) { return { ok: false, def: null, error: msg } }
  try { root = JSON.parse(text) } catch (e) { return bad("invalid JSON: " + e.message) }
  if (!isObject(root)) return bad("block.json must be an object")
  if (root.schema !== 1) return bad("'schema' must be 1")
  if (typeof root.name !== "string" || !root.name) return bad("'name' must be text")
  if (root.name !== folder) return bad("'name' is '" + root.name + "' but the folder is '" + folder + "'")
  if (!BLOCK_NAME.test(root.name)) return bad("block name '" + root.name + "' must match [a-z0-9-]+")
  if (!Array.isArray(root.controls)) return bad("'controls' must be a list")
  for (var c = 0; c < root.controls.length; c++) {
    if (BLOCK_CONTROLS.indexOf(root.controls[c]) < 0) return bad("unknown control '" + root.controls[c] + "'")
  }
  // `background` on the state: the daemon's parse_state message (deck/src/block.rs).
  if (isObject(root.state) && root.state.background !== undefined && typeof root.state.background !== "boolean") {
    return bad("state: 'background' must be true or false")
  }
  // An obs state's params: the daemon's validate_params message (deck/src/obs/mod.rs).
  if (isObject(root.state) && root.state.use === "obs") {
    var obsParams = {}
    Object.keys(root.state).forEach(function (k) { if (k !== "use" && k !== "background") obsParams[k] = root.state[k] })
    var obsError = obsParamsError(obsParams)
    if (obsError) return bad("state: " + obsError)
  }
  var specs = root.inputs === undefined ? {} : root.inputs
  if (!isObject(specs)) return bad("'inputs' must be an object")
  var inputs = []
  var names = Object.keys(specs)
  for (var i = 0; i < names.length; i++) {
    var raw = specs[names[i]]
    var where = "input '" + names[i] + "': "
    if (!isObject(raw)) return bad(where + "must be an object")
    if (INPUT_TYPES.indexOf(raw.type) < 0) return bad(where + "unknown type '" + raw.type + "' (use " + INPUT_TYPES.join(", ") + ")")
    var values = []
    if (raw.type === "enum") {
      if (!Array.isArray(raw.values) || !raw.values.length || raw.values.some(function (x) { return typeof x !== "string" })) {
        return bad(where + "an enum needs a non-empty list of text 'values'")
      }
      values = raw.values.slice()
    }
    var spec = {
      name: names[i], type: raw.type, required: raw.required === true, values: values,
      description: typeof raw.description === "string" ? raw.description : ""
    }
    if (raw.default !== undefined) {
      var de = inputValueError(spec, raw.default)
      if (de) return bad(where + "default: " + de)
      spec.default = raw.default
    }
    inputs.push(spec)
  }
  return {
    ok: true, error: "",
    def: { name: root.name, description: typeof root.description === "string" ? root.description : "", controls: root.controls.slice(), inputs: inputs }
  }
}

// Turn the output of the listing command into [{ name, ok, def, error }], sorted by name. The command prints, per
// block, "\x1e" + folder + "\x1f" + the file (at most BLOCK_MAX_BYTES + 1 bytes, with any \x1e/\x1f in it already replaced by \x01). One bad block is one entry with
// an error; nothing here throws.
function parseBlockListing(text) {
  if (typeof text !== "string" || !text) return []
  var out = []
  text.split("\x1e").forEach(function (entry) {
    var cut = entry.indexOf("\x1f")
    if (cut < 0) return
    var name = entry.slice(0, cut)
    var body = entry.slice(cut + 1)
    var r
    if (!BLOCK_NAME.test(name)) r = { ok: false, def: null, error: "block folder '" + name + "' must match [a-z0-9-]+" }
    else if (/[\x00-\x08\x0b\x0c\x0e-\x1f]/.test(body)) r = { ok: false, def: null, error: "block.json contains control characters" }
    else if (utf8Length(body) > BLOCK_MAX_BYTES) r = { ok: false, def: null, error: "block.json is larger than 256 KiB" }
    else r = parseBlockDef(body, name)
    out.push({ name: name, ok: r.ok, def: r.def, error: r.error })
  })
  out.sort(function (a, b) { return a.name < b.name ? -1 : a.name > b.name ? 1 : 0 })
  return out
}

function indexBlocks(list) {
  var map = {}
  ;(list || []).forEach(function (b) { map[b.name] = b })
  return map
}

// Rows for the inputs of one block definition (kind withText / withChoice). Each carries its `spec` and `input`.
function blockRows(def) {
  if (!def || !Array.isArray(def.inputs)) return []
  return def.inputs.map(function (spec) {
    var hint = []
    if (spec.description) hint.push(spec.description)
    hint.push(spec.type + (spec.required && spec.default === undefined ? ", required" : ""))
    if (spec.default !== undefined) hint.push("default " + JSON.stringify(spec.default))
    if (spec.type === "string") hint.push("secret:NAME reads the keyring")
    var choice = spec.type === "bool" || spec.type === "enum"
    return {
      id: "with." + spec.name, input: spec.name, spec: spec, label: spec.name,
      kind: choice ? "withChoice" : "withText",
      choices: spec.type === "bool" ? ["false", "true"] : spec.type === "enum" ? spec.values.slice() : [],
      hint: hint.join("; ")
    }
  })
}

function keyRows(slot, blocks) {
  var use = typeof slot.use === "string" && slot.use ? slot.use : ""
  var names = Object.keys(blocks).filter(function (n) {
    return blocks[n].ok && blocks[n].def.controls.indexOf("key") >= 0
  }).sort()
  if (use && names.indexOf(use) < 0) names.push(use)
  var info = use ? blocks[use] : null
  var warning = ""
  if (use && !info) warning = "block '" + use + "' is not installed; this key shows ! until it is"
  else if (use && !info.ok) warning = "block '" + use + "' is unavailable: " + info.error
  else if (use && info.def.controls.indexOf("key") < 0) warning = "block '" + use + "' does not support keys"
  var rows = [{ id: "use", label: "Block", kind: "block", choices: ["none"].concat(names), warning: warning,
    hint: "h/l picks a block; none is a plain key with its own action" }]
  var inline = inlineRows("keys")
  if (!use) return rows.concat(inline)
  var overrides = inline.filter(function (r) { return r.id === "icon" || r.id === "label" || r.id === "color" })
  return rows.concat(overrides, info && info.ok ? blockRows(info.def) : [])
}

// Inline warning for a row of a slot ("" when fine): the Block row's own status; an action row's hotkey `window`
// problem (the control shows !) and ignored keys; a v1 live source's ignored keys (`v2` false: the document is
// version 1; omitted means 2); or an input that is required, has no default and no value, or holds a value the
// daemon would refuse.
function rowWarning(slot, row, v2) {
  v2 = v2 !== false
  if (row.kind === "block") return row.warning || ""
  if (row.kind === "action") {
    if (!isObject(slot)) return ""
    var a = slot[row.id], parts = []
    var strict = actionError(a, v2)
    if (strict && !deckActionError(a, v2)) parts.push(strict + " (this control shows ! until it is fixed)")
    return parts.concat(actionWarnings(a)).join("; ")
  }
  if (row.id === "source") return isObject(slot) ? sourceWarnings(slot.source, v2).join("; ") : ""
  if (row.kind !== "withText" && row.kind !== "withChoice") return ""
  var own = slot && isObject(slot.with) && slot.with.hasOwnProperty(row.input)
  if (!own) return row.spec.required && row.spec.default === undefined ? "required" : ""
  return inputValueError(row.spec, slot.with[row.input]) || ""
}

// Set or clear one `with` value from text (or a bool/enum choice). Only values that differ from the block's
// default are stored; an empty entry goes back to the default. Returns { ok, value, error }.
function writeWith(key, name, value, spec) {
  var v = cloneJson(key) || {}
  if (!spec) return fail("this block has no input '" + name + "'", key)
  var t = typeof value === "string" ? value.trim() : value
  var typed
  if (t === "" || t === undefined || t === null) typed = undefined
  else if (spec.type === "number") {
    if (typeof t === "number") typed = t
    else if (/^-?[0-9]+(\.[0-9]+)?$/.test(t)) typed = Number(t)
    else return fail(name + " must be a number", key)
  } else if (spec.type === "bool") {
    if (t === true || t === "true") typed = true
    else if (t === false || t === "false") typed = false
    else return fail(name + " must be true or false", key)
  } else typed = t
  if (typed !== undefined) {
    var err = inputValueError(spec, typed)
    if (err) return fail(name + ": " + err, key)
  }
  var next = isObject(v.with) ? v.with : {}
  if (typed === undefined || typed === spec.default) delete next[name]
  else next[name] = typed
  if (Object.keys(next).length) v.with = next
  else delete v.with
  return ok(v)
}

// Pick a block for a key (`none` removes it, with its `with` inputs and `on` overrides). The key's label/icon/colour
// stay; the inline action, live source and state binding go because the block owns them now. `with` resets when the
// block changes.
function chooseBlock(key, name) {
  var v = cloneJson(key) || {}
  if (!name || name === "none") {
    delete v.use
    delete v.with
    delete v.on
    return v
  }
  if (v.use !== name) delete v.with
  v.use = name
  delete v.action
  delete v.source
  delete v.stateFrom
  return v
}

// "Firefox, code" -> ["firefox", "code"]: trimmed, lowercase (the daemon compares lowercase), no repeats.
function parseApps(text) {
  var seen = {}
  var out = []
  String(text === undefined || text === null ? "" : text).split(",").forEach(function (part) {
    var app = part.trim().toLowerCase()
    if (app && !seen[app]) { seen[app] = true; out.push(app) }
  })
  return out
}

// Window classes listed by more than one page: [{ page, app, other }] for every page involved (`other` is another
// page with the same class). The daemon follows the first page that lists a class.
function appConflicts(pages) {
  var out = []
  var lists = (Array.isArray(pages) ? pages : []).map(function (p) {
    return isObject(p) && Array.isArray(p.apps) ? parseApps(p.apps.join(",")) : []
  })
  lists.forEach(function (apps, i) {
    apps.forEach(function (app) {
      for (var j = 0; j < lists.length; j++) {
        if (j !== i && lists[j].indexOf(app) >= 0) { out.push({ page: i, app: app, other: j }); break }
      }
    })
  })
  return out
}

function setPageApps(decks, serial, p, apps) {
  var next = cloneJson(decks) || {}
  var page = next[serial] && Array.isArray(next[serial].pages) ? next[serial].pages[p] : null
  if (!isObject(page)) return next
  var list = parseApps((apps || []).join(","))
  if (list.length) page.apps = list
  else delete page.apps
  return next
}

// ---------------------------------------------------------------------------
// Importers

// streamdeck-ui stores { state: { <serial>: { buttons: { <page>: { <key>: { state, states: { <n>: {...} } } } },
// brightness, display_timeout, ... } }, streamdeck_ui_version }. Its switch_page is 1-based.
function streamdeckUiSerials(obj) {
  var state = obj && isObject(obj.state) ? obj.state : {}
  return Object.keys(state)
}

var BLACK = /^#0{3}(0{3})?$/

// Convert a streamdeck-ui hotkey ("ctrl+shift+t") to the daemon form ("CTRL SHIFT, t"). Null when unusable.
function hotkeyFromUi(keys) {
  var parts = String(keys || "").split("+").map(function (s) { return s.trim() }).filter(Boolean)
  if (!parts.length) return null
  var key = parts[parts.length - 1]
  var mods = []
  var names = { ctrl: "CTRL", control: "CTRL", shift: "SHIFT", alt: "ALT", super: "SUPER", meta: "SUPER", win: "SUPER", cmd: "SUPER" }
  for (var i = 0; i < parts.length - 1; i++) {
    var m = names[parts[i].toLowerCase()]
    if (!m) return null
    mods.push(m)
  }
  var spec = mods.length ? mods.join(" ") + ", " + key : key
  return hotkeyError(spec) ? null : spec
}

// Why a guarded import read (PrompterModel.guardedReadCommand: 1 MiB, regular file, owned by you, symlinks not
// followed) failed, from its exit code; "" for success.
function importReadError(code, path) {
  var p = String(path || "")
  switch (code) {
    case 0: return ""
    case 3: return "No file at " + p
    case 4: return "Could not open " + p + " (a symlink is not followed, or no permission)"
    case 7: return p + " is not owned by you"
    case 8: return p + " is too large (over 1 MiB)"
    case 9: return p + " is not a regular file"
    case 124: return "Reading " + p + " took too long"
    default: return "Could not read " + p
  }
}

// Import one deck of a streamdeck-ui file. Returns { ok, serial, deck, dropped, warnings, error }.
// `dropped` lists what has no Gato equivalent (typed text, brightness steps, extra states, unusable hotkeys).
function importStreamdeckUi(text, opts) {
  var o = opts || {}
  var dropped = [], warnings = []
  var obj = null
  try { obj = JSON.parse(text) } catch (e) {
    return { ok: false, error: "not valid JSON: " + e.message, dropped: dropped, warnings: warnings }
  }
  var serials = streamdeckUiSerials(obj)
  var serial = o.serial || serials[0]
  if (!serial || serials.indexOf(serial) < 0) {
    return { ok: false, error: "no deck '" + (serial || "") + "' in this file", dropped: dropped, warnings: warnings, serials: serials }
  }
  var src = obj.state[serial] || {}
  var buttons = isObject(src.buttons) ? src.buttons : {}
  var pageIds = Object.keys(buttons).sort(function (a, b) { return Number(a) - Number(b) })
  var newIndex = {}
  pageIds.forEach(function (id, i) { newIndex[String(Number(id) + 1)] = i })
  var home = typeof o.home === "string" ? o.home.replace(/\/+$/, "") : ""
  var pages = pageIds.map(function (id, pi) {
    var page = emptyPage("Page " + (pi + 1))
    var keys = isObject(buttons[id]) ? buttons[id] : {}
    Object.keys(keys).sort(function (a, b) { return Number(a) - Number(b) }).forEach(function (k) {
      var where = "page " + (pi + 1) + " key " + k
      var key = keys[k] || {}
      var stateMap = isObject(key.states) ? key.states : {}
      var stateIds = Object.keys(stateMap)
      if (stateIds.length > 1) dropped.push(where + ": " + (stateIds.length - 1) + " extra state(s) dropped")
      var s = stateMap[String(key.state)] || stateMap[stateIds[0]] || {}
      var out = { icon: null, label: null, color: null, action: null, stateFrom: null, source: null }
      var label = typeof s.text === "string" ? s.text.replace(/\s*\n\s*/g, " ").trim() : ""
      if (label) out.label = label
      if (typeof s.icon === "string" && s.icon) {
        var icon = s.icon
        if (home && icon.indexOf(home + "/") === 0) icon = "~" + icon.slice(home.length)
        out.icon = "file:" + icon
      }
      var bg = typeof s.background_color === "string" ? s.background_color : ""
      if (bg && !BLACK.test(bg.toLowerCase()) && isHexColour(bg)) out.color = bg.toLowerCase()
      var pageTo = Number(s.switch_page) || 0
      var candidates = []
      if (s.command) candidates.push("command")
      if (s.keys) candidates.push("hotkey")
      if (pageTo > 0) candidates.push("page")
      if (candidates.length) {
        var pick = candidates[0]
        if (pick === "command") out.action = { type: "command", run: String(s.command) }
        if (pick === "hotkey") {
          var spec = hotkeyFromUi(s.keys)
          if (spec) out.action = { type: "hotkey", keys: spec }
          else dropped.push(where + ": hotkey '" + s.keys + "' has no daemon form")
        }
        if (pick === "page") {
          var target = newIndex[String(pageTo)]
          if (target === undefined) dropped.push(where + ": switches to a page that does not exist")
          else out.action = { type: "page", to: target }
        }
        if (candidates.length > 1) dropped.push(where + ": " + candidates.slice(1).join(" + ") + " action(s) dropped")
      }
      if (s.write) dropped.push(where + ": typed text is not supported")
      if (Number(s.brightness_change)) dropped.push(where + ": brightness change is not supported")
      var empty = !out.label && !out.icon && !out.action
      if (!empty) page.keys[k] = out
    })
    return page
  })
  if (!pages.length) pages = [emptyPage("Home")]
  var deck = emptyDeck(o.kind || "", o.name || DEFAULT_DECK_NAME)
  if (!o.kind) delete deck.model
  deck.brightness = isInt(src.brightness) ? Math.max(0, Math.min(100, src.brightness)) : DEFAULT_BRIGHTNESS
  deck.sleepAfterMin = isInt(src.display_timeout) && src.display_timeout > 0 ? src.display_timeout : 0
  if (isInt(src.display_timeout) && src.display_timeout > 0) warnings.push("display_timeout read as minutes")
  deck.pages = pages
  var errors = validateDocument({ version: 1, decks: (function () { var d = {}; d[serial] = deck; return d })() })
  if (errors.length) return { ok: false, error: errors[0], dropped: dropped, warnings: warnings, serial: serial }
  return { ok: true, serial: serial, deck: deck, dropped: dropped, warnings: warnings, pages: pages.length, serials: serials }
}

// Import a deck from a Gato layout file (deck.json shape). The single deck in it (or one under the
// `<serial>` placeholder) is moved to `serial`. Returns { ok, deck, error, errors }.
function importOmaGatoLayout(text, serial) {
  var parsed = parseDocument(text)
  if (!parsed.doc || !isObject(parsed.doc.decks)) return { ok: false, error: parsed.errors[0] || "no decks in this file", errors: parsed.errors }
  var names = Object.keys(parsed.doc.decks)
  if (names.length !== 1) return { ok: false, error: "the layout must hold exactly one deck (found " + names.length + ")", errors: [] }
  var deck = cloneJson(parsed.doc.decks[names[0]])
  var check = {}
  check[serial] = deck
  var errors = validateDocument({ version: parsed.doc.version, decks: check })
  if (errors.length) return { ok: false, error: errors[0], errors: errors }
  return { ok: true, deck: normalizeDeck(deck), errors: [] }
}

// ---------------------------------------------------------------------------
// Socket messages (deck/src/protocol.rs). Each returns a plain object; the service writes JSON.stringify(x)+"\n".

function msgHello() { return { op: "hello", client: CLIENT_NAME, version: PROTOCOL_VERSION } }
function msgDevices() { return { op: "devices" } }
function msgPage(serial, page) { return { op: "page", serial: serial, page: page } }
function msgBrightness(serial, pct) {
  return { op: "brightness", serial: serial === undefined || serial === "" ? null : serial, pct: clampPct(pct) }
}
function msgState(key, value) { return { op: "state", key: key, value: value } }
function msgTheme(palette) { return { op: "theme", palette: palette } }
function msgSleep() { return { op: "sleep" } }
function msgWake() { return { op: "wake" } }
function msgReload() { return { op: "reload" } }
function msgIdentify(serial) { return { op: "identify", serial: serial } }

function clampPct(p) {
  var n = Math.round(Number(p))
  return isFinite(n) ? Math.max(0, Math.min(100, n)) : 0
}

// The longest event line the socket reader accepts (characters). A longer one drops the link; it reconnects
// with the usual backoff. Only a line that ends is seen here (SplitParser buffers until a newline); the daemon's
// own output cap is the real bound.
var MAX_EVENT_LINE = 1048576

function lineTooLong(line) {
  return String(line).length > MAX_EVENT_LINE
}

// Parse one daemon event line. Returns the object, or null when it is not JSON.
function parseEvent(line) {
  try {
    var v = JSON.parse(line)
    return isObject(v) && typeof v.ev === "string" ? v : null
  } catch (e) {
    return null
  }
}

// ---------------------------------------------------------------------------
// Native state (lights, camera, prompter) pushed to the daemon for keys bound to it.

// peers: { lights, camera, prompter } sub-service objects. Unknown or undefined values are skipped, so a stub
// service sends nothing rather than false.
function nativeStateFrom(peers) {
  var out = {}
  var p = peers || {}
  var L = p.lights || {}, C = p.camera || {}, P = p.prompter || {}
  var bool = function (key, v) { if (typeof v === "boolean") out[key] = v }
  var num = function (key, v) { if (typeof v === "number" && isFinite(v) && v >= 0) out[key] = v }
  var str = function (key, v) { if (typeof v === "string" && v) out[key] = v }
  bool("lights.on", L.anyOn)
  num("lights.brightness", L.brightness)
  num("lights.temperature", L.temperature)
  bool("camera.present", C.present)
  bool("camera.inUse", C.inUse)
  bool("camera.off", C.off)
  bool("prompter.connected", P.connected)
  str("prompter.mode", P.mode)
  bool("prompter.screenOff", P.screenOff)
  bool("prompter.playing", P.playing)
  str("prompter.autopilot", P.autopilot)
  return out
}

// Keys whose value differs between two native-state snapshots (prev may be {}). Returns [{ key, value }].
function changedStates(prev, next) {
  var out = []
  var before = prev || {}
  Object.keys(next || {}).forEach(function (k) {
    if (JSON.stringify(before[k]) !== JSON.stringify(next[k])) out.push({ key: k, value: next[k] })
  })
  return out
}

// "#rrggbb" from a QML colour string ("#AARRGGBB" from Qt, or "#rrggbb"/"#rgb"). Null when unreadable.
function hexOf(c) {
  var s = String(c === undefined || c === null ? "" : c).trim().toLowerCase()
  if (/^#[0-9a-f]{8}$/.test(s)) return "#" + s.slice(3)
  if (/^#[0-9a-f]{6}$/.test(s)) return s
  if (/^#[0-9a-f]{3}$/.test(s)) return "#" + s[1] + s[1] + s[2] + s[2] + s[3] + s[3]
  return null
}

// Palette for the daemon's `theme` op from the shell's colour tokens. Entries that cannot be read are left out.
function paletteFrom(colors) {
  var out = {}
  var c = colors || {}
  ;["background", "foreground", "accent", "muted", "urgent"].forEach(function (k) {
    var h = hexOf(c[k])
    if (h) out[k] = h
  })
  return out
}

// ---------------------------------------------------------------------------
// Deck list and per-deck facts

// One device from the daemon's `devices` event, with defaults filled.
function normalizeDevice(d) {
  var x = isObject(d) ? d : {}
  return {
    serial: String(x.serial || ""),
    kind: String(x.kind || ""),
    name: typeof x.name === "string" ? x.name : "",
    keys: isInt(x.keys) ? x.keys : 0,
    cols: isInt(x.cols) ? x.cols : 0,
    rows: isInt(x.rows) ? x.rows : 0,
    dials: isInt(x.dials) ? x.dials : 0,
    pedals: isInt(x.pedals) ? x.pedals : 0,
    strip: isObject(x.strip) ? x.strip : null,
    page: isInt(x.page) ? x.page : 0,
    pages: isInt(x.pages) ? x.pages : 0,
    brightness: isInt(x.brightness) ? x.brightness : DEFAULT_BRIGHTNESS,
    sleeping: x.sleeping === true,
    connected: x.connected === true,
    status: typeof x.status === "string" ? x.status : "ok"
  }
}

// Decks the editor offers: connected ones first, then saved decks (from deck.json) that are not connected.
// `live` is the normalised daemon device list, `saved` is the deck.json decks map.
function deckList(live, saved) {
  var out = []
  var seen = {}
  ;(live || []).forEach(function (d) {
    out.push({ serial: d.serial, name: (saved && saved[d.serial] && saved[d.serial].name) || d.name || d.kind, kind: d.kind || inferKind(saved && saved[d.serial]), connected: d.connected === true, saved: !!(saved && saved[d.serial]) })
    seen[d.serial] = true
  })
  Object.keys(saved || {}).forEach(function (serial) {
    if (seen[serial]) return
    var deck = saved[serial] || {}
    out.push({ serial: serial, name: deck.name || DEFAULT_DECK_NAME, kind: inferKind(deck), connected: false, saved: true })
  })
  return out
}

function handBackCommand(doc) {
  var cmd = doc && typeof doc.handBack === "string" ? doc.handBack.trim() : ""
  return cmd || DEFAULT_HAND_BACK
}

// The status object (INTERFACES "The status object"). Input:
//   enabled      take-over done (the user chose Take over)
//   linked       the daemon socket answered hello
//   installed    the gato-deck unit exists (true, false, or null while unknown)
//   devices      normalised devices from the daemon
//   configError  message of the last rejected deck.json, or ""
//   lastSeen     epoch ms of the last daemon event (0 = never)
function deckStatus(input) {
  var i = input || {}
  var lastSeen = i.lastSeen || 0
  if (!i.enabled) {
    return { state: "off", summary: "Stream Deck: not taken over", problem: "", fix: "", lastSeen: lastSeen }
  }
  if (!i.linked) {
    if (i.installed === false) {
      return { state: "degraded", summary: "Stream Deck: daemon not installed", problem: "Deck daemon not installed", fix: "Set up: run setup.sh", lastSeen: lastSeen }
    }
    return { state: "degraded", summary: "Stream Deck: daemon not running", problem: "Deck daemon not running", fix: "Start it: systemctl --user start " + DAEMON_UNIT, lastSeen: lastSeen }
  }
  var issues = []
  if (i.configError) issues.push({ problem: "deck.json was rejected (" + i.configError + ")", fix: "Fix the Stream Deck config; the last good one is in use" })
  var devices = i.devices || []
  devices.forEach(function (d) {
    var label = d.name || d.serial || d.kind
    if (d.status === "busy") issues.push({ problem: label + " is held by streamdeck-ui", fix: "Take over Stream Deck" })
    if (d.status === "permission") issues.push({ problem: label + " has no permission", fix: "Install the udev rule: run setup.sh" })
    if (d.status === "nohid") issues.push({ problem: label + " has no HID driver", fix: "Replug the deck" })
    if (d.status === "open") issues.push({ problem: label + " could not be opened", fix: "Replug the deck" })
  })
  var connected = devices.filter(function (d) { return d.connected })
  if (issues.length) {
    return {
      state: "degraded",
      summary: "Stream Deck: " + issues.length + " problem" + (issues.length > 1 ? "s" : ""),
      problem: issues.map(function (x) { return x.problem }).join("; "),
      fix: issues[0].fix,
      lastSeen: lastSeen
    }
  }
  if (!connected.length) {
    return { state: "missing", summary: "Stream Deck: no deck connected", problem: "", fix: "", lastSeen: lastSeen }
  }
  return {
    state: "ok",
    summary: "Stream Deck: " + connected.length + " deck" + (connected.length > 1 ? "s" : "") + " on page " + (connected[0].page + 1),
    problem: "",
    fix: "",
    lastSeen: lastSeen
  }
}

// Brightness is per deck in the daemon; the drawer shows the first connected one.
function firstConnected(devices) {
  for (var i = 0; i < (devices || []).length; i++) if (devices[i].connected) return devices[i]
  return null
}

// ---------------------------------------------------------------------------

// ---- compare-and-swap writes (GatoStore casWrites). The store wrote expecting the file to hash `expectedHash`;
// the writer found `foundHash` (null: the writer failed, unknown). `pending` is what the lost write carried:
// "none", "autocorrect" (the device-model fix, re-applied after the reload) or "user" (an editor edit, named in the
// deck tab). Returns { action: "write" | "reload" | "reload-reapply", message }.
var CAS_LOST_EDIT = "deck.json changed outside the editor; reloaded, your last change was not saved"
var CAS_BUSY = "deck.json is busy (locked); your last change was not saved"
var CAS_TOO_LARGE = "deck.json would be over 4 MiB; your last change was not saved"
// `tooLarge`: the store refused the write for size (GatoStore tooLarge). Always named, never re-applied (an
// auto-correct would only grow it again).
function casOutcome(expectedHash, foundHash, pending, tooLarge) {
  if (tooLarge) return { action: "reload", message: CAS_TOO_LARGE }
  if (typeof foundHash === "string" && foundHash === String(expectedHash || "")) return { action: "write", message: "" }
  if (pending === "autocorrect") return { action: "reload-reapply", message: "" }
  if (pending === "user") return { action: "reload", message: foundHash === null || foundHash === undefined ? CAS_BUSY : CAS_LOST_EDIT }
  return { action: "reload", message: "" }
}

if (typeof module !== "undefined" && module.exports) {
  module.exports = {
    casOutcome, CAS_LOST_EDIT, CAS_BUSY, CAS_TOO_LARGE,
    SCHEMA_VERSION, PROTOCOL_VERSION, CLIENT_NAME, DEFAULT_BRIGHTNESS, DEFAULT_EVERY, DEFAULT_DECK_NAME,
    MIN_SCHEMA_VERSION, DAEMON_UNIT, STREAMDECK_UI_STOP, DEFAULT_HAND_BACK, ACTION_TYPES, ACTION_TYPES_V2, STATE_KEYS, LAYOUTS,
    layout, kinds, layoutFor, inferKind, slotsFor, cursorMove,
    cloneJson, isInt, isHexColour, cycle,
    hotkeyError, hotkeyWarnings, actionWarnings, sourceWarnings, documentWarnings, slotWindowError, actionError, obsParamsError, exprError, commandError, shellLineError, documentForSave, iconError, sourceError, slotErrors, validateDocument, parseDocument, emptyDocument,
    emptyPage, emptyDeck, normalizeDeck,
    withDeck, removeDeck, setDeckField, pagesOf, slotValue, addPage, renamePage, deletePage, movePage,
    setSlot, deleteSlot, patchSlot, moveSlot, copySlot, pasteSlot,
    inspectorRows, choicesFor, rowEditsText, rowWarning, rowText,
    parseBlockDef, parseBlockListing, indexBlocks, blockRows, writeWith, chooseBlock, parseApps, appConflicts, setPageApps, writeRow, cycleRow, defaultAction, actionType, actionText, actionFromText,
    streamdeckUiSerials, hotkeyFromUi, importStreamdeckUi, importOmaGatoLayout, importReadError, MAX_EVENT_LINE, lineTooLong,
    msgHello, msgDevices, msgPage, msgBrightness, msgState, msgTheme, msgSleep, msgWake, msgReload, msgIdentify,
    parseEvent, nativeStateFrom, changedStates, hexOf, paletteFrom,
    normalizeDevice, deckList, handBackCommand, deckStatus, firstConnected
  }
}
