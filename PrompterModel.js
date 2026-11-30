// Ported from io.github.dominicboettger.prompter 0.9.3 (MIT, Dominic Boettger)
.pragma library

// Pure logic for the Prompter sub-service: monitor detection, Screen off, wl-mirror argv, meeting and camera
// detection, autopilot decisions, Markdown scripts, the setup doctor, guarded file IO, profiles and the legacy
// import. No QML, no Quickshell, no I/O, so `node --test tests/prompter.test.js` can load it.
// Contract: docs/INTERFACES.md ("Prompter"). Parts marked "ported" keep the upstream behaviour.

// ---------------------------------------------------------------------------
// Constants

var MODES = ["idle", "mirror", "window", "region", "teleprompter"]
var AUTOPILOT_MODES = ["off", "ask", "instant"]
var SPEED_MIN = 5
var SPEED_MAX = 300
var SPEED_DEFAULT = 40
var SPEED_STEP = 10
var FONT_MIN = 0.6
var FONT_MAX = 2.0
var FONT_DEFAULT = 1.0
var EYELINE_DEFAULT = 0.33
var MIRROR_CLASS = "at.yrlf.wl_mirror"
var FIX_IDS = ["packages", "service", "drm-env", "wl-mirror"]

// ---------------------------------------------------------------------------
// Prompter and monitor detection

// The Elgato Prompter identifies itself over EDID as make "IDI" with a model starting "Elgato Prom"
// (EDID truncates the model to 13 characters). Matching on that survives replugs and docks.
// (ported)
function isPrompterMonitor(monitor) {
  if (!monitor) return false
  var make = String(monitor.make || "").trim().toUpperCase()
  var model = String(monitor.model || "").trim().toUpperCase()
  return make === "IDI" && model.indexOf("ELGATO PROM") === 0
}

function findPrompter(monitors) {
  var list = monitors instanceof Array ? monitors : []
  for (var i = 0; i < list.length; i++) {
    if (isPrompterMonitor(list[i])) return list[i]
  }
  return null
}

// The list must come from `hyprctl -j monitors all`: a disabled output is still listed there, with
// disabled: true. A disabled Prompter is "Screen off", not "disconnected".
function isScreenOff(monitors) {
  var p = findPrompter(monitors)
  return !!p && p.disabled === true
}

// Outputs a mirror can take as its source: enabled and not the Prompter.
function sourceCandidates(monitors) {
  var list = monitors instanceof Array ? monitors : []
  return list.filter(function (m) {
    return m && !isPrompterMonitor(m) && m.disabled !== true
  })
}

function monitorByName(monitors, name) {
  var list = monitors instanceof Array ? monitors : []
  for (var i = 0; i < list.length; i++) {
    if (list[i] && String(list[i].name) === String(name)) return list[i]
  }
  return null
}

function monitorKey(monitor) {
  if (!monitor) return ""
  return [monitor.make || "", monitor.model || "", monitor.serial || ""].join("|")
}

// A setup is identified by which displays are attached, never by port. Disabled outputs are left out
// (as upstream, whose list excluded them), except the Prompter, so Screen off/on never switches profile.
// Sorted so cable shuffles produce the same fingerprint.
function setupFingerprint(monitors) {
  var list = monitors instanceof Array ? monitors : []
  var parts = list
    .filter(function (m) { return m && (m.disabled !== true || isPrompterMonitor(m)) })
    .map(monitorKey)
  parts.sort()
  return parts.join("::")
}

// Parse the output of `hyprctl -j monitors all`. Anything else is an empty list.
function parseMonitors(text) {
  try {
    var parsed = JSON.parse(String(text || "[]"))
    return parsed instanceof Array ? parsed : []
  } catch (e) {
    return []
  }
}

// ---------------------------------------------------------------------------
// Screen off / on (Hyprland's Lua dispatch syntax)

