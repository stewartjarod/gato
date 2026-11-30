"use strict"
// Pure-model tests for DeckModel.js: deck.json validation (mirrors deck/src/config.rs), model layouts
// (deck/src/model.rs), immutable page and slot edits, the streamdeck-ui and Gato-layout importers, the
// daemon socket messages, native-state mapping, the palette and the status rules.
const test = require("node:test")
const assert = require("node:assert/strict")
const fs = require("fs")
const path = require("path")

const ROOT = path.join(__dirname, "..")

// `.pragma library` is not valid JavaScript for node; strip that line before evaluating.
function load(file) {
  const src = fs.readFileSync(path.join(ROOT, file), "utf8").replace(/^\.pragma library\s*$/m, "")
  const mod = { exports: {} }
  new Function("module", src)(mod)
  return mod.exports
}

function fixture(name) {
  return fs.readFileSync(path.join(__dirname, "fixtures", "deck", name), "utf8")
}

const D = load("DeckModel.js")
const clone = (v) => JSON.parse(JSON.stringify(v))
const doc = (decks, extra) => Object.assign({ version: 1, decks }, extra || {})
const page = (keys, more) => Object.assign({ name: "P", keys: keys || {}, dials: {}, strip: {}, pedals: {} }, more || {})

// ---------------------------------------------------------------- schema

test("the SPEC example validates (it is the daemon's own test document)", () => {
  const text = fixture("spec-example.deck.json")
  assert.deepEqual(D.parseDocument(text).errors, [])
  const parsed = D.parseDocument(text).doc
  assert.equal(parsed.decks.AAAA0001.pages[0].keys["0"].stateFrom, "lights.on")
})

test("the user-like fixture validates and names one fake deck", () => {
  const text = fs.readFileSync(path.join(ROOT, "tests", "fixtures", "deck-v1", "user-like.json"), "utf8")
  const parsed = D.parseDocument(text)
  assert.deepEqual(parsed.errors, [])
  assert.deepEqual(Object.keys(parsed.doc.decks), ["FAKE0001"])
  assert.equal(parsed.doc.decks.FAKE0001.pages.length, 3)
  assert.equal(D.inferKind(parsed.doc.decks.FAKE0001), "Mk2")
})

test("rejects documents the daemon would reject, with a reason", () => {
  const bad = (d) => D.validateDocument(d)
  assert.match(bad(doc({}, { version: 3 }))[0], /unsupported version 3/)
  assert.match(bad(doc({}, { version: 0 }))[0], /unsupported version 0/)
  assert.match(bad(doc({ S: { brightness: 101 } }))[0], /brightness/)
  assert.match(bad(doc({ S: { pages: [page({ 0: { color: "red" } })] } }))[0], /colour/)
  assert.match(bad(doc({ S: { pages: [page({ 0: { icon: "bogus" } })] } }))[0], /glyph: or file:/)
  assert.match(bad(doc({ S: { pages: [page({ 0: { action: { type: "shell" } } })] } }))[0], /unknown action type/)
  assert.match(bad(doc({ S: { pages: [page({ 0: { action: { type: "page", to: "sideways" } } })] } }))[0], /page action/)
  assert.match(bad(doc({ S: { pages: [page({ 0: { action: { type: "command", run: "  " } } })] } }))[0], /empty 'run'/)
  assert.match(bad(doc({ S: { pages: [page({ 0: { action: { type: "gato", method: "x; rm" } } })] } }))[0], /plain identifier/)
  assert.match(bad(doc({ S: { pages: [page({ 0: { action: { type: "hotkey", keys: "SUPER; os.exit()" } } })] } }))[0], /key name|modifier/)
  assert.match(bad(doc({ S: { pages: [page({ x: {} })] } }))[0], /index/)
  assert.match(bad(doc({ S: { pages: [page({ 0: { source: { run: "" } } })] } }))[0], /live source/)
  assert.match(bad(doc({ S: { pages: [page({ 0: { source: { run: "x", every: 0 } } })] } }))[0], /every/)
  assert.match(bad(doc({ S: { pages: [page({ 0: null })] } }))[0], /delete the slot/)
  assert.match(bad(doc({ S: { model: "Toaster", pages: [] } }))[0], /unknown model/)
})

test("deck and page names are at most 64 characters, as the daemon checks (M-1)", () => {
  const ok = "é".repeat(64)
  const long = "😀".repeat(65)
  assert.deepEqual(D.validateDocument(doc({ S: { name: ok, pages: [{ name: ok }] } }, { version: 2 })), [])
  assert.deepEqual(D.validateDocument(doc({ S: { name: "😀".repeat(64) } }, { version: 2 })), [], "code points, not UTF-16 units")
  assert.deepEqual(D.validateDocument(doc({ S: { name: long } }, { version: 2 })), ["deck S: name is over 64 characters"])
  assert.deepEqual(D.validateDocument(doc({ S: { pages: [{ name: long }] } }, { version: 2 })), ["deck S page 1: name is over 64 characters"])
})

test("a key index must fit the model when the deck has one", () => {
  const e = D.validateDocument(doc({ S: { model: "Mk2", pages: [page({ 15: {} })] } }))
  assert.match(e[0], /outside the Mk2/)
  assert.deepEqual(D.validateDocument(doc({ S: { model: "Mk2", pages: [page({ 14: {} })] } })), [])
})

test("hotkeys use the daemon's rule: a key name after an optional comma, modifiers are names", () => {
  assert.equal(D.hotkeyError("SUPER, Return"), null)
  assert.equal(D.hotkeyError("CTRL SHIFT, t"), null)
  assert.equal(D.hotkeyError("ctrl+shift, t"), null)
  assert.equal(D.hotkeyError("F24"), null)
  assert.notEqual(D.hotkeyError("SUPER, a b"), null)
  assert.notEqual(D.hotkeyError("SUPER; x, a"), null)
})

test("colours are #rgb or #rrggbb only", () => {
  assert.equal(D.isHexColour("#abc"), true)
  assert.equal(D.isHexColour("#A1B2C3"), true)
  assert.equal(D.isHexColour("#ff"), false)
  assert.equal(D.isHexColour("red"), false)
})

// ---------------------------------------------------------------- layouts

test("layouts per kind mirror deck/src/model.rs", () => {
  const mk2 = D.layoutFor("Mk2")
  assert.deepEqual([mk2.keys, mk2.cols, mk2.rows, mk2.keyPx, mk2.dials], [15, 5, 3, 72, 0])
  assert.equal(D.layoutFor("Mini").keys, 6)
  assert.equal(D.layoutFor("Mini").keyPx, 80)
  assert.equal(D.layoutFor("Xl").keys, 32)
  assert.equal(D.layoutFor("Xl").keyPx, 96)
  const neo = D.layoutFor("Neo")
  assert.deepEqual([neo.keys, neo.cols, neo.rows], [8, 4, 2])
  assert.deepEqual(neo.infoBar, { w: 248, h: 58 })
  const plus = D.layoutFor("Plus")
  assert.deepEqual([plus.keys, plus.dials, plus.keyPx], [8, 4, 120])
  assert.deepEqual(plus.strip, { segments: 4, w: 800, h: 100 })
  const xl = D.layoutFor("PlusXl")
  assert.deepEqual([xl.keys, xl.dials], [36, 6])
  assert.equal(xl.strip.segments, 6)
  const pedal = D.layoutFor("Pedal")
  assert.deepEqual([pedal.keys, pedal.pedals], [0, 3])
  assert.equal(D.layoutFor("Nope"), null)
  assert.equal(D.kinds().length, 16)
})

test("slotsFor lays out keys, dials, strip and pedals as a grid", () => {
  const plus = D.slotsFor(D.layoutFor("Plus"))
  assert.equal(plus.filter((s) => s.control === "keys").length, 8)
  assert.equal(plus.filter((s) => s.control === "dials").length, 4)
  assert.equal(plus.filter((s) => s.control === "strip").length, 4)
  const pedal = D.slotsFor(D.layoutFor("Pedal"))
  assert.deepEqual(pedal.map((s) => s.control), ["pedals", "pedals", "pedals"])
  assert.equal(D.slotsFor(D.layoutFor("Mk2")).length, 15)
})

test("cursor moves across a row and between rows, and stops at the edges", () => {
  const slots = D.slotsFor(D.layoutFor("Mk2"))
  let cur = { control: "keys", index: 0 }
  cur = D.cursorMove(slots, cur, 1, 0)
  assert.equal(cur.index, 1)
  cur = D.cursorMove(slots, cur, 0, 1)
  assert.equal(cur.index, 6)
  assert.equal(D.cursorMove(slots, { control: "keys", index: 4 }, 1, 0).index, 4, "right edge stays")
  assert.equal(D.cursorMove(slots, { control: "keys", index: 2 }, 0, -1).index, 2, "top edge stays")
  const up = D.cursorMove(slots, { control: "keys", index: 12 }, 0, 1)
  assert.equal(up.index, 12, "bottom edge stays")
})

