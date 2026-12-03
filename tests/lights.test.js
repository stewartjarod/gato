"use strict"
// Pure-model tests for LightsModel.js (Key Lights): avahi parsing of a scrubbed line, probe and control
// output, mired and kelvin stepping with clamping, shared brightness and temperature (Mixed), names and
// order merge, reconnect of unreachable lights, preferences import, and the status object. The helper's
// argument checks are run for real (no network: every case is refused before a request is made).
const test = require("node:test")
const assert = require("node:assert/strict")
const fs = require("fs")
const path = require("path")
const { spawnSync } = require("child_process")

// `.pragma library` is not valid JavaScript for node; strip that line before evaluating.
function load(file) {
  const src = fs.readFileSync(path.join(__dirname, "..", file), "utf8").replace(/^\.pragma library\s*$/m, "")
  const mod = { exports: {} }
  new Function("module", src)(mod)
  return mod.exports
}

const L = load("LightsModel.js")
const HELPER = path.join(__dirname, "..", "bin", "gato-keylight")

// Scrubbed avahi-browse -rtp line: documentation-style id and host, a private test address, avahi's \DDD
// escapes for the spaces in the name.
const AVAHI_LINE = '=;wlp3s0;IPv4;Elgato\\032Key\\032Light\\032Air;_elg._tcp;local;scrubbed-light.local;10.0.0.50;9123;"id=SCRUBBED0000" "pv=1.0"'

const light = (over) => {
  const o = Object.assign({ id: "A", label: "Key Light A", address: "10.0.0.2", port: 9123,
    reachable: true, on: true, brightness: 40, temperature: 213, lastSeen: 1 }, over || {})
  if (o.discoveryId === undefined) o.discoveryId = o.id
  return o
}

test("avahi: a scrubbed line becomes one row with the decoded label and the TXT id", () => {
  const rows = L.parseAvahi(AVAHI_LINE + "\n")
  assert.deepEqual(rows, [{ discoveryId: "SCRUBBED0000", label: "Elgato Key Light Air", address: "10.0.0.50", port: 9123 }])
})

test("avahi: unresolved, IPv6, public, bad-port and duplicate rows are dropped", () => {
  const unresolved = AVAHI_LINE.replace(/^=/, "+")
  const v6 = AVAHI_LINE.replace("IPv4", "IPv6")
  const publicAddr = AVAHI_LINE.replace("10.0.0.50", "8.8.8.8")
  const badPort = AVAHI_LINE.replace(";9123;", ";0;")
  const dup = AVAHI_LINE
  assert.equal(L.parseAvahi([unresolved, v6, publicAddr, badPort].join("\n")).length, 0)
  assert.equal(L.parseAvahi([AVAHI_LINE, dup].join("\n")).length, 1)
  assert.equal(L.parseAvahi("").length, 0)
})

test("avahi: without a TXT id the host stands in; UTF-8 escapes decode", () => {
  const line = '=;wlp3s0;IPv4;Licht\\195\\169;_elg._tcp;local;scrubbed-2.local;10.0.0.51;9123;'
  const rows = L.parseAvahi(line)
  assert.equal(rows[0].discoveryId, "scrubbed-2.local")
  assert.equal(rows[0].label, "Lichté")
})

test("private IPv4 only", () => {
  for (const a of ["10.1.2.3", "172.16.0.1", "172.31.255.1", "192.168.0.9", "169.254.1.1"]) assert.equal(L.isPrivateIPv4(a), true, a)
  for (const a of ["172.32.0.1", "8.8.8.8", "192.169.0.1", "fe80::1", "10.0.0.256", ""]) assert.equal(L.isPrivateIPv4(a), false, a)
})

test("parseProbe reads devices and tolerates junk", () => {
  const p = L.parseProbe(JSON.stringify({
    devices: [
      { id: "SER1", discoveryId: "SCRUBBED0000", address: "10.0.0.50", port: 9123, reachable: true, on: true, brightness: 30, temperature: 250 },
      { discoveryId: "SCRUBBED0001", address: "10.0.0.51", port: 9123, reachable: false, on: false, brightness: -1, temperature: -1 },
      { no: "discoveryId" }
    ],
    setupSupported: true, setupAvailable: false
  }))
  assert.equal(p.devices.length, 2)
  assert.equal(p.devices[0].id, "SER1")
  assert.equal(p.devices[1].id, "SCRUBBED0001")
  assert.equal(p.setupSupported, true)
  assert.equal(p.setupAvailable, false)
  assert.equal(L.parseProbe("not json"), null)
  assert.equal(L.parseProbe("{}"), null)
})

