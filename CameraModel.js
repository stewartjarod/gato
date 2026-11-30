.pragma library

// Pure logic for the Camera: control parsing, sections, steps, saved-value rules, the one-time import
// of webcam.json, the Facecam USB 2 check and the camera status. No QML, no I/O. The tests are in
// tests/camera.test.js.
// Ported from io.github.phil-bowens.camera-tuning 1.0.0 (MIT, Phil Bowens): the control parser, sections,
// steps and labels of Model.js, and the cameraLabel / appLabel / statusText rules of webcam-ctl's panel.

var LABELS = {
  brightness: "Brightness",
  contrast: "Contrast",
  saturation: "Saturation",
  hue: "Hue",
  gamma: "Gamma",
  gain: "Gain",
  sharpness: "Sharpness",
  backlight_compensation: "Backlight compensation",
  power_line_frequency: "Power line frequency",
  white_balance_automatic: "Auto white balance",
  white_balance_temperature: "White balance",
  auto_exposure: "Exposure mode",
  exposure_time_absolute: "Exposure time",
  exposure_absolute: "Exposure time",
  exposure_dynamic_framerate: "Dynamic frame rate",
  exposure_auto_priority: "Dynamic frame rate",
  focus_automatic_continuous: "Autofocus",
  focus_auto: "Autofocus",
  focus_absolute: "Focus",
  zoom_absolute: "Zoom",
  pan_absolute: "Pan",
  tilt_absolute: "Tilt",
  led1_mode: "LED",
  led1_frequency: "LED frequency",
  privacy: "Privacy shutter"
}

var SECTION_TITLES = {
  "User Controls": "IMAGE",
  "Camera Controls": "CAMERA"
}

// Control types the Camera tab can render. Others (rect, bitmask, string, button, arrays) are left out.
var EDITABLE_TYPES = { bool: true, int: true, menu: true, intmenu: true }

// Caps on what one listing may turn into: the real cameras here have 17 and 16 controls.
var MAX_CONTROLS = 256
var MAX_MENU_ITEMS = 64
var MAX_LINE = 1024
var TRUNCATED_MARK = "# truncated"
var MAX_ID = 256
var USB2_MARKER = "USB3-REQUIRED-FOR-FACECAM"
var NAME_BLOCKLIST = ["__proto__", "constructor", "prototype"]

function has(table, key) {
  return !!table && Object.prototype.hasOwnProperty.call(table, key)
}

function emptyMap() {
  return Object.create(null)
}

// Trailing whitespace off, by index.
function rtrim(s) {
  var end = s.length
  while (end > 0 && /\s/.test(s.charAt(end - 1))) end--
  return s.slice(0, end)
}

// A control name as the driver spells it. Anything else is not written to a device or stored.
function isControlName(name) {
  var n = String(name === undefined || name === null ? "" : name)
  return /^[a-z0-9_]{1,64}$/.test(n) && NAME_BLOCKLIST.indexOf(n) === -1
}

// A saved value: a whole number inside the range v4l2 uses.
function isControlValue(value) {
  return typeof value === "number" && isFinite(value) && Math.floor(value) === value
    && Math.abs(value) <= 2147483647
}

var HEADER = /^\s*([a-z0-9_]+)\s+0x([0-9a-f]+)\s+\((\w+)\)\s*:\s*(.*)$/
var MENU_ITEM = /^\s+(-?\d+):\s*(.*)$/
var NUMBER_FIELD = /\b(min|max|step|default|value)=(-?\d+)\b/g
var VALUE_LABEL = /\bvalue=-?\d+\s+\(([^)]*)\)/
var FLAGS_FIELD = /\bflags=(.*)$/