test("cursor drops from the keys into the dials row on a Plus", () => {
  const slots = D.slotsFor(D.layoutFor("Plus"))
  const cur = D.cursorMove(slots, { control: "keys", index: 6 }, 0, 1)
  assert.equal(cur.control, "dials")
  assert.equal(cur.index, 2, "the dial under the same column")
})

// ---------------------------------------------------------------- edits are immutable

test("every edit returns a new object and leaves its input untouched", () => {
  const decks = doc({
    S: {
      name: "Desk", brightness: 70, sleepAfterMin: 0, model: "Mk2",
      pages: [page({ 0: { label: "A", action: { type: "page", to: 1 } }, 1: { label: "B" } }), page({ 0: { label: "C" } })]
    }
  }).decks
  const before = JSON.stringify(decks)
  const ops = [
    () => D.addPage(decks, "S"),
    () => D.renamePage(decks, "S", 0, "Renamed"),
    () => D.deletePage(decks, "S", 1),
    () => D.movePage(decks, "S", 0, 1),
    () => D.setSlot(decks, "S", 0, "keys", 2, { label: "X" }),
    () => D.patchSlot(decks, "S", 0, "keys", 0, { label: "Z" }),
    () => D.moveSlot(decks, "S", { page: 0, control: "keys", index: 0 }, { page: 0, control: "keys", index: 1 }, false),
    () => D.moveSlot(decks, "S", { page: 0, control: "keys", index: 0 }, { page: 1, control: "keys", index: 0 }, true),
    () => D.deleteSlot(decks, "S", 0, "keys", 0),
    () => D.pasteSlot(decks, "S", 1, "keys", 3, D.copySlot(decks, "S", 0, "keys", 0)),
    () => D.setDeckField(decks, "S", "brightness", 10),
    () => D.removeDeck(decks, "S"),
    () => D.withDeck(decks, "T", D.emptyDeck("Mini"))
  ]
  for (const op of ops) {
    const out = op()
    assert.notEqual(out, decks)
    assert.equal(JSON.stringify(decks), before, "input changed")
  }
})

test("a move into an occupied slot swaps, a copy leaves the source", () => {
  const decks = doc({ S: { model: "Mk2", pages: [page({ 0: { label: "A" }, 1: { label: "B" } })] } }).decks
  const swapped = D.moveSlot(decks, "S", { page: 0, control: "keys", index: 0 }, { page: 0, control: "keys", index: 1 }, false)
  assert.equal(swapped.S.pages[0].keys["0"].label, "B")
  assert.equal(swapped.S.pages[0].keys["1"].label, "A")
  const copied = D.moveSlot(decks, "S", { page: 0, control: "keys", index: 0 }, { page: 0, control: "keys", index: 4 }, true)
  assert.equal(copied.S.pages[0].keys["0"].label, "A")
  assert.equal(copied.S.pages[0].keys["4"].label, "A")
})

test("a move to an empty slot empties the source; moving nothing changes nothing", () => {
  const decks = doc({ S: { model: "Mk2", pages: [page({ 0: { label: "A" } })] } }).decks
  const moved = D.moveSlot(decks, "S", { page: 0, control: "keys", index: 0 }, { page: 0, control: "keys", index: 3 }, false)
  assert.equal(moved.S.pages[0].keys["0"], undefined)
  assert.equal(moved.S.pages[0].keys["3"].label, "A")
  const nothing = D.moveSlot(decks, "S", { page: 0, control: "keys", index: 9 }, { page: 0, control: "keys", index: 3 }, false)
  assert.deepEqual(nothing, decks)
})

test("copy and paste keep the same control kind only", () => {
  const decks = doc({ S: { model: "Plus", pages: [page({ 0: { label: "K" } }, { dials: { 0: { label: "D" } } })] } }).decks
  const clip = D.copySlot(decks, "S", 0, "keys", 0)
  assert.equal(clip.control, "keys")
  const same = D.pasteSlot(decks, "S", 0, "keys", 5, clip)
  assert.equal(same.S.pages[0].keys["5"].label, "K")
  const wrong = D.pasteSlot(decks, "S", 0, "dials", 0, clip)
  assert.equal(wrong.S.pages[0].dials["0"].label, "D", "a key clip does not overwrite a dial")
  assert.equal(D.copySlot(decks, "S", 0, "keys", 7), null)
})

test("patchSlot removes a field set to null and creates the slot when empty", () => {
  const decks = doc({ S: { model: "Mk2", pages: [page({ 0: { label: "A", color: "#abc" } })] } }).decks
  const out = D.patchSlot(decks, "S", 0, "keys", 0, { color: null, label: "B" })
  assert.deepEqual(out.S.pages[0].keys["0"], { label: "B" })
  const fresh = D.patchSlot(decks, "S", 0, "keys", 6, { label: "New" })
  assert.equal(fresh.S.pages[0].keys["6"].label, "New")
})

test("deleting a page keeps the last page and re-points page actions", () => {
  const decks = doc({
    S: {
      model: "Mk2",
      pages: [
        page({ 0: { action: { type: "page", to: 2 } } }),
        page({ 0: { action: { type: "page", to: 1 } } }),
        page({ 0: { action: { type: "page", to: 0 } }, 1: { action: { type: "page", to: "next" } } })
      ]
    }
  }).decks
  const out = D.deletePage(decks, "S", 1)
  assert.equal(out.S.pages.length, 2)
  assert.equal(out.S.pages[0].keys["0"].action.to, 1, "page 2 moved down")
  assert.equal(out.S.pages[0].keys["0"].action.to === 1, true)
  assert.equal(out.S.pages[1].keys["0"].action.to, 0)
  assert.equal(out.S.pages[1].keys["1"].action.to, "next", "next/prev are not indices")
  const single = doc({ S: { pages: [page({})] } }).decks
  assert.equal(D.deletePage(single, "S", 0).S.pages.length, 1)
})

// Shared with deck/src/cli/edit.rs (`gato page remove`): both remap page targets the same way.
test("deleting a page remaps targets in every control, on overrides and toggle/sequence steps (shared fixture)", () => {
  const table = JSON.parse(fs.readFileSync(path.join(__dirname, "fixtures", "deck-v2", "page-remove-remap.json"), "utf8"))
  assert.ok(table.cases.length >= 2)
  for (const c of table.cases) {
    const out = D.deletePage({ S: { model: "Mk2", pages: clone(c.pages) } }, "S", c.remove)
    assert.deepEqual(out.S.pages, c.expected, c.name)
  }
})

test("moving a page re-points page actions so they keep their target", () => {
  const decks = doc({
    S: {
      model: "Mk2",
      pages: [
        page({ 0: { label: "p0", action: { type: "page", to: 1 } } }),
        page({ 0: { label: "p1", action: { type: "page", to: 2 } } }),
        page({ 0: { label: "p2", action: { type: "page", to: 0 } } })
      ]
    }
  }).decks
  const out = D.movePage(decks, "S", 0, 2)
  assert.deepEqual(out.S.pages.map((p) => p.keys["0"].label), ["p1", "p2", "p0"])
  assert.equal(out.S.pages[0].keys["0"].action.to, 1, "p1 (now first) still points at p2 (now second)")
  assert.equal(out.S.pages[2].keys["0"].action.to, 0, "p0 still points at p1 (now first)")
  assert.equal(out.S.pages[1].keys["0"].action.to, 2, "p2 still points at p0 (now last)")
})

test("addPage and renamePage name pages Page N when no name is given", () => {
  const decks = doc({ S: { model: "Mk2", pages: [page({})] } }).decks
  const added = D.addPage(decks, "S")
  assert.equal(added.S.pages[1].name, "Page 2")
  assert.equal(D.renamePage(added, "S", 1, "Markets").S.pages[1].name, "Markets")
})

// ---------------------------------------------------------------- inspector rows

test("editing a hotkey's keys keeps the window it is sent to", () => {
  const row = D.inspectorRows("keys").find((r) => r.id === "action")
  const slot = { action: { type: "hotkey", keys: "CTRL SHIFT, M", window: "discord" } }
  assert.equal(D.rowText(slot, row), "hotkey: CTRL SHIFT, M")
  const r = D.writeRow(slot, row, "CTRL, D")
  assert.equal(r.ok, true)
  assert.deepEqual(r.value.action, { type: "hotkey", keys: "CTRL, D", window: "discord" })
  assert.deepEqual(D.writeRow({ action: { type: "hotkey", keys: "F1" } }, row, "F2").value.action, { type: "hotkey", keys: "F2" })
})

