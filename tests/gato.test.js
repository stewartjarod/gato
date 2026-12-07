"use strict"
// Pure-model tests for GatoModel.js: status normalising and aggregation, bar icon state, tab mapping,
// payload parsing, last-seen text. The QML files are checked by qmllint and the live smoke test.
const test = require("node:test")
const assert = require("node:assert/strict")
const fs = require("fs")
const path = require("path")

// `.pragma library` is not valid JavaScript for node; strip that line before evaluating.
function load(file) {
  const src = fs.readFileSync(path.join(__dirname, "..", file), "utf8").replace(/^\.pragma library\s*$/m, "")
  const mod = { exports: {} }
  new Function("module", src)(mod)
  return mod.exports
}

const M = load("GatoModel.js")
const ok = (summary, extra) => Object.assign({ state: "ok", summary, problem: "", fix: "", lastSeen: 0 }, extra || {})
const degraded = (problem, fix) => ({ state: "degraded", summary: "", problem, fix, lastSeen: 1700000000000 })
const stub = { state: "unavailable", summary: "Not built yet", problem: "", fix: "", lastSeen: 0 }

test("normalizeStatus fills every field and maps unknown states to unavailable", () => {
  assert.deepEqual(M.normalizeStatus(undefined), { state: "unavailable", summary: "", problem: "", fix: "", lastSeen: 0 })
  assert.equal(M.normalizeStatus({ state: "bogus" }).state, "unavailable")
  assert.equal(M.normalizeStatus({ state: "degraded", lastSeen: -5 }).lastSeen, 0)
  assert.equal(M.normalizeStatus({ state: "ok", lastSeen: 1700000000123.9 }).lastSeen, 1700000000123)
  assert.equal(M.normalizeStatus({ state: "off", summary: null }).summary, "")
})

test("only degraded devices are problems, and each carries its fix", () => {
  const p = M.problemsOf({
    lights: degraded("Key Light unreachable", "Check the light is on the network"),
    camera: ok("USB 3"),
    prompter: { state: "missing", summary: "Not plugged in" },
    deck: stub,
  })
  assert.equal(p.length, 1)
  assert.equal(p[0].device, "lights")
  assert.equal(p[0].label, "Key Lights")
  assert.equal(p[0].problem, "Key Light unreachable")
  assert.equal(p[0].fix, "Check the light is on the network")
})

test("a degraded device with no problem text falls back to its summary", () => {
  const p = M.problemsOf({ deck: { state: "degraded", summary: "Daemon not running" } })
  assert.equal(p[0].problem, "Daemon not running")
})

test("overall state is the worst device state", () => {
  assert.equal(M.worstState(["ok", "ok"]), "ok")
  assert.equal(M.worstState(["ok", "off", "unavailable"]), "unavailable")
  assert.equal(M.worstState(["ok", "missing", "unavailable"]), "missing")
  assert.equal(M.worstState(["ok", "degraded", "missing"]), "degraded")
  assert.equal(M.worstState([]), "ok")
})

test("statusReport aggregates every device and keeps device fields", () => {
  const r = M.statusReport({
    lights: { status: ok("2 lights"), anyOn: true, brightness: 40, lights: [{ id: "a", on: true }] },
    camera: { status: degraded("Facecam on USB 2", "Switch the KVM away and back"), inUse: false },
    prompter: { status: stub },
    deck: { status: { state: "missing", summary: "No Stream Deck" } },
  })
  assert.equal(r.app, "stewartjarod.gato")
  assert.equal(r.version, 1)
  assert.equal(r.overall.state, "degraded")
  assert.equal(r.overall.problems.length, 1)
  assert.equal(r.devices.lights.anyOn, true)
  assert.equal(r.devices.lights.status.state, "ok")
  assert.equal(r.devices.camera.status.fix, "Switch the KVM away and back")
  assert.equal(r.devices.prompter.status.state, "unavailable")
  assert.equal(r.devices.deck.status.state, "missing")
  // JSON round-trip: IPC returns this as a string
  assert.deepEqual(JSON.parse(JSON.stringify(r)), r)
})

test("statusReport tolerates missing devices", () => {
  const r = M.statusReport({})
  assert.equal(r.overall.state, "unavailable")
  assert.equal(Object.keys(r.devices).length, 4)
})

test("icon: stubs only give a neutral icon (no accent, no dot, no warning)", () => {
  const i = M.iconState({ anyOn: false, cameraInUse: false, statuses: { lights: stub, camera: stub, prompter: stub, deck: stub } })
  assert.deepEqual([i.accent, i.dot, i.warning], [false, false, false])
  assert.equal(i.tooltip, "Gato")
})

test("icon: no input at all is neutral", () => {
  const i = M.iconState()
  assert.deepEqual([i.accent, i.dot, i.warning], [false, false, false])
})

test("icon: accent when a light is on and nothing is wrong", () => {
  const i = M.iconState({ anyOn: true, statuses: { lights: ok("on") } })
  assert.equal(i.accent, true)
  assert.equal(i.warning, false)
  assert.equal(i.tooltip, "Gato · Key Lights on")
})

test("icon: dot when the camera is in use, independent of lights", () => {
  const i = M.iconState({ anyOn: false, cameraInUse: true, statuses: {} })
  assert.equal(i.dot, true)
  assert.equal(i.accent, false)
  assert.equal(i.tooltip, "Gato · Facecam in use")
})

test("icon: warning tint and tooltip name the problem; accent is dropped while degraded", () => {
  const i = M.iconState({
    anyOn: true,
    cameraInUse: false,
    statuses: { camera: degraded("Facecam on USB 2", "Switch the KVM away and back") },
  })
  assert.equal(i.warning, true)
  assert.equal(i.accent, false)
  assert.equal(i.tooltip, "Gato · Facecam: Facecam on USB 2")
})

test("icon: missing and off never tint the icon", () => {
  const i = M.iconState({ statuses: { prompter: { state: "missing", summary: "Not plugged in" }, deck: { state: "off" } } })
  assert.equal(i.warning, false)
})