test("parseControl reads results and failures", () => {
  const c = L.parseControl(JSON.stringify({ results: [{ id: "A", ok: true, on: true, brightness: 10, temperature: 200 }, { id: "B", ok: false }], failures: 1 }))
  assert.equal(c.failures, 1)
  assert.equal(c.results[0].ok, true)
  assert.equal(c.results[1].ok, false)
  assert.equal(L.parseControl("[]"), null)
})

test("mired and kelvin: the 143-344 range is enforced in both directions", () => {
  assert.equal(L.kelvinToMired(2900), 344)   // 345 clamped to 344
  assert.equal(L.kelvinToMired(1000), 344)
  assert.equal(L.kelvinToMired(7000), 143)
  assert.equal(L.kelvinToMired(20000), 143)
  assert.equal(L.kelvinToMired(0), 344)
  assert.equal(L.miredToKelvin(344), 2907)
  assert.equal(L.miredToKelvin(143), 6993)
  assert.equal(L.miredToKelvin(10), 6993)
  assert.equal(L.miredToKelvin(999), 2907)
  assert.equal(L.miredToKelvin(L.kelvinToMired(4500)), 4505)
})

test("kelvin stepping: warmer lowers K, cooler raises it, both clamp to 2900-7000", () => {
  assert.equal(L.stepKelvin(4700, -1), 4450)
  assert.equal(L.stepKelvin(4700, +1), 4950)
  assert.equal(L.stepKelvin(2900, -1), 2900)
  assert.equal(L.stepKelvin(2907, -1), 2900)
  assert.equal(L.stepKelvin(7000, +1), 7000)
  assert.equal(L.stepKelvin(6950, +1), 7000)
  assert.equal(L.clampKelvin(9999), 7000)
  assert.equal(L.clampKelvin(NaN), 4500)
})

test("brightness stepping: 5 per press, clamped to 1-100", () => {
  assert.equal(L.stepBrightness(50, +1), 55)
  assert.equal(L.stepBrightness(50, -1), 45)
  assert.equal(L.stepBrightness(98, +1), 100)
  assert.equal(L.stepBrightness(3, -1), 1)
  assert.equal(L.stepBrightness(1, -1), 1)
  assert.equal(L.clampBrightness(0), 1)
  assert.equal(L.clampBrightness(250), 100)
  assert.equal(L.clampBrightness(undefined), 50)
})

test("summary: shared values when the reachable lights agree, Mixed (-1) when they differ", () => {
  const same = L.summary([light({ id: "A" }), light({ id: "B", brightness: 40, temperature: 213 })])
  assert.equal(same.brightness, 40)
  assert.equal(same.brightnessMixed, false)
  assert.equal(same.temperature, 213)
  const mixed = L.summary([light({ id: "A", brightness: 40 }), light({ id: "B", brightness: 60, temperature: 300 })])
  assert.equal(mixed.brightness, -1)
  assert.equal(mixed.brightnessMixed, true)
  assert.equal(mixed.avgBrightness, 50)
  assert.equal(mixed.temperatureMixed, true)
  assert.equal(mixed.avgMired, 257)
})

test("summary ignores unreachable lights and reports -1 when none is reachable", () => {
  const s = L.summary([light({ id: "A", brightness: 10 }), light({ id: "B", reachable: false, brightness: 90, on: true })])
  assert.equal(s.reachable, 1)
  assert.equal(s.brightness, 10)
  assert.equal(s.onCount, 1)
  const none = L.summary([light({ reachable: false })])
  assert.equal(none.brightness, -1)
  assert.equal(none.avgBrightness, -1)
  assert.equal(L.baseOf([light({ reachable: false })], "brightness"), -1)
})

test("baseOf: the shared value, else the average (Mixed); kelvin for temperature", () => {
  const known = [light({ id: "A", brightness: 40, temperature: 200 }), light({ id: "B", brightness: 60, temperature: 300 })]
  assert.equal(L.baseOf(known, "brightness"), 50)
  assert.equal(L.baseOf(known, "temperature"), L.miredToKelvin(250))
  assert.equal(L.baseOf([light({ temperature: 213 })], "temperature"), L.miredToKelvin(213))
})

