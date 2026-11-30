.pragma library

// Pure logic for GatoTextField: the bounded clipboard read and the length caps. No QML, no I/O, so
// `node --test tests/textfield.test.js` can load it.

var MAX_COMMAND = 4096   // commands, paths, app lists, values
var MAX_NAME = 64        // light and page names
var PASTE_BYTES = 61440  // 60 KiB: the most a paste reads from the clipboard
var PASTE_SECONDS = 2

// The only clipboard read in the plugin. It runs on Ctrl+V / Shift+Insert while a field is open, never
// otherwise. `timeout` bounds the time, `head -c` bounds the bytes (wl-paste then gets SIGPIPE).
function pasteCommand() {
  return ["sh", "-c", "timeout " + PASTE_SECONDS + " wl-paste -n -t text/plain 2>/dev/null | head -c " + PASTE_BYTES]
}

function maxLength(kind) {
  return kind === "name" ? MAX_NAME : MAX_COMMAND
}

// Turn what wl-paste printed into text for a one-line field: line breaks and tabs become spaces; other
// control characters, the Unicode line/paragraph separators (U+2028, U+2029) and the bidi embedding, override
// and isolate controls (U+202A-U+202E, U+2066-U+2069, which can make a command read differently from what
// runs) go; trailing whitespace goes; and the result fits in `room` characters (default: the kind's cap).
function sanitizePaste(text, kind, room) {
  var cap = room === undefined ? maxLength(kind) : Math.max(0, room | 0)
  var s = String(text === undefined || text === null ? "" : text)
    .replace(/[\r\n\t]+/g, " ")
    .replace(/[\u0000-\u001f\u007f-\u009f\u2028\u2029\u202a-\u202e\u2066-\u2069]/g, "")
  if (s.length > cap) s = s.slice(0, cap)
  return s.replace(/\s+$/, "")
}

// Where a finished paste goes. `from` is the selection captured when the paste started (selectionStart,
// selectionEnd, cursorPosition); `now` is { focused, length, maximumLength } of the field when the clipboard
// read is back. null: skip (the field lost focus meanwhile, or no paste was started). Positions are clamped to
// the current text. Returns { removeFrom, removeTo, insertAt, room }.
function pastePlan(from, now) {
  if (!from || !now || !now.focused) return null
  var len = Math.max(0, now.length | 0)
  var a = Math.min(Math.max(0, from.selectionStart | 0), len)
  var b = Math.min(Math.max(a, from.selectionEnd | 0), len)
  var at = a < b ? a : Math.min(Math.max(0, from.cursorPosition | 0), len)
  return { removeFrom: a, removeTo: b, insertAt: at, room: Math.max(0, (now.maximumLength | 0) - (len - (b - a))) }
}

// Qt enum values (stable across Qt 6) so isPasteKey is testable without QML.
var QT = {
  Key_V: 0x56,
  Key_Insert: 0x01000006,
  Key_Paste: 0x010000e2,
  Key_Menu: 0x01000055,
  Key_F10: 0x01000039,
  ShiftModifier: 0x02000000,
  ControlModifier: 0x04000000
}

// The keys that paste: whatever the platform maps to StandardKey.Paste (`standardPaste`), Ctrl+V and
// Ctrl+Shift+V (the terminal habit), Shift+Insert and the Paste key.
function isPasteKey(key, modifiers, standardPaste) {
  if (standardPaste) return true
  if (key === QT.Key_Paste) return true
  if (key === QT.Key_V && (modifiers & QT.ControlModifier)) return true
  return key === QT.Key_Insert && !!(modifiers & QT.ShiftModifier)
}

// The keys that open Qt's text context menu: the Menu key and Shift+F10. That menu's Paste reads the whole
// clipboard (no 60 KiB / 2 s cap), so GatoTextField swallows these keys and the right button.
function isContextMenuKey(key, modifiers) {
  if (key === QT.Key_Menu) return true
  return key === QT.Key_F10 && !!(modifiers & QT.ShiftModifier)
}

if (typeof module !== "undefined") {
  module.exports = { MAX_COMMAND, MAX_NAME, PASTE_BYTES, PASTE_SECONDS, QT, pasteCommand, maxLength, sanitizePaste, pastePlan,
    isPasteKey, isContextMenuKey }
}
