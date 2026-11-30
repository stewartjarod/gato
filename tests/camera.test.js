"use strict"
// Camera: pure-model tests for CameraModel.js on captured fixtures, and end-to-end tests of
// bin/gato-webcam (restore/verify, reset order, list, saved, usb2) with a fake v4l2-ctl, udevadm, fuser,
// lsusb on PATH. Nothing here touches a real camera, pkexec or sysfs.
const { test, after } = require("node:test")
const assert = require("node:assert/strict")
const fs = require("fs")
const os = require("os")
const path = require("path")
const { spawnSync } = require("child_process")

// `.pragma library` is not valid JavaScript for node; strip that line before evaluating (as tests/gato.test.js).
function load(file) {
  const src = fs.readFileSync(path.join(__dirname, "..", file), "utf8").replace(/^\.pragma library\s*$/m, "")
  const mod = { exports: {} }
  new Function("module", src)(mod)
  return mod.exports
}

const M = load("CameraModel.js")
const FIX = path.join(__dirname, "fixtures", "camera")
const fixture = (name) => fs.readFileSync(path.join(FIX, name), "utf8")
const BIN = path.join(__dirname, "..", "bin", "gato-webcam")

// ---------------------------------------------------------------- parsing (the captured Facecam listing)

test("parseControls reads the captured listing: names, types, ranges, defaults, flags", () => {
  const parsed = M.parseControlsDetailed(fixture("facecam-list-ctrls-menus.txt"))
  assert.equal(parsed.truncated, false)
  const byName = Object.fromEntries(parsed.controls.map((c) => [c.name, c]))
  assert.equal(byName.brightness.type, "int")
  assert.equal(byName.brightness.min, 0)
  assert.equal(byName.brightness.max, 255)
  assert.equal(byName.brightness.defaultValue, 128)
  assert.equal(byName.brightness.value, 150)
  assert.equal(byName.white_balance_automatic.type, "bool")
  assert.equal(byName.white_balance_automatic.max, 1)
  assert.equal(byName.white_balance_temperature.inactive, true)
  assert.equal(M.isEditable(byName.white_balance_temperature), false)
  assert.equal(M.isEditable(byName.brightness), true)
  assert.equal(byName.zoom_absolute.section, "Camera Controls")
})

test("a v4l2 'error 32' line neither becomes a section nor ends the one it sits in", () => {
  const parsed = M.parseControlsDetailed(fixture("facecam-list-ctrls-menus.txt"))
  const titles = M.sections(parsed.controls).map((s) => s.title)
  assert.deepEqual(titles, ["IMAGE", "CAMERA"])
  const zoom = parsed.controls.find((c) => c.name === "zoom_absolute")
  assert.equal(zoom.section, "Camera Controls")
})

test("menus keep their entries, sections order image first, controls in a fixed order", () => {
  const controls = M.parseControls(fixture("facecam-list-ctrls-menus.txt"))
  const auto = controls.find((c) => c.name === "auto_exposure")
  assert.deepEqual(auto.menu.map((m) => m.value), [0, 2])
  assert.equal(M.valueText(auto), "Auto Mode")
  const sections = M.sections(controls)
  assert.equal(sections[0].title, "IMAGE")
  assert.equal(sections[0].controls[0].name, "brightness")
  assert.equal(sections[1].controls[0].name, "auto_exposure")
})

test("labels: table entries win, unknown names are humanized", () => {
  assert.equal(M.label("white_balance_automatic"), "Auto white balance")
  assert.equal(M.label("exposure_time_absolute"), "Exposure time")
  assert.equal(M.label("some_new_control_absolute"), "Some new control")
  assert.equal(M.label("constructor"), "Constructor")
})

test("a control the camera cannot read is counted, not silently dropped", () => {
  const parsed = M.parseControlsDetailed(fixture("facecam-list-ctrls-menus.txt"))
  assert.equal(parsed.unreadable, 1)
  assert.equal(parsed.controls.find((c) => c.name === "exposure_time_absolute"), undefined)
})