// Parse `v4l2-ctl --list-ctrls-menus` into control records, in driver order, each tagged with the class
// heading it sat under. `truncated` is true when webcam-ctl's byte cap left its marker, or when the
// control and menu caps here were hit.
function parseControlsDetailed(text) {
  var controls = []
  var section = ""
  var current = null
  var truncated = false
  var unreadable = 0
  var lines = String(text || "").split("\n")

  for (var i = 0; i < lines.length; i++) {
    var line = lines[i]
    if (line.length > MAX_LINE) line = line.slice(0, MAX_LINE)
    line = rtrim(line)
    if (line === "") continue
    if (line === TRUNCATED_MARK) { truncated = true; break }
    // v4l2-ctl reports a control it cannot read as "error 32 getting ext_ctrl ..." on stdout. It is neither
    // a heading nor a control, and must not end the section it sits in.
    if (line.indexOf("error ") === 0) { unreadable++; continue }

    var header = HEADER.exec(line)
    if (header) {
      var rest = header[4]
      var flagsMatch = FLAGS_FIELD.exec(rest)
      var flags = flagsMatch ? flagsMatch[1].split(/,\s*/) : []
      var fields = flagsMatch ? rest.slice(0, flagsMatch.index) : rest
      var ctrl = {
        name: header[1],
        id: "0x" + header[2],
        type: header[3],
        section: section,
        min: null,
        max: null,
        step: 1,
        defaultValue: null,
        value: null,
        valueLabel: "",
        flags: flags,
        inactive: flags.indexOf("inactive") !== -1,
        readOnly: flags.indexOf("read-only") !== -1 || flags.indexOf("grabbed") !== -1
          || flags.indexOf("disabled") !== -1,
        menu: []
      }
      var m
      NUMBER_FIELD.lastIndex = 0
      while ((m = NUMBER_FIELD.exec(fields)) !== null) {
        var n = parseInt(m[2], 10)
        if (m[1] === "min") ctrl.min = n
        else if (m[1] === "max") ctrl.max = n
        else if (m[1] === "step") ctrl.step = n
        else if (m[1] === "default") ctrl.defaultValue = n
        else if (m[1] === "value") ctrl.value = n
      }
      var labelMatch = VALUE_LABEL.exec(fields)
      if (labelMatch) ctrl.valueLabel = labelMatch[1]
      if (ctrl.type === "bool") { ctrl.min = 0; ctrl.max = 1; ctrl.step = 1 }
      if (controls.length >= MAX_CONTROLS) { truncated = true; break }
      controls.push(ctrl)
      current = ctrl
      continue
    }

    var item = MENU_ITEM.exec(line)
    if (item && current && (current.type === "menu" || current.type === "intmenu")) {
      if (current.menu.length >= MAX_MENU_ITEMS) { truncated = true; continue }
      current.menu.push({ value: parseInt(item[1], 10), label: item[2] })
      continue
    }

    if (!/^\s/.test(line)) {
      section = line.trim()
      current = null
    }
  }

  return { controls: controls, truncated: truncated, unreadable: unreadable }
}

function parseControls(text) {
  return parseControlsDetailed(text).controls
}

function isRenderable(ctrl) {
  return !!ctrl && has(EDITABLE_TYPES, String(ctrl.type))
}

function isEditable(ctrl) {
  return isRenderable(ctrl) && !ctrl.inactive && !ctrl.readOnly
}

function humanize(name) {
  var text = String(name || "").replace(/_absolute$/, "").replace(/_/g, " ").trim()
  return text ? text.charAt(0).toUpperCase() + text.slice(1) : ""
}

function label(name) {
  var key = String(name || "")
  return has(LABELS, key) ? LABELS[key] : humanize(key)
}

function sectionTitle(className) {
  var key = rtrim(String(className || "")).trim()
  if (key.length > MAX_LINE) key = key.slice(0, MAX_LINE)
  if (has(SECTION_TITLES, key)) return SECTION_TITLES[key]
  var stripped = /controls$/i.test(key) ? key.slice(0, -"controls".length) : key
  stripped = rtrim(stripped)
  return (stripped || "CONTROLS").toUpperCase()
}