test("reconcile: a new light is added, an unseen one stays listed as unreachable", () => {
  const rows = [{ discoveryId: "A", label: "Elgato Key Light Air", address: "10.0.0.2", port: 9123 }]
  const known = L.hydrate([{ id: "A", discoveryId: "A", label: "Key Light A" }, { id: "B", discoveryId: "B", label: "Key Light B" }])
  const devices = [{ id: "A", discoveryId: "A", address: "10.0.0.2", port: 9123, reachable: true, on: true, brightness: 30, temperature: 200 }]
  const next = L.reconcile(known, rows, devices, 1000)
  const a = next.find((e) => e.id === "A")
  const b = next.find((e) => e.id === "B")
  assert.equal(a.reachable, true)
  assert.equal(a.label, "Elgato Key Light Air")
  assert.equal(a.brightness, 30)
  assert.equal(a.lastSeen, 1000)
  assert.equal(b.reachable, false)
  assert.equal(b.label, "Key Light B")
  const added = L.reconcile(next, [], [{ id: "C", discoveryId: "C", address: "10.0.0.3", port: 9123, reachable: false, on: false, brightness: -1, temperature: -1 }], 2000)
  assert.equal(added.length, 3)
  assert.equal(added.find((e) => e.id === "C").reachable, false)
  assert.equal(known[0].reachable, false, "input is not changed")
})

test("reconcile matches a light by its advertised id when the serial was not known yet", () => {
  const known = L.hydrate([{ id: "ADVERTISED", discoveryId: "ADVERTISED", label: "Key Light" }])
  const next = L.reconcile(known, [], [{ id: "SERIAL", discoveryId: "ADVERTISED", address: "10.0.0.2", port: 9123, reachable: true, on: false, brightness: 5, temperature: 300 }], 5)
  assert.equal(next.length, 1)
  assert.equal(next[0].id, "ADVERTISED")
  assert.equal(next[0].reachable, true)
})

test("targetsFor: reachable lights only, optionally filtered by id", () => {
  const known = [light({ id: "A" }), light({ id: "B", reachable: false })]
  assert.deepEqual(L.targetsFor(known, null).map((t) => t.id), ["A"])
  assert.deepEqual(L.targetsFor(known, ["B"]), [])
  assert.deepEqual(L.targetsFor(known, ["A"])[0], { id: "A", discoveryId: "A", name: "Key Light A", address: "10.0.0.2", port: 9123 })
})

test("optimistic and result updates: brightness, kelvin to mired, failed lights turn unreachable", () => {
  const known = [light({ id: "A" }), light({ id: "B" })]
  const opt = L.applyOptimistic(known, ["A", "B"], "temperature", 2900)
  assert.equal(opt[0].temperature, 344)
  assert.equal(L.applyOptimistic(known, ["A"], "brightness", 250)[0].brightness, 100)
  assert.equal(L.applyOptimistic(known, ["A"], "off", null)[0].on, false)
  const after = L.applyResults(opt, [{ id: "A", ok: true, on: false, brightness: 80, temperature: 150 }, { id: "B", ok: false }], 9)
  assert.equal(after[0].brightness, 80)
  assert.equal(after[0].lastSeen, 9)
  assert.equal(after[1].reachable, false)
})

test("order and names: sorted by order, rest after by label, renames and resets", () => {
  const known = [light({ id: "A", label: "Zed" }), light({ id: "B", label: "Amy" }), light({ id: "C", label: "Bob" })]
  const names = L.renamed({}, "C", "  Desk  ")
  assert.equal(names.C, "Desk")
  const view = L.lightsView(known, names, ["C", "A"])
  assert.deepEqual(view.map((v) => v.id), ["C", "A", "B"])
  assert.equal(view[0].name, "Desk")
  assert.equal(view[2].name, "Amy")
  assert.deepEqual(L.renamed(names, "C", "   "), {}, "an empty name resets to the discovered label")
  assert.equal(L.renamed({}, "C", "x".repeat(80)).C.length, 64)
  assert.deepEqual(L.moveItem(["A", "B", "C"], 2, 0), ["C", "A", "B"])
  assert.deepEqual(L.moveItem(["A", "B", "C"], 0, 0), ["A", "B", "C"])
  assert.deepEqual(L.moveItem(["A", "B"], 0, 5), ["A", "B"])
})