test("a listing past the caps is reported as truncated, and a cut marker is honoured", () => {
  const menu = ["x 0x00980901 (menu)   : min=0 max=1 default=0 value=0"]
  for (let i = 0; i < M.MAX_MENU_ITEMS + 5; i++) menu.push("\t" + i + ": item " + i)
  const many = M.parseControlsDetailed(menu.join("\n"))
  assert.equal(many.controls[0].menu.length, M.MAX_MENU_ITEMS)
  assert.equal(many.truncated, true)
  const cut = M.parseControlsDetailed(fixture("facecam-list-ctrls-menus.txt") + "\n# truncated\n")
  assert.equal(cut.truncated, true)
})

// ---------------------------------------------------------------- steps and values

test("menus step through their listed entries and wrap; sparse menus skip the gaps", () => {
  const auto = M.parseControls(fixture("facecam-list-ctrls-menus.txt")).find((c) => c.name === "auto_exposure")
  assert.equal(M.menuStep(auto, 1), 2)
  assert.equal(M.menuStep(Object.assign({}, auto, { value: 2 }), 1), 0)
  assert.equal(M.menuStep(Object.assign({}, auto, { value: 0 }), -1), 2)
})

test("slider values snap to the grid and stay in range; keyboard nudge is about 1/40 of the range", () => {
  const brightness = M.parseControls(fixture("facecam-list-ctrls-menus.txt")).find((c) => c.name === "brightness")
  assert.equal(M.clampValue(brightness, 300), 255)
  assert.equal(M.clampValue(brightness, -4), 0)
  assert.equal(M.keyStep(brightness), 6)
  const wb = { min: 2800, max: 12500, step: 100 }
  assert.equal(M.clampValue(wb, 5040), 5000)
  assert.equal(M.keyStep({ min: 0, max: 3, step: 1 }), 1)
})

test("apply order puts mode switches first and drops names or values that cannot be written", () => {
  const order = M.applyOrder(JSON.parse('{"brightness":150,"auto_exposure":1,"bad name":3,"contrast":"x","__proto__":2}'))
  assert.deepEqual(order, [["auto_exposure", 1], ["brightness", 150]])
  assert.deepEqual(M.argsFor({ contrast: 5, white_balance_automatic: 0 }), ["white_balance_automatic=0", "contrast=5"])
  assert.equal(M.isControlName("__proto__"), false)
  assert.equal(M.isControlValue(1.5), false)
})

// ---------------------------------------------------------------- changed-only storage

test("only changed controls are kept: a value back at its default is forgotten", () => {
  let entry = { name: "Elgato Facecam", usb: "/devices/x/usb1/1-2", controls: {} }
  entry = M.storeControl(entry, "brightness", 150, 128)
  entry = M.storeControl(entry, "contrast", 3, 3)
  assert.deepEqual(entry.controls, { brightness: 150 })
  assert.equal(entry.name, "Elgato Facecam")
  entry = M.storeControl(entry, "brightness", 128, 128)
  assert.deepEqual(entry.controls, {})
  assert.deepEqual(M.changedOnly({ brightness: 150, contrast: 3, junk: "x" }, { brightness: 128, contrast: 3 }),
    { brightness: 150 })
})

test("importing webcam.json: schema kept, invalid entries dropped, off mark not imported, current wins", () => {
  const legacy = JSON.parse(fixture("webcam.json"))
  const current = { Elgato_Elgato_Facecam_TESTSERIAL: { name: "Already here", usb: "/x", controls: { contrast: 9 } } }
  const out = M.importLegacy(legacy, current)
  assert.deepEqual(out.Elgato_Elgato_Facecam_TESTSERIAL, current.Elgato_Elgato_Facecam_TESTSERIAL)
  const other = M.importLegacy(legacy, {})
  assert.deepEqual(other.Other_Camera_TESTSERIAL, { name: "Other Camera", usb: "", controls: { contrast: 4 } })
  const facecam = other.Elgato_Elgato_Facecam_TESTSERIAL
  assert.equal(facecam.off, undefined)
  assert.equal(facecam.usb, "/devices/pci0000:00/0000:00:00.0/usb1/1-1/1-1.2")
  assert.equal(facecam.controls.brightness, 150)
  assert.equal(facecam.controls.white_balance_automatic, 0)
  assert.equal(M.importLegacy(null, {}).x, undefined)
  assert.deepEqual(M.importLegacy("nope", { a: 1 }), { a: 1 })
  // The source object is not changed (the file is read only).
  assert.equal(legacy.Elgato_Elgato_Facecam_TESTSERIAL.off, true)
})