// Renderable controls grouped under their class heading: image first, then camera, then anything else.
var SECTION_ORDER = { IMAGE: 0, CAMERA: 1 }
var CONTROL_ORDER = [
  "brightness", "contrast", "saturation", "sharpness",
  "white_balance_automatic", "white_balance_temperature",
  "gain", "gamma", "hue", "backlight_compensation", "power_line_frequency",
  "auto_exposure", "exposure_time_absolute", "exposure_absolute",
  "focus_automatic_continuous", "focus_auto", "focus_absolute",
  "zoom_absolute", "pan_absolute", "tilt_absolute",
  "exposure_dynamic_framerate", "exposure_auto_priority",
  "led1_mode", "led1_frequency", "privacy"
]

function controlRank(name) {
  var rank = CONTROL_ORDER.indexOf(name)
  return rank === -1 ? CONTROL_ORDER.length : rank
}

function sections(controls) {
  var out = []
  var byTitle = emptyMap()
  var list = Array.isArray(controls) ? controls : []
  for (var i = 0; i < list.length; i++) {
    var ctrl = list[i]
    if (!isRenderable(ctrl)) continue
    var title = sectionTitle(ctrl.section)
    if (!byTitle[title]) {
      byTitle[title] = { title: title, controls: [], order: out.length }
      out.push(byTitle[title])
    }
    byTitle[title].controls.push({ ctrl: ctrl, position: byTitle[title].controls.length })
  }
  out.sort(function(a, b) {
    var ra = has(SECTION_ORDER, a.title) ? SECTION_ORDER[a.title] : 2 + a.order
    var rb = has(SECTION_ORDER, b.title) ? SECTION_ORDER[b.title] : 2 + b.order
    return ra - rb
  })
  for (var s = 0; s < out.length; s++) {
    out[s].controls.sort(function(a, b) {
      return (controlRank(a.ctrl.name) - controlRank(b.ctrl.name)) || (a.position - b.position)
    })
    out[s].controls = out[s].controls.map(function(entry) { return entry.ctrl })
    delete out[s].order
  }
  return out
}

function menuLabel(ctrl, value) {
  if (!ctrl) return ""
  for (var i = 0; i < ctrl.menu.length; i++)
    if (ctrl.menu[i].value === value) return ctrl.menu[i].label
  return String(value)
}

// The value a menu control moves to when stepped by delta, wrapping. Menus can be sparse, so step through
// the listed entries rather than the numeric range.
function menuStep(ctrl, delta) {
  if (!ctrl || ctrl.menu.length === 0) return ctrl ? ctrl.value : null
  var index = 0
  for (var i = 0; i < ctrl.menu.length; i++)
    if (ctrl.menu[i].value === ctrl.value) { index = i; break }
  var next = (index + delta + ctrl.menu.length) % ctrl.menu.length
  return ctrl.menu[next].value
}

// Snap a value onto the control's grid and inside its range.
function clampValue(ctrl, value) {
  if (!ctrl || ctrl.min === null || ctrl.max === null) return Math.round(value)
  var step = ctrl.step > 0 ? ctrl.step : 1
  var snapped = ctrl.min + Math.round((value - ctrl.min) / step) * step
  return Math.max(ctrl.min, Math.min(ctrl.max, snapped))
}

// One keyboard nudge: about a fortieth of the range, kept on the step grid.
function keyStep(ctrl) {
  if (!ctrl || ctrl.min === null || ctrl.max === null) return 1
  var step = ctrl.step > 0 ? ctrl.step : 1
  var span = ctrl.max - ctrl.min
  return Math.max(step, Math.round(span / 40 / step) * step)
}

function valueText(ctrl) {
  if (!ctrl) return ""
  if (ctrl.type === "bool") return ctrl.value ? "On" : "Off"
  if (ctrl.type === "menu" || ctrl.type === "intmenu") return menuLabel(ctrl, ctrl.value)
  return String(ctrl.value)
}