test("preferences import: the upstream file maps to names, order and known lights", () => {
  const content = JSON.stringify({ version: 1, lights: {
    SCRUBBED0001: { discoveryId: "SCRUBBED0001", name: "Desk", order: 1 },
    SCRUBBED0000: { discoveryId: "SCRUBBED0000", name: "Ceiling", order: 0 },
    BROKEN: { name: "", order: 2 }
  } })
  const imported = L.parsePreferences(content)
  assert.deepEqual(imported.order, ["SCRUBBED0000", "SCRUBBED0001"])
  assert.equal(imported.names.SCRUBBED0001, "Desk")
  assert.equal(imported.names.BROKEN, undefined)
  assert.equal(imported.known.length, 2)
  assert.equal(L.parsePreferences('{"version":2,"lights":{}}'), null)
  assert.equal(L.parsePreferences("{oops"), null)
  const merged = L.mergeImport({ names: { SCRUBBED0001: "Renamed" }, order: [], known: [] }, imported)
  assert.equal(merged.names.SCRUBBED0001, "Renamed", "an existing rename wins")
  assert.deepEqual(merged.order, imported.order)
})

test("status: unavailable while looking, missing when none, degraded when a known light is unreachable", () => {
  assert.equal(L.status({}).state, "unavailable")
  assert.equal(L.status({ discovered: true, known: [] }).state, "missing")
  assert.equal(L.status({ discovered: true, known: [], setupAvailable: true }).state, "missing")
  assert.match(L.status({ discovered: true, known: [], setupAvailable: true }).fix, /set it up/)
  const ok = L.status({ discovered: true, known: [light({ id: "A" }), light({ id: "B", on: false })], lastSeen: 1700000000000.5 })
  assert.equal(ok.state, "ok")
  assert.equal(ok.summary, "2 lights, 1 on")
  assert.equal(ok.lastSeen, 1700000000000)
  const partial = L.status({ discovered: true, known: [light({ id: "A" }), light({ id: "B", reachable: false })] })
  assert.equal(partial.state, "degraded")
  assert.match(partial.problem, /1 Key Light not reachable/)
  assert.ok(partial.fix.length > 0)
  const none = L.status({ discovered: true, known: [light({ reachable: false })] })
  assert.equal(none.state, "degraded")
  assert.equal(L.status({ discovered: true, known: [light()], lookupError: "Key Light lookup failed" }).state, "unavailable")
  assert.equal(L.status({ discovered: true, known: [light({ on: false }), light({ id: "B", on: false })] }).summary, "2 lights, all off")
})

test("hydrate drops malformed entries and keeps the stored label", () => {
  const out = L.hydrate([null, { id: 5 }, { id: "A", label: "Left" }, { id: "A", label: "Dup" }, { id: "B", discoveryId: 7 }])
  assert.deepEqual(out.map((e) => e.id), ["A", "B"])
  assert.equal(out[0].label, "Left")
  assert.equal(out[0].reachable, false)
  assert.equal(out[1].discoveryId, "B")
})

test("helper refuses bad input before any request (no network needed)", () => {
  const run = (...args) => spawnSync("bash", [HELPER, ...args], { encoding: "utf8", timeout: 20000 })
  assert.equal(spawnSync("bash", ["-n", HELPER]).status, 0, "bash -n")
  assert.equal(run().status, 2, "no command")
  assert.equal(run("nope").status, 2)
  assert.equal(run("control", "explode", "-", "[]").status, 2, "unknown action")
  assert.equal(run("control", "brightness", "0", '[{"id":"A","discoveryId":"A","name":"A","address":"10.0.0.2","port":9123}]').status, 2, "brightness below 1")
  assert.equal(run("control", "temperature", "9000", '[{"id":"A","discoveryId":"A","name":"A","address":"10.0.0.2","port":9123}]').status, 2, "kelvin above range")
  assert.equal(run("control", "on", "-", '[{"id":"A","discoveryId":"A","name":"A","address":"8.8.8.8","port":9123}]').status, 2, "public address refused")
  assert.equal(run("probe", '[{"discoveryId":"A","address":"8.8.8.8","port":9123}]').status, 2, "probe refuses public address")
  assert.equal(run("probe", '{"not":"an array"}').status, 2)
})