test("off marks: listed only with a USB port, cleared for cameras that are present", () => {
  const store = {
    a: { name: "A", usb: "/devices/a/1-2", off: true, controls: {} },
    b: { name: "B", usb: "", off: true },
    c: { name: "C", usb: "/devices/c/1-3", controls: {} }
  }
  assert.deepEqual(M.offEntries(store).map((e) => e.id), ["a"])
  assert.deepEqual(M.offPresent(store, ["a"]), ["a"])
  assert.deepEqual(M.offPresent(store, ["c"]), [])
  assert.equal(M.withoutOff(store.a).off, undefined)
  assert.equal(store.a.off, true)
})

// ---------------------------------------------------------------- camera list, USB 2, status

test("the camera list is normalised: video nodes only, users kept with their window", () => {
  const cams = M.parseCameraList(fixture("cameras.json"))
  assert.equal(cams.length, 1)
  assert.equal(cams[0].device, "/dev/video0")
  assert.equal(cams[0].users[0].name, "firefox")
  assert.equal(cams[0].users[0].window, "Meeting - Firefox")
  assert.deepEqual(M.parseCameraList('[{"device":"/tmp/evil","id":"x"}]'), [])
  assert.deepEqual(M.parseCameraList("not json"), [])
  assert.equal(M.parseCameraList('{"device":"/dev/video1"}').length, 0)
  assert.equal(M.pickCamera(cams, "missing").id, cams[0].id)
  assert.equal(M.pickCamera([], "x"), null)
})

test("USB 2 detection reads the USB3-REQUIRED-FOR-FACECAM marker, not a healthy listing", () => {
  assert.equal(M.usbRequired(fixture("lsusb-usb2.txt")), true)
  assert.equal(M.usbRequired(fixture("lsusb-usb3.txt")), false)
  assert.equal(M.usbRequired(""), false)
})

test("status: ok with the app using it, off, degraded on USB 2 with the KVM fix, missing, helper down", () => {
  const ok = M.deriveStatus({ present: true, cameraName: "Elgato Facecam", inUse: true, userName: "firefox", lastSeen: 1700000000123.7 })
  assert.equal(ok.state, "ok")
  assert.equal(ok.summary, "Elgato Facecam · in use by Firefox")
  assert.equal(ok.lastSeen, 1700000000123)
  assert.equal(M.deriveStatus({ present: true, cameraName: "Elgato Facecam" }).summary, "Elgato Facecam · ready")
  assert.equal(M.deriveStatus({ off: true }).state, "off")
  const usb2 = M.deriveStatus({ usb2: true })
  assert.equal(usb2.state, "degraded")
  assert.equal(usb2.fix, "Switch the KVM away and back")
  assert.equal(M.deriveStatus({}).state, "missing")
  assert.equal(M.deriveStatus({ toolFailed: true, usb2: true }).state, "unavailable")
  assert.equal(M.deriveStatus({ present: true, off: true }).state, "ok")
})

// ---------------------------------------------------------------- who has the camera (event-driven)

test("holder self-filter: Gato's preview and the helper's own tools never count as in use", () => {
  for (const own of ["quickshell", "quickshell-preview", "v4l2-ctl", "fuser", "inotifywait", "gato-webcam", "bash", "timeout", ""]) {
    assert.equal(M.isOwnHolder(own), true, own)
  }
  for (const app of ["firefox", "zoom", "obs", "chromium"]) assert.equal(M.isOwnHolder(app), false, app)
  const users = [
    { pid: 10, name: "quickshell", window: "" },
    { pid: 11, name: "v4l2-ctl", window: "" },
    { pid: 12, name: "firefox", window: "Meet - Firefox" },
    { pid: 13, name: "fuser", window: "" }
  ]
  assert.deepEqual(M.filterHolders(users), [{ pid: 12, name: "firefox", window: "Meet - Firefox" }])
  assert.deepEqual(M.parseUsers(JSON.stringify(users)).map((u) => u.name), ["firefox"])
  assert.deepEqual(M.parseUsers("not json"), [])
  assert.equal(M.deriveStatus({ present: true, cameraName: "Cam", inUse: M.filterHolders([{ name: "bash" }]).length > 0 }).summary, "Cam · ready")
})

