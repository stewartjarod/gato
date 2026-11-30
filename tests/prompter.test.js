"use strict"
// Pure-model tests for PrompterModel.js: Prompter and Screen-off detection from a `monitors all` fixture,
// profile fingerprints, wl-mirror argv, meeting and camera detection, autopilot decisions, Markdown chapters,
// speed clamping, the setup doctor, status rules and the one-time state import. Ported checks keep the
// upstream names (Dominic Boettger, MIT). Run: node --test tests/prompter.test.js
const test = require("node:test")
const assert = require("node:assert/strict")
const fs = require("fs")
const path = require("path")

// `.pragma library` is not valid JavaScript for node; strip that line before evaluating (same loader as gato.test.js).
function load(file) {
  const src = fs.readFileSync(path.join(__dirname, "..", file), "utf8").replace(/^\.pragma library\s*$/m, "")
  const mod = { exports: {} }
  new Function("module", src)(mod)
  return mod.exports
}
function fixture(name) {
  return JSON.parse(fs.readFileSync(path.join(__dirname, "fixtures", "prompter", name), "utf8"))
}

const M = load("PrompterModel.js")
const offList = fixture("monitors-all-screen-off.json")
const onList = fixture("monitors-all-screen-on.json")

// ---------------------------------------------------------------------------
// Detection (ported + Screen off)

test("the Prompter is found by EDID make IDI and model starting Elgato Prom", () => {
  assert.equal(M.findPrompter(offList).name, "DVI-I-2")
  assert.equal(M.isPrompterMonitor({ make: "IDI", model: "Elgato Prom." }), true)
  assert.equal(M.isPrompterMonitor({ make: "IDI", model: "Other" }), false)
  assert.equal(M.isPrompterMonitor({ make: "Dell", model: "Elgato Prom." }), false)
  assert.equal(M.findPrompter([]), null)
  assert.equal(M.findPrompter(undefined), null)
})

test("a disabled Prompter from monitors all reads as Screen off, not disconnected", () => {
  assert.equal(M.isScreenOff(offList), true)
  assert.equal(M.findPrompter(offList) !== null, true, "still listed while disabled")
  assert.equal(M.isScreenOff(onList), false)
  assert.equal(M.isScreenOff([offList[0], offList[1]]), false, "no Prompter at all is not Screen off")
})

test("the Prompter is never a mirror source; disabled outputs are not sources either", () => {
  const names = M.sourceCandidates(offList).map((m) => m.name)
  assert.deepEqual(names, ["DP-3", "HDMI-A-1"])
  const lidClosed = offList.map((m) => (m.name === "HDMI-A-1" ? Object.assign({}, m, { disabled: true }) : m))
  assert.deepEqual(M.sourceCandidates(lidClosed).map((m) => m.name), ["DP-3"])
})

test("monitorByName and monitorForClient resolve against the list", () => {
  assert.equal(M.monitorByName(offList, "DP-3").id, 0)
  assert.equal(M.monitorByName(offList, "nope"), null)
  assert.equal(M.monitorForClient({ monitor: 1 }, offList).name, "HDMI-A-1")
  assert.equal(M.monitorForClient(null, offList), null)
})

test("parseMonitors is forgiving: bad JSON gives an empty list", () => {
  assert.equal(M.parseMonitors(JSON.stringify(offList)).length, 3)
  assert.deepEqual(M.parseMonitors("not json"), [])
  assert.deepEqual(M.parseMonitors('{"a":1}'), [])
})

// ---------------------------------------------------------------------------
// Profiles: the fingerprint must not change with Screen off/on or with cable ports

test("the fingerprint ignores ports and survives Screen off and on", () => {
  assert.equal(M.setupFingerprint(offList), M.setupFingerprint(onList))
  const replugged = offList.map((m) => Object.assign({}, m, { name: m.name + "-x" }))
  assert.equal(M.setupFingerprint(offList), M.setupFingerprint(replugged))
})

test("a disabled laptop-style output leaves the fingerprint, as upstream's enabled-only list did", () => {
  const lidClosed = offList.map((m) => (m.name === "HDMI-A-1" ? Object.assign({}, m, { disabled: true }) : m))
  assert.notEqual(M.setupFingerprint(lidClosed), M.setupFingerprint(offList))
  assert.equal(M.setupFingerprint(lidClosed).indexOf("Monitor 24"), -1)
  assert.notEqual(M.setupFingerprint(lidClosed).indexOf("Elgato Prom."), -1, "the Prompter always counts")
})