test("helper probe of nothing reports the setup flags as JSON", () => {
  const r = spawnSync("bash", [HELPER, "probe", "[]"], { encoding: "utf8", timeout: 20000 })
  assert.equal(r.status, 0, r.stderr)
  const out = JSON.parse(r.stdout)
  assert.deepEqual(out.devices, [])
  assert.equal(typeof out.setupSupported, "boolean")
  assert.equal(typeof out.setupAvailable, "boolean")
})

// ---------------------------------------------------------------- output caps (L2) and the guarded import (L4)

const capRun = (argv, max, secs) => {
  const a = L.cappedCommand(argv, max, secs === undefined ? 30 : secs)
  return spawnSync(a[0], a.slice(1), { encoding: "utf8", timeout: 10000, maxBuffer: 8 * 1024 * 1024 })
}

test("cappedCommand: argv passes through untouched, output stops after max + 1 bytes, exit code kept", () => {
  const a = L.cappedCommand(["timeout", "8", "avahi-browse", "-rtp", "_elg._tcp"], 262144, 11)
  assert.deepEqual(a.slice(0, 2), ["sh", "-c"])
  assert.deepEqual(a.slice(3), ["sh", "262145", "11", "timeout", "8", "avahi-browse", "-rtp", "_elg._tcp"])
  // A flood is cut at max + 1 bytes (one more than allowed, so a cut is detectable).
  let r = capRun(["yes", "0123456789"], 1000)
  assert.equal(Buffer.byteLength(r.stdout), 1001)
  assert.equal(L.outputTruncated(r.stdout, 1000), true)
  // Exit code and stderr of the command are kept; arguments are never re-parsed by the shell.
  r = capRun(["sh", "-c", 'printf "%s\\n" "$1"; echo oops >&2; exit 3', "sh", "a b; $(id) `x`"], 1000)
  assert.equal(r.status, 3)
  assert.equal(r.stdout, "a b; $(id) `x`\n")
  assert.equal(r.stderr, "oops\n")
  assert.equal(L.outputTruncated(r.stdout, 1000), false)
  r = capRun(["true"], 10)
  assert.equal(r.status, 0)
  assert.equal(r.stdout, "")
})

test("cappedCommand caps stderr at 64 KiB too, and keeps stdout and the exit code apart (M-3)", () => {
  assert.equal(L.STDERR_BYTES, 65536)
  // A stderr flood stops at 64 KiB; stdout and the exit code are untouched.
  let r = capRun(["sh", "-c", 'echo out; yes 0123456789 | head -c 400000 >&2; exit 4'], 1000)
  assert.equal(r.status, 4)
  assert.equal(r.stdout, "out\n")
  assert.equal(Buffer.byteLength(r.stderr), 65536)
  // Both floods at once: each stream keeps its own cap.
  r = capRun(["sh", "-c", 'yes aaaa | head -c 400000 & yes bbbb | head -c 400000 >&2; wait'], 1000)
  assert.equal(Buffer.byteLength(r.stdout), 1001)
  assert.ok(/^(aaaa\n)+a*$/.test(r.stdout), "stdout has only stdout")
  assert.equal(Buffer.byteLength(r.stderr), 65536)
  assert.ok(/^(bbbb\n)+b*$/.test(r.stderr), "stderr has only stderr")
})

test("cappedCommand: a chatty child is drained, not killed; its exit code 0 survives and stderr stays capped", () => {
  const r = capRun(["sh", "-c", 'yes e | head -c 400000 >&2; yes o | head -c 400000; echo done >&2; exit 0'], 1000)
  assert.equal(r.status, 0)
  assert.equal(Buffer.byteLength(r.stderr), 65536)
  assert.equal(Buffer.byteLength(r.stdout), 1001, "stdout cut stays detectable")
})

test("outputTruncated counts UTF-8 bytes; completeLines drops a cut last line", () => {
  assert.equal(L.outputTruncated("é".repeat(5), 10), false)
  assert.equal(L.outputTruncated("é".repeat(5) + "x", 10), true)
  assert.equal(L.completeLines("a\nb\nc"), "a\nb\n")
  assert.equal(L.completeLines("a\nb\n"), "a\nb\n")
  assert.equal(L.completeLines("partial"), "")
})

test("a truncated avahi dump is parsed without its cut line", () => {
  const full = AVAHI_LINE + "\n" + AVAHI_LINE.replace("10.0.0.50", "10.0.0.51").replace("SCRUBBED0000", "SCRUBBED0001") + "\n"
  const cut = full.slice(0, full.length - 30)
  assert.equal(L.parseAvahi(L.completeLines(cut)).length, 1)
})