test("debounce: a holder check waits for 500 ms of quiet since the last open/close, then runs once", () => {
  const Q = 500
  // Events at 0, 100, 200 ms: the first check is due 500 ms after the last event, so at 700 ms.
  let last = 0
  for (const t of [0, 100, 200]) last = t
  assert.equal(M.waitMs(last, 200, Q), 500)
  assert.equal(M.waitMs(last, 450, Q), 250)
  assert.equal(M.waitMs(last, 700, Q), 0)
  assert.equal(M.waitMs(last, 1000, Q), 0)
  // No event yet: nothing to wait for.
  assert.equal(M.waitMs(0, 1000, Q), 0)
  // The timer re-arms for the remaining quiet time, never for a negative one.
  assert.equal(M.waitMs(1000, 1100, Q), 400)
})

test("watcher device set: video nodes only, sorted and unique (re-arm key)", () => {
  const cams = [{ device: "/dev/video1" }, { device: "/dev/video0" }, { device: "/dev/video1" }, { device: "/tmp/x" }, {}, null]
  assert.deepEqual(M.openWatchDevices(cams), ["/dev/video0", "/dev/video1"])
  assert.deepEqual(M.openWatchDevices([]), [])
  assert.deepEqual(M.openWatchDevices(undefined), [])
})

// ---------------------------------------------------------------- bin/gato-webcam, with fakes on PATH

const tmpRoots = []
after(() => { for (const d of tmpRoots) fs.rmSync(d, { recursive: true, force: true }) })

// A fake v4l2-ctl (state in files: val-<name>, fail-<name> = EPIPE count left, attempts.log), plus fake
// udevadm, fuser, lsusb and a listing. Returns the env to run the real bin with.
function rig(opts = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "gato-camera-test-"))
  tmpRoots.push(root)
  const bin = path.join(root, "bin")
  const state = path.join(root, "state")
  const dev = path.join(root, "dev")
  const sys = path.join(root, "sys")
  for (const d of [bin, state, dev]) fs.mkdirSync(d)
  fs.writeFileSync(path.join(dev, "video0"), "")
  fs.writeFileSync(path.join(root, "listing.txt"), opts.listing || fixture("facecam-list-ctrls-menus.txt"))
  fs.writeFileSync(path.join(root, "list.txt"), opts.listCtrls || [
    "brightness 0x00980900 (int)    : min=0 max=255 step=1 default=128 value=150 flags=has-min-max",
    "contrast 0x00980901 (int)    : min=0 max=10 step=1 default=3 value=5 flags=has-min-max",
    "white_balance_automatic 0x0098090c (bool)   : default=1 value=0",
    "white_balance_temperature 0x0098091a (int)    : min=2800 max=12500 step=100 default=5000 value=5000 flags=has-min-max",
    "auto_exposure 0x009a0901 (menu)   : min=0 max=3 default=0 value=1 (Auto Mode)"
  ].join("\n") + "\n")
  const fake = (name, body) => {
    const p = path.join(bin, name)
    fs.writeFileSync(p, "#!/bin/bash\n" + body + "\n")
    fs.chmodSync(p, 0o755)
  }
  fake("v4l2-ctl", `
state="${state}"
dev=""; set=""; get=""; menus=0; list=0; info=0
while [ $# -gt 0 ]; do
  case "$1" in
    --device|-d) dev="$2"; shift 2 ;;
    --set-ctrl) set="$2"; shift 2 ;;
    --get-ctrl) get="$2"; shift 2 ;;
    --list-ctrls-menus) menus=1; shift ;;
    --list-ctrls) list=1; shift ;;
    --info) info=1; shift ;;
    *) shift ;;
  esac
done
if [ -n "$set" ]; then
  name="\${set%%=*}"
  echo "$set" >> "$state/attempts.log"
  if [ "$name" = white_balance_temperature ] && [ "$(cat "$state/val-white_balance_automatic" 2>/dev/null || echo 0)" = 1 ]; then
    echo "VIDIOC_S_EXT_CTRLS: Invalid argument" >&2; exit 1
  fi
  left=$(cat "$state/fail-$name" 2>/dev/null || echo 0)
  if [ "$left" -gt 0 ]; then echo $((left - 1)) > "$state/fail-$name"; echo "VIDIOC_S_EXT_CTRLS: Broken pipe" >&2; exit 1; fi
  echo "\${set#*=}" > "$state/val-$name"
  exit 0
fi
if [ -n "$get" ]; then echo "$get: $(cat "$state/val-$get" 2>/dev/null || echo 0)"; exit 0; fi
if [ "$menus" = 1 ]; then cat "${root}/listing.txt"; exit 0; fi
if [ "$list" = 1 ]; then
  if [ "$(cat "$state/val-white_balance_automatic" 2>/dev/null || echo 0)" = 1 ]; then
    sed '/^white_balance_temperature/ s/flags=/flags=inactive, /' "${root}/list.txt"
  else
    cat "${root}/list.txt"
  fi
  exit 0
fi
if [ "$info" = 1 ]; then printf 'Driver Info:\\n\\tDriver name      : uvcvideo\\nCard type        : Elgato Facecam\\nDevice Caps      : 0x04200001\\n\\t\\tVideo Capture\\n'; exit 0; fi
exit 0`)
  fake("udevadm", `
case "$*" in
  *--query=property*) echo "ID_SERIAL=Elgato_Elgato_Facecam_TESTSERIAL"; echo "ID_PATH=pci-0000:00:00.0-usb-0:1.2:1.0" ;;
  *--query=path*) echo "/devices/virtual/video4linux/video0" ;;
esac
exit 0`)
  fake("fuser", "exit 1")
  fake("lsusb", `cat "${opts.lsusb || path.join(FIX, "lsusb-usb3.txt")}"`)
  return {
    root, state, dev, sys,
    env: Object.assign({}, process.env, {
      PATH: bin + ":" + process.env.PATH,
      GATO_WEBCAM_TEST: "1",
      GATO_WEBCAM_DEV_DIR: dev,
      GATO_WEBCAM_SYS_DIR: sys,
      GATO_WEBCAM_RETRY_DELAY: "0",
      GATO_WEBCAM_CONFIG: path.join(root, "camera.json"),
      GATO_WEBCAM_TIMEOUT: "5"
    })
  }
}