test("monitorKey joins make, model and serial", () => {
  assert.equal(M.monitorKey({ make: "A", model: "B", serial: "C" }), "A|B|C")
  assert.equal(M.monitorKey(null), "")
})

test("profileFor gives defaults for an unknown setup and a sanitised copy for a known one", () => {
  const d = M.profileFor({}, "x")
  assert.equal(d.mode, "idle")
  assert.equal(d.autopilot, "off")
  assert.equal(d.scaling, "fit")
  const p = M.profileFor({ x: { mode: "bogus", scaling: "cover", autopilot: "instant", flip: 1 } }, "x")
  assert.equal(p.mode, "idle")
  assert.equal(p.scaling, "cover")
  assert.equal(p.autopilot, "instant")
  assert.equal(p.flip, false, "only a real true sets flip")
})

// ---------------------------------------------------------------------------
// Screen off / on commands

test("Screen off dispatches the Lua that disables the output", () => {
  assert.deepEqual(M.screenOffArgv("DVI-I-2"),
    ["hyprctl", "dispatch", 'hl.monitor({ output = "DVI-I-2", disabled = true })'])
})

test("Screen off refuses a connector name that could escape the Lua string", () => {
  assert.equal(M.screenOffArgv('DVI"; os.execute("x")'), null)
  assert.equal(M.screenOffArgv(""), null)
  assert.equal(M.screenOffArgv("a".repeat(80)), null)
})

test("Screen on reloads Hyprland so monitors.lua re-enables the output with its rule", () => {
  assert.deepEqual(M.screenOnArgv(), ["hyprctl", "reload"])
})

// ---------------------------------------------------------------------------
// wl-mirror (ported)

test("wl-mirror argv for a display", () => {
  assert.deepEqual(
    M.wlMirrorCommand({ prompterName: "DVI-I-1", source: "DP-7", flip: true, scaling: "fit", showCursor: false }),
    ["wl-mirror", "--stream", "--fullscreen-output", "DVI-I-1", "-s", "fit", "--no-show-cursor", "-t", "flipX", "DP-7"])
})

test("wl-mirror argv for a region", () => {
  assert.deepEqual(
    M.wlMirrorCommand({ prompterName: "DVI-I-1", region: "0,0 3840x2160 DP-7", scaling: "cover", showCursor: true }),
    ["wl-mirror", "--stream", "--fullscreen-output", "DVI-I-1", "-s", "cover", "-r", "0,0 3840x2160 DP-7"])
})

test("stdin option lines for a running wl-mirror", () => {
  assert.equal(M.streamRegionLine("1,2 3x4 DP-3"), "-r '1,2 3x4 DP-3'")
  assert.equal(M.streamRegionLine("a'b"), "-r 'ab'", "quotes are stripped")
  assert.equal(M.streamTransformLine(true), "-t flipX")
  assert.equal(M.streamTransformLine(false), "-t normal")
  assert.equal(M.streamScalingLine("cover"), "-s cover")
  assert.equal(M.streamScalingLine("nope"), "-s fit")
  assert.equal(M.streamCursorLine(true), "--show-cursor")
  assert.equal(M.streamCursorLine(false), "--no-show-cursor")
})

test("region for a client on a 4k display stays global", () => {
  const samsung = { name: "DP-7", x: 1024, y: 0, width: 3840, height: 2160, scale: 1 }
  assert.equal(M.regionForClient({ at: [1224, 100], size: [1280, 720] }, samsung), "1224,100 1280x720 DP-7")
})

test("region clamps to a scaled output", () => {
  const laptop = { name: "eDP-1", x: 4864, y: 0, width: 2880, height: 1920, scale: 2 }
  assert.equal(M.regionForClient({ at: [4864, 0], size: [2000, 2000] }, laptop), "4864,0 1440x960 eDP-1")
  assert.equal(M.regionForClient({ at: [9000, 0], size: [10, 10] }, laptop), "", "fully off-screen gives no region")
})