test("LightsService caps avahi at 256 KiB and the helper at 1 MiB, and handles a cut", () => {
  const svc = fs.readFileSync(path.join(__dirname, "..", "LightsService.qml"), "utf8")
  const run = fs.readFileSync(path.join(__dirname, "..", "LightsRun.qml"), "utf8")
  assert.match(run, /property int maxBytes: 0/)
  assert.match(run, /Model\.outputTruncated\(run\._out, run\.maxBytes\)/)
  for (const [id, max] of [["avahi", 262144], ["probe", 1048576], ["control", 1048576], ["setup", 1048576]]) {
    assert.match(svc, new RegExp("id: " + id + "\\n\\s*maxBytes: " + max), id)
  }
  assert.match(svc, /avahi\.truncated \? Model\.completeLines\(output\) : output/)
  assert.match(svc, /probe\.truncated/)
})

test("the keylights preferences import is a guarded read, and Lights becomes ready whatever it returns (L4)", () => {
  const svc = fs.readFileSync(path.join(__dirname, "..", "LightsService.qml"), "utf8")
  assert.doesNotMatch(svc, /FileView/)
  assert.match(svc, /PrompterModel\.guardedReadCommand\(Quickshell\.env\("HOME"\) \+ "\/\.config\/omarchy\/keylights\/preferences\.json", 262144\)/)
  assert.match(svc, /onExited: function\(code\) \{\s*root\._prefsCode = code\s*root\._prefsText = code === 0 \? String\(prefsOut\.text\) : ""\s*root\._prefsRead = true\s*root\._tryReady\(\)/)
})

test("cappedCommand ends the command at its own deadline, so it never outlives the call (minor 2)", () => {
  const t0 = Date.now()
  const r = capRun(["sh", "-c", "echo start; exec sleep 30"], 1000, 1)
  const waited = Date.now() - t0
  assert.ok(waited < 5000, "ended by the inner deadline, got " + waited + " ms")
  assert.equal(r.stdout, "start\n")
  assert.notEqual(r.status, 0)
  const run = fs.readFileSync(path.join(__dirname, "..", "LightsRun.qml"), "utf8")
  assert.match(run, /Model\.cappedCommand\(argv, run\.maxBytes, Math\.max\(1, Math\.floor\(run\.timeoutMs \/ 1000\) - 1\)\)/)
})

test("the preferences import keeps trying after a refused or slow read (exit 4/124) and says why", () => {
  const P = load("PrompterModel.js")
  assert.deepEqual(P.guardedImportPlan(0), { read: true, migrate: true, reason: "" })
  assert.deepEqual(P.guardedImportPlan(3), { read: false, migrate: true, reason: "" })
  for (const c of [4, 124]) {
    const p = P.guardedImportPlan(c)
    assert.equal(p.read, false)
    assert.equal(p.migrate, false, String(c))
    assert.notEqual(p.reason, "")
  }
  for (const c of [7, 8, 9, 1]) {
    const p = P.guardedImportPlan(c)
    assert.deepEqual([p.read, p.migrate], [false, true], String(c))
    assert.notEqual(p.reason, "")
  }
  const svc = fs.readFileSync(path.join(__dirname, "..", "LightsService.qml"), "utf8")
  assert.match(svc, /plan = PrompterModel\.guardedImportPlan\(root\._prefsCode\)/)
  assert.match(svc, /if \(plan\.migrate\) \{[\s\S]*?store\.set\("migrated", true\)/)
})

// ---------------------------------------------------------------- self-heal: active browse and last known address

const probeDev = (over) => Object.assign({ id: "SER1", discoveryId: "MAC1", address: "10.0.0.7", port: 9123,
  reachable: true, on: true, brightness: 40, temperature: 200 }, over || {})
const storedLight = (over) => ({ id: "SER1", discoveryId: "MAC1", label: "Desk", address: "10.0.0.7", port: 9123, ...(over || {}) })

test("LightsService discovers with an active browse (-rtp), never the cache dump (-c)", () => {
  const svc = fs.readFileSync(path.join(__dirname, "..", "LightsService.qml"), "utf8")
  assert.match(svc, /"avahi-browse", "-rtp", "_elg\._tcp"/)
  assert.doesNotMatch(svc, /-rcp|"-c"/)
})

test("persistKnown stores a valid address and port, and nothing else about state", () => {
  const out = L.persistKnown([light({ id: "SER1", discoveryId: "MAC1", address: "10.0.0.7", port: 9123 })])
  assert.deepEqual(out, [{ id: "SER1", discoveryId: "MAC1", label: "Key Light A", address: "10.0.0.7", port: 9123 }])
  const bad = L.persistKnown([light({ address: "8.8.8.8", port: 9123 }), light({ id: "B", address: "10.0.0.2", port: 0 }), light({ id: "C", address: "" })])
  for (const e of bad) { assert.equal(e.address, undefined); assert.equal(e.port, undefined) }
})

test("hydrate restores a stored address and port; a public or malformed one is dropped", () => {
  const out = L.hydrate([storedLight(), storedLight({ id: "B", discoveryId: "B", address: "8.8.8.8" }), storedLight({ id: "C", discoveryId: "C", port: 70000 }),
    { id: "D", discoveryId: "D", label: "x", address: "10.0.0.9" }])
  assert.equal(out[0].address, "10.0.0.7")
  assert.equal(out[0].port, 9123)
  assert.equal(out[1].address, "")
  assert.equal(out[2].address, "")
  assert.equal(out[3].address, "10.0.0.9")
  assert.equal(out[3].port, 9123, "port defaults to 9123")
  assert.equal(out[0].reachable, false)
})

test("probeTargets adds the last address of a known light that discovery did not see", () => {
  const known = L.hydrate([storedLight(), storedLight({ id: "SER2", discoveryId: "MAC2", address: "10.0.0.8" })])
  const rows = [{ discoveryId: "MAC2", label: "x", address: "10.0.0.20", port: 9123 }]
  const t = L.probeTargets(rows, known)
  assert.deepEqual(t, [
    { discoveryId: "MAC2", address: "10.0.0.20", port: 9123 },
    { discoveryId: "MAC1", address: "10.0.0.7", port: 9123, quick: true }
  ])
  assert.deepEqual(L.addressOnlyIds(rows, known), ["MAC1"])
  assert.deepEqual(L.probeTargets(rows), [{ discoveryId: "MAC2", address: "10.0.0.20", port: 9123 }], "known is optional")
  assert.deepEqual(L.probeTargets([], L.hydrate([{ id: "N", discoveryId: "N", label: "x" }])), [], "no stored address, no target")
  assert.deepEqual(L.probeTargets([], L.hydrate([storedLight({ id: "MAC1" })])), [], "a light with no serial yet is never adopted by address")
})

test("a probe whose serial matches the known id restores the light via address", () => {
  const known = L.hydrate([storedLight()])
  const ids = L.addressOnlyIds([], known)
  const next = L.reconcile(known, [], [probeDev()], 500, ids)
  assert.equal(next[0].reachable, true)
  assert.equal(next[0].via, "address")
  assert.equal(next[0].address, "10.0.0.7")
  assert.equal(next[0].lastSeen, 500)
  assert.equal(L.lightsView(next, {}, [])[0].via, "address")
  // Controlled exactly like a discovered light: the same target, with the stored address.
  assert.deepEqual(L.targetsFor(next, null), [{ id: "SER1", discoveryId: "MAC1", name: "Desk", address: "10.0.0.7", port: 9123 }])
})

test("a probe whose serial differs never adopts the light", () => {
  const known = L.hydrate([storedLight()])
  const next = L.reconcile(known, [], [probeDev({ id: "OTHER" })], 500, L.addressOnlyIds([], known))
  assert.equal(next.length, 1, "no new light is added either")
  assert.equal(next[0].id, "SER1")
  assert.equal(next[0].reachable, false)
  assert.notEqual(next[0].via, "address")
  assert.equal(next[0].address, "10.0.0.7")
})

test("an unreachable address probe leaves the light unreachable and keeps its address", () => {
  const known = L.hydrate([storedLight()])
  const next = L.reconcile(known, [], [probeDev({ reachable: false, on: false, brightness: -1, temperature: -1 })], 500, ["MAC1"])
  assert.equal(next[0].reachable, false)
  assert.equal(next[0].address, "10.0.0.7")
})

test("discovery at a new address replaces the stored one and marks via discovery", () => {
  const known = L.hydrate([storedLight()])
  const rows = [{ discoveryId: "MAC1", label: "Elgato", address: "10.0.0.99", port: 9124 }]
  const next = L.reconcile(known, rows, [probeDev({ address: "10.0.0.99", port: 9124 })], 600, L.addressOnlyIds(rows, known))
  assert.equal(next[0].address, "10.0.0.99")
  assert.equal(next[0].port, 9124)
  assert.equal(next[0].via, "discovery")
  assert.equal(L.persistKnown(next)[0].address, "10.0.0.99")
})

test("a probe result with a non-private address or bad port never overwrites the stored address", () => {
  const known = L.hydrate([storedLight()])
  const rows = [{ discoveryId: "MAC1", label: "Elgato", address: "10.0.0.7", port: 9123 }]
  for (const bad of [{ address: "8.8.8.8" }, { port: 0 }, { port: 70000 }, { address: "" }]) {
    const next = L.reconcile(known, rows, [probeDev(bad)], 600, [])
    assert.equal(next[0].address, "10.0.0.7", JSON.stringify(bad))
    assert.equal(next[0].port, 9123, JSON.stringify(bad))
  }
})

test("the Lights tab row shows 'found by address' muted and plain, only for via address", () => {
  const row = fs.readFileSync(path.join(__dirname, "..", "LightRow.qml"), "utf8")
  assert.match(row, /found by address/)
  assert.match(row, /visible: !root\.editing && root\.light\.via === "address"/)
  const block = row.slice(row.indexOf("found by address") - 400, row.indexOf("found by address") + 400)
  assert.match(block, /textFormat: Text\.PlainText/)
  assert.match(block, /color: Commons\.Color\.muted/)
})

test("an address probe answering with another known light's serial changes neither light", () => {
  const known = L.hydrate([storedLight(), storedLight({ id: "SER2", discoveryId: "MAC2", address: "10.0.0.8" })])
  const ids = L.addressOnlyIds([], known)
  assert.deepEqual(ids.sort(), ["MAC1", "MAC2"])
  const next = L.reconcile(known, [], [probeDev({ id: "SER2", discoveryId: "MAC1", on: true, brightness: 99 })], 700, ids)
  for (const e of next) { assert.equal(e.reachable, false); assert.equal(e.brightness, -1) }
})

test("address-only targets ask for one short attempt; discovered rows do not", () => {
  const known = L.hydrate([storedLight()])
  assert.equal(L.probeTargets([], known)[0].quick, true)
  assert.equal(L.probeTargets([{ discoveryId: "X", label: "x", address: "10.0.0.2", port: 9123 }])[0].quick, undefined)
})

test("backoff schedule: 1, 2, 4, 8, 16 polls, capped at 20", () => {
  assert.deepEqual([0, 1, 2, 3, 4, 5, 6, 40].map(L.backoffWait), [0, 1, 2, 4, 8, 16, 20, 20])
})

test("backoff: a failed address probe skips the light, counts down, then retries; success or discovery resets", () => {
  const known = L.hydrate([storedLight()])
  let b = L.updateBackoff({}, known, ["MAC1"])
  assert.deepEqual(b, { SER1: { fails: 1, wait: 1 } })
  assert.deepEqual(L.addressOnlyIds([], known, b), [], "skipped this poll")
  assert.deepEqual(L.probeTargets([], known, b), [])
  b = L.updateBackoff(b, known, [])
  assert.deepEqual(b, { SER1: { fails: 1, wait: 0 } })
  assert.deepEqual(L.addressOnlyIds([], known, b), ["MAC1"], "probed again")
  b = L.updateBackoff(b, known, ["MAC1"])
  assert.deepEqual(b.SER1, { fails: 2, wait: 2 })
  const restored = known.map((e) => Object.assign({}, e, { reachable: true }))
  assert.deepEqual(L.updateBackoff(b, restored, ["MAC1"]), {})
  assert.deepEqual(L.updateBackoff(b, restored, []), {}, "seen by discovery resets too")
})

test("helper accepts a quick flag in probe targets and refuses a non-boolean one", () => {
  const run = (t) => spawnSync("bash", [HELPER, "probe", t], { encoding: "utf8", timeout: 20000 })
  assert.equal(run('[{"discoveryId":"a","address":"8.8.8.8","port":9123,"quick":true}]').status, 2)
  assert.equal(run('[{"discoveryId":"a","address":"10.0.0.2","port":9123,"quick":"yes"}]').status, 2)
})