function run(r, args) {
  return spawnSync("bash", [BIN, ...args], { env: r.env, encoding: "utf8", timeout: 30000 })
}

function attempts(r, name) {
  const p = path.join(r.state, "attempts.log")
  if (!fs.existsSync(p)) return []
  return fs.readFileSync(p, "utf8").split("\n").filter((l) => l.startsWith(name + "="))
}

test("bin: a control write that fails with EPIPE twice is retried and verified on the third try", () => {
  const r = rig()
  fs.writeFileSync(path.join(r.state, "fail-brightness"), "2")
  const out = run(r, ["restore", path.join(r.dev, "video0"), "brightness=150"])
  assert.equal(out.status, 0, out.stderr)
  assert.equal(attempts(r, "brightness").length, 3)
  assert.equal(fs.readFileSync(path.join(r.state, "val-brightness"), "utf8").trim(), "150")
})

test("bin: a control that keeps failing is given up after six tries, reported, and the rest still applied", () => {
  const r = rig()
  fs.writeFileSync(path.join(r.state, "fail-contrast"), "7")
  const out = run(r, ["restore", path.join(r.dev, "video0"), "contrast=5", "brightness=150"])
  assert.equal(out.status, 1)
  assert.equal(attempts(r, "contrast").length, 6)
  assert.match(out.stderr, /could not set contrast=5/)
  assert.equal(fs.readFileSync(path.join(r.state, "val-brightness"), "utf8").trim(), "150")
})

test("bin: restore writes mode switches before the values they gate, and skips bad assignments", () => {
  const r = rig()
  const out = run(r, ["restore", path.join(r.dev, "video0"), "brightness=150", "../etc=1", "auto_exposure=1", "contrast=5"])
  assert.equal(out.status, 0, out.stderr)
  assert.match(out.stderr, /skipped '\.\.\/etc=1'/)
  const order = fs.readFileSync(path.join(r.state, "attempts.log"), "utf8").trim().split("\n")
  assert.deepEqual(order, ["auto_exposure=1", "brightness=150", "contrast=5"])
})