test("full output region is global and in logical pixels", () => {
  assert.equal(M.regionForOutput({ name: "DP-3", x: 0, y: 450, width: 3840, height: 2160, scale: 1.25 }),
    "0,450 3072x1728 DP-3")
  assert.equal(M.regionForOutput(null), "")
})

// ---------------------------------------------------------------------------
// Meeting windows (ported)

test("meeting windows match by class first, then by title", () => {
  assert.equal(M.matchMeetingWindow({ class: "teams-for-linux" }, null, null), true)
  assert.equal(M.matchMeetingWindow({ class: "us.zoom.Zoom" }, null, null), true)
  assert.equal(M.matchMeetingWindow({ class: "chrome-abc-Default", title: "Google Meet" }, null, null), false)
  assert.equal(M.matchMeetingTitle({ title: "Microsoft Teams | Call" }, null), true)
  assert.equal(M.matchMeetingTitle({ title: "Notes" }, null), false)
})

test("the focused meeting window wins within a rank and a Prompter window is skipped", () => {
  const clients = [
    { address: "0x1", class: "teams-for-linux", mapped: true, focusHistoryID: 1, monitor: 1 },
    { address: "0x2", class: "teams-for-linux", mapped: true, focusHistoryID: 0, monitor: 1 },
    { address: "0x3", class: "teams-for-linux", mapped: true, focusHistoryID: 0, monitor: 2 },
    { address: "0x4", class: "at.yrlf.wl_mirror", mapped: true, focusHistoryID: 0, monitor: 1 }
  ]
  assert.equal(M.findMeetingClient(clients, offList).address, "0x2")
  assert.equal(M.findMeetingClient([{ address: "0x9", class: "kitty", title: "x", mapped: true }], offList), null)
})

// ---------------------------------------------------------------------------
// Camera holders (ported)

test("camera poll output: malformed lines are skipped, chains keep pids above 1", () => {
  const text = fs.readFileSync(path.join(__dirname, "fixtures", "prompter", "camera-holders.txt"), "utf8")
  const holders = M.parseCameraHolders(text)
  assert.equal(holders.length, 2)
  assert.deepEqual(holders[0], { device: "/dev/video0", comm: "obs", chain: [1234, 1000, 999] })
  assert.deepEqual(holders[1].chain, [4321, 3])
  assert.deepEqual(M.parseCameraHolders(""), [])
})

test("a camera held by a browser child maps to the window of its parent", () => {
  const holders = [{ device: "/dev/video0", comm: "Web Content", chain: [500, 400] }]
  const clients = [
    { address: "0xa", class: "chromium", title: "Notes", pid: 300, mapped: true, monitor: 1, focusHistoryID: 0 },
    { address: "0xb", class: "chromium", title: "Meet - standup", pid: 400, mapped: true, monitor: 1, focusHistoryID: 1 },
    { address: "0xc", class: "chromium", title: "Other", pid: 999, mapped: true, monitor: 1, focusHistoryID: 0 }
  ]
  assert.equal(M.windowForCameraHolders(clients, holders, offList).address, "0xb")
  assert.equal(M.windowForCameraHolders(clients, [], offList), null)
})

test("the camera poll script is bounded by a timeout and a size cap", () => {
  assert.match(M.CAMERA_POLL_SCRIPT, /^timeout 4 sh -c/)
  assert.match(M.CAMERA_POLL_SCRIPT, /head -c 8192$/)
})

// ---------------------------------------------------------------------------
// Autopilot decisions (SPEC: ask or instant, stop or remind 8 s after the call)

test("normalizeAutopilot accepts the three modes, on as ask, and nothing else", () => {
  assert.equal(M.normalizeAutopilot("off"), "off")
  assert.equal(M.normalizeAutopilot("ask"), "ask")
  assert.equal(M.normalizeAutopilot("on"), "ask")
  assert.equal(M.normalizeAutopilot(" INSTANT "), "instant")
  assert.equal(M.normalizeAutopilot("bogus"), "")
  assert.equal(M.normalizeAutopilot(undefined), "")
})