// Mode switches (auto ...) are applied before the values they gate.
function isModeControl(name) {
  return /auto/.test(String(name || ""))
}

// [name, value] pairs in apply order, mode switches first. Invalid names or values are dropped.
function applyOrder(values) {
  var src = values && typeof values === "object" ? values : {}
  var names = Object.keys(src).filter(function(n) { return isControlName(n) && isControlValue(src[n]) })
  var modes = names.filter(isModeControl)
  var rest = names.filter(function(n) { return !isModeControl(n) })
  return modes.concat(rest).map(function(n) { return [n, src[n]] })
}

// The arguments for `gato-webcam restore <dev> ...`: "name=value", in apply order.
function argsFor(values) {
  return applyOrder(values).map(function(pair) { return pair[0] + "=" + pair[1] })
}

// The remembered value map after one control was set on one camera. Only values that differ from the
// camera's default are kept (changed-only): a value back at its default is forgotten.
function storeControl(entry, name, value, defaultValue) {
  var out = Object.assign({}, entry || {})
  var controls = Object.assign({}, (entry && entry.controls) || {})
  if (!isControlName(name) || !isControlValue(value) || value === defaultValue) delete controls[name]
  else controls[name] = value
  out.controls = controls
  return out
}

// Only the controls whose value differs from the default (defaults: name -> number).
function changedOnly(values, defaults) {
  var out = {}
  var src = values && typeof values === "object" ? values : {}
  var def = defaults && typeof defaults === "object" ? defaults : {}
  Object.keys(src).forEach(function(name) {
    if (!isControlName(name) || !isControlValue(src[name])) return
    if (has(def, name) && def[name] === src[name]) return
    out[name] = src[name]
  })
  return out
}

// A saved controls map, with anything that is not a valid name and an integer value dropped.
function sanitizeControls(controls) {
  var out = {}
  if (!controls || typeof controls !== "object" || Array.isArray(controls)) return out
  Object.keys(controls).forEach(function(name) {
    if (isControlName(name) && isControlValue(controls[name])) out[name] = controls[name]
  })
  return out
}

// One-time import of ~/.config/omarchy/webcam.json (camera-tuning's file, read only) into camera.json.
// Entries already in `current` win. The off mark is not imported: it is stale by definition.
function importLegacy(legacy, current) {
  var out = Object.assign({}, current || {})
  if (!legacy || typeof legacy !== "object" || Array.isArray(legacy)) return out
  Object.keys(legacy).forEach(function(id) {
    if (!id || id.length > MAX_ID || has(out, id)) return
    var entry = legacy[id]
    if (!entry || typeof entry !== "object") return
    var name = typeof entry.name === "string" ? entry.name.slice(0, MAX_ID) : ""
    var usb = typeof entry.usb === "string" ? entry.usb.slice(0, 4096) : ""
    var controls = sanitizeControls(entry.controls)
    if (!name && !usb && Object.keys(controls).length === 0) return
    out[id] = { name: name, usb: usb, controls: controls }
  })
  return out
}

// Processes that never count as "in use": Gato's own preview (quickshell) and the helper's own tools
// (v4l2-ctl opens the node itself; fuser and inotifywait only look). A check that lists one of them ignores it.
var OWN_HOLDERS = ["v4l2-ctl", "fuser", "inotifywait", "stdbuf", "timeout", "gato-webcam", "bash", "sh"]

function isOwnHolder(name) {
  var lower = String(name || "").trim().toLowerCase()
  if (lower === "") return true
  if (lower.indexOf("quickshell") === 0) return true
  return OWN_HOLDERS.indexOf(lower) !== -1
}

// The holders that are other apps, normalised: { pid, name, window }.
function filterHolders(users) {
  var list = Array.isArray(users) ? users : []
  return list.filter(function(u) {
    return u && typeof u === "object" && typeof u.name === "string" && !isOwnHolder(u.name)
  }).map(function(u) {
    return { pid: Number(u.pid) || 0, name: String(u.name).slice(0, 256), window: String(u.window || "").slice(0, 512) }
  })
}