test("tabIndex maps keys, digits, aliases and rejects unknown names", () => {
  assert.equal(M.tabIndex("overview"), 0)
  assert.equal(M.tabIndex("lights"), 1)
  assert.equal(M.tabIndex("camera"), 2)
  assert.equal(M.tabIndex("prompter"), 3)
  assert.equal(M.tabIndex("deck"), 4)
  assert.equal(M.tabIndex("Stream Deck"), 4)
  assert.equal(M.tabIndex("stream-deck"), 4)
  assert.equal(M.tabIndex("streamdeck"), 4)
  assert.equal(M.tabIndex("facecam"), 2)
  assert.equal(M.tabIndex("  DECK "), 4)
  assert.equal(M.tabIndex("3"), 2)
  assert.equal(M.tabIndex("9"), -1)
  assert.equal(M.tabIndex("nope"), -1)
  assert.equal(M.tabIndex(undefined), -1)
  assert.equal(M.tabIndex(""), -1)
})

test("tabKey gives the canonical key or empty", () => {
  assert.equal(M.tabKey("Facecam"), "camera")
  assert.equal(M.tabKey("nope"), "")
})

test("cycleTab wraps forwards and backwards; unknown starts at overview", () => {
  assert.equal(M.cycleTab("overview", 1), "lights")
  assert.equal(M.cycleTab("deck", 1), "overview")
  assert.equal(M.cycleTab("overview", -1), "deck")
  assert.equal(M.cycleTab("camera", -1), "lights")
  assert.equal(M.cycleTab("bogus", 1), "lights")
  assert.equal(M.cycleTab("bogus", -1), "deck")
})

test("digitTab maps 1-5 only", () => {
  assert.equal(M.digitTab("1"), "overview")
  assert.equal(M.digitTab("5"), "deck")
  assert.equal(M.digitTab("0"), "")
  assert.equal(M.digitTab("6"), "")
  assert.equal(M.digitTab("j"), "")
  assert.equal(M.digitTab("12"), "")
})

test("tabFile names one QML file per tab", () => {
  assert.equal(M.tabFile("lights"), "LightsTab.qml")
  assert.equal(M.tabFile("deck"), "DeckTab.qml")
  assert.equal(M.tabFile("overview"), "OverviewTab.qml")
  assert.equal(M.tabFile("bogus"), "OverviewTab.qml")
  const files = M.TABS.map((t) => t.file)
  assert.equal(new Set(files).size, files.length)
})

test("parsePayload reads the tab from the summon payload and never throws", () => {
  assert.deepEqual(M.parsePayload('{"tab":"deck"}'), { tab: "deck" })
  assert.deepEqual(M.parsePayload('{"tab":"Stream Deck"}'), { tab: "deck" })
  assert.deepEqual(M.parsePayload('{"tab":"nope"}'), { tab: "" })
  assert.deepEqual(M.parsePayload("{}"), { tab: "" })
  assert.deepEqual(M.parsePayload(""), { tab: "" })
  assert.deepEqual(M.parsePayload(undefined), { tab: "" })
  assert.deepEqual(M.parsePayload("not json"), { tab: "" })
  assert.deepEqual(M.parsePayload("[1,2]"), { tab: "" })
  assert.deepEqual(M.parsePayload({ tab: "camera" }), { tab: "camera" })
})

test("payloadFor builds the summon payload", () => {
  assert.equal(M.payloadFor("deck"), '{"tab":"deck"}')
  assert.equal(M.payloadFor("nope"), "{}")
  assert.deepEqual(JSON.parse(M.payloadFor("lights")), { tab: "lights" })
})

test("lastSeenText is absolute local time, and 'never' for 0", () => {
  assert.equal(M.lastSeenText(0), "never")
  assert.equal(M.lastSeenText(undefined), "never")
  const d = new Date(2026, 9, 29, 14, 5, 9)
  assert.equal(M.lastSeenText(d.getTime()), "2026-10-29 14:05:09")
})

test("clampPct keeps percentages in 0..100 as integers", () => {
  assert.equal(M.clampPct(150), 100)
  assert.equal(M.clampPct(-3), 0)
  assert.equal(M.clampPct(49.6), 50)
  assert.equal(M.clampPct("abc"), 0)
})

test("drawer reasons and usable states", () => {
  assert.equal(M.reasonFor({ state: "missing", summary: "Not plugged in" }), "Not plugged in")
  assert.equal(M.reasonFor(degraded("Daemon not running", "")), "Daemon not running")
  assert.equal(M.reasonFor(undefined), "Unavailable")
  assert.equal(M.isUsable("ok"), true)
  assert.equal(M.isUsable("off"), true)
  assert.equal(M.isUsable("degraded"), true)
  assert.equal(M.isUsable("missing"), false)
  assert.equal(M.isUsable("unavailable"), false)
})

test("tone maps states to colour roles", () => {
  assert.equal(M.tone("ok"), "ok")
  assert.equal(M.tone("degraded"), "warn")
  assert.equal(M.tone("missing"), "muted")
  assert.equal(M.tone("off"), "muted")
  assert.equal(M.tone("nonsense"), "muted")
})

test("menuState writes one grep-able line per menu toggle", () => {
  assert.equal(M.menuState({}), "lights=off\ncamera=absent\nscreen=absent\nprompter=idle\nplaying=no\ninuse=no\n")
  assert.equal(
    M.menuState({ lightsOn: true, cameraPresent: true, prompterConnected: true, screenOff: false, mode: "mirror", playing: true }),
    "lights=on\ncamera=on\nscreen=on\nprompter=mirror\nplaying=yes\ninuse=no\n")
  // A camera switched off is not present, but it is "off", not "absent".
  assert.match(M.menuState({ cameraOff: true, prompterConnected: true, screenOff: true }), /camera=off\nscreen=off\n/)
})