test("a call start offers in ask mode, mirrors in instant mode, and does nothing when off or busy", () => {
  const base = { connected: true, mode: "idle" }
  assert.equal(M.autopilotOnTrigger(Object.assign({ autopilot: "ask" }, base)), "offer")
  assert.equal(M.autopilotOnTrigger(Object.assign({ autopilot: "instant" }, base)), "start")
  assert.equal(M.autopilotOnTrigger(Object.assign({ autopilot: "off" }, base)), "none")
  assert.equal(M.autopilotOnTrigger(Object.assign({ autopilot: "instant" }, base, { connected: false })), "none")
  assert.equal(M.autopilotOnTrigger(Object.assign({ autopilot: "instant" }, base, { mode: "teleprompter" })), "none")
  assert.equal(M.autopilotOnTrigger(Object.assign({ autopilot: "ask" }, base, { mode: "window" })), "none")
})

test("the call end reminds in ask mode and stops in instant mode, only for a followed meeting", () => {
  assert.equal(M.autopilotOnCallEnd({ meetingFollow: true, mode: "window", autopilot: "ask" }), "remind")
  assert.equal(M.autopilotOnCallEnd({ meetingFollow: true, mode: "window", autopilot: "instant" }), "stop")
  assert.equal(M.autopilotOnCallEnd({ meetingFollow: false, mode: "window", autopilot: "instant" }), "none")
  assert.equal(M.autopilotOnCallEnd({ meetingFollow: true, mode: "mirror", autopilot: "ask" }), "none")
})

test("a scan result starts only on a start scan, offers otherwise, and does nothing without a window", () => {
  assert.equal(M.autopilotOnScan("start", { address: "0x1" }), "start")
  assert.equal(M.autopilotOnScan("offer", { address: "0x1" }), "offer")
  assert.equal(M.autopilotOnScan("start", null), "none")
})

// ---------------------------------------------------------------------------
// Speed, font, eyeline, chapters

test("speed is clamped to 5 to 300 px/s and steps by 10", () => {
  assert.equal(M.clampSpeed(1), 5)
  assert.equal(M.clampSpeed(9999), 300)
  assert.equal(M.clampSpeed("nope"), M.SPEED_DEFAULT)
  assert.equal(M.stepSpeed(295, 10), 300)
  assert.equal(M.stepSpeed(5, -10), 5)
  assert.equal(M.stepSpeed(40, M.SPEED_STEP), 50)
})

test("font scale and eyeline are clamped", () => {
  assert.equal(M.clampFontScale(9), 2)
  assert.equal(M.clampFontScale(0.1), 0.6)
  assert.equal(M.clampFontScale(1.234), 1.2)
  assert.equal(M.clampFontScale(NaN), 1)
  assert.equal(M.clampEyeline(0.9), 0.6)
  assert.equal(M.clampEyeline(0.01), 0.2)
})

test("chapter moves stay inside the script and report no chapters as -1", () => {
  assert.equal(M.chapterAfter(3, 0, -1), 0)
  assert.equal(M.chapterAfter(3, 2, 1), 2)
  assert.equal(M.chapterAfter(3, 0, 1), 1)
  assert.equal(M.chapterAfter(0, 0, 1), -1)
})

// ---------------------------------------------------------------------------
// Markdown scripts (ported, plus the chapter rules)