// Returns the argv that disables the output, or null for a connector name that could break the Lua string.
function screenOffArgv(connectorName) {
  var name = safeConnectorName(connectorName)
  if (name === "") return null
  return ["hyprctl", "dispatch", "hl.monitor({ output = \"" + name + "\", disabled = true })"]
}

// `hyprctl reload` re-reads monitors.lua, which re-enables the output with its pinned rule.
function screenOnArgv() {
  return ["hyprctl", "reload"]
}

// argv under `timeout <seconds>` (at least 1), so a hung desktop program never holds its Process for good.
function deadlineArgv(argv, seconds) {
  return ["timeout", String(Math.max(1, seconds | 0))].concat(argv)
}

// ---------------------------------------------------------------------------
// wl-mirror command construction (ported)

// Build the argv for wl-mirror. opts: prompterName, source ("" when region carries it), region ("x,y WxH
// output" or ""), flip (horizontal mirror for the beam splitter), scaling ("fit" | "cover"), showCursor.
function wlMirrorCommand(opts) {
  var argv = ["wl-mirror", "--stream", "--fullscreen-output", String(opts.prompterName)]
  argv.push("-s", opts.scaling === "cover" ? "cover" : "fit")
  if (!opts.showCursor) argv.push("--no-show-cursor")
  if (opts.flip) argv.push("-t", "flipX")
  if (opts.region) argv.push("-r", String(opts.region))
  else argv.push(String(opts.source))
  return argv
}