test("rows read and write each field with validation", () => {
  const keyRows = D.inspectorRows("keys")
  const byId = (rows, id) => rows.find((r) => r.id === id)
  let slot = { icon: null, label: null, color: null, action: null, stateFrom: null, source: null }
  let r = D.writeRow(slot, byId(keyRows, "label"), "Lights")
  assert.equal(r.ok, true)
  assert.equal(r.value.label, "Lights")
  r = D.writeRow(r.value, byId(keyRows, "color"), "#12ab34")
  assert.equal(r.value.color, "#12ab34")
  r = D.writeRow(r.value, byId(keyRows, "color"), "red")
  assert.equal(r.ok, false)
  assert.equal(r.value.color, "#12ab34", "a failed write keeps the old value")
  r = D.writeRow(r.value, byId(keyRows, "source"), "gato-src-quote SPY")
  assert.deepEqual(r.value.source, { run: "gato-src-quote SPY", every: 60 })
  r = D.writeRow(r.value, byId(keyRows, "every"), "15")
  assert.equal(r.value.source.every, 15)
  assert.equal(D.writeRow(r.value, byId(keyRows, "every"), "0").ok, false)
  assert.equal(D.writeRow(slot, byId(keyRows, "every"), "5").ok, false, "every needs a source")
  r = D.writeRow(r.value, byId(keyRows, "icon"), "glyph:|file:~/x.png")
  assert.equal(r.value.icon, "glyph:|file:~/x.png")
  assert.equal(D.writeRow(r.value, byId(keyRows, "icon"), "bogus").ok, false)
  r = D.writeRow(r.value, byId(keyRows, "label"), "")
  assert.equal(r.value.label, null, "empty clears")
})

test("the action row cycles its type and writes the value for that type", () => {
  const actionRow = D.inspectorRows("keys").find((x) => x.id === "action")
  let slot = { action: null }
  slot = D.cycleRow(slot, actionRow, 1)
  assert.equal(D.actionType(slot.action), "command")
  assert.equal(D.writeRow(slot, actionRow, "").value.action, null)
  let r = D.writeRow(slot, actionRow, "omarchy-toggle-bar")
  assert.deepEqual(r.value.action, { type: "command", run: "omarchy-toggle-bar" })
  slot = D.cycleRow(slot, actionRow, 1)
  assert.equal(slot.action.type, "page")
  assert.equal(D.writeRow(slot, actionRow, "next").value.action.to, "next")
  assert.equal(D.writeRow(slot, actionRow, "7").value.action.to, 7)
  assert.equal(D.writeRow(slot, actionRow, "x").ok, false)
  slot = D.cycleRow(slot, actionRow, 1)
  r = D.writeRow(slot, actionRow, "lightsBrighter 5")
  assert.deepEqual(r.value.action, { type: "gato", method: "lightsBrighter", args: [5] })
  assert.equal(D.writeRow(slot, actionRow, "bad;method").ok, false)
  slot = D.cycleRow(slot, actionRow, 1)
  assert.equal(slot.action.type, "hotkey")
  assert.equal(D.writeRow(slot, actionRow, "SUPER, Return").value.action.keys, "SUPER, Return")
  assert.equal(D.writeRow(slot, actionRow, "SUPER; x").ok, false)
  slot = D.cycleRow(slot, actionRow, 1)
  assert.equal(slot.action, null, "cycling past hotkey returns to none")
  assert.equal(D.writeRow(slot, actionRow, "ls").ok, false, "text needs a type first")
})

test("choice rows cycle native state keys, with none first", () => {
  const row = D.inspectorRows("keys").find((x) => x.id === "stateFrom")
  let v = { stateFrom: null }
  v = D.cycleRow(v, row, 1)
  assert.equal(v.stateFrom, "lights.on")
  v = D.cycleRow(v, row, -1)
  assert.equal(v.stateFrom, null)
  assert.equal(D.rowText(v, row), "")
})

test("rowText shows what the slot holds", () => {
  const rows = D.inspectorRows("keys")
  const slot = { label: "L", action: { type: "gato", method: "lightsToggle", args: ["x"] }, source: { run: "r", every: 3 } }
  assert.equal(D.rowText(slot, rows.find((r) => r.id === "label")), "L")
  assert.equal(D.rowText(slot, rows.find((r) => r.id === "action")), "gato: lightsToggle x")
  assert.equal(D.rowText(slot, rows.find((r) => r.id === "every")), "3")
  assert.equal(D.rowText({}, rows.find((r) => r.id === "action")), "none")
})

// ---------------------------------------------------------------- importers

test("streamdeck-ui import reads the scrubbed fixture into a valid deck", () => {
  const text = fixture("streamdeck_ui.sample.json")
  assert.deepEqual(D.streamdeckUiSerials(JSON.parse(text)), ["FAKE0001"])
  const r = D.importStreamdeckUi(text, { home: "/fixture/user" })
  assert.equal(r.ok, true, r.error)
  assert.equal(r.serial, "FAKE0001")
  assert.equal(r.pages, 2)
  assert.deepEqual(D.validateDocument({ version: 1, decks: { FAKE0001: r.deck } }), [])
  const k = r.deck.pages[0].keys
  assert.equal(k["0"].label, "SPY")
  assert.equal(k["0"].icon, "file:~/.cache/deck/p0k0.png", "home prefix becomes ~")
  assert.deepEqual(k["0"].action, { type: "command", run: "omarchy-launch-browser https://example.com/quote/SPY/" })
  assert.deepEqual(k["1"].action, { type: "hotkey", keys: "CTRL SHIFT, t" })
  assert.deepEqual(k["2"].action, { type: "page", to: 1 }, "switch_page is 1-based")
  assert.equal(k["5"].color, "#ff8800", "a non-black background is kept")
  assert.equal(k["0"].color, null, "the black default is not copied")
  assert.deepEqual(k["6"].action, { type: "hotkey", keys: "SUPER, Return" })
  assert.deepEqual(k["7"].action, { type: "hotkey", keys: "f5" })
  assert.equal(k["8"].action, null, "a hotkey with an unknown modifier is dropped")
  assert.equal(k["9"].action, null, "a page that does not exist is dropped")
  assert.equal(k["10"], undefined, "an empty key is not written")
  assert.equal(r.deck.brightness, 60)
  assert.equal(r.deck.sleepAfterMin, 0)
  assert.equal(r.deck.pages[1].keys["2"].label, "B", "the active state of a key is used")
  assert.equal(r.deck.pages[1].keys["0"].action.to, 0, "a 1-based page target maps to the new index")
})

test("streamdeck-ui import reports what has no Gato equivalent", () => {
  const r = D.importStreamdeckUi(fixture("streamdeck_ui.sample.json"), { home: "/fixture/user" })
  const text = r.dropped.join("\n")
  assert.match(text, /typed text/)
  assert.match(text, /brightness change/)
  assert.match(text, /hotkey 'ctrl\+bogus\+x'/)
  assert.match(text, /page that does not exist/)
  assert.match(text, /1 extra state/)
  const none = D.importStreamdeckUi("{}", {})
  assert.equal(none.ok, false)
  assert.equal(D.importStreamdeckUi("not json", {}).ok, false)
  assert.equal(D.importStreamdeckUi(fixture("streamdeck_ui.sample.json"), { serial: "NOPE" }).ok, false)
})

test("importing with a model checks the key indexes against it", () => {
  const r = D.importStreamdeckUi(fixture("streamdeck_ui.sample.json"), { home: "/fixture/home", kind: "Mini" })
  assert.equal(r.ok, false, "keys above 5 do not fit a Mini")
  assert.match(r.error, /outside the Mini/)
})

test("Gato layout import moves the single deck to the given serial", () => {
  const text = fs.readFileSync(path.join(ROOT, "tests", "fixtures", "deck-v1", "user-like.json"), "utf8")
  const r = D.importOmaGatoLayout(text, "FAKE0002")
  assert.equal(r.ok, true, r.error)
  assert.equal(r.deck.pages.length, 3)
  assert.equal(D.validateDocument({ version: 1, decks: { FAKE0002: r.deck } }).length, 0)
  assert.equal(D.importOmaGatoLayout('{"version":1,"decks":{"A":{},"B":{}}}', "X").ok, false)
  assert.equal(D.importOmaGatoLayout("nope", "X").ok, false)
})

// ---------------------------------------------------------------- socket messages