// ---------------------------------------------------------------- GatoStore writers
// The scripts GatoStore runs, executed exactly as written against temp files. Never ~/.config.
const os = require("os")
const { spawn, spawnSync } = require("child_process")

const STORE_QML = fs.readFileSync(path.join(__dirname, "..", "GatoStore.qml"), "utf8")
const sha = (file) => spawnSync("sha256sum", ["--", file], { encoding: "utf8" }).stdout.split(" ")[0]
const mode = (file) => (fs.statSync(file).mode & 0o777).toString(8)

function tmpdir() {
  return fs.mkdtempSync(path.join(os.tmpdir(), "gato-store-test-"))
}
// The writers take the document on stdin (GatoStore sends JSON + "\n") and its UTF-8 byte count on argv.
function cas(file, lock, expected, text, input) {
  const w = M.storeWireText(text + "\n")
  return spawnSync("sh", ["-c", M.STORE_CAS_SCRIPT, "sh", file, lock, expected, String(w.bytes)],
    { encoding: "utf8", timeout: 20000, input: input === undefined ? w.text : input })
}
function plain(file, text, input, bytes) {
  const w = M.storeWireText(text + "\n")
  return spawnSync("sh", ["-c", M.STORE_WRITE_SCRIPT, "sh", file, String(bytes === undefined ? w.bytes : bytes)],
    { encoding: "utf8", timeout: 20000, input: input === undefined ? w.text : input })
}
function runAsync(args, input) {
  return new Promise((resolve) => {
    const p = spawn("sh", args, { stdio: ["pipe", "pipe", "pipe"] })
    let out = ""
    p.stdout.on("data", (d) => { out += d })
    p.stdin.on("error", () => {})
    p.stdin.end(input === undefined ? "" : input)
    p.on("exit", (code) => resolve({ code, out }))
  })
}
// Hold the lock in a process of its own (the `exec`s make the holder the sleep itself, so a kill frees it).
async function holdLock(lock, secs) {
  const holder = spawn("sh", ["-c", 'exec 9>>"$1" && flock 9 && exec sleep "$2"', "sh", lock, String(secs)], { stdio: "ignore" })
  for (let i = 0; i < 200; i++) {
    if (spawnSync("flock", ["-n", lock, "true"]).status !== 0) return holder
    await new Promise((r) => setTimeout(r, 10))
  }
  holder.kill()
  throw new Error("lock holder did not start")
}

test("plain stores: no watch, no compare-and-swap by default; the writer takes the text on stdin, never argv (L3)", () => {
  assert.match(STORE_QML, /property bool watch: false/)
  assert.match(STORE_QML, /property bool casWrites: false/)
  assert.match(STORE_QML, /watchChanges: root\.watch/)
  // Both command arrays carry only the path, the lock path, the expected hash and a byte count.
  const commands = STORE_QML.match(/(writer|casWriter)\.command = \[[\s\S]*?\]/g)
  assert.equal(commands.length, 2)
  for (const c of commands) {
    assert.doesNotMatch(c, /JSON\.stringify|root\.doc|_flushText|_writeText/, c)
    assert.match(c, /GatoModel\.STORE_(CAS|WRITE)_SCRIPT/)
  }
  assert.match(STORE_QML, /writer\.command = \["sh", "-c", GatoModel\.STORE_WRITE_SCRIPT, "sh", root\.path, String\(w\.bytes\)\]/)
  assert.match(STORE_QML, /casWriter\.command = \["sh", "-c", GatoModel\.STORE_CAS_SCRIPT, "sh", root\.path, root\.lockPath, root\.lastHash,\s*String\(w\.bytes\)\]/)
  // The text is written on start and stdin is then closed; stdin is re-enabled before each run.
  for (const id of ["writer", "casWriter"]) {
    assert.match(STORE_QML, new RegExp(id + "\\.stdinEnabled = true[\\s\\S]*?" + id + "\\.running = true"))
  }
  assert.equal((STORE_QML.match(/onStarted: \{[^}]*\.write\(root\._(flush|write)Text\)[^}]*stdinEnabled = false/g) || []).length, 2)
  assert.doesNotMatch(STORE_QML, /fine for these small files/)
})

test("storeWireText: UTF-8 byte count, lone surrogates become U+FFFD (Qt would drop them)", () => {
  assert.deepEqual(M.storeWireText("ab\n"), { text: "ab\n", bytes: 3 })
  assert.deepEqual(M.storeWireText("é日\uD83D\uDE00"), { text: "é日\uD83D\uDE00", bytes: 2 + 3 + 4 })
  assert.deepEqual(M.storeWireText("a\uD800z"), { text: "a\uFFFDz", bytes: 5 })
  assert.deepEqual(M.storeWireText("\uDC00\uD83D"), { text: "\uFFFD\uFFFD", bytes: 6 })
  for (const s of ["plain", "é日\uD83D\uDE00 \u2028", "a\uD800z\uDC00"]) {
    const w = M.storeWireText(s)
    assert.equal(Buffer.byteLength(w.text, "utf8"), w.bytes, JSON.stringify(s))
  }
})