test("Markdown # and ## start chapters; deeper headings are text; text before the first heading is a chapter", () => {
  const md = "Intro line one\nintro two\n\n# Hello there\nsome words here\n## Second\nmore\n### Not a chapter\nstill second\n"
  const s = M.parseScript(md)
  assert.equal(s.chapters.length, 3)
  assert.equal(s.chapters[0].title, "")
  assert.equal(s.chapters[0].text, "Intro line one\nintro two")
  assert.equal(s.chapters[1].title, "Hello there")
  assert.equal(s.chapters[2].title, "Second")
  assert.match(s.chapters[2].text, /### Not a chapter/)
  assert.equal(s.totalWords, 15)
})

test("an empty script has no chapters", () => {
  assert.deepEqual(M.parseScript("").chapters, [])
  assert.deepEqual(M.parseScript(null).chapters, [])
})

test("duration and remaining time", () => {
  assert.equal(M.formatDuration(65), "1:05")
  assert.equal(M.formatDuration(-3), "0:00")
  assert.equal(M.remainingSeconds(300, 100), 3)
  assert.equal(M.remainingSeconds(300, 0), -1)
})

test("script names and connector names are confined", () => {
  assert.equal(M.safeScriptName("talk.md"), "talk.md")
  assert.equal(M.safeScriptName("../talk.md"), "")
  assert.equal(M.safeScriptName("a/b.md"), "")
  assert.equal(M.safeScriptName("talk.exe"), "")
  assert.equal(M.safeConnectorName("DVI-I-2"), "DVI-I-2")
  assert.equal(M.safeConnectorName('x"y'), "")
})

// ---------------------------------------------------------------------------
// Setup doctor (ported checks and fix argv)

test("the doctor runs its checks in order and each fix id is known", () => {
  const checks = M.doctorChecks()
  assert.deepEqual(checks.map((c) => c.id), ["usb", "packages", "dkms", "service", "drm-env", "wl-mirror"])
  for (const c of checks) {
    if (c.fix) assert.ok(M.FIX_IDS.indexOf(c.fix) >= 0, c.fix)
    assert.deepEqual(c.command.slice(0, 4), ["timeout", "5", "sh", "-c"], c.id)
    assert.equal(c.command.length, 5, c.id)
  }
})

test("a doctor check that hangs ends after 5 s, its children too (L11)", () => {
  const os = require("os")
  const { spawnSync } = require("child_process")
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "gato-doctor-test-"))
  try {
    // A stub lsusb that never returns, first on PATH. Its marker file proves it was killed with the check.
    fs.writeFileSync(path.join(dir, "lsusb"), '#!/bin/sh\necho $$ > "' + dir + '/pid"\nexec sleep 30\n', { mode: 0o755 })
    const usb = M.doctorChecks().find((c) => c.id === "usb")
    const t0 = Date.now()
    const r = spawnSync(usb.command[0], usb.command.slice(1), { env: Object.assign({}, process.env, { PATH: dir + ":" + process.env.PATH }), timeout: 15000 })
    const waited = Date.now() - t0
    assert.ok(waited >= 4500 && waited < 9000, "bounded, got " + waited + " ms")
    assert.notEqual(r.status, 0)
    const pid = Number(fs.readFileSync(path.join(dir, "pid"), "utf8"))
    // Killed, but a zombie can linger a moment until it is reaped: poll for up to 2 s.
    const gone = () => {
      try { process.kill(pid, 0) } catch (e) { return true }
      try { return /^State:\s+Z/m.test(fs.readFileSync("/proc/" + pid + "/status", "utf8")) } catch (e) { return true }
    }
    const until = Date.now() + 2000
    while (!gone() && Date.now() < until) spawnSync("sleep", ["0.05"])
    assert.equal(gone(), true, "the hung lsusb was ended with the check")
  } finally { fs.rmSync(dir, { recursive: true, force: true }) }
})

test("fix argv opens the helper in a floating terminal; unknown ids and unsafe paths are refused", () => {
  const argv = M.fixArgv("service", "/opt/plugin/bin/gato-prompter-fix")
  assert.deepEqual(argv.slice(0, 6), ["omarchy", "launch", "floating", "terminal", "with", "presentation"])
  assert.equal(argv[6], "sh '/opt/plugin/bin/gato-prompter-fix' service")
  assert.equal(M.fixArgv("rm -rf", "/opt/x"), null)
  assert.equal(M.fixArgv("service", "/opt/it's/x"), null)
  assert.equal(M.fixArgv("service", ""), null)
})

test("every fix id has a label", () => {
  for (const id of M.FIX_IDS) assert.notEqual(M.fixLabel(id), "", id)
  assert.equal(M.fixLabel("nope"), "")
})

test("the guarded read refuses symlinks and bounds the size", () => {
  const argv = M.guardedReadCommand("/x/state.json", 262144)
  assert.deepEqual(argv.slice(0, 2), ["timeout", "5"])
  assert.equal(argv[argv.length - 1], "262144")
  assert.deepEqual(argv.slice(2, 5).slice(0, 2), ["python3", "-I"])
  assert.equal(argv[4], "-c")
  assert.match(argv[5], /O_NOFOLLOW/)
})

// ---------------------------------------------------------------------------
// Status (docs/INTERFACES.md rules)

