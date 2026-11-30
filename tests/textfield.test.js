"use strict"
// Pure tests for TextFieldModel.js: the bounded clipboard read and the length caps of GatoTextField, plus a
// structural check that GatoTextField only exists inside a Loader (no always-present text input).
const test = require("node:test")
const assert = require("node:assert/strict")
const fs = require("fs")
const path = require("path")

function load(file) {
  const src = fs.readFileSync(path.join(__dirname, "..", file), "utf8").replace(/^\.pragma library\s*$/m, "")
  const mod = { exports: {} }
  new Function("module", src)(mod)
  return mod.exports
}
const M = load("TextFieldModel.js")
const read = (f) => fs.readFileSync(path.join(__dirname, "..", f), "utf8")

test("the paste command is bounded in time (2 s) and size (60 KiB)", () => {
  assert.deepEqual(M.pasteCommand(), ["sh", "-c", "timeout 2 wl-paste -n -t text/plain 2>/dev/null | head -c 61440"])
  assert.equal(M.PASTE_BYTES, 60 * 1024)
})

test("length caps: 4096 for commands and paths, 64 for names", () => {
  assert.equal(M.maxLength("command"), 4096)
  assert.equal(M.maxLength(undefined), 4096)
  assert.equal(M.maxLength("name"), 64)
})

test("sanitizePaste flattens lines, drops control characters and respects the room left", () => {
  assert.equal(M.sanitizePaste("a\r\nb\tc", "command"), "a b c")
  assert.equal(M.sanitizePaste("a\u0000b\u001b[31m", "command"), "ab[31m")
  assert.equal(M.sanitizePaste("x".repeat(100000), "command").length, 4096)
  assert.equal(M.sanitizePaste("x".repeat(100), "name").length, 64)
  assert.equal(M.sanitizePaste("hello world", "name", 5), "hello")
  assert.equal(M.sanitizePaste("hello", "name", 0), "")
  assert.equal(M.sanitizePaste(undefined, "name"), "")
})

test("GatoTextField wires the paste keys and blocks middle click; no other file makes a text input", () => {
  const q = read("GatoTextField.qml")
  assert.match(q, /StandardKey\.Paste/)
  assert.match(q, /acceptedButtons: Qt\.MiddleButton/)
  assert.match(q, /Model\.pasteCommand\(\)/)
  assert.doesNotMatch(q, /selectByMouse/)
  assert.doesNotMatch(read("LightRow.qml"), /selectByMouse|maximumLength/)
})