test("plain writer: stdin to a 0600 temp file renamed over the target in a 0700 folder", () => {
  const dir = tmpdir()
  try {
    const f = path.join(dir, "gato", "state.json")
    const odd = '{"run": "echo \\"$HOME\\" `id` \'x\'\\n", "u": "é日\uD83D\uDE00"}'
    let r = plain(f, odd)
    assert.equal(r.status, 0, r.stderr)
    assert.equal(fs.readFileSync(f, "utf8"), odd + "\n")
    assert.equal(mode(f), "600")
    assert.equal(mode(path.dirname(f)), "700")
    // A big document (over the 128 KiB argv limit) is fine on stdin.
    const big = JSON.stringify({ x: "y".repeat(300000) }, null, 2)
    r = plain(f, big)
    assert.equal(r.status, 0, r.stderr)
    assert.equal(fs.readFileSync(f, "utf8"), big + "\n")
    assert.deepEqual(fs.readdirSync(path.dirname(f)), ["state.json"], "no temp file left")
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("plain writer: empty or cut stdin (byte count mismatch) leaves the file alone and no temp file", () => {
  const dir = tmpdir()
  try {
    const f = path.join(dir, "state.json")
    fs.writeFileSync(f, '{"keep": true}\n', { mode: 0o600 })
    for (const [input, bytes] of [["", undefined], ['{"cut', undefined], ['{"a": 1}\n', 3], ['{"a": 1}\n', "x"]]) {
      const r = plain(f, '{"a": 1}', input, bytes)
      assert.notEqual(r.status, 0, JSON.stringify([input, bytes]))
      assert.equal(fs.readFileSync(f, "utf8"), '{"keep": true}\n')
      assert.deepEqual(fs.readdirSync(dir), ["state.json"])
    }
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("parseCasResult reads the writer's last line", () => {
  const H = "c".repeat(64)
  assert.deepEqual(M.parseCasResult("ok " + H + "\n"), { ok: true, hash: H })
  assert.deepEqual(M.parseCasResult("conflict " + H + "\n"), { ok: false, hash: H })
  assert.deepEqual(M.parseCasResult("conflict \n"), { ok: false, hash: "" }, "the file is gone")
  assert.deepEqual(M.parseCasResult(""), { ok: false, hash: null })
  assert.deepEqual(M.parseCasResult("ok nothex\n"), { ok: false, hash: null })
})

function snapshot(file) {
  return spawnSync("sh", ["-c", M.STORE_SNAPSHOT_SCRIPT, "sh", file], { encoding: "utf8", maxBuffer: 16 * 1024 * 1024, timeout: 20000 })
}

test("snapshot script: one read gives the hash of the file bytes and the same bytes, nothing for a missing file", () => {
  const dir = tmpdir()
  try {
    const f = path.join(dir, "deck.json")
    let r = snapshot(f)
    assert.equal(r.status, 0)
    assert.equal(r.stdout, "")
    for (const text of ['{"version": 2}\n', '{"a": 1}\n\n\n', '{"a": 1}', "", "{ broken\n"]) {
      fs.writeFileSync(f, text)
      r = snapshot(f)
      assert.equal(r.status, 0)
      const nl = r.stdout.indexOf("\n")
      assert.equal(r.stdout.slice(0, nl), sha(f), "hash equals sha256sum of the file for " + JSON.stringify(text))
      assert.equal(r.stdout.slice(nl + 1), text, "content keeps its trailing newlines")
    }
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("snapshot script: a FIFO is refused without being opened, and returns at once (L4)", async () => {
  const dir = tmpdir()
  let writer = null
  try {
    const f = path.join(dir, "deck.json")
    assert.equal(spawnSync("mkfifo", [f]).status, 0)
    // A writer blocks in open() until someone opens the FIFO for reading.
    writer = spawn("sh", ["-c", 'exec 3>"$1"; echo opened', "sh", f], { stdio: ["ignore", "pipe", "ignore"] })
    let opened = false
    writer.stdout.on("data", () => { opened = true })
    const t0 = Date.now()
    const r = spawnSync("sh", ["-c", M.STORE_SNAPSHOT_SCRIPT, "sh", f], { encoding: "utf8", timeout: 7000 })
    assert.ok(Date.now() - t0 < 2000, "returned without waiting")
    assert.equal(r.status, 0)
    assert.equal(r.stdout, M.STORE_REFUSED + "\n")
    await new Promise((res) => setTimeout(res, 200))
    assert.equal(opened, false, "the FIFO was never opened for reading")
    assert.equal(writer.exitCode, null, "the writer is still blocked")
    // A symlink to the FIFO is refused the same way.
    const link = path.join(dir, "link.json")
    fs.symlinkSync(f, link)
    assert.equal(spawnSync("sh", ["-c", M.STORE_SNAPSHOT_SCRIPT, "sh", link], { encoding: "utf8", timeout: 7000 }).stdout, M.STORE_REFUSED + "\n")
    // A dangling symlink still reads as missing.
    const dangling = path.join(dir, "gone.json")
    fs.symlinkSync(path.join(dir, "nowhere"), dangling)
    assert.equal(spawnSync("sh", ["-c", M.STORE_SNAPSHOT_SCRIPT, "sh", dangling], { encoding: "utf8" }).stdout, "")
  } finally {
    if (writer && writer.exitCode === null) writer.kill()
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

test("snapshot script: 4 MiB is read, 4 MiB + 1 is refused (L4)", () => {
  const dir = tmpdir()
  try {
    const f = path.join(dir, "deck.json")
    assert.equal(M.STORE_MAX_BYTES, 4194304)
    const body = '{"x": "' + "y".repeat(M.STORE_MAX_BYTES - 10) + '"}'
    fs.writeFileSync(f, body.padEnd(M.STORE_MAX_BYTES, " "))
    let r = snapshot(f)
    assert.equal(r.status, 0)
    assert.equal(r.stdout.slice(0, 64), sha(f))
    assert.equal(r.stdout.length, 65 + M.STORE_MAX_BYTES)
    fs.appendFileSync(f, " ")
    r = snapshot(f)
    assert.equal(r.status, 0)
    assert.equal(r.stdout, M.STORE_REFUSED + "\n")
    // Size counts bytes, not characters: 2-byte characters past the cap are refused too.
    fs.writeFileSync(f, "é".repeat(M.STORE_MAX_BYTES / 2 + 1))
    assert.equal(snapshot(f).stdout, M.STORE_REFUSED + "\n")
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("planStoreLoad: a refused file (FIFO, too large) is treated like a broken one", () => {
  const out = M.STORE_REFUSED + "\n"
  assert.deepEqual(M.planStoreLoad(out, true), { action: "keep" })
  assert.deepEqual(M.planStoreLoad(out, false), { action: "apply", parsed: null, hash: null })
})

test("planStoreLoad: a watched store keeps its data and hash when the file is broken or empty", () => {
  const H = "e".repeat(64)
  const out = (text) => H + "\n" + text
  // Missing file: defaults, hash "".
  assert.deepEqual(M.planStoreLoad("", false), { action: "apply", parsed: null, hash: "" })
  assert.deepEqual(M.planStoreLoad("", true), { action: "apply", parsed: null, hash: "" })
  // Valid: data and its hash come from the same read.
  assert.deepEqual(M.planStoreLoad(out('{"a": 1}\n'), true), { action: "apply", parsed: { a: 1 }, hash: H })
  // Broken or partial JSON (an editor mid-save) after the first load: keep data and the old hash, so a write conflicts.
  assert.deepEqual(M.planStoreLoad(out('{"decks": {"S"'), true), { action: "keep" })
  assert.deepEqual(M.planStoreLoad(out("[1, 2]"), true), { action: "keep" }, "not an object")
  assert.deepEqual(M.planStoreLoad(out(""), true), { action: "keep" }, "empty while loaded")
  assert.deepEqual(M.planStoreLoad(out("  \n"), true), { action: "keep" })
  // Broken at the first load: defaults to show, but its hash is never adopted (writes stay refused).
  assert.deepEqual(M.planStoreLoad(out("{ nope"), false), { action: "apply", parsed: null, hash: null })
  // Empty at the first load (a touched file) reads as {} like today, and is writable.
  assert.deepEqual(M.planStoreLoad(out(""), false), { action: "apply", parsed: null, hash: H })
  // Output that is not a snapshot.
  assert.deepEqual(M.planStoreLoad(null, true), { action: "fail" })
  assert.deepEqual(M.planStoreLoad("nothash\n{}", true), { action: "fail" })
})

test("the compare-and-swap store loads data and hash from one snapshot, not from FileView", () => {
  assert.match(STORE_QML, /GatoModel\.storeSnapshotScript\(root\.maxBytes\)/)
  assert.match(STORE_QML, /GatoModel\.planStoreLoad\(/)
  assert.doesNotMatch(STORE_QML, /STORE_HASH_SCRIPT/)
})

test("cas writer: a matching hash writes 0600 and prints the new file's hash", () => {
  const dir = tmpdir()
  try {
    const f = path.join(dir, "gato", "deck.json")
    // Missing file, never loaded: an empty expected hash writes (and makes the 0700 folder).
    let r = cas(f, f + ".lock", "", '{"a": 1}')
    assert.equal(r.status, 0, r.stderr)
    assert.equal(fs.readFileSync(f, "utf8"), '{"a": 1}\n')
    assert.equal(r.stdout, "ok " + sha(f) + "\n")
    assert.equal(mode(f), "600")
    assert.equal(mode(path.dirname(f)), "700")
    // A file that was 0644 (hand edit) comes back 0600; the lock file is private too.
    fs.chmodSync(f, 0o644)
    r = cas(f, f + ".lock", sha(f), '{"a": 2}')
    assert.equal(r.stdout, "ok " + sha(f) + "\n")
    assert.equal(fs.readFileSync(f, "utf8"), '{"a": 2}\n')
    assert.equal(mode(f), "600")
    assert.equal(mode(f + ".lock"), "600")
    assert.deepEqual(fs.readdirSync(path.dirname(f)).sort(), ["deck.json", "deck.json.lock"], "no temp file left")
    // Text with quotes, $, backslashes and newlines is written as given.
    const odd = '{"run": "echo \\"$HOME\\" `id` \'x\'\\n"}'
    r = cas(f, f + ".lock", sha(f), odd)
    assert.equal(fs.readFileSync(f, "utf8"), odd + "\n")
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("cas writer: empty, cut or never-closed stdin writes nothing, leaves no temp file and frees the lock", async () => {
  const dir = tmpdir()
  try {
    const f = path.join(dir, "deck.json")
    fs.writeFileSync(f, '{"keep": true}\n', { mode: 0o600 })
    const before = sha(f)
    for (const input of ["", '{"cu', '{"a": 1}\n{"extra"}\n']) {
      const r = cas(f, f + ".lock", before, '{"a": 1}', input)
      assert.notEqual(r.status, 0, JSON.stringify(input))
      assert.equal(M.parseCasResult(r.stdout).ok, false)
      assert.equal(fs.readFileSync(f, "utf8"), '{"keep": true}\n')
      assert.deepEqual(fs.readdirSync(dir).sort(), ["deck.json", "deck.json.lock"])
    }
    // stdin left open (a writer that never closes it): bounded by the 5 s read deadline.
    const t0 = Date.now()
    const p = spawn("sh", ["-c", M.STORE_CAS_SCRIPT, "sh", f, f + ".lock", before, "9"], { stdio: ["pipe", "pipe", "ignore"] })
    p.stdin.write('{"a": 1}')
    const code = await new Promise((res) => p.on("exit", res))
    p.stdin.destroy()
    const waited = Date.now() - t0
    assert.ok(waited >= 4000 && waited < 12000, "bounded, got " + waited + " ms")
    assert.notEqual(code, 0)
    assert.equal(fs.readFileSync(f, "utf8"), '{"keep": true}\n')
    assert.deepEqual(fs.readdirSync(dir).sort(), ["deck.json", "deck.json.lock"])
    assert.equal(spawnSync("flock", ["-n", f + ".lock", "true"]).status, 0, "lock is free")
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("cas writer: a FIFO at the path is never opened; the write fails at once and the lock is freed (L4)", async () => {
  const dir = tmpdir()
  let reader = null
  try {
    const f = path.join(dir, "deck.json")
    assert.equal(spawnSync("mkfifo", [f]).status, 0)
    reader = spawn("sh", ["-c", 'exec 3<"$1"; echo opened', "sh", f], { stdio: ["ignore", "pipe", "ignore"] })
    let opened = false
    reader.stdout.on("data", () => { opened = true })
    const t0 = Date.now()
    const r = cas(f, f + ".lock", "", '{"a": 1}')
    assert.ok(Date.now() - t0 < 3000, "returned at once")
    assert.notEqual(r.status, 0)
    assert.equal(M.parseCasResult(r.stdout).ok, false)
    await new Promise((res) => setTimeout(res, 200))
    assert.equal(opened, false, "the FIFO was never opened for writing")
    assert.ok(fs.lstatSync(f).isFIFO())
    assert.equal(spawnSync("flock", ["-n", f + ".lock", "true"]).status, 0, "lock is free")
  } finally {
    if (reader && reader.exitCode === null) reader.kill()
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

test("both writers refuse a document over 4 MiB before reading stdin; nothing written, lock freed (H8)", async () => {
  const dir = tmpdir()
  try {
    const f = path.join(dir, "deck.json")
    fs.writeFileSync(f, '{"keep": true}\n', { mode: 0o600 })
    const before = sha(f)
    const big = "x".repeat(M.STORE_MAX_BYTES + 1)
    // Exactly 4 MiB is allowed.
    const ok = "y".repeat(M.STORE_MAX_BYTES)
    let r = spawnSync("sh", ["-c", M.STORE_WRITE_SCRIPT, "sh", path.join(dir, "p.json"), String(M.STORE_MAX_BYTES)], { input: ok, timeout: 20000 })
    assert.equal(r.status, 0)
    fs.unlinkSync(path.join(dir, "p.json"))
    r = spawnSync("sh", ["-c", M.STORE_WRITE_SCRIPT, "sh", f, String(M.STORE_MAX_BYTES + 1)], { input: big, timeout: 20000 })
    assert.equal(r.status, 3)
    r = spawnSync("sh", ["-c", M.STORE_CAS_SCRIPT, "sh", f, f + ".lock", before, String(M.STORE_MAX_BYTES + 1)], { input: big, encoding: "utf8", timeout: 20000 })
    assert.equal(r.status, 3)
    assert.equal(M.parseCasResult(r.stdout).ok, false)
    assert.equal(fs.readFileSync(f, "utf8"), '{"keep": true}\n')
    assert.deepEqual(fs.readdirSync(dir).sort().filter((n) => n !== "deck.json.lock"), ["deck.json"], "no temp file")
    assert.equal(spawnSync("flock", ["-n", f + ".lock", "true"]).status, 0, "lock is free")
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("GatoStore refuses to write a document over its cap and tells the owner (H8, I-2)", () => {
  assert.match(STORE_QML, /signal tooLarge\(\)/)
  // Both paths check the byte count against the store's snapshot cap (never above 4 MiB) before starting a writer.
  assert.equal((STORE_QML.match(/w\.bytes > Math\.min\(root\.maxBytes, GatoModel\.STORE_MAX_BYTES\)/g) || []).length, 2)
  assert.match(STORE_QML, /function _refuseTooLarge\(\) \{[\s\S]*?console\.warn[\s\S]*?root\.tooLarge\(\)/)
})

test("no store reads its file through FileView (no preload, no file.reload)", () => {
  assert.match(STORE_QML, /preload: false/)
  // reload() and start-up go straight to the bounded snapshot, for every store (I-2).
  assert.match(STORE_QML, /function reload\(\) \{\s*root\.hashKnown = false\s*root\._snapshot\(\)\s*\}/)
  assert.match(STORE_QML, /Component\.onCompleted: if \(root\.path\) root\._snapshot\(\)/)
  // No FileView load handler starts the snapshot (it would wait on a whole-file read first).
  const fv = STORE_QML.slice(STORE_QML.indexOf("FileView {"))
  assert.doesNotMatch(fv, /_snapshot\(\)/)
})

test("cas writer: a stale hash prints conflict with the found hash and writes nothing", () => {
  const dir = tmpdir()
  try {
    const f = path.join(dir, "deck.json")
    fs.writeFileSync(f, '{"by": "gato"}\n', { mode: 0o600 })
    const before = sha(f)
    let r = cas(f, f + ".lock", "d".repeat(64), '{"by": "editor"}')
    assert.equal(r.status, 0)
    assert.equal(r.stdout, "conflict " + before + "\n")
    assert.equal(fs.readFileSync(f, "utf8"), '{"by": "gato"}\n')
    // Loaded as missing, but the file exists now: conflict too.
    r = cas(f, f + ".lock", "", '{"by": "editor"}')
    assert.equal(r.stdout, "conflict " + before + "\n")
    // Loaded, then deleted: conflict with an empty hash, and the file stays deleted.
    fs.unlinkSync(f)
    r = cas(f, f + ".lock", before, '{"by": "editor"}')
    assert.equal(r.stdout, "conflict \n")
    assert.equal(fs.existsSync(f), false)
    assert.equal(M.parseCasResult(r.stdout).ok, false)
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("cas writer: a symlinked deck.json stays a link and its target is replaced in place", () => {
  const dir = tmpdir()
  try {
    fs.mkdirSync(path.join(dir, "dotfiles"))
    fs.mkdirSync(path.join(dir, "gato"))
    const real = path.join(dir, "dotfiles", "deck.json")
    const link = path.join(dir, "gato", "deck.json")
    fs.writeFileSync(real, "{}\n", { mode: 0o600 })
    fs.symlinkSync(real, link)
    const r = cas(link, link + ".lock", sha(link), '{"x": 1}')
    assert.equal(r.stdout, "ok " + sha(real) + "\n")
    assert.ok(fs.lstatSync(link).isSymbolicLink())
    assert.equal(fs.readFileSync(real, "utf8"), '{"x": 1}\n')
    assert.deepEqual(fs.readdirSync(path.join(dir, "dotfiles")), ["deck.json"], "temp file was made beside the target")
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("cas writer: waits for a held lock, then writes", async () => {
  const dir = tmpdir()
  let holder = null
  try {
    const f = path.join(dir, "deck.json")
    fs.writeFileSync(f, "{}\n", { mode: 0o600 })
    holder = await holdLock(f + ".lock", 1)
    const t0 = Date.now()
    const r = await runAsync(["-c", M.STORE_CAS_SCRIPT, "sh", f, f + ".lock", sha(f), "15"], '{"late": true}\n')
    assert.ok(Date.now() - t0 >= 700, "the write waited for the lock")
    assert.equal(r.code, 0)
    assert.equal(r.out, "ok " + sha(f) + "\n")
    assert.equal(fs.readFileSync(f, "utf8"), '{"late": true}\n')
  } finally {
    if (holder && holder.exitCode === null) holder.kill()
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

test("cas writer: a lock held past 5 s fails without writing (the store treats it as a conflict)", async () => {
  const dir = tmpdir()
  let holder = null
  try {
    const f = path.join(dir, "deck.json")
    fs.writeFileSync(f, "{}\n", { mode: 0o600 })
    holder = await holdLock(f + ".lock", 30)
    const t0 = Date.now()
    const r = await runAsync(["-c", M.STORE_CAS_SCRIPT, "sh", f, f + ".lock", sha(f), "15"], '{"lost": true}\n')
    const waited = Date.now() - t0
    assert.ok(waited >= 4500 && waited < 15000, "bounded wait, got " + waited + " ms")
    assert.notEqual(r.code, 0)
    assert.equal(M.parseCasResult(r.out).ok, false)
    assert.equal(fs.readFileSync(f, "utf8"), "{}\n")
  } finally {
    if (holder && holder.exitCode === null) holder.kill()
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

test("runtimeFile guards an unset XDG_RUNTIME_DIR (P7)", () => {
  assert.equal(M.runtimeFile("/run/user/1000", "stewartjarod.gato.state"), "/run/user/1000/stewartjarod.gato.state")
  assert.equal(M.runtimeFile("/run/user/1000/", "x"), "/run/user/1000/x")
  for (const bad of [undefined, null, "", "undefined", "relative/dir"]) assert.equal(M.runtimeFile(bad, "x"), "", String(bad))
})

test("the user-facing name is Gato everywhere a person reads it (B6), and docs/graph is gone (B3)", () => {
  const fs = require("fs")
  const path = require("path")
  const root = path.join(__dirname, "..")
  const man = JSON.parse(fs.readFileSync(path.join(root, "manifest.json"), "utf8"))
  assert.equal(man.name, "Gato")
  assert.equal(man.barWidget.displayName, "Gato")
  for (const f of ["README.md", "App.qml", "QuickDrawer.qml", "DeckTab.qml", "PrompterService.qml", "TeleprompterOverlay.qml", "setup.sh", "docs/SPEC.md"]) {
    const text = fs.readFileSync(path.join(root, f), "utf8").replace(/importOmaGatoLayout/g, "")
    assert.ok(!/OmaGato/.test(text), f + " still says OmaGato")
  }
  assert.equal(fs.existsSync(path.join(root, "docs", "graph")), false)
})

// ---------------------------------------------------------------- every store loads through the bounded snapshot (I-2)
// lights.json, camera.json, prompter.json and state.json used to load through FileView (whole file, any file type).
function smallSnapshot(file) {
  return spawnSync("sh", ["-c", M.storeSnapshotScript(M.STORE_SMALL_MAX_BYTES), "sh", file],
    { encoding: "utf8", maxBuffer: 16 * 1024 * 1024, timeout: 20000 })
}

test("storeSnapshotScript(cap): the deck script is the 4 MiB one; the small stores' cap is 1 MiB", () => {
  assert.equal(M.STORE_SMALL_MAX_BYTES, 1048576)
  assert.equal(M.storeSnapshotScript(M.STORE_MAX_BYTES), M.STORE_SNAPSHOT_SCRIPT)
  assert.match(M.storeSnapshotScript(M.STORE_SMALL_MAX_BYTES), /head -c 1048577 /)
})

test("small store snapshot: a FIFO lights.json is refused without being opened (I-2)", async () => {
  const dir = tmpdir()
  let writer = null
  try {
    const f = path.join(dir, "lights.json")
    assert.equal(spawnSync("mkfifo", [f]).status, 0)
    writer = spawn("sh", ["-c", 'exec 3>"$1"; echo opened', "sh", f], { stdio: ["ignore", "pipe", "ignore"] })
    let opened = false
    writer.stdout.on("data", () => { opened = true })
    const t0 = Date.now()
    const r = spawnSync("sh", ["-c", M.storeSnapshotScript(M.STORE_SMALL_MAX_BYTES), "sh", f], { encoding: "utf8", timeout: 7000 })
    assert.ok(Date.now() - t0 < 2000, "returned without waiting")
    assert.equal(r.stdout, M.STORE_REFUSED + "\n")
    await new Promise((res) => setTimeout(res, 200))
    assert.equal(opened, false, "the FIFO was never opened for reading")
    assert.deepEqual(M.planPlainLoad(r.stdout), { action: "apply", parsed: null, invalid: true, refused: true })
  } finally {
    if (writer && writer.exitCode === null) writer.kill()
    fs.rmSync(dir, { recursive: true, force: true })
  }
})

test("small store snapshot: 1 MiB is read, 1 MiB + 1 is refused (I-2)", () => {
  const dir = tmpdir()
  try {
    const f = path.join(dir, "prompter.json")
    const body = '{"x": "' + "y".repeat(M.STORE_SMALL_MAX_BYTES - 10) + '"}'
    fs.writeFileSync(f, body.padEnd(M.STORE_SMALL_MAX_BYTES, " "))
    let r = smallSnapshot(f)
    assert.equal(r.status, 0)
    assert.equal(r.stdout.length, 65 + M.STORE_SMALL_MAX_BYTES)
    assert.equal(M.planPlainLoad(r.stdout).parsed.x.length, M.STORE_SMALL_MAX_BYTES - 10)
    fs.appendFileSync(f, " ")
    r = smallSnapshot(f)
    assert.equal(r.status, 0)
    assert.equal(r.stdout, M.STORE_REFUSED + "\n")
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("planPlainLoad: what a store without casWrites does with a snapshot (as FileView did)", () => {
  const H = "e".repeat(64)
  assert.deepEqual(M.planPlainLoad(""), { action: "apply", parsed: null, invalid: false, refused: false }, "missing")
  assert.deepEqual(M.planPlainLoad(H + "\n" + '{"a": 1}\n'), { action: "apply", parsed: { a: 1 }, invalid: false, refused: false })
  assert.deepEqual(M.planPlainLoad(H + "\n"), { action: "apply", parsed: {}, invalid: false, refused: false }, "empty file reads as {}")
  assert.deepEqual(M.planPlainLoad(H + "\n{ nope"), { action: "apply", parsed: null, invalid: true, refused: false })
  assert.deepEqual(M.planPlainLoad(null), { action: "fail" })
  assert.deepEqual(M.planPlainLoad("nothash\n{}"), { action: "fail" })
})

test("GatoStore loads every store through the snapshot; FileView only watches (I-2)", () => {
  assert.match(STORE_QML, /preload: false/)
  assert.doesNotMatch(STORE_QML, /file\.text\(\)|file\.reload\(\)|onLoaded:|onLoadFailed:/)
  assert.match(STORE_QML, /Component\.onCompleted: if \(root\.path\) root\._snapshot\(\)/)
  assert.match(STORE_QML, /GatoModel\.storeSnapshotScript\(root\.maxBytes\)/)
  assert.match(STORE_QML, /GatoModel\.planPlainLoad\(/)
  // 1 MiB unless the owner says otherwise; only the deck store does (4 MiB).
  assert.match(STORE_QML, /property int maxBytes: GatoModel\.STORE_SMALL_MAX_BYTES/)
  const read = (f) => fs.readFileSync(path.join(__dirname, "..", f), "utf8")
  assert.match(read("DeckService.qml"), /maxBytes: 4194304/)
  for (const f of ["LightsService.qml", "CameraService.qml", "PrompterService.qml", "Service.qml"]) {
    const src = read(f)
    const block = src.slice(src.indexOf("GatoStore {"), src.indexOf("}", src.indexOf("GatoStore {")))
    assert.doesNotMatch(block, /maxBytes/, f)
  }
  // A plain write never runs before the first load (it would write defaults over the real file).
  assert.match(STORE_QML, /if \(!root\.loaded \|\| snapshot\.running\) \{\s*root\._pending = true\s*return\s*\}/)
})

// ---------------------------------------------------------------- Qt name clashes
// A QML property named like one Item already has (GatoStore's `data`, DeckTab's `clip`) shadows it: qmllint 6.12.1
// warns, and `data` is Item's default property, so the store's own Timer and Process children bound it twice.
const ITEM_PROPERTIES = ["data", "resources", "children", "clip", "visible", "enabled", "opacity", "x", "y", "z",
  "width", "height", "state", "states", "transitions", "parent", "focus", "anchors", "rotation", "scale", "smooth",
  "antialiasing", "layer", "implicitWidth", "implicitHeight", "objectName", "activeFocus", "activeFocusOnTab",
  "baselineOffset", "transform", "transformOrigin", "containmentMask", "childrenRect", "visibleChildren"]

function qmlFiles() {
  const root = path.join(__dirname, "..")
  return fs.readdirSync(root).filter((f) => f.endsWith(".qml")).map((f) => [f, fs.readFileSync(path.join(root, f), "utf8")])
}

test("no QML property shadows an Item property", () => {
  const decl = new RegExp("^\\s*(?:(?:readonly|default|required)\\s+)*property\\s+[\\w<>.]+\\s+(" +
    ITEM_PROPERTIES.join("|") + ")\\b", "gm")
  const files = qmlFiles()
  assert.ok(files.length > 20)
  for (const [f, src] of files) {
    const hits = [...src.matchAll(decl)].map((m) => m[1])
    assert.deepEqual(hits, [], f + " declares " + hits.join(", "))
  }
})

test("GatoStore keeps its document in `doc`; no owner reads a store's `data`", () => {
  assert.match(STORE_QML, /^  property var doc: \(\{\}\)$/m)
  assert.doesNotMatch(STORE_QML, /root\.data\b/)
  let owners = 0
  for (const [f, src] of qmlFiles()) {
    for (const m of src.matchAll(/GatoStore \{\s*id: (\w+)/g)) {
      owners++
      assert.doesNotMatch(src, new RegExp("\\b" + m[1] + "\\.data\\b"), f + ": " + m[1] + ".data")
    }
  }
  assert.ok(owners >= 5, "found " + owners + " GatoStore owners")
})

test("parseMenuState reads back what menuState writes, and tolerates junk", () => {
  const text = M.menuState({ lightsOn: true, cameraPresent: true, prompterConnected: true, mode: "mirror" })
  assert.deepEqual(M.parseMenuState(text), { lights: "on", camera: "on", screen: "on", prompter: "mirror", playing: "no", inuse: "no", problems: [] })
  assert.equal(M.parseMenuState("").lights, "off")
  assert.equal(M.parseMenuState(undefined).camera, "absent")
  assert.equal(M.parseMenuState("__proto__=x\nlights=on\n=bad").lights, "on")
})

test("the state file carries camera-in-use and problems, and the icon reads them back without a service", () => {
  const text = M.menuState({ lightsOn: true, cameraInUse: true, statuses: { lights: degraded("Key Light unreachable", "Check it") } })
  const f = M.parseMenuState(text)
  assert.equal(f.inuse, "yes")
  assert.deepEqual(f.problems, ["Key Lights: Key Light unreachable"])
  const i = M.iconState({ anyOn: true, cameraInUse: true, problemTexts: f.problems })
  assert.equal(i.warning, true)
  assert.equal(i.accent, false)
  assert.equal(i.dot, true)
  assert.match(i.tooltip, /Key Light unreachable/)
  assert.equal(M.parseMenuState(M.menuState({ cameraInUse: true })).problems.length, 0)
})