const base = { connected: true, screenOff: false, mode: "idle", playing: false, doctorFailures: [], lastSeen: 1700000000123 }

test("status: not connected is missing (no tint) unless it dropped during a mirror, which is degraded", () => {
  assert.equal(M.prompterStatus({ connected: false }).state, "missing")
  const dropped = M.prompterStatus({ connected: false, disconnectedWhileRunning: true })
  assert.equal(dropped.state, "degraded")
  assert.notEqual(dropped.fix, "")
})

test("status: Screen off is off, not degraded", () => {
  const s = M.prompterStatus(Object.assign({}, base, { screenOff: true }))
  assert.equal(s.state, "off")
  assert.equal(s.summary, "Screen off")
})

test("status: a failing doctor check is degraded with its fix", () => {
  const s = M.prompterStatus(Object.assign({}, base, { doctorFailures: [{ failure: "service down", fix: "service" }] }))
  assert.equal(s.state, "degraded")
  assert.equal(s.problem, "service down")
  assert.equal(s.fix, "Setup doctor: Enable DisplayLink service")
})

test("status: ok names the mode and keeps lastSeen as whole milliseconds", () => {
  assert.equal(M.prompterStatus(Object.assign({}, base, { mode: "window" })).summary, "Mirroring window")
  assert.equal(M.prompterStatus(Object.assign({}, base, { mode: "teleprompter", playing: true })).summary, "Teleprompter scrolling")
  assert.equal(M.prompterStatus(base).state, "ok")
  assert.equal(M.prompterStatus(Object.assign({}, base, { lastSeen: 1700000000123.9 })).lastSeen, 1700000000124)
})

test("status objects always carry the five fields", () => {
  for (const input of [{ connected: false }, base, Object.assign({}, base, { screenOff: true })]) {
    const s = M.prompterStatus(input)
    assert.deepEqual(Object.keys(s).sort(), ["fix", "lastSeen", "problem", "state", "summary"])
  }
})

// ---------------------------------------------------------------------------
// One-time import from the Prompter plugin (read-only on the old files)

test("the legacy state maps to the new profile shape with the mode reset to idle", () => {
  const legacy = fixture("state-legacy.json")
  const imported = M.importLegacyProfiles(legacy.profiles)
  const keys = Object.keys(imported)
  assert.equal(keys.length, 1)
  const p = imported[keys[0]]
  assert.equal(p.mode, "idle", "an imported mirror must not restart next to the old plugin")
  assert.equal(p.sourceStrategy, "pinned")
  assert.equal(p.flip, true)
  assert.equal(p.scaling, "cover")
  assert.equal(p.autopilot, "instant", "autopilot true with confirm false is instant")
  assert.equal(p.micTrigger, true)
})

test("autopilot true with confirm on (or unset) becomes ask; false becomes off", () => {
  const ask = M.importLegacyProfiles({ a: { autopilot: true } }).a
  assert.equal(ask.autopilot, "ask")
  const off = M.importLegacyProfiles({ a: { autopilot: false } }).a
  assert.equal(off.autopilot, "off")
  assert.deepEqual(M.importLegacyProfiles(null), {})
  assert.deepEqual(M.importLegacyProfiles([1, 2]), {})
  assert.deepEqual(M.importLegacyProfiles({ a: "junk" }), {})
})

test("the legacy globals are clamped and the script is reduced to a basename", () => {
  const g = M.importLegacyGlobal(fixture("state-legacy.json").global)
  assert.equal(g.scrollSpeed, 300, "999 px/s clamps to the 300 maximum")
  assert.equal(g.fontScale, 1.4)
  assert.equal(g.teleprompterFlip, true)
  assert.equal(g.lastScript, "talk.md")
  assert.deepEqual(M.importLegacyGlobal(undefined), M.defaultGlobal())
})

test("sanitizeProfile drops unknown values instead of trusting them", () => {
  const p = M.sanitizeProfile({ sourceStrategy: "evil", scaling: "stretch", mode: "../../x", pinnedSource: "y".repeat(400) })
  assert.equal(p.sourceStrategy, "auto")
  assert.equal(p.scaling, "fit")
  assert.equal(p.mode, "idle")
  assert.equal(p.pinnedSource.length, 300)
})