test("messages match deck/src/protocol.rs", () => {
  assert.deepEqual(D.msgHello(), { op: "hello", client: "gato", version: 1 })
  assert.deepEqual(D.msgDevices(), { op: "devices" })
  assert.deepEqual(D.msgPage("S1", 2), { op: "page", serial: "S1", page: 2 })
  assert.deepEqual(D.msgPage("S1", "next"), { op: "page", serial: "S1", page: "next" })
  assert.deepEqual(D.msgBrightness("", 150), { op: "brightness", serial: null, pct: 100 })
  assert.deepEqual(D.msgBrightness(undefined, -4), { op: "brightness", serial: null, pct: 0 })
  assert.deepEqual(D.msgState("lights.on", true), { op: "state", key: "lights.on", value: true })
  assert.deepEqual(D.msgTheme({ accent: "#ff0000" }), { op: "theme", palette: { accent: "#ff0000" } })
  assert.deepEqual(D.msgSleep(), { op: "sleep" })
  assert.deepEqual(D.msgWake(), { op: "wake" })
  assert.deepEqual(D.msgIdentify("S1"), { op: "identify", serial: "S1" })
  const hello = JSON.parse(JSON.stringify(D.msgHello()))
  assert.equal(hello.version, D.PROTOCOL_VERSION)
})

test("daemon events parse, and garbage is ignored", () => {
  assert.deepEqual(D.parseEvent('{"ev":"page","serial":"S","page":1}'), { ev: "page", serial: "S", page: 1 })
  assert.equal(D.parseEvent("nope"), null)
  assert.equal(D.parseEvent('{"no":"ev"}'), null)
})

// ---------------------------------------------------------------- native state

test("native state maps peer fields to the documented keys and skips unknown values", () => {
  const stub = { status: { state: "unavailable" } }
  assert.deepEqual(D.nativeStateFrom({ lights: stub, camera: stub, prompter: stub }), {})
  const peers = {
    lights: { anyOn: true, brightness: 40, temperature: -1 },
    camera: { present: true, inUse: false, off: true },
    prompter: { connected: false, mode: "teleprompter", screenOff: true, playing: false, autopilot: "off" }
  }
  const s = D.nativeStateFrom(peers)
  assert.equal(s["lights.on"], true)
  assert.equal(s["lights.brightness"], 40)
  assert.equal("lights.temperature" in s, false, "-1 means unknown")
  assert.equal(s["camera.inUse"], false)
  assert.equal(s["camera.off"], true)
  assert.equal(s["prompter.mode"], "teleprompter")
  assert.equal(s["prompter.screenOff"], true)
  assert.equal(s["prompter.playing"], false)
})

test("changedStates returns only what moved", () => {
  const a = { "lights.on": true, "prompter.mode": "idle" }
  const b = { "lights.on": true, "prompter.mode": "mirror", "camera.off": false }
  assert.deepEqual(D.changedStates(a, b), [{ key: "prompter.mode", value: "mirror" }, { key: "camera.off", value: false }])
  assert.deepEqual(D.changedStates(b, b), [])
  assert.equal(D.changedStates({}, { "lights.on": false }).length, 1)
})

test("theme palette from Qt colour strings is #rrggbb, alpha dropped", () => {
  assert.equal(D.hexOf("#ff112233"), "#112233")
  assert.equal(D.hexOf("#AABBCC"), "#aabbcc")
  assert.equal(D.hexOf("#abc"), "#aabbcc")
  assert.equal(D.hexOf("red"), null)
  const p = D.paletteFrom({ background: "#ff101315", foreground: "#ffcacccc", accent: "#ffcacccc", muted: "#ff707880", urgent: "#ffa55555" })
  assert.deepEqual(Object.keys(p).sort(), ["accent", "background", "foreground", "muted", "urgent"])
  assert.equal(p.background, "#101315")
  assert.deepEqual(D.paletteFrom({ background: "nope" }), {})
})

// ---------------------------------------------------------------- status

const dev = (over) => Object.assign(D.normalizeDevice({ serial: "S", kind: "Mk2", connected: true, status: "ok", page: 0 }), over || {})

test("status: off when the user has not taken over", () => {
  const s = D.deckStatus({ enabled: false, linked: false })
  assert.equal(s.state, "off")
})

test("status: enabled but the daemon is missing or stopped is degraded with a fix", () => {
  const notInstalled = D.deckStatus({ enabled: true, linked: false, installed: false })
  assert.equal(notInstalled.state, "degraded")
  assert.match(notInstalled.fix, /Set up/)
  const stopped = D.deckStatus({ enabled: true, linked: false, installed: true })
  assert.equal(stopped.state, "degraded")
  assert.match(stopped.fix, /systemctl --user start gato-deck\.service/)
  assert.equal(D.deckStatus({ enabled: true, linked: false, installed: null }).state, "degraded")
})

test("status: each device problem names its fix", () => {
  const busy = D.deckStatus({ enabled: true, linked: true, devices: [dev({ status: "busy" })] })
  assert.equal(busy.state, "degraded")
  assert.equal(busy.fix, "Take over Stream Deck")
  assert.equal(D.deckStatus({ enabled: true, linked: true, devices: [dev({ status: "permission" })] }).fix, "Install the udev rule: run setup.sh")
  assert.equal(D.deckStatus({ enabled: true, linked: true, devices: [dev({ status: "nohid" })] }).fix, "Replug the deck")
  assert.equal(D.deckStatus({ enabled: true, linked: true, devices: [dev({ status: "open" })] }).state, "degraded")
  const config = D.deckStatus({ enabled: true, linked: true, devices: [], configError: "deck.json: bad colour" })
  assert.equal(config.state, "degraded")
  assert.match(config.problem, /rejected/)
})

test("status: ok with a connected deck, missing (not a fault) with none", () => {
  const ok = D.deckStatus({ enabled: true, linked: true, devices: [dev({ page: 2 })] })
  assert.equal(ok.state, "ok")
  assert.match(ok.summary, /page 3/)
  const none = D.deckStatus({ enabled: true, linked: true, devices: [dev({ connected: false })] })
  assert.equal(none.state, "missing")
  assert.equal(none.problem, "")
})

test("deck list merges live decks with saved ones that are unplugged", () => {
  const saved = {
    LIVE1: { name: "Desk", model: "Mk2", pages: [] },
    OLD: { name: "Old", model: "Xl", pages: [] }
  }
  const live = [D.normalizeDevice({ serial: "LIVE1", kind: "Mk2", connected: true })]
  const list = D.deckList(live, saved)
  assert.deepEqual(list.map((d) => [d.serial, d.connected, d.saved]), [["LIVE1", true, true], ["OLD", false, true]])
  assert.equal(list[1].kind, "Xl")
})

test("hand back uses the deck.json override, else streamdeck -n", () => {
  assert.equal(D.handBackCommand({}), "streamdeck -n")
  assert.equal(D.handBackCommand({ handBack: "   " }), "streamdeck -n")
  assert.equal(D.handBackCommand({ handBack: "my-launcher --tray" }), "my-launcher --tray")
  assert.equal(D.validateDocument({ version: 1, decks: {}, handBack: 5 })[0], "handBack must be text")
})