test("bin: set writes one control with the same verify; a bad assignment is refused without a write", () => {
  const r = rig()
  const dev = path.join(r.dev, "video0")
  assert.equal(run(r, ["set", dev, "contrast=7"]).status, 0)
  assert.equal(fs.readFileSync(path.join(r.state, "val-contrast"), "utf8").trim(), "7")
  const bad = run(r, ["set", dev, "contrast=7;rm"])
  assert.equal(bad.status, 1)
  assert.equal(attempts(r, "contrast").length, 1)
})

test("bin: reset writes defaults, auto first, leaves inactive controls alone", () => {
  const r = rig()
  const out = run(r, ["reset", path.join(r.dev, "video0")])
  assert.equal(out.status, 0, out.stderr)
  const order = fs.readFileSync(path.join(r.state, "attempts.log"), "utf8").trim().split("\n")
  assert.deepEqual(order, ["white_balance_automatic=1", "auto_exposure=0", "brightness=128", "contrast=3"])
})

test("bin: reset with white balance on manual: the switch goes back to auto, then white balance is skipped", () => {
  const r = rig()
  const out = run(r, ["reset", path.join(r.dev, "video0")])
  assert.equal(out.status, 0, out.stderr)
  assert.equal(attempts(r, "white_balance_temperature").length, 0)
  assert.equal(attempts(r, "white_balance_automatic").length, 1)
})

test("bin: list reports the camera, its id from ID_SERIAL, and its USB port (none when not USB)", () => {
  const r = rig()
  const out = run(r, ["list"])
  assert.equal(out.status, 0, out.stderr)
  const cams = JSON.parse(out.stdout)
  assert.equal(cams.length, 1)
  assert.equal(cams[0].device, path.join(r.dev, "video0"))
  assert.equal(cams[0].id, "Elgato_Elgato_Facecam_TESTSERIAL")
  assert.equal(cams[0].name, "Elgato Facecam")
  assert.equal(cams[0].usb, "")
  assert.deepEqual(cams[0].users, [])
})

test("bin: saved reads the remembered controls for a camera id, and writes nothing", () => {
  const r = rig()
  const store = { Elgato_Elgato_Facecam_TESTSERIAL: { name: "Elgato Facecam", usb: "", controls: { contrast: 5 } } }
  fs.writeFileSync(path.join(r.root, "camera.json"), JSON.stringify(store))
  const before = fs.readFileSync(path.join(r.root, "camera.json"), "utf8")
  const out = run(r, ["saved", path.join(r.dev, "video0")])
  assert.equal(out.status, 0, out.stderr)
  assert.deepEqual(JSON.parse(out.stdout), { contrast: 5 })
  assert.equal(fs.readFileSync(path.join(r.root, "camera.json"), "utf8"), before)
})

test("bin: usb2 prints the marker only when the Facecam product says it needs USB 3", () => {
  const r = rig({ lsusb: path.join(FIX, "lsusb-usb2.txt") })
  const out = run(r, ["usb2"])
  assert.equal(out.stdout.trim(), "USB3-REQUIRED-FOR-FACECAM")
  const healthy = rig()
  assert.equal(run(healthy, ["usb2"]).stdout.trim(), "")
})

test("bin: users with nobody holding the node prints an empty JSON array", () => {
  const r = rig()
  const out = run(r, ["users", path.join(r.dev, "video0")])
  assert.equal(out.status, 0, out.stderr)
  assert.deepEqual(JSON.parse(out.stdout), [])
})