test("the legacy Screen-off flag seeds the session only when present", () => {
  assert.equal(M.legacyScreenOff(true), true)
  assert.equal(M.legacyScreenOff(false), false)
})

test("autopilot labels", () => {
  assert.equal(M.autopilotLabel("ask"), "Ask first")
  assert.equal(M.autopilotLabel("instant"), "Instant")
  assert.equal(M.autopilotLabel("off"), "Off")
  assert.equal(M.autopilotLabel("nope"), "Off")
})

test("the mode labels cover every engine mode", () => {
  for (const m of M.MODES) assert.equal(typeof M.modeLabel(m), "string")
  assert.equal(M.modeLabel("mirror"), "Mirroring display")
  assert.equal(M.modeLabel("idle"), "Idle")
})

// ---------------------------------------------------------------- deadlines and the bounded script import (M-5)
{
  const os = require("os")
  const { spawnSync } = require("child_process")
  const root = path.join(__dirname, "..")
  const svc = fs.readFileSync(path.join(root, "PrompterService.qml"), "utf8")

  test("deadlineArgv puts `timeout <s>` in front of argv; notify-send and the screen hyprctl calls use it (M-5)", () => {
    assert.deepEqual(M.deadlineArgv(["hyprctl", "reload"], 5), ["timeout", "5", "hyprctl", "reload"])
    assert.deepEqual(M.deadlineArgv(["x"], 0), ["timeout", "1", "x"])
    assert.match(svc, /notifyProcess\.command = Model\.deadlineArgv\(\["notify-send", "-a", "Prompter", title, body\], 5\)/)
    assert.match(svc, /screenProcess\.command = Model\.deadlineArgv\(argv, 5\)/)
  })

  const runImport = (oldDir, newDir, flag) => spawnSync("sh", [path.join(root, "bin/gato-prompter-import"), oldDir, newDir, flag],
    { encoding: "utf8", timeout: 20000 })

  test("gato-prompter-import copies at most 200 scripts of at most 1 MiB each, with valid names and no symlinks (M-5)", () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "gato-prompter-import-"))
    try {
      const oldDir = path.join(dir, "old")
      const newDir = path.join(dir, "new")
      fs.mkdirSync(oldDir)
      for (let i = 0; i < 205; i++) fs.writeFileSync(path.join(oldDir, "s" + String(i).padStart(3, "0") + ".md"), "# " + i + "\n")
      let r = runImport(oldDir, newDir, path.join(dir, "no-flag"))
      assert.equal(r.status, 0, r.stderr)
      assert.equal(fs.readdirSync(newDir).length, 200, "at most 200")
      assert.equal(r.stdout, "")

      fs.rmSync(oldDir, { recursive: true }); fs.rmSync(newDir, { recursive: true })
      fs.mkdirSync(oldDir)
      fs.writeFileSync(path.join(oldDir, "ok.md"), "fine\n")
      fs.writeFileSync(path.join(oldDir, "exact.txt"), "x".repeat(1048576))
      fs.writeFileSync(path.join(oldDir, "big.md"), "x".repeat(1048577))
      fs.writeFileSync(path.join(oldDir, "-dash.md"), "bad name\n")
      fs.writeFileSync(path.join(dir, "secret.md"), "outside\n")
      fs.symlinkSync(path.join(dir, "secret.md"), path.join(oldDir, "link.md"))
      fs.writeFileSync(path.join(dir, "flag"), "")
      r = runImport(oldDir, newDir, path.join(dir, "flag"))
      assert.equal(r.status, 0, r.stderr)
      assert.deepEqual(fs.readdirSync(newDir).sort(), ["exact.txt", "ok.md"])
      assert.equal(r.stdout, "screen-off\n")

      // A symlinked old folder is not followed.
      fs.rmSync(newDir, { recursive: true })
      const linkDir = path.join(dir, "old-link")
      fs.symlinkSync(oldDir, linkDir)
      r = runImport(linkDir, newDir, path.join(dir, "no-flag"))
      assert.equal(r.status, 0, r.stderr)
      assert.deepEqual(fs.readdirSync(newDir), [])
    } finally { fs.rmSync(dir, { recursive: true, force: true }) }
  })
}