// Holder check output (`gato-webcam users <dev>`): a JSON array, minus our own processes.
function parseUsers(json) {
  try {
    return filterHolders(JSON.parse(String(json || "[]")))
  } catch (e) {
    return []
  }
}

// Debounce: a holder check runs once the node has been quiet for quietMs since its last open/close event.
// Returns how long to wait from nowMs (0 means check now).
function waitMs(lastEventMs, nowMs, quietMs) {
  var last = Number(lastEventMs) || 0
  if (last <= 0) return 0
  var due = last + (Number(quietMs) || 0)
  return Math.max(0, due - (Number(nowMs) || 0))
}

// Device paths the open/close watcher is armed on: video nodes only, sorted, unique.
function openWatchDevices(cams) {
  var list = Array.isArray(cams) ? cams : []
  var out = []
  for (var i = 0; i < list.length; i++) {
    var d = list[i] && typeof list[i].device === "string" ? list[i].device : ""
    if (/^\/dev\/video[0-9]+$/.test(d) && out.indexOf(d) === -1) out.push(d)
  }
  return out.sort()
}

// Camera list entries from `gato-webcam list`, each normalised. Entries without a video node are dropped.
function parseCameraList(json) {
  var list
  try {
    list = JSON.parse(String(json || "[]"))
  } catch (e) {
    return []
  }
  if (!Array.isArray(list)) return []
  var out = []
  for (var i = 0; i < list.length && out.length < 128; i++) {
    var c = list[i]
    if (!c || typeof c !== "object") continue
    var device = String(c.device || "")
    if (!/^\/dev\/video[0-9]+$/.test(device)) continue
    var users = filterHolders(c.users)
    out.push({
      device: device,
      id: String(c.id || "").slice(0, MAX_ID) || device,
      name: String(c.name || "").slice(0, MAX_ID),
      usb: String(c.usb || "").slice(0, 4096),
      users: users
    })
  }
  return out
}

// A few process names read better as the app they belong to.
var APP_NAMES = {
  chromium: "Chromium", chrome: "Chrome", firefox: "Firefox", zoom: "Zoom",
  obs: "OBS", mpv: "mpv", "wf-recorder": "Screen recording", ffmpeg: "ffmpeg",
  "gst-launch-1.0": "GStreamer", cheese: "Cheese", guvcview: "guvcview",
  teams: "Teams", slack: "Slack", discord: "Discord", signal: "Signal"
}

function appLabel(app) {
  var key = String(app || "").trim()
  if (!key) return ""
  var lower = key.toLowerCase()
  for (var known in APP_NAMES)
    if (lower === known || lower.indexOf(known) === 0) return APP_NAMES[known]
  return key
}

// True when `gato-webcam usb2` reported a Facecam on USB 2 (the marker is in its output).
function usbRequired(text) {
  return String(text || "").indexOf(USB2_MARKER) !== -1
}

// The camera that the tab shows: the selected id when it is present, else the first one.
function pickCamera(cams, selectedId) {
  var list = Array.isArray(cams) ? cams : []
  for (var i = 0; i < list.length; i++)
    if (list[i].id === selectedId) return list[i]
  return list.length > 0 ? list[0] : null
}

// Off entries in camera.json: [{ id, name, usb }] for every camera marked off with a known USB port.
function offEntries(store) {
  var out = []
  if (!store || typeof store !== "object") return out
  Object.keys(store).forEach(function(id) {
    var e = store[id]
    if (e && typeof e === "object" && e.off === true && typeof e.usb === "string" && e.usb !== "")
      out.push({ id: id, name: typeof e.name === "string" ? e.name : "", usb: e.usb })
  })
  return out
}

// Ids of cameras that are present but still marked off (the kernel authorizes everything at boot).
function offPresent(store, presentIds) {
  var ids = Array.isArray(presentIds) ? presentIds : []
  return offEntries(store).map(function(e) { return e.id }).filter(function(id) {
    return ids.indexOf(id) !== -1
  })
}