test("the stop command is the anchored streamdeck-ui match, never a bare name", () => {
  assert.match(D.STREAMDECK_UI_STOP, /^pkill -f '\^\/usr\/bin\/python \/usr\/bin\/streamdeck/)
})

test("cycle wraps around and the layout helpers stay pure", () => {
  assert.equal(D.cycle(["a", "b"], "b", 1), "a")
  assert.equal(D.cycle(["a", "b"], "a", -1), "b")
  assert.equal(D.firstConnected([dev({ connected: false }), dev({ serial: "T" })]).serial, "T")
})

// ---------------------------------------------------------------- schema v2 (mirrors deck/src/config.rs tests)

const V2 = path.join(ROOT, "tests", "fixtures", "deck-v2")
const readJson = (p) => JSON.parse(fs.readFileSync(p, "utf8"))

test("deck-v2 fixtures: same verdicts as the daemon", () => {
  assert.deepEqual(D.validateDocument(readJson(path.join(V2, "valid.json"))), [])
  const files = fs.readdirSync(path.join(V2, "invalid")).filter((f) => f.endsWith(".json"))
  assert.ok(files.length >= 9, "the invalid fixtures are there")
  for (const f of files) {
    const d = readJson(path.join(V2, "invalid", f))
    const errs = D.validateDocument(d)
    assert.ok(errs.length, `${f} must be rejected`)
    assert.ok(errs.some((e) => e.includes(d._expect)), `${f}: expected "${d._expect}" in ${JSON.stringify(errs)}`)
  }
})

test("gato set output (tests/fixtures/deck-v2/gato-set-output.json, written by deck/tests/cli_edit.rs) validates and is in the editor's format", () => {
  const text = fs.readFileSync(path.join(V2, "gato-set-output.json"), "utf8")
  const d = JSON.parse(text)
  assert.deepEqual(D.validateDocument(d), [])
  assert.equal(d.version, 2)
  assert.equal(d.handBack, "streamdeck --no-ui")
  assert.deepEqual(d.decks.FAKE0001.pages[0].keys[5], { use: "github-ci", with: { repo: "a/b" } })
  // An editor load + save writes the same bytes: same key order, same indentation.
  assert.equal(JSON.stringify(d, null, 2) + "\n", text)
})

test("v1 user-like deck still validates", () => {
  const d = readJson(path.join(ROOT, "tests", "fixtures", "deck-v1", "user-like.json"))
  assert.equal(d.version, 1)
  assert.deepEqual(D.validateDocument(d), [])
})

test("v1 documents reject v2 fields and actions", () => {
  const v1 = (slot, extra) => doc({ S: { pages: [Object.assign(page({ 0: slot }), extra || {})] } })
  assert.match(D.validateDocument(v1({ use: "clock" }))[0], /'use' needs version 2/)
  assert.match(D.validateDocument(v1({ on: { press: { type: "back" } } }))[0], /'on' needs version 2/)
  assert.match(D.validateDocument(v1({ with: { a: 1 } }))[0], /'with' needs version 2/)
  assert.match(D.validateDocument(v1({}, { apps: ["firefox"] }))[0], /'apps' needs version 2/)
  for (const type of ["back", "block"]) {
    assert.match(D.validateDocument(v1({ action: { type } }))[0], new RegExp(type + " action needs version 2"))
  }
  assert.match(D.validateDocument(v1({ action: { type: "sequence", steps: [] } }))[0], /sequence action needs version 2/)
  // a v1 command with braces passes verbatim
  assert.deepEqual(D.validateDocument(v1({ action: { type: "command", run: "awk '{print $1}'" } })), [])
})

test("template and expression checks match the daemon's limits", () => {
  assert.equal(D.commandError("echo {{x}"), null)
  assert.equal(D.commandError("echo \"{input.x}\""), null)
  assert.equal(D.commandError("echo \\{input.x}"), null)
  assert.equal(D.commandError("echo {input.a|default:'x\"'} {input.b}"), null)
  assert.equal(D.exprError("state.v == 'a' and not (x or y)"), null)
  assert.match(D.exprError("a ==") , /expected a literal/)
  assert.match(D.exprError("a b"), /unexpected input/)
  assert.match(D.exprError("x".repeat(1025)), /longer than 1024/)
  assert.match(D.exprError("(".repeat(40) + "a" + ")".repeat(40)), /nested too deeply/)
  assert.match(D.exprError("not ".repeat(40) + "a"), /nested too deeply/)
  assert.equal(D.exprError("(".repeat(30) + "a" + ")".repeat(30)), null)
})

test("templated commands: same argv verdicts as the daemon (tests/fixtures/deck-v2/argv-cases.json)", () => {
  const cases = readJson(path.join(V2, "argv-cases.json")).cases
  assert.ok(cases.length > 100, "the probe rows are there")
  for (const c of cases) {
    const err = D.commandError(c.run)
    if (c.expect === null) assert.equal(err, null, c.run)
    else assert.ok(err && err.includes(c.expect), `${JSON.stringify(c.run)}: "${err}" lacks "${c.expect}"`)
    // The same verdict through a document, as a toggle branch and as a sequence step.
    const cmd = { type: "command", run: c.run }
    for (const action of [cmd, { type: "toggle", if: "state.on", then: cmd, else: { type: "back" } }, { type: "sequence", steps: [cmd] }]) {
      const errs = D.validateDocument({ version: 2, decks: { S: { pages: [{ keys: { 0: { on: { press: action } } } }] } } })
      if (c.expect === null) assert.deepEqual(errs, [], c.run)
      else assert.ok(errs.some((e) => e.includes(c.expect)), `${JSON.stringify(c.run)}: ${JSON.stringify(errs)}`)
    }
  }
})

test("unknown placeholder roots and filters are refused, like the daemon", () => {
  for (const tpl of ["echo ${HOME}", "{ sleep 1; x; } &", "find . -exec rm {} \\;", "echo {input}", "echo {env.PATH}", "echo {state..x}"]) {
    assert.match(String(D.commandError(tpl)), /use \{\{ for a literal brace/, tpl)
  }
  assert.match(String(D.commandError("echo {input.x|bogus}")), /unknown filter 'bogus'.*use \{\{ for a literal brace/)
  for (const tpl of ["echo {state}", "echo {state.a.b} {input.x|basename|upper}", "echo {input.x|default:'-'|lower|round|pct}", "echo $${{HOME}"]) {
    assert.equal(D.commandError(tpl), null, tpl)
  }
})

test("shell lines take {{ but no placeholder, like the daemon", () => {
  assert.equal(D.shellLineError("echo {{x} | wc -c"), null)
  assert.equal(D.shellLineError("echo {input.x}"),
    "a line run by a shell cannot use {…} values: run a script and pass the values as arguments (write {{ for a literal brace)")
  assert.match(String(D.shellLineError("awk '{print $1}'")), /use \{\{ for a literal brace/)
})

test("an inline v2 live source is a shell template; a v1 one is verbatim", () => {
  const src = { run: "awk '{print $1}' /proc/loadavg" }
  assert.equal(D.sourceError(src), null)
  assert.equal(D.sourceError(src, false), null)
  assert.match(String(D.sourceError(src, true)), /^source 'run': unknown placeholder '\{print \$1\}' at position 5/)
  assert.equal(D.sourceError({ run: "awk '{{print $1}' /proc/loadavg" }, true), null)
  assert.match(String(D.sourceError({ run: "echo {input.x}" }, true)), /^source 'run': a line run by a shell cannot use \{…\} values/)
})

test("deck.json on events must be inputs of the control kind, like the daemon", () => {
  const v2 = (control, slot) => ({ version: 2, decks: { S: { pages: [{ [control]: { 0: slot } }] } } })
  const back = { type: "back" }
  assert.deepEqual(D.validateDocument(v2("keys", { on: { hold: back, double: back, release: back } })), [])
  assert.deepEqual(D.validateDocument(v2("strip", { on: { tap: back, "swipe-left": back, "swipe-right": back } })), [])
  assert.deepEqual(D.validateDocument(v2("pedals", { on: { press: back, release: back } })), [])
  assert.ok(D.validateDocument(v2("keys", { on: { cw: back } })).some((e) => e.includes("on 'cw' is not an input of a key (use press, release, hold, double)")))
  assert.ok(D.validateDocument(v2("pedals", { on: { hold: back } })).some((e) => e.includes("on 'hold' is not an input of a pedal (use press, release)")))
})

test("asset: icons are a v2 form, like the daemon", () => {
  assert.equal(D.iconError("asset:on.png|glyph:A", true, true), null)
  assert.match(String(D.iconError("asset:on.png", false)), /glyph: or file:/)
  assert.match(String(D.iconError("asset:on.png")), /glyph: or file:/)
  // Only a key that uses a block has a folder to read an asset from.
  assert.equal(D.iconError("asset:on.png", true, false), "asset: icons only work in blocks")
  const v2 = { version: 2, decks: { S: { pages: [{ keys: { 0: { icon: "asset:on.png" } } }] } } }
  assert.ok(D.validateDocument(v2).some((e) => e.includes("asset: icons only work in blocks")))
  v2.decks.S.pages[0].keys[0].use = "clock"
  assert.deepEqual(D.validateDocument(v2), [])
  assert.equal(D.writeRow({}, { id: "icon" }, "asset:on.png").error, "asset: icons only work in blocks")
  assert.equal(D.writeRow({ use: "clock" }, { id: "icon" }, "asset:on.png").ok, true)
})

test("an empty 'use' reports only the block name, like the daemon", () => {
  const d = { version: 2, decks: { S: { pages: [{ keys: { 0: { use: "", icon: "asset:on.png" } } }] } } }
  const errs = D.validateDocument(d)
  assert.equal(errs.length, 1, JSON.stringify(errs))
  assert.ok(errs[0].endsWith("block name '' must match [a-z0-9-]+"), errs[0])
})

test("NUL bytes are refused in templates, shell lines and sources", () => {
  assert.match(String(D.commandError("echo a\0b {input.x}")), /NUL byte/)
  assert.match(String(D.commandError("echo a\0b")), /NUL byte/)
  assert.match(String(D.shellLineError("echo a\0b")), /NUL byte/)
  assert.match(String(D.sourceError({ run: "echo a\0b", every: 5 }, true)), /NUL byte/)
})

test("saving a v1 doc writes version 2, escapes inline braces and leaves keys inline", () => {
  const v1 = doc({ S: { pages: [page({
    0: { icon: "glyph:A", action: { type: "command", run: "awk '{print $1}'" }, source: { run: "echo {x}", every: 5 } },
    1: { action: { type: "hotkey", keys: "SUPER, M" } }
  }, { dials: { 0: { cw: { type: "command", run: "echo {a}" } } } })] } })
  const before = clone(v1)
  const out = D.documentForSave(v1.decks, 1)
  assert.deepEqual(v1, before, "the input is not changed")
  assert.equal(out.version, 2)
  const keys = out.decks.S.pages[0].keys
  assert.equal(keys[0].action.run, "awk '{{print $1}'")
  assert.equal(keys[0].source.run, "echo {{x}")
  assert.equal(keys[0].use, undefined, "inline keys stay inline")
  assert.equal(keys[1].action.keys, "SUPER, M")
  assert.equal(out.decks.S.pages[0].dials[0].cw.run, "echo {{a}")
  assert.deepEqual(D.validateDocument(out), [])
  // already v2: written as is, no second escaping
  assert.deepEqual(D.documentForSave(out.decks, 2).decks, out.decks)
  assert.equal(D.emptyDocument().version, 2)
})

// ---------------------------------------------------------------- blocks and page apps (editor rows)

const blockText = (name) => fs.readFileSync(path.join(__dirname, "fixtures", "blocks", name, "block.json"), "utf8")
const clockDef = () => D.parseBlockDef(blockText("clock"), "clock").def
const withInputs = (inputs) => ({ name: "t", description: "", controls: ["key"], inputs })

test("parseBlockDef reads a block.json and rejects what the daemon would", () => {
  const r = D.parseBlockDef(blockText("clock"), "clock")
  assert.equal(r.ok, true)
  assert.equal(r.def.name, "clock")
  assert.deepEqual(r.def.controls, ["key", "strip"])
  assert.equal(r.def.inputs[0].name, "format")
  assert.equal(D.parseBlockDef(blockText("bad-input"), "bad-input").ok, false)
  assert.match(D.parseBlockDef(blockText("clock"), "other").error, /folder/)
  assert.match(D.parseBlockDef("{nope", "x").error, /JSON/)
})

test("parseBlockListing keeps a bad block as an error and never throws", () => {
  const text = "\x1eclock\x1f" + blockText("clock") + "\x1ebad-input\x1f" + blockText("bad-input") + "\x1ebroken\x1f{" +
    "\x1ebig\x1f" + " ".repeat(262145) + "\x1eBad Name\x1f{}" + "\x1enoseparator"
  const list = D.parseBlockListing(text)
  const by = (n) => list.find((b) => b.name === n)
  assert.equal(by("clock").ok, true)
  assert.equal(by("bad-input").ok, false)
  assert.match(by("bad-input").error, /integer|type/)
  assert.equal(by("broken").ok, false)
  assert.match(by("big").error, /256 KiB/)
  assert.equal(by("Bad Name").ok, false)
  assert.equal(list.length, 5, "an entry without a separator is dropped")
  assert.deepEqual(D.parseBlockListing(""), [])
  assert.deepEqual(D.parseBlockListing(null), [])
})

test("blockRows lists inputs with defaults", () => {
  const rows = D.blockRows(clockDef())
  assert.equal(rows.length, 1)
  assert.equal(rows[0].input, "format")
  assert.equal(rows[0].kind, "withText")
  assert.equal(rows[0].spec.default, "%H:%M")
  assert.match(rows[0].hint, /strftime/)
  const mixed = D.blockRows(withInputs([
    { name: "on", type: "bool", default: false, required: false, values: [] },
    { name: "mode", type: "enum", default: "a", required: false, values: ["a", "b"] },
    { name: "repo", type: "string", required: true, values: [] }
  ]))
  assert.deepEqual(mixed.map((r) => r.kind), ["withChoice", "withChoice", "withText"])
  assert.deepEqual(mixed[0].choices, ["false", "true"])
  assert.deepEqual(mixed[1].choices, ["a", "b"])
  assert.match(mixed[2].hint, /required/)
  assert.deepEqual(D.blockRows(null), [])
})

test("writeWith type-checks numbers and enums and stores only non-defaults", () => {
  const num = { name: "n", type: "number", default: 5, required: false, values: [] }
  const en = { name: "m", type: "enum", default: "a", required: false, values: ["a", "b"] }
  const col = { name: "c", type: "color", required: false, values: [] }
  const str = { name: "s", type: "string", default: "x", required: false, values: [] }
  const bool = { name: "b", type: "bool", default: false, required: false, values: [] }
  let r = D.writeWith({ use: "t" }, "n", "12", num)
  assert.deepEqual(r.value.with, { n: 12 })
  assert.equal(D.writeWith({ use: "t" }, "n", "12x", num).ok, false)
  assert.match(D.writeWith({ use: "t" }, "n", "abc", num).error, /number/)
  r = D.writeWith(r.value, "n", "5", num)
  assert.equal(r.value.with, undefined, "the default is not stored; an empty with goes away")
  assert.equal(D.writeWith({ use: "t" }, "m", "c", en).ok, false)
  assert.equal(D.writeWith({ use: "t" }, "m", "b", en).value.with.m, "b")
  assert.equal(D.writeWith({ use: "t" }, "c", "#12ab34", col).value.with.c, "#12ab34")
  assert.equal(D.writeWith({ use: "t" }, "c", "accent", col).value.with.c, "accent")
  assert.equal(D.writeWith({ use: "t" }, "c", "#abc", col).ok, false, "the daemon wants #rrggbb")
  assert.equal(D.writeWith({ use: "t" }, "s", "secret:gh", str).value.with.s, "secret:gh")
  assert.equal(D.writeWith({ use: "t" }, "b", "true", bool).value.with.b, true)
  assert.equal(D.writeWith({ use: "t", with: { s: "y" } }, "s", "", str).value.with, undefined, "empty reverts to the default")
  const keep = D.writeWith({ use: "t", with: { s: "y" } }, "n", "9", num)
  assert.deepEqual(keep.value.with, { s: "y", n: 9 })
  const input = { use: "t" }
  D.writeWith(input, "n", "9", num)
  assert.deepEqual(input, { use: "t" }, "the input is not changed")
})

test("cycling the Block row sets use, keeps the overrides and clears the inline control", () => {
  const blocks = D.indexBlocks(D.parseBlockListing("\x1eclock\x1f" + blockText("clock") + "\x1evolume\x1f" + blockText("volume")))
  let slot = { label: "Mine", color: "#112233", action: { type: "command", run: "true" }, stateFrom: "lights.on", source: { run: "x", every: 5 } }
  const rows = D.inspectorRows("keys", slot, blocks)
  const row = rows.find((r) => r.id === "use")
  assert.deepEqual(row.choices, ["none", "clock", "volume"])
  slot = D.cycleRow(slot, row, 1)
  assert.equal(slot.use, "clock")
  assert.equal(slot.label, "Mine")
  assert.equal(slot.color, "#112233")
  for (const f of ["action", "source", "stateFrom"]) assert.equal(slot[f], undefined, f)
  slot = D.writeWith(slot, "format", "%S", clockDef().inputs[0]).value
  slot = D.cycleRow(slot, D.inspectorRows("keys", slot, blocks).find((r) => r.id === "use"), 1)
  assert.equal(slot.use, "volume")
  assert.equal(slot.with, undefined, "inputs of the old block do not carry over")
  slot = D.cycleRow(slot, D.inspectorRows("keys", slot, blocks).find((r) => r.id === "use"), 1)
  assert.equal(slot.use, undefined, "none removes use and with")
  assert.equal(slot.label, "Mine")
})

test("the key inspector shows the block's inputs and hides the inline rows", () => {
  const blocks = D.indexBlocks(D.parseBlockListing("\x1eclock\x1f" + blockText("clock")))
  const inline = D.inspectorRows("keys", {}, blocks).map((r) => r.id)
  assert.deepEqual(inline, ["use", "icon", "label", "color", "action", "stateFrom", "source", "every"])
  const used = D.inspectorRows("keys", { use: "clock" }, blocks)
  assert.deepEqual(used.map((r) => r.id), ["use", "icon", "label", "color", "with.format"])
  assert.equal(D.rowText({ use: "clock" }, used[4]), "%H:%M", "the default shows until a value is set")
  assert.equal(D.rowText({ use: "clock", with: { format: "%S" } }, used[4]), "%S")
  assert.equal(D.rowText({}, used[0]), "none")
  const row = used[4]
  assert.equal(D.writeRow({ use: "clock" }, row, "%S").value.with.format, "%S")
  assert.deepEqual(D.inspectorRows("dials", {}, blocks).map((r) => r.id), D.inspectorRows("dials").map((r) => r.id))
  assert.deepEqual(D.inspectorRows("keys").map((r) => r.id), ["icon", "label", "color", "action", "stateFrom", "source", "every"])
})

test("a missing or broken block, and a missing required input, warn but never block saving", () => {
  const blocks = D.indexBlocks(D.parseBlockListing("\x1ebad-input\x1f" + blockText("bad-input") + "\x1egithub-ci\x1f" + blockText("github-ci")))
  const missing = D.inspectorRows("keys", { use: "gone" }, blocks)
  assert.match(missing[0].warning, /not installed/)
  assert.ok(missing[0].choices.includes("gone"), "the current block stays selectable")
  assert.equal(missing.length, 4, "no input rows for an unknown block")
  const broken = D.inspectorRows("keys", { use: "bad-input" }, blocks)
  assert.match(broken[0].warning, /unavailable/)
  assert.ok(!broken[0].choices.includes("bad-input") || broken[0].choices.indexOf("bad-input") === broken[0].choices.lastIndexOf("bad-input"))
  const ci = D.inspectorRows("keys", { use: "github-ci" }, blocks)
  const req = ci.filter((r) => r.spec && r.spec.required && r.spec.default === undefined)
  assert.ok(req.length >= 1, "the fixture has a required input without a default")
  assert.match(D.rowWarning({ use: "github-ci" }, req[0]), /required/)
  assert.equal(D.rowWarning({ use: "github-ci", with: { [req[0].input]: "x/y" } }, req[0]), "")
  const document = { version: 2, decks: { S: { pages: [{ keys: { 0: { use: "github-ci" } } }] } } }
  assert.deepEqual(D.validateDocument(document), [])
})

test("choosing none for a key drops the block's use, with and on overrides", () => {
  const key = { use: "clock", with: { format: "%H" }, on: { hold: { type: "back" } }, label: "T" }
  assert.deepEqual(D.chooseBlock(key, "none"), { label: "T" })
  assert.equal(key.on.hold.type, "back", "the input is untouched")
})

test("the block listing reads up to 256 KiB per block.json, like the daemon", () => {
  const ok = { schema: 1, name: "wide", description: "d", controls: ["key"] }
  const text = JSON.stringify(ok) + " ".repeat(100 * 1024)
  assert.equal(D.parseBlockListing("\x1ewide\x1f" + text)[0].ok, true)
  const svc = fs.readFileSync(path.join(ROOT, "DeckService.qml"), "utf8")
  assert.ok(svc.includes("head -c 262145"), "the listing reads 256 KiB + 1 per file")
  assert.ok(svc.includes('${XDG_CONFIG_HOME:-$HOME/.config}\\"/omarchy/gato/blocks/'), "the listing follows XDG_CONFIG_HOME")
})

test("parseApps trims, lowercases and de-duplicates", () => {
  assert.deepEqual(D.parseApps(" Firefox, code ,FIREFOX,,  "), ["firefox", "code"])
  assert.deepEqual(D.parseApps(""), [])
  assert.deepEqual(D.parseApps(null), [])
  assert.deepEqual(D.parseApps("org.gnome.Nautilus"), ["org.gnome.nautilus"])
})

test("appConflicts finds the same class on two pages", () => {
  const pages = [{ apps: ["firefox", "code"] }, { apps: ["Firefox"] }, { name: "no apps" }, { apps: ["slack"] }]
  assert.deepEqual(D.appConflicts(pages), [{ page: 0, app: "firefox", other: 1 }, { page: 1, app: "firefox", other: 0 }])
  assert.deepEqual(D.appConflicts([{ apps: ["a"] }, { apps: ["b"] }]), [])
  assert.deepEqual(D.appConflicts(null), [])
})

test("setPageApps writes a de-duplicated list, or removes it when empty, without touching the input", () => {
  const decks = { S: { name: "D", pages: [{ name: "A", keys: {} }, { name: "B", keys: {} }] } }
  const frozen = clone(decks)
  const next = D.setPageApps(decks, "S", 1, ["firefox"])
  assert.deepEqual(next.S.pages[1].apps, ["firefox"])
  assert.deepEqual(decks, frozen)
  assert.equal("apps" in D.setPageApps(next, "S", 1, []).S.pages[1], false)
  assert.deepEqual(D.validateDocument({ version: 2, decks: next }), [])
})

test("a block.json with control characters is an error entry (the listing command turns RS/US into SOH)", () => {
  const forged = "\x1eevil\x1f" + blockText("clock").replace("{", "{\x01") + "\x1eclock\x1f" + blockText("clock")
  const list = D.parseBlockListing(forged)
  assert.match(list.find((b) => b.name === "evil").error, /control characters/)
  assert.equal(list.find((b) => b.name === "clock").ok, true)
  assert.equal(D.parseBlockListing("\x1ea\x1f" + blockText("clock").replace(/\n/g, "\r\n").replace("clock", "a")).find((b) => b.name === "a").error.includes("control"), false, "CR, LF and tab are fine")
})

test("a block that does not list keys warns on the Block row and offers no inputs", () => {
  const strip = JSON.stringify({ schema: 1, name: "strip-only", description: "", controls: ["strip"], inputs: { x: { type: "string" } } })
  const blocks = D.indexBlocks(D.parseBlockListing("\x1estrip-only\x1f" + strip))
  const rows = D.inspectorRows("keys", { use: "strip-only" }, blocks)
  assert.match(rows[0].warning, /does not support keys/)
  assert.deepEqual(D.inspectorRows("keys", {}, blocks)[0].choices, ["none"])
})

// ---------------------------------------------------------------- compare-and-swap writes (GatoStore casWrites)

test("casOutcome: equal hashes write; a changed file reloads, re-applies an auto-correct, or names the lost edit", () => {
  const H1 = "a".repeat(64)
  const H2 = "b".repeat(64)
  const MSG = "deck.json changed outside the editor; reloaded, your last change was not saved"
  assert.deepEqual(D.casOutcome(H1, H1, "none"), { action: "write", message: "" })
  assert.deepEqual(D.casOutcome(H1, H1, "user"), { action: "write", message: "" })
  assert.deepEqual(D.casOutcome("", "", "user"), { action: "write", message: "" }, "missing file, never loaded")
  assert.deepEqual(D.casOutcome(H1, H2, "none"), { action: "reload", message: "" })
  assert.deepEqual(D.casOutcome(H1, H2, "autocorrect"), { action: "reload-reapply", message: "" })
  assert.deepEqual(D.casOutcome(H1, H2, "user"), { action: "reload", message: MSG })
  assert.deepEqual(D.casOutcome("", H2, "user"), { action: "reload", message: MSG })
  // The writer failed (flock timeout, I/O): the found hash is unknown; it reloads and says the file was busy.
  const BUSY = "deck.json is busy (locked); your last change was not saved"
  assert.equal(D.CAS_BUSY, BUSY)
  assert.deepEqual(D.casOutcome(H1, null, "user"), { action: "reload", message: BUSY })
  assert.deepEqual(D.casOutcome(H1, null, "none"), { action: "reload", message: "" })
  assert.deepEqual(D.casOutcome(H1, null, "autocorrect"), { action: "reload-reapply", message: "" })
  assert.deepEqual(D.casOutcome(H1, H2, "bogus"), { action: "reload", message: "" })
})

// ---------------------------------------------------------------- bounded reads (L1, L5)

test("import reads go through the guarded read (1 MiB, regular file, own file, no symlink) (L1)", () => {
  const tab = fs.readFileSync(path.join(ROOT, "DeckTab.qml"), "utf8")
  assert.match(tab, /importCat\.command = PrompterModel\.guardedReadCommand\(root\.importPath, 1048576\)/)
  assert.match(tab, /import "PrompterModel\.js" as PrompterModel/)
  assert.doesNotMatch(tab, /"cat", "--"/)
  assert.match(tab, /Model\.importReadError\(code, root\.importPath\)/)
  const P = load("PrompterModel.js")
  const argv = P.guardedReadCommand("/x/.streamdeck_ui.json", 1048576)
  assert.equal(argv[argv.length - 1], "1048576")
})

test("importReadError names why the guarded read refused the file", () => {
  const p = "/x/.streamdeck_ui.json"
  assert.equal(D.importReadError(0, p), "")
  assert.match(D.importReadError(3, p), /No file at \/x\/\.streamdeck_ui\.json/)
  assert.match(D.importReadError(4, p), /symlink/)
  assert.match(D.importReadError(7, p), /not owned by you/)
  assert.match(D.importReadError(8, p), /too large \(over 1 MiB\)/)
  assert.match(D.importReadError(9, p), /not a regular file/)
  assert.match(D.importReadError(124, p), /took too long/)
  assert.match(D.importReadError(1, p), /Could not read/)
})

test("the guarded read refuses a FIFO, a symlink and a file over the cap without hanging", () => {
  const os = require("os")
  const { spawnSync } = require("child_process")
  const P = load("PrompterModel.js")
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "gato-import-test-"))
  try {
    const run = (p, max) => {
      const a = P.guardedReadCommand(p, max)
      return spawnSync(a[0], a.slice(1), { encoding: "utf8", timeout: 10000 })
    }
    const f = path.join(dir, "ui.json")
    fs.writeFileSync(f, '{"a": 1}')
    assert.equal(run(f, 1048576).stdout, '{"a": 1}')
    assert.equal(run(f, 4).status, 8)
    fs.symlinkSync(f, path.join(dir, "link.json"))
    assert.equal(run(path.join(dir, "link.json"), 1048576).status, 4)
    assert.equal(spawnSync("mkfifo", [path.join(dir, "fifo")]).status, 0)
    const t0 = Date.now()
    assert.equal(run(path.join(dir, "fifo"), 1048576).status, 9)
    assert.ok(Date.now() - t0 < 4000)
    assert.equal(run(path.join(dir, "missing"), 1048576).status, 3)
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("the socket reader drops a line over 1 MiB and reconnects later (L5 client side)", () => {
  assert.equal(D.MAX_EVENT_LINE, 1048576)
  assert.equal(D.lineTooLong("x".repeat(1048576)), false)
  assert.equal(D.lineTooLong("x".repeat(1048577)), true)
  const svc = fs.readFileSync(path.join(ROOT, "DeckService.qml"), "utf8")
  assert.match(svc, /onRead: function \(line\) \{[^}]*Model\.lineTooLong\(line\)[^}]*Qt\.callLater\(root\.dropOversized\)/)
  assert.match(svc, /function dropOversized\(\) \{\s*if \(root\.linkOpen\) root\.dropLink\(\)/)
})

test("casOutcome: a write refused for size names it and never re-applies (H8)", () => {
  assert.match(D.CAS_TOO_LARGE, /over 4 MiB; your last change was not saved/)
  for (const pending of ["none", "autocorrect", "user"]) {
    assert.deepEqual(D.casOutcome("a".repeat(64), null, pending, true), { action: "reload", message: D.CAS_TOO_LARGE })
  }
  const svc = fs.readFileSync(path.join(ROOT, "DeckService.qml"), "utf8")
  assert.match(svc, /onTooLarge: root\._lostWrite\(Model\.casOutcome\("", null, "none", true\), false\)/)
})

test("importReadError: exit 4 says symlink or permission", () => {
  assert.match(D.importReadError(4, "/x/a.json"), /could not open \/x\/a\.json \(a symlink is not followed, or no permission\)/i)
})

test("when expressions: same parse verdicts as the daemon (tests/fixtures/deck-v2/expr-cases.json)", () => {
  const cases = readJson(path.join(V2, "expr-cases.json")).cases
  for (const c of cases) assert.equal(D.exprError(c.expr), c.expect, c.expr)
})

test("per_control is refused on inline sources, like the daemon", () => {
  assert.equal(D.sourceError({ run: "date", per_control: true }, true), "live source: 'per_control' only works in a block's program state")
  assert.equal(D.sourceError({ run: "date", per_control: false }, false), null)
  assert.equal(D.sourceError({ run: "date" }, true), null)
})

test("background is refused on inline sources, like the daemon", () => {
  assert.equal(D.sourceError({ run: "date", background: true }, true), "live source: 'background' only works in a block's state")
  // A v1 deck ignores it (0.3.0 did), with a warning; null is absent, as in the daemon.
  assert.equal(D.sourceError({ run: "date", background: false }, false), null)
  assert.equal(D.sourceError({ run: "date", background: null, per_control: null }, true), null)
})

test("keys 0.3.0 ignored never refuse the deck: same verdicts as the daemon (tests/fixtures/deck-v2/lenient-cases.json)", () => {
  const cases = readJson(path.join(V2, "lenient-cases.json")).cases
  for (const c of cases) {
    const what = JSON.stringify(c.slot)
    const doc = { version: c.v2 ? 2 : 1, decks: { S: { pages: [{ [c.control]: { 3: c.slot } }] } } }
    assert.deepEqual(D.documentWarnings(doc), c.warnings, what)
    const errs = D.validateDocument(doc)
    if (c.error === null) {
      assert.deepEqual(errs, [], what)
      assert.equal(D.slotWindowError(c.control, c.slot, c.v2), c.control_error, what)
    } else {
      assert.ok(errs.length && errs[0].includes(c.error), what + ": " + errs[0])
    }
  }
  // The inspector shows a window problem on the action's row, and a v1 source key on the source row.
  const bad = { action: { type: "hotkey", keys: "F5", window: 5 } }
  assert.equal(D.rowWarning(bad, { id: "action", kind: "action" }, true), "hotkey 'window' must be text (this control shows ! until it is fixed)")
  const v1src = { source: { run: "date", per_control: true } }
  assert.equal(D.rowWarning(v1src, { id: "source", kind: "text" }, false), "live source: 'per_control' is ignored in version 1 (it only works in a block's program state)")
  assert.equal(D.rowWarning(v1src, { id: "source", kind: "text" }, true), "")
  // Saving a v1 deck as v2 drops the keys it ignored, so the saved file still validates.
  const up = D.documentForSave({ S: { pages: [{ keys: { 0: { source: { run: "date", per_control: true, background: false } } } }] } }, 1)
  assert.deepEqual(up.decks.S.pages[0].keys[0].source, { run: "date" })
  assert.deepEqual(D.validateDocument(up), [])
})

test("variable actions: same verdicts as the daemon (tests/fixtures/deck-v2/action-cases.json)", () => {
  const cases = readJson(path.join(V2, "action-cases.json")).cases
  for (const c of cases) {
    assert.equal(D.actionError(c.action, c.v2), c.expect, JSON.stringify(c.action))
    assert.deepEqual(D.actionWarnings(c.action), c.warnings || [], JSON.stringify(c.action))
  }
})

test("hotkey actions: same verdicts as the daemon (tests/fixtures/deck-v2/hotkey-cases.json)", () => {
  const cases = readJson(path.join(V2, "hotkey-cases.json")).cases
  for (const c of cases) {
    assert.equal(D.actionError(c.action, c.v2), c.expect, JSON.stringify(c.action))
    assert.deepEqual(D.hotkeyWarnings(c.action), c.warnings || [], JSON.stringify(c.action))
  }
  // The inspector shows them on the action's row; a 0.3.0 deck with one still validates.
  const slot = { action: { type: "hotkey", keys: "F5", label: "x" } }
  assert.equal(D.rowWarning(slot, { id: "action", kind: "action" }), "hotkey: unknown key 'label' (ignored)")
  assert.equal(D.rowWarning({}, { id: "action", kind: "action" }), "")
  assert.deepEqual(D.validateDocument({ version: 1, decks: { S: { pages: [{ keys: { 0: slot } }] } } }), [])
})

test("http actions: same verdicts as the daemon (tests/fixtures/deck-v2/http-action-cases.json)", () => {
  const cases = readJson(path.join(V2, "http-action-cases.json")).cases
  for (const c of cases) assert.equal(D.actionError(c.action, c.v2), c.expect, JSON.stringify(c.action))
  const post = (body) => ({ type: "http", method: "POST", url: "https://x.org/", body })
  assert.equal(D.actionError(post("a".repeat(64 * 1024)), true), null)
  assert.equal(D.actionError(post("a".repeat(64 * 1024 + 1)), true), "http 'body' is over 64 KiB")
  assert.equal(D.actionError(post(["a".repeat(64 * 1024 - 2)]), true), "http 'body' is over 64 KiB")
})

test("obs actions and state params: same verdicts as the daemon (tests/fixtures/deck-v2/obs-cases.json)", () => {
  const table = readJson(path.join(V2, "obs-cases.json"))
  for (const c of table.actions) assert.equal(D.actionError(c.action, c.v2), c.expect, JSON.stringify(c.action))
  for (const c of table.params) assert.equal(D.obsParamsError(c.params), c.expect, JSON.stringify(c.params))
  assert.ok(D.ACTION_TYPES_V2.includes("obs"))
  // A block.json with a bad obs state is a block error with the daemon's prefix.
  const block = (state) => JSON.stringify({ schema: 1, name: "t", description: "d", controls: ["key"], state })
  assert.equal(D.parseBlockDef(block({ use: "obs", host: "{input.host}", background: true }), "t").ok, true)
  const bad = D.parseBlockDef(block({ use: "obs", password: "hunter2" }), "t")
  assert.equal(bad.error, "state: obs 'password' must be {input.<name>}, an input set to secret:<name>")
})

test("block state 'background' must be true or false, like the daemon (block.rs parse_state)", () => {
  const block = (state) => JSON.stringify({ schema: 1, name: "t", description: "d", controls: ["key"], state })
  assert.equal(D.parseBlockDef(block({ use: "clock", background: true }), "t").ok, true)
  assert.equal(D.parseBlockDef(block({ use: "clock" }), "t").ok, true)
  assert.equal(D.parseBlockDef(block({ use: "clock", background: "yes" }), "t").error, "state: 'background' must be true or false")
})

test("icons: same verdicts as the daemon (tests/fixtures/deck-v2/icon-cases.json)", () => {
  const cases = readJson(path.join(V2, "icon-cases.json")).cases
  for (const c of cases) assert.equal(D.iconError(c.icon, c.v2, c.inBlock), c.expect, c.icon)
})