test("bin: without GATO_WEBCAM_TEST=1 the GATO_WEBCAM_* overrides are ignored (L9)", () => {
  const r = rig()
  const env = Object.assign({}, r.env, { GATO_WEBCAM_TEST: "" })
  const ctl = spawnSync("bash", [BIN, "controls", path.join(r.dev, "video0")], { env, encoding: "utf8", timeout: 30000 })
  assert.notEqual(ctl.status, 0, "GATO_WEBCAM_DEV_DIR not honored")
  assert.match(ctl.stderr, /not a video device/)
  const src = fs.readFileSync(BIN, "utf8")
  assert.match(src, /^PKEXEC=\/usr\/bin\/pkexec$/m)
  assert.match(src, /^TEE=\/usr\/bin\/tee$/m)
  const gate = src.indexOf('GATO_WEBCAM_TEST:-}')
  assert.ok(gate > 0)
  for (const m of src.matchAll(/\$\{GATO_WEBCAM_(?!TEST)\w+/g)) assert.ok(m.index > gate, m[0] + " is read only after the test gate")
})

test("bin: a device argument outside the video directory is refused", () => {
  const r = rig()
  const out = run(r, ["set", "/etc/passwd", "contrast=1"])
  assert.equal(out.status, 1)
  assert.match(out.stderr, /not a video device/)
})

test("switchError names a missing password agent, a dismissed prompt and other failures", () => {
  assert.equal(M.switchError(126, "", "off"), "Switching off was cancelled")
  assert.match(
    M.switchError(127, "Error creating textual authentication agent: Error opening current controlling terminal", "off"),
    /No password prompt is running.*omarchy restart shell/)
  assert.equal(M.switchError(1, "rejected", "on"), "Could not switch the camera on")
})

test("appendTail keeps only the last 2 KiB of a growing error buffer (P8)", () => {
  assert.equal(M.appendTail("a\n", "b", 2048), "a\nb\n")
  let buf = ""
  for (let i = 0; i < 5000; i++) buf = M.appendTail(buf, "line " + i, 2048)
  assert.ok(buf.length <= 2048, String(buf.length))
  assert.ok(buf.endsWith("line 4999\n"))
  assert.equal(M.appendTail("", "x".repeat(5000), 2048).length, 2048)
})

// ---------------------------------------------------------------- deadlines (L11) and the guarded import (L4)

test("every one-shot camera Process has a watchdog: 30 s for list, 15 s otherwise, 120 s for the pkexec switch", () => {
  const svc = fs.readFileSync(path.join(__dirname, "..", "CameraService.qml"), "utf8")
  const want = { listProc: 30000, usb2Proc: 15000, controlsProc: 15000, holderProc: 15000, restoreProc: 15000,
    setProc: 15000, resetProc: 15000, offProc: 120000, onProc: 120000 }
  const procs = [...svc.matchAll(/Process \{\s*id: (\w+)/g)].map((m) => m[1])
  // The two long-lived watchers are the only Processes without one.
  assert.deepEqual(procs.filter((p) => !(p in want)).sort(), ["legacyRead", "openWatchProc", "watchProc"])
  for (const [proc, ms] of Object.entries(want)) {
    assert.ok(procs.includes(proc), proc)
    assert.match(svc, new RegExp("ProcessDeadline \\{[^}]*process: " + proc + "\\b[^}]*ms: " + ms + "\\b"), proc)
  }
  // Output of a call that was ended is not parsed as if it were whole.
  for (const d of ["listDeadline", "usb2Deadline", "controlsDeadline", "holderDeadline"]) {
    assert.match(svc, new RegExp("if \\(" + d + "\\.expired\\)"), d)
  }
  assert.match(svc, /function onListTimedOut\(\)/)
})

test("ProcessDeadline ends the process and marks the run expired; the state machines still advance on exit", () => {
  const d = fs.readFileSync(path.join(__dirname, "..", "ProcessDeadline.qml"), "utf8")
  assert.match(d, /^Timer \{/m)
  assert.match(d, /running: d\.process !== null && d\.process\.running/)
  assert.match(d, /onTriggered: \{[\s\S]*d\.expired = true[\s\S]*d\.process\.running = false/)
  assert.match(d, /onRunningChanged: if \(running\) d\.expired = false/)
})

test("the webcam.json import is a guarded read, and the import step runs whatever it returns (L4)", () => {
  const svc = fs.readFileSync(path.join(__dirname, "..", "CameraService.qml"), "utf8")
  assert.doesNotMatch(svc, /FileView/)
  assert.match(svc, /PrompterModel\.guardedReadCommand\(Quickshell\.env\("HOME"\) \+ "\/\.config\/omarchy\/webcam\.json", 262144\)/)
  assert.match(svc, /onExited: function\(code\) \{ root\._legacyCode = code; root\._legacyText = code === 0 \? String\(legacyOut\.text\) : ""; root\._legacyRead = true; root\.maybeImport\(\) \}/)
  // A refused or slow read (exit 4/124) does not mark the import done.
  assert.match(svc, /var plan = PrompterModel\.guardedImportPlan\(root\._legacyCode\)/)
  assert.match(svc, /if \(!plan\.migrate\) return/)
})