// An entry with its off mark removed.
// Message for a failed off/on switch. pkexec exits 126 when the password dialog is dismissed and 127
// when it could not ask at all; "authentication agent" on stderr means no polkit agent is running
// (it happens when the shell reloads its UI and its built-in agent fails to re-register).
function switchError(code, stderr, verb) {
  if (code === 126) return "Switching " + verb + " was cancelled"
  if (/authentication agent/i.test(stderr || ""))
    return "No password prompt is running. Restart the shell (omarchy restart shell) and try again"
  return "Could not switch the camera " + verb
}

function withoutOff(entry) {
  var out = Object.assign({}, entry || {})
  delete out.off
  return out
}

// Status object for the overview (docs/INTERFACES.md). facts: { toolFailed, present, cameraName, userName,
// inUse, off, usb2, lastSeen }.
function deriveStatus(facts) {
  var f = facts || {}
  var lastSeen = Number(f.lastSeen) > 0 ? Math.floor(Number(f.lastSeen)) : 0
  if (f.toolFailed) {
    return { state: "unavailable", summary: "Camera helper not running", problem: "gato-webcam did not answer",
      fix: "Check that v4l-utils, jq and udev are installed", lastSeen: lastSeen }
  }
  if (f.present) {
    var who = f.inUse ? " · in use by " + (appLabel(f.userName) || "an app") : " · ready"
    return { state: "ok", summary: (f.cameraName || "Facecam") + who, problem: "", fix: "", lastSeen: lastSeen }
  }
  if (f.off) {
    return { state: "off", summary: "Switched off", problem: "", fix: "", lastSeen: lastSeen }
  }
  if (f.usb2) {
    return { state: "degraded", summary: "Facecam on USB 2",
      problem: "The Facecam enumerated on a USB 2 port and has no video device",
      fix: "Switch the KVM away and back", lastSeen: lastSeen }
  }
  return { state: "missing", summary: "Not connected", problem: "", fix: "", lastSeen: lastSeen }
}

// Append a line to a captured-stderr buffer and keep only the last `max` characters, so a chatty tool cannot
// grow it without bound.
function appendTail(buf, line, max) {
  var s = String(buf || "") + String(line) + "\n"
  return s.length > max ? s.slice(s.length - max) : s
}

if (typeof module !== "undefined") {
  module.exports = {
    appendTail: appendTail,
    parseControls: parseControls,
    parseControlsDetailed: parseControlsDetailed,
    emptyMap: emptyMap,
    has: has,
    rtrim: rtrim,
    MAX_CONTROLS: MAX_CONTROLS,
    MAX_MENU_ITEMS: MAX_MENU_ITEMS,
    isControlName: isControlName,
    isControlValue: isControlValue,
    isRenderable: isRenderable,
    isEditable: isEditable,
    humanize: humanize,
    label: label,
    sectionTitle: sectionTitle,
    sections: sections,
    menuLabel: menuLabel,
    menuStep: menuStep,
    clampValue: clampValue,
    keyStep: keyStep,
    valueText: valueText,
    isModeControl: isModeControl,
    applyOrder: applyOrder,
    argsFor: argsFor,
    storeControl: storeControl,
    changedOnly: changedOnly,
    sanitizeControls: sanitizeControls,
    importLegacy: importLegacy,
    parseCameraList: parseCameraList,
    isOwnHolder: isOwnHolder,
    filterHolders: filterHolders,
    parseUsers: parseUsers,
    waitMs: waitMs,
    openWatchDevices: openWatchDevices,
    appLabel: appLabel,
    usbRequired: usbRequired,
    pickCamera: pickCamera,
    offEntries: offEntries,
    offPresent: offPresent,
    withoutOff: withoutOff,
    switchError: switchError,
    deriveStatus: deriveStatus,
    USB2_MARKER: USB2_MARKER
  }
}