// Lines written to a running `wl-mirror --stream` stdin. Each line is parsed like command-line options.
function streamRegionLine(region) {
  return "-r '" + String(region).replace(/'/g, "") + "'"
}

function streamTransformLine(flip) {
  return flip ? "-t flipX" : "-t normal"
}

function streamScalingLine(scaling) {
  return "-s " + (scaling === "cover" ? "cover" : "fit")
}

function streamCursorLine(showCursor) {
  return showCursor ? "--show-cursor" : "--no-show-cursor"
}

// wl-mirror regions use global logical coordinates; a trailing output name binds the region to that output.
// Clamped to the output so a partly off-screen window still yields a region wl-mirror accepts. (ported)
function regionForClient(client, monitor) {
  if (!client || !monitor) return ""
  var at = client.at instanceof Array ? client.at : [0, 0]
  var size = client.size instanceof Array ? client.size : [0, 0]
  var scale = Number(monitor.scale || 1) || 1
  var x = Math.round(Number(at[0]))
  var y = Math.round(Number(at[1]))
  var w = Math.round(Number(size[0]))
  var h = Math.round(Number(size[1]))
  var mx = Math.round(Number(monitor.x || 0))
  var my = Math.round(Number(monitor.y || 0))
  var mw = Math.round(Number(monitor.width || 0) / scale)
  var mh = Math.round(Number(monitor.height || 0) / scale)
  if (mw > 0 && mh > 0) {
    if (x < mx) { w -= mx - x; x = mx }
    if (y < my) { h -= my - y; y = my }
    w = Math.min(w, mx + mw - x)
    h = Math.min(h, my + mh - y)
  }
  if (w <= 0 || h <= 0) return ""
  return x + "," + y + " " + w + "x" + h + " " + String(monitor.name)
}

// Full-output region in global logical coordinates. (ported)
function regionForOutput(monitor) {
  if (!monitor) return ""
  var scale = Number(monitor.scale || 1) || 1
  var w = Math.round(Number(monitor.width || 0) / scale)
  var h = Math.round(Number(monitor.height || 0) / scale)
  if (w <= 0 || h <= 0) return ""
  return Math.round(Number(monitor.x || 0)) + "," + Math.round(Number(monitor.y || 0))
    + " " + w + "x" + h + " " + String(monitor.name)
}

// Which monitor a client sits on, via Hyprland's client.monitor id. (ported)
function monitorForClient(client, monitors) {
  if (!client) return null
  var list = monitors instanceof Array ? monitors : []
  for (var i = 0; i < list.length; i++) {
    if (list[i] && Number(list[i].id) === Number(client.monitor)) return list[i]
  }
  return null
}

// ---------------------------------------------------------------------------
// Meeting window detection (ported)

var DEFAULT_MEETING_PATTERNS = [
  "^teams-for-linux$",
  "^us\\.zoom\\.Zoom$",
  "^[Zz]oom(\\s|$)",
  "teams\\.microsoft\\.com",
  "meet\\.google\\.com"
]

// Chromium-family PWAs carry an opaque app-id hash in their class, so they are only recognisable by title.
var DEFAULT_MEETING_TITLE_PATTERNS = [
  "Microsoft Teams",
  "Zoom (Meeting|Workplace)",
  "Google Meet",
  "meet\\.google\\.com"
]

function matchMeetingTitle(client, titlePatterns) {
  var tps = titlePatterns instanceof Array && titlePatterns.length
    ? titlePatterns : DEFAULT_MEETING_TITLE_PATTERNS
  var title = String(client && client.title || "")
  for (var i = 0; i < tps.length; i++) {
    try { if (new RegExp(tps[i]).test(title)) return true } catch (e) {}
  }
  return false
}

function matchMeetingWindow(client, classPatterns, titlePatterns) {
  if (!client) return false
  var classes = [String(client["class"] || ""), String(client.initialClass || "")]
  var cps = classPatterns instanceof Array && classPatterns.length
    ? classPatterns : DEFAULT_MEETING_PATTERNS
  for (var i = 0; i < cps.length; i++) {
    var re
    try { re = new RegExp(cps[i]) } catch (e) { continue }
    if (re.test(classes[0]) || re.test(classes[1])) return true
  }
  var tps = titlePatterns instanceof Array ? titlePatterns : []
  var title = String(client.title || "")
  for (var j = 0; j < tps.length; j++) {
    try { if (new RegExp(tps[j]).test(title)) return true } catch (e) {}
  }
  return false
}

// Find a meeting window among open clients (a Teams PWA lives all day; joining a meeting only changes its
// title). Class matches rank above title matches; the focused one wins within a rank. (ported)
function findMeetingClient(clients, monitors) {
  var list = clients instanceof Array ? clients : []
  var best = null
  var bestScore = 0
  for (var i = 0; i < list.length; i++) {
    var c = list[i]
    if (!c || c.mapped === false) continue
    if (String(c["class"] || "") === MIRROR_CLASS) continue
    var monitor = monitorForClient(c, monitors)
    if (monitor && isPrompterMonitor(monitor)) continue
    var score = 0
    if (matchMeetingWindow(c, null, null)) score = 4
    else if (matchMeetingTitle(c, null)) score = 2
    if (score > 0 && c.focusHistoryID === 0) score += 1
    if (score > bestScore) { best = c; bestScore = score }
  }
  return best
}

// ---------------------------------------------------------------------------
// Camera-based call detection (ported)

// Parse the camera-poll output: one "device|comm|pid,ppid,..." line per process holding a /dev/video* node.
function parseCameraHolders(text) {
  var holders = []
  var lines = String(text || "").split("\n").slice(0, 32)
  for (var i = 0; i < lines.length; i++) {
    var parts = lines[i].split("|")
    if (parts.length < 3) continue
    var chain = parts[2].split(",").map(function (p) { return Number(p) })
      .filter(function (p) { return p > 1 })
    if (!chain.length) continue
    holders.push({ device: parts[0], comm: parts[1], chain: chain })
  }
  return holders
}

// The camera holder is usually a child process (browser capture helper), so match windows against the whole
// ancestor chain; prefer a meeting-looking window, then the focused one.
function windowForCameraHolders(clients, holders, monitors) {
  var pids = {}
  var list = holders instanceof Array ? holders : []
  for (var h = 0; h < list.length; h++) {
    var chain = list[h].chain instanceof Array ? list[h].chain : []
    for (var c = 0; c < chain.length; c++) pids[Number(chain[c])] = true
  }
  var candidates = (clients instanceof Array ? clients : []).filter(function (w) {
    if (!w || w.mapped === false) return false
    if (String(w["class"] || "") === MIRROR_CLASS) return false
    if (!pids[Number(w.pid)]) return false
    var monitor = monitorForClient(w, monitors)
    return !(monitor && isPrompterMonitor(monitor))
  })
  if (!candidates.length) return null
  var meeting = findMeetingClient(candidates, monitors)
  if (meeting) return meeting
  var focused = candidates.filter(function (w) { return w.focusHistoryID === 0 })
  return focused.length ? focused[0] : candidates[0]
}

// Shell script that lists which processes hold each /dev/video* node, one "device|comm|chain" line each.
var CAMERA_POLL_SCRIPT =
  "timeout 4 sh -c 'for dev in /dev/video*; do [ -e \"$dev\" ] || continue; " +
  "for pid in $(fuser \"$dev\" 2>/dev/null); do " +
  "chain=\"$pid\"; p=\"$pid\"; i=0; while [ \"$i\" -lt 8 ]; do " +
  "p=$(awk \"/^PPid:/{print \\$2}\" \"/proc/$p/status\" 2>/dev/null); " +
  "[ -n \"$p\" ] && [ \"$p\" -gt 1 ] 2>/dev/null || break; " +
  "chain=\"$chain,$p\"; i=$((i+1)); done; " +
  "printf \"%s|%s|%s\\n\" \"$dev\" \"$(head -c 64 \"/proc/$pid/comm\" 2>/dev/null)\" \"$chain\"; " +
  "done; done' | head -n 32 | head -c 8192"

// ---------------------------------------------------------------------------
// Autopilot decisions

// "on" is accepted as an alias of "ask" (upstream's name). Returns "" for anything unknown.
function normalizeAutopilot(mode) {
  var m = String(mode || "").trim().toLowerCase()
  if (m === "on") m = "ask"
  return AUTOPILOT_MODES.indexOf(m) >= 0 ? m : ""
}

// A call started (camera or mic trigger). "offer" notifies, "start" mirrors the meeting window at once.
// Teleprompter and an already followed window are left alone.
function autopilotOnTrigger(input) {
  var i = input || {}
  if (normalizeAutopilot(i.autopilot) === "" || normalizeAutopilot(i.autopilot) === "off") return "none"
  if (!i.connected) return "none"
  if (i.mode === "teleprompter" || i.mode === "window") return "none"
  return normalizeAutopilot(i.autopilot) === "instant" ? "start" : "offer"
}

// The call ended while a meeting window is followed: "remind" (ask mode) or "stop" (instant mode).
function autopilotOnCallEnd(input) {
  var i = input || {}
  if (!i.meetingFollow || i.mode !== "window") return "none"
  return normalizeAutopilot(i.autopilot) === "instant" ? "stop" : "remind"
}

// A meeting window was found by a scan: "start" mirrors it, "offer" notifies, "none" when nothing was found.
function autopilotOnScan(action, meeting) {
  if (!meeting) return "none"
  return action === "start" ? "start" : "offer"
}

// ---------------------------------------------------------------------------
// Speed, font, eyeline

function clampSpeed(value) {
  var n = Number(value)
  if (!isFinite(n)) return SPEED_DEFAULT
  return Math.max(SPEED_MIN, Math.min(SPEED_MAX, Math.round(n)))
}

function stepSpeed(current, delta) {
  return clampSpeed(clampSpeed(current) + Number(delta || 0))
}

function clampFontScale(value) {
  var n = Number(value)
  if (!isFinite(n)) return FONT_DEFAULT
  return Math.round(Math.max(FONT_MIN, Math.min(FONT_MAX, n)) * 10) / 10
}

function clampEyeline(value) {
  var n = Number(value)
  if (!isFinite(n)) return EYELINE_DEFAULT
  return Math.max(0.2, Math.min(0.6, n))
}

// Chapter index after moving by delta, clamped to the script. -1 when the script has no chapters.
function chapterAfter(count, current, delta) {
  if (!(count > 0)) return -1
  return Math.max(0, Math.min(count - 1, (Number(current) || 0) + Number(delta || 0)))
}

// ---------------------------------------------------------------------------
// Teleprompter scripts (ported)

// Markdown headings (# and ##) open chapters; text before the first heading becomes an untitled chapter so
// plain-text scripts still work.
function parseScript(markdown) {
  var lines = String(markdown || "").split("\n")
  var chapters = []
  var current = null
  var ensure = function (title) {
    current = { title: title, lines: [], words: 0 }
    chapters.push(current)
  }
  for (var i = 0; i < lines.length; i++) {
    var line = lines[i]
    var heading = line.match(/^#{1,2}\s+(.*)$/)
    if (heading) {
      ensure(heading[1].trim())
      continue
    }
    if (!current) {
      if (line.trim() === "") continue
      ensure("")
    }
    current.lines.push(line)
    current.words += line.trim().split(/\s+/).filter(function (w) { return w !== "" }).length
  }
  var total = 0
  for (var c = 0; c < chapters.length; c++) {
    chapters[c].text = chapters[c].lines.join("\n").replace(/^\n+|\n+$/g, "")
    delete chapters[c].lines
    total += chapters[c].words
  }
  return { chapters: chapters, totalWords: total }
}

function formatDuration(seconds) {
  var s = Math.max(0, Math.round(Number(seconds) || 0))
  var m = Math.floor(s / 60)
  var r = s % 60
  return m + ":" + (r < 10 ? "0" : "") + r
}

// Remaining reading time from the scroll distance left. -1 when the speed is not positive.
function remainingSeconds(remainingPx, pxPerSec) {
  var speed = Number(pxPerSec) || 0
  if (speed <= 0) return -1
  return Math.max(0, Number(remainingPx) || 0) / speed
}

// Only a plain basename with a known extension, never a path.
function safeScriptName(name) {
  var n = String(name || "")
  if (n.indexOf("/") !== -1 || n.indexOf("\\") !== -1 || n.indexOf("..") !== -1) return ""
  if (!/^[A-Za-z0-9][A-Za-z0-9._ -]{0,120}\.(md|txt)$/i.test(n)) return ""
  return n
}

// Connector names go into a Lua string literal; permit only the charset real connectors use.
function safeConnectorName(name) {
  var n = String(name || "")
  return /^[A-Za-z0-9._-]{1,64}$/.test(n) ? n : ""
}

// ---------------------------------------------------------------------------
// Setup doctor (ported checks; fixes run through bin/gato-prompter-fix). Each check runs under `timeout 5`, which
// ends the whole process group, so a hung lsusb, pacman or systemctl cannot stall the doctor.

function doctorChecks() {
  return [
    {
      id: "usb",
      title: "DisplayLink device on USB",
      command: ["timeout", "5", "sh", "-c", "lsusb | grep -qi ' 17e9:'"],
      failure: "No DisplayLink USB device found. Connect the Prompter's USB-C cable.",
      fix: ""
    },
    {
      id: "packages",
      title: "Driver packages installed",
      command: ["timeout", "5", "sh", "-c", "pacman -Q evdi-dkms displaylink linux-headers >/dev/null 2>&1 || pacman -Q evdi displaylink >/dev/null 2>&1"],
      failure: "evdi-dkms, displaylink or linux-headers missing.",
      fix: "packages"
    },
    {
      id: "dkms",
      title: "evdi module built for this kernel",
      command: ["timeout", "5", "sh", "-c", "modinfo evdi >/dev/null 2>&1"],
      failure: "The evdi kernel module is not built for the running kernel.",
      fix: "packages"
    },
    {
      id: "service",
      title: "DisplayLink service running",
      command: ["timeout", "5", "sh", "-c", "systemctl is-enabled --quiet displaylink.service && systemctl is-active --quiet displaylink.service"],
      failure: "displaylink.service is not enabled and running.",
      fix: "service"
    },
    {
      id: "drm-env",
      title: "evdi visible to Hyprland (AQ_DRM_DEVICES)",
      // An empty AQ_DRM_DEVICES means aquamarine scans every DRM device, evdi included. Only a set but
      // incomplete list hides the DisplayLink output.
      command: ["timeout", "5", "sh", "-c",
        "[ -z \"$AQ_DRM_DEVICES\" ] && exit 0; set -- /sys/class/drm/card[0-9]*; evdi=; for c; do d=$(basename \"$(readlink -f \"$c/device/driver\" 2>/dev/null)\" 2>/dev/null); [ \"$d\" = evdi ] && evdi=/dev/dri/$(basename \"$c\"); done; [ -n \"$evdi\" ] && case \":$AQ_DRM_DEVICES:\" in *:$evdi:*) exit 0;; esac; exit 1"],
      failure: "AQ_DRM_DEVICES is set but misses the evdi DRM device, so Hyprland cannot see the Prompter. Install the env snippet and log in again.",
      fix: "drm-env"
    },
    {
      id: "wl-mirror",
      title: "wl-mirror installed",
      command: ["timeout", "5", "sh", "-c", "command -v wl-mirror >/dev/null"],
      failure: "wl-mirror (official repos) is required for mirroring.",
      fix: "wl-mirror"
    }
  ]
}

// Human label for a fix button.
function fixLabel(fixId) {
  switch (fixId) {
    case "packages": return "Install driver packages"
    case "service": return "Enable DisplayLink service"
    case "drm-env": return "Install Hyprland env snippet"
    case "wl-mirror": return "Install wl-mirror"
    default: return ""
  }
}

// argv that opens the fix helper in a floating terminal (the helper reports through marker files in
// $XDG_RUNTIME_DIR, so the shell can see when it ends). null for an unknown fix id.
function fixArgv(fixId, helperPath) {
  if (FIX_IDS.indexOf(fixId) < 0) return null
  var helper = String(helperPath || "")
  if (helper === "" || helper.indexOf("'") !== -1) return null
  return ["omarchy", "launch", "floating", "terminal", "with", "presentation",
    "sh '" + helper + "' " + fixId]
}

// ---------------------------------------------------------------------------
// Status (docs/INTERFACES.md rules: missing is not a fault, degraded needs a fix, off is on purpose)

// input: { connected, screenOff, mode, playing, doctorFailures: [{ failure, fix }], disconnectedWhileRunning,
//          lastSeen }
function prompterStatus(input) {
  var i = input || {}
  var lastSeen = Math.max(0, Math.round(Number(i.lastSeen) || 0))
  if (!i.connected) {
    if (i.disconnectedWhileRunning) {
      return { state: "degraded", summary: "Disconnected", problem: "Prompter disconnected while mirroring",
        fix: "Plug the Prompter back in, then choose a mode again", lastSeen: lastSeen }
    }
    return { state: "missing", summary: "Not connected", problem: "", fix: "", lastSeen: lastSeen }
  }
  if (i.screenOff) {
    return { state: "off", summary: "Screen off", problem: "", fix: "", lastSeen: lastSeen }
  }
  var failures = i.doctorFailures instanceof Array ? i.doctorFailures : []
  if (failures.length) {
    return { state: "degraded", summary: "Setup incomplete", problem: String(failures[0].failure || ""),
      fix: String(failures[0].fix ? "Setup doctor: " + fixLabel(failures[0].fix) : "Open the Setup doctor"),
      lastSeen: lastSeen }
  }
  return { state: "ok", summary: modeSummary(i.mode, i.playing), problem: "", fix: "", lastSeen: lastSeen }
}

function modeSummary(mode, playing) {
  switch (mode) {
    case "mirror": return "Mirroring display"
    case "window": return "Mirroring window"
    case "region": return "Mirroring region"
    case "teleprompter": return playing ? "Teleprompter scrolling" : "Teleprompter"
    default: return "Idle"
  }
}

// Short label for a mode, for the tab header.
function modeLabel(mode) {
  return modeSummary(mode, false)
}

// ---------------------------------------------------------------------------
// Guarded file IO (ported). The shell must not trust files an attacker could have replaced: reads refuse
// symlinks, validate the opened descriptor (regular file, owned by us, size ceiling) and read a bounded number
// of bytes. Writes for the store go through GatoStore (temp file and rename).

function guardedReadCommand(path, maxBytes) {
  var py =
    "import os,sys,stat\n" +
    "p=sys.argv[1]; m=int(sys.argv[2])\n" +
    "try:\n" +
    "    fd=os.open(p, os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)\n" +
    "except FileNotFoundError: sys.exit(3)\n" +
    "except OSError: sys.exit(4)\n" +
    "try:\n" +
    "    st=os.fstat(fd)\n" +
    "    if not stat.S_ISREG(st.st_mode): sys.exit(9)\n" +
    "    if st.st_uid != os.getuid(): sys.exit(7)\n" +
    "    if st.st_size > m: sys.exit(8)\n" +
    "    os.set_blocking(fd, True)\n" +
    "    left=m; buf=b''\n" +
    "    while left>0:\n" +
    "        chunk=os.read(fd, min(65536,left))\n" +
    "        if not chunk: break\n" +
    "        buf+=chunk; left-=len(chunk)\n" +
    "    os.write(1, buf)\n" +
    "finally:\n" +
    "    os.close(fd)\n"
  return ["timeout", "5", "python3", "-I", "-c", py, String(path), String(Math.max(1, maxBytes | 0))]
}

// What an automatic one-time import does with a guarded read's exit code: read the text (0), or nothing to import.
// `migrate` false (4: could not open, e.g. a symlink; 124: too slow) leaves the import to try again next start.
// `reason` is "" when there is nothing worth a warning (read, or no file).
function guardedImportPlan(code) {
  switch (code) {
    case 0: return { read: true, migrate: true, reason: "" }
    case 3: return { read: false, migrate: true, reason: "" }
    case 4: return { read: false, migrate: false, reason: "could not open it (a symlink is not followed, or no permission); will try again" }
    case 124: return { read: false, migrate: false, reason: "reading it took too long; will try again" }
    case 7: return { read: false, migrate: true, reason: "not owned by you; not imported" }
    case 8: return { read: false, migrate: true, reason: "too large; not imported" }
    case 9: return { read: false, migrate: true, reason: "not a regular file; not imported" }
    default: return { read: false, migrate: true, reason: "could not read it (exit " + code + "); not imported" }
  }
}

// ---------------------------------------------------------------------------
// Profiles, global settings and the one-time import (ported shapes, validated)

function defaultProfile() {
  return {
    mode: "idle",            // idle | mirror | window | region | teleprompter
    sourceStrategy: "auto",  // auto | pinned
    pinnedSource: "",        // "make|model|serial" of the pinned source
    flip: false,
    scaling: "fit",          // fit | cover
    showCursor: false,
    autopilot: "off",        // off | ask | instant
    micTrigger: false        // also trigger on audio-only calls
  }
}

function defaultGlobal() {
  return {
    scrollSpeed: SPEED_DEFAULT,
    fontScale: FONT_DEFAULT,
    eyelinePosition: EYELINE_DEFAULT,
    teleprompterFlip: false,
    lastScript: ""
  }
}

function sanitizeProfile(p) {
  var src = p && typeof p === "object" ? p : {}
  var d = defaultProfile()
  d.mode = MODES.indexOf(src.mode) >= 0 ? src.mode : "idle"
  d.sourceStrategy = src.sourceStrategy === "pinned" ? "pinned" : "auto"
  d.pinnedSource = typeof src.pinnedSource === "string" ? src.pinnedSource.slice(0, 300) : ""
  d.flip = src.flip === true
  d.scaling = src.scaling === "cover" ? "cover" : "fit"
  d.showCursor = src.showCursor === true
  d.autopilot = normalizeAutopilot(src.autopilot) || "off"
  d.micTrigger = src.micTrigger === true
  return d
}

function sanitizeGlobal(g) {
  var src = g && typeof g === "object" ? g : {}
  return {
    scrollSpeed: clampSpeed(src.scrollSpeed),
    fontScale: clampFontScale(src.fontScale),
    eyelinePosition: clampEyeline(src.eyelinePosition),
    teleprompterFlip: src.teleprompterFlip === true,
    lastScript: safeScriptName(String(src.lastScript || "").split("/").pop()) || ""
  }
}

// Upstream state (~/.local/state/omarchy-prompter/state.json) to this plugin's shape. The mode is reset to
// idle so an imported profile never restarts a mirror next to the old plugin, and "autopilot" becomes a mode.
function importLegacyProfiles(old) {
  var out = {}
  if (!old || typeof old !== "object" || Array.isArray(old)) return out
  for (var fp in old) {
    var p = old[fp]
    if (!p || typeof p !== "object") continue
    var d = sanitizeProfile({
      sourceStrategy: p.sourceStrategy,
      pinnedSource: p.pinnedSource,
      flip: p.flip,
      scaling: p.scaling,
      showCursor: p.showCursor,
      micTrigger: p.micTrigger,
      autopilot: p.autopilot === true ? (p.autopilotConfirm === false ? "instant" : "ask") : "off"
    })
    out[String(fp).slice(0, 500)] = d
  }
  return out
}

function importLegacyGlobal(old) {
  var src = old && typeof old === "object" ? old : {}
  return sanitizeGlobal(src)
}

// Pure check of the legacy Screen-off flag file's presence is done by the helper; this maps its result.
function legacyScreenOff(flagPresent) {
  return flagPresent === true
}

// Profile for a fingerprint, defaults when unknown. Always a fresh object.
function profileFor(profiles, fingerprint) {
  var base = profiles && fingerprint && profiles[fingerprint] ? profiles[fingerprint] : null
  var d = defaultProfile()
  if (!base) return d
  var s = sanitizeProfile(base)
  for (var k in s) d[k] = s[k]
  return d
}

// ---------------------------------------------------------------------------
// Autopilot status helpers for the tab

function autopilotLabel(mode) {
  switch (normalizeAutopilot(mode)) {
    case "ask": return "Ask first"
    case "instant": return "Instant"
    default: return "Off"
  }
}

if (typeof module !== "undefined") {
  module.exports = {
    MODES, AUTOPILOT_MODES, SPEED_MIN, SPEED_MAX, SPEED_DEFAULT, SPEED_STEP, FONT_MIN, FONT_MAX, FONT_DEFAULT,
    EYELINE_DEFAULT, MIRROR_CLASS, FIX_IDS, CAMERA_POLL_SCRIPT,
    DEFAULT_MEETING_PATTERNS, DEFAULT_MEETING_TITLE_PATTERNS,
    isPrompterMonitor, findPrompter, isScreenOff, sourceCandidates, monitorByName, monitorKey,
    setupFingerprint, parseMonitors, screenOffArgv, screenOnArgv, deadlineArgv,
    wlMirrorCommand, streamRegionLine, streamTransformLine, streamScalingLine, streamCursorLine,
    regionForClient, regionForOutput, monitorForClient,
    matchMeetingTitle, matchMeetingWindow, findMeetingClient, parseCameraHolders, windowForCameraHolders,
    normalizeAutopilot, autopilotOnTrigger, autopilotOnCallEnd, autopilotOnScan,
    clampSpeed, stepSpeed, clampFontScale, clampEyeline, chapterAfter,
    parseScript, formatDuration, remainingSeconds, safeScriptName, safeConnectorName,
    doctorChecks, fixLabel, fixArgv, prompterStatus, modeSummary, modeLabel,
    guardedReadCommand, guardedImportPlan, defaultProfile, defaultGlobal, sanitizeProfile, sanitizeGlobal,
    importLegacyProfiles, importLegacyGlobal, legacyScreenOff, profileFor, autopilotLabel
  }
}