test("GatoTextField is only created from a Loader's sourceComponent", () => {
  for (const f of fs.readdirSync(path.join(__dirname, ".."))) {
    if (!f.endsWith(".qml") || f === "GatoTextField.qml") continue
    const src = read(f)
    const lines = src.split("\n")
    lines.forEach((l, i) => {
      if (!/^\s*GatoTextField\s*\{/.test(l)) return
      const before = lines.slice(Math.max(0, i - 12), i).join("\n")
      assert.match(before, /Loader\s*\{[\s\S]*(active:|sourceComponent:)/, f + ":" + (i + 1))
    })
  }
})

test("sanitizePaste strips line/paragraph separators and bidi controls, and trailing whitespace", () => {
  assert.equal(M.sanitizePaste("a b c", "command"), "abc")
  for (const c of ["‪", "‫", "‬", "‭", "‮", "⁦", "⁧", "⁨", "⁩"]) {
    assert.equal(M.sanitizePaste("rm" + c + "x", "command"), "rmx", c.charCodeAt(0).toString(16))
  }
  assert.equal(M.sanitizePaste("echo hi  \n\t ", "command"), "echo hi")
  assert.equal(M.sanitizePaste("x  ", "command"), "x")
  assert.equal(M.sanitizePaste("  lead", "command"), "  lead", "leading space is kept")
  assert.equal(M.sanitizePaste("ab   cd", "name", 4), "ab", "a cut ending in spaces is trimmed too")
})

test("pastePlan uses the selection from when the paste started, and skips when focus was lost", () => {
  const from = { selectionStart: 2, selectionEnd: 5, cursorPosition: 5 }
  // Focus gone: nothing is inserted.
  assert.equal(M.pastePlan(from, { focused: false, length: 10, maximumLength: 64 }), null)
  assert.equal(M.pastePlan(null, { focused: true, length: 10, maximumLength: 64 }), null)
  // The selection captured at the start is replaced, whatever the field shows now.
  assert.deepEqual(M.pastePlan(from, { focused: true, length: 10, maximumLength: 64 }), { removeFrom: 2, removeTo: 5, insertAt: 2, room: 57 })
  // No selection: insert at the captured cursor.
  assert.deepEqual(M.pastePlan({ selectionStart: 3, selectionEnd: 3, cursorPosition: 3 }, { focused: true, length: 10, maximumLength: 12 }),
    { removeFrom: 3, removeTo: 3, insertAt: 3, room: 2 })
  // Text got shorter meanwhile: positions are clamped to it.
  assert.deepEqual(M.pastePlan({ selectionStart: 8, selectionEnd: 12, cursorPosition: 12 }, { focused: true, length: 4, maximumLength: 64 }),
    { removeFrom: 4, removeTo: 4, insertAt: 4, room: 60 })
})

test("isPasteKey: Ctrl+V, Ctrl+Shift+V, Shift+Insert and the Paste key; not plain V or Ctrl+C", () => {
  const K = M.QT
  assert.equal(M.isPasteKey(K.Key_V, K.ControlModifier, false), true)
  assert.equal(M.isPasteKey(K.Key_V, K.ControlModifier | K.ShiftModifier, false), true)
  assert.equal(M.isPasteKey(K.Key_Insert, K.ShiftModifier, false), true)
  assert.equal(M.isPasteKey(K.Key_Paste, 0, false), true)
  assert.equal(M.isPasteKey(0x43, K.ControlModifier, false), false)
  assert.equal(M.isPasteKey(K.Key_V, 0, false), false)
  assert.equal(M.isPasteKey(K.Key_V, K.ShiftModifier, false), false)
  assert.equal(M.isPasteKey(0x41, 0, true), true, "whatever the platform maps to StandardKey.Paste")
})

test("GatoTextField captures the selection at paste start and routes keys through isPasteKey", () => {
  const q = read("GatoTextField.qml")
  assert.match(q, /Model\.isPasteKey\(event\.key, event\.modifiers, event\.matches\(StandardKey\.Paste\)\)/)
  assert.match(q, /field\._pasteFrom = \{ selectionStart: field\.selectionStart, selectionEnd: field\.selectionEnd, cursorPosition: field\.cursorPosition \}/)
  assert.match(q, /Model\.pastePlan\(field\._pasteFrom, \{ focused: field\.activeFocus, length: field\.length, maximumLength: field\.maximumLength \}\)/)
})

test("isContextMenuKey: the Menu key and Shift+F10 open Qt's context menu (I-1)", () => {
  assert.equal(M.QT.Key_Menu, 0x01000055)
  assert.equal(M.QT.Key_F10, 0x01000039)
  assert.equal(M.isContextMenuKey(M.QT.Key_Menu, 0), true)
  assert.equal(M.isContextMenuKey(M.QT.Key_Menu, M.QT.ShiftModifier), true)
  assert.equal(M.isContextMenuKey(M.QT.Key_F10, M.QT.ShiftModifier), true)
  assert.equal(M.isContextMenuKey(M.QT.Key_F10, M.QT.ShiftModifier | M.QT.ControlModifier), true)
  assert.equal(M.isContextMenuKey(M.QT.Key_F10, 0), false)
  assert.equal(M.isContextMenuKey(M.QT.Key_V, M.QT.ControlModifier), false)
})

test("GatoTextField never opens Qt's context menu (its Paste action is uncapped) (I-1)", () => {
  const q = read("GatoTextField.qml")
  assert.match(q, /acceptedButtons: Qt\.MiddleButton \| Qt\.RightButton/)
  assert.match(q, /Model\.isContextMenuKey\(event\.key, event\.modifiers\)\)\s*\{\s*event\.accepted = true\s*\}/)
  // The ContextMenu attached property exists only from Qt 6.9; on an older Qt it breaks the whole file (H9).
  assert.doesNotMatch(q, /ContextMenu\./)
})
