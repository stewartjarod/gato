// Ported from io.github.dominicboettger.prompter 0.9.3 (MIT, Dominic Boettger)
import QtQuick
import Quickshell
import Quickshell.Io
import Quickshell.Hyprland
import Quickshell.Services.Pipewire
import "PrompterModel.js" as Model

// Prompter sub-service. Owns every process, timer and file of the Prompter: mirror (display, window,
// region), the teleprompter overlay, Screen off, the meeting autopilot, profiles and the setup doctor.
// Contract: docs/INTERFACES.md ("Prompter"). Every IPC function returns "ok" or a short reason.
//
// Polling (SPEC): the camera holder check runs every 3 s only while the Prompter is connected and autopilot is
// on; the window follow runs every 1 s only in window mode. Nothing else polls. The two bounded waits (Screen on
// before a mirror starts, and the Setup doctor's recheck) are one-shot and stop by themselves.
Item {
  id: root

  // ---- injected by Service (docs/INTERFACES.md, "Injected by Service")
  property var session: null
  property bool uiOpen: false
  property string appTab: ""
  property var peers: ({})

  readonly property string home: String(Quickshell.env("HOME") || "")
  readonly property string pluginDir: String(Qt.resolvedUrl(".")).replace(/^file:\/\//, "").replace(/\/$/, "")
  readonly property string helperPath: pluginDir + "/bin/gato-prompter-fix"
  readonly property string importHelperPath: pluginDir + "/bin/gato-prompter-import"
  readonly property string scriptsDir: home + "/.local/share/omarchy-gato/scripts"
  readonly property string oldScriptsDir: home + "/.local/share/omarchy-prompter/scripts"
  readonly property string oldStatePath: home + "/.local/state/omarchy-prompter/state.json"
  // Flag file of a pre-Gato screen-off script ("prompter-screen/off"); read only by the one-time import.
  readonly property string legacyFlagPath: (String(Quickshell.env("XDG_STATE_HOME") || "") || (home + "/.local/state"))
    + "/prompter-screen/off"

  // ---- config: ~/.config/omarchy/gato/prompter.json (profiles per monitor set, global settings, migrated)
  GatoStore {
    id: store
    path: root.home + "/.config/omarchy/gato/prompter.json"
    defaults: ({ profiles: ({}), global: ({}), migrated: false })
  }

  // ---- hardware state, from `hyprctl -j monitors all` (a disabled output is still listed: Screen off)
  property var monitors: []
  property bool monitorsKnown: false
  property bool monitorsQueued: false
  property var clients: []
  property real lastSeenMs: 0
  property bool lastConnected: false
  property bool disconnectedWhileRunning: false
  property string activeFingerprint: ""
  property bool reconcileRequested: false

  readonly property var prompter: Model.findPrompter(monitors)
  readonly property bool connected: prompter !== null
  readonly property string prompterName: prompter ? String(prompter.name) : ""
  readonly property bool screenOff: Model.isScreenOff(monitors)
  readonly property var sources: Model.sourceCandidates(monitors)
  readonly property string fingerprint: Model.setupFingerprint(monitors)
  readonly property var globals: Model.sanitizeGlobal(store.data.global)
  readonly property var profile: Model.profileFor(store.data.profiles, activeFingerprint)
  readonly property int scrollSpeed: globals.scrollSpeed
  readonly property real fontScale: globals.fontScale
  readonly property real eyelinePosition: globals.eyelinePosition
  readonly property bool teleprompterFlip: globals.teleprompterFlip

  // ---- engine state
  property string mode: "idle"            // idle | mirror | window | region | teleprompter
  property string mirrorSource: ""
  property string windowAddress: ""
  property string windowLabel: ""
  property string regionValue: ""
  property bool stopRequested: false
  property string lastError: ""
  property string autopilotAddress: ""
  property string meetingScanAction: ""
  property bool meetingFollow: false
  property bool callWasActive: false
  property string pendingRefocus: ""
  property var cameraHolders: []
  property bool teleprompterPlaying: false
  property int teleprompterChapter: 0
  property string currentScriptName: ""
  property string currentScriptText: ""
  property var scriptFiles: []
  property var pendingAction: null
  property int pendingTries: 0
  property bool legacyFlagSeen: false

  // ---- setup doctor
  property var doctorResults: []
  property bool doctorRan: false
  property int doctorIndex: -1
  property string pendingFix: ""

  readonly property bool engineRunning: mirrorProcess.running || root.mode === "teleprompter"
  readonly property bool cameraActive: cameraHolders.length > 0

  // A capture stream is a call (infrastructure such as noise filters holds one all the time; skipped).
  readonly property bool micActive: {
    var nodes = Pipewire.nodes ? Pipewire.nodes.values : []
    var infra = /^capture\.|noise|rnnoise|echo[-_ ]?cancel|filter[-_ ]?chain|^ns[-_ ]|_ns_/i
    for (var i = 0; i < nodes.length; i++) {
      var n = nodes[i]
      if (!n || !n.isStream || !n.audio || n.isSink === true) continue
      if (infra.test(String(n.name || ""))) continue
      return true
    }
    return false
  }
  readonly property bool callActive: cameraActive || micActive
  readonly property bool triggerActive: cameraActive || (profile.micTrigger === true && micActive)

  readonly property var doctorFailures: doctorResults.filter(function (r) { return !r.ok })
  readonly property var scriptModel: Model.parseScript(currentScriptText)
  readonly property string currentScriptPath: currentScriptName !== "" ? scriptsDir + "/" + currentScriptName : ""

  readonly property var status: Model.prompterStatus({
    connected: root.connected,
    screenOff: root.screenOff,
    mode: root.mode,
    playing: root.teleprompterPlaying,
    doctorFailures: root.doctorFailures,
    disconnectedWhileRunning: root.disconnectedWhileRunning,
    lastSeen: root.lastSeenMs
  })

  function snapshot() {
    return {
      status: root.status,
      connected: root.connected,
      screenOff: root.screenOff,
      mode: root.mode,
      playing: root.teleprompterPlaying,
      autopilot: root.profile.autopilot
    }
  }

  // ------------------------------------------------------------------ config and session

  // Session memory: the Screen-off flag. Written before the monitor changes, so the reload that follows
  // (configreloaded) already sees it.
  function wantScreenOff() {
    return !!root.session && root.session.loaded === true && root.session.get("prompter.screenOff", false) === true
  }

  function saveScreenFlag(off) {
    if (!root.session) return
    root.session.set("prompter.screenOff", off === true)
    root.session.save()
  }

  function persistProfile(patch) {
    if (!store.loaded || root.activeFingerprint === "") return
    var all = {}
    var prev = store.get("profiles", {})
    for (var f in prev) all[f] = prev[f]
    var cur = Model.profileFor(prev, root.activeFingerprint)
    for (var k in patch) cur[k] = patch[k]
    all[root.activeFingerprint] = Model.sanitizeProfile(cur)
    store.set("profiles", all)
  }

  function persistGlobal(patch) {
    if (!store.loaded) return
    var next = Model.sanitizeGlobal(Object.assign({}, store.get("global", {}), patch))
    store.set("global", next)
  }

  // One-time import from the Prompter plugin (read-only on the old files). Scripts are copied, the old
  // state is mapped (mode reset to idle, so an imported profile never restarts a mirror), and a legacy
  // Screen-off flag seeds the session. Guarded by `migrated`.
  function maybeImport() {
    if (!store.loaded) return
    if (store.get("migrated", false) === true) { root.listScripts(); return }
    if (importScriptsProcess.running) return
    importScriptsProcess.command = ["sh", root.importHelperPath, root.oldScriptsDir, root.scriptsDir,
      root.legacyFlagPath]
    importScriptsProcess.running = true
  }

  function finishImport(oldState) {
    var old = oldState && typeof oldState === "object" && !Array.isArray(oldState) ? oldState : {}
    var merged = {}
    var prev = store.get("profiles", {})
    for (var f in prev) merged[f] = prev[f]
    var imported = Model.importLegacyProfiles(old.profiles)
    for (var g in imported) if (!(g in merged)) merged[g] = imported[g]
    store.set("profiles", merged)
    store.set("global", Model.importLegacyGlobal(old.global))
    if (root.legacyFlagSeen && root.session) root.saveScreenFlag(true)
    store.set("migrated", true)
    store.save()
    root.listScripts()
  }

  // ------------------------------------------------------------------ monitors and clients

  function refreshMonitors() {
    if (monitorsProcess.running) { root.monitorsQueued = true; return }
    monitorsProcess.running = true
  }

  function refreshClients() {
    if (clientsProcess.running) return
    clientsProcess.running = true
  }

  // Monitor state changes: hotplug, Screen off/on, a reload. Deferred one tick: the handler can run before the
  // bindings that derive `prompter`/`connected` from `monitors` have updated (it did at shell start).
  onMonitorsChanged: Qt.callLater(root.handleMonitors)

  function handleMonitors() {
    if (!root.monitorsKnown) return
    if (!root.connected) {
      if (root.engineRunning) {
        root.disconnectedWhileRunning = true
        root.stopEngine()
        root.lastError = "The Prompter was unplugged."
      }
      root.pendingAction = null
      screenWait.stop()
      root.lastConnected = false
      return
    }
    root.disconnectedWhileRunning = false
    root.lastSeenMs = Date.now()
    if (root.activeFingerprint !== root.fingerprint) root.activeFingerprint = root.fingerprint

    // Hyprland 0.56 sends no configreloaded event; a reload shows up as monitorremoved/monitoradded, so every
    // monitor change re-checks the remembered Screen off (reconcileScreen is a no-op when nothing is wanted).
    root.reconcileRequested = false
    root.reconcileScreen()
    root.flushPending()

    // The Prompter just appeared (or the shell just started): restore a mirror the profile had running.
    // Never while Screen off is wanted, or the restore would switch the output back on.
    if (!root.lastConnected) {
      root.lastConnected = true
      // Screen off is the remembered intent: a shell start or replug must not leave the output on.
      root.reconcileScreen()
      if (root.mode === "idle" && root.profile.mode === "mirror" && !root.screenOff && !root.wantScreenOff())
        root.startDisplay("")
    }

    // The mirrored source went away: fall back to auto.
    if (root.mode === "mirror" && root.mirrorSource !== ""
        && !Model.monitorByName(root.sources, root.mirrorSource))
      root.startDisplay("")
  }

  Connections {
    target: Hyprland
    function onRawEvent(event) { root.handleRawEvent(event) }
  }

  // The session may finish loading after the first monitor list; apply a remembered Screen off then.
  Connections {
    target: root.session
    function onLoadedChanged() { if (root.session.loaded) root.reconcileScreen() }
  }
  onSessionChanged: root.reconcileScreen()

  function handleRawEvent(event) {
    var name = String(event && event.name ? event.name : "")
    var data = String(event && event.data !== undefined ? event.data : "")
    switch (name) {
    case "monitoraddedv2":
    case "monitoradded":
    case "monitorremovedv2":
    case "monitorremoved":
      root.refreshMonitors()
      break
    case "configreloaded":
      // A reload re-enables every output; put Screen off back if it is wanted.
      root.reconcileRequested = true
      root.refreshMonitors()
      break
    case "openwindow": {
      var parts = data.split(",")
      if (String(parts[2] || "") === Model.MIRROR_CLASS) {
        // The mirror window steals focus when it goes fullscreen; hand focus back once that has settled.
        if (root.pendingRefocus !== "") refocusTimer.restart()
        break
      }
      if (root.profile.autopilot === "off" || !root.connected || root.mode === "teleprompter") break
      var address = "0x" + parts[0]
      var cls = String(parts[2] || "")
      var title = parts.slice(3).join(",")
      if (Model.matchMeetingWindow({ "class": cls, title: title }, null, null)) {
        root.autopilotAddress = address
        if (root.profile.autopilot === "instant") root.startWindow(address, cls, true)
        else root.notify("Meeting window detected", "Mirror it from Gato's Prompter tab.")
      }
      break
    }
    case "closewindow":
      if (root.mode === "window" && "0x" + data === root.windowAddress) {
        root.stopEngine()
        root.lastError = "The mirrored window was closed."
      }
      break
    case "movewindowv2":
    case "movewindow":
    case "changefloatingmode":
    case "fullscreen":
    case "workspacev2":
    case "workspace":
      if (root.mode === "window") followDebounce.restart()
      break
    case "focusedmonv2":
    case "focusedmon":
      if (root.mode === "mirror" && root.profile.sourceStrategy === "auto") {
        var mon = data.split(",")[0]
        if (mon !== "" && mon !== root.prompterName && mon !== root.mirrorSource
            && Model.monitorByName(root.sources, mon)) {
          root.mirrorSource = mon
          var region = Model.regionForOutput(Model.monitorByName(root.monitors, mon))
          if (region !== "" && mirrorProcess.running)
            mirrorProcess.write(Model.streamRegionLine(region) + "\n")
        }
      }
      break
    }
  }

  // ------------------------------------------------------------------ Screen off / on

  // Runs one hyprctl command (5 s at most). Returns false when another is still running.
  function runHypr(argv) {
    if (screenProcess.running) return false
    screenProcess.command = Model.deadlineArgv(argv, 5)
    screenProcess.running = true
    return true
  }

  // `hyprctl reload` re-reads monitors.lua, which re-enables the output with its pinned rule.
  function setScreenOn() {
    if (!root.connected) return "unavailable"
    if (screenProcess.running) return "busy"
    root.saveScreenFlag(false)
    root.runHypr(Model.screenOnArgv())
    refreshSoon.restart()
    return "ok"
  }

  // Disables the output with `hl.monitor({ disabled = true })`. Stops the engine first.
  function setScreenOff() {
    if (!root.connected) return "unavailable"
    var argv = Model.screenOffArgv(root.prompterName)
    if (!argv) return "failed"
    if (screenProcess.running) return "busy"
    root.stopEngine()
    root.saveScreenFlag(true)
    root.runHypr(argv)
    refreshSoon.restart()
    return "ok"
  }

  // Re-apply Screen off after a reload or a hotplug (the session flag is the intent, the monitors show the state).
  function reconcileScreen() {
    if (!root.connected || root.screenOff || !root.wantScreenOff()) return
    var argv = Model.screenOffArgv(root.prompterName)
    if (argv && root.runHypr(argv)) refreshSoon.restart()
  }

  // Runs action once the output is on. A mirror or the teleprompter cannot start on a disabled output, so
  // the action waits (bounded) for the monitor list to show it enabled.
  function runWhenScreenOn(action) {
    if (!root.connected) return "unavailable"
    if (!root.screenOff) { action(); return "ok" }
    var r = root.setScreenOn()
    if (r !== "ok") return r
    root.pendingAction = action
    root.pendingTries = 0
    screenWait.restart()
    return "ok"
  }

  function flushPending() {
    if (!root.pendingAction || !root.connected || root.screenOff) return
    var action = root.pendingAction
    root.pendingAction = null
    screenWait.stop()
    action()
  }

  function screenWaitTick() {
    if (!root.pendingAction) { screenWait.stop(); return }
    root.pendingTries += 1
    if (root.pendingTries > 12) {
      root.pendingAction = null
      screenWait.stop()
      root.lastError = "The Prompter output did not come back on."
      return
    }
    root.refreshMonitors()
  }

  // ------------------------------------------------------------------ engine: mirror

  function resolveAutoSource() {
    var focused = Hyprland.focusedMonitor ? String(Hyprland.focusedMonitor.name) : ""
    if (focused !== "" && focused !== root.prompterName && Model.monitorByName(root.sources, focused))
      return focused
    if (root.mirrorSource !== "" && root.mirrorSource !== root.prompterName
        && Model.monitorByName(root.sources, root.mirrorSource)) return root.mirrorSource
    return root.sources.length ? String(root.sources[0].name) : ""
  }

  // Mirror a whole display. source "" follows the profile (auto or pinned).
  function startDisplay(source) {
    if (!root.connected) return "unavailable"
    if (root.screenOff) return root.runWhenScreenOn(function () { root.startDisplay(source) })
    root.stopTeleprompter()
    var name = String(source || "")
    if (name === "") {
      if (root.profile.sourceStrategy === "pinned" && root.profile.pinnedSource !== "") {
        var pinned = root.monitors.filter(function (m) {
          return Model.monitorKey(m) === root.profile.pinnedSource && m.disabled !== true
        })
        if (pinned.length) name = String(pinned[0].name)
      }
      if (name === "") name = root.resolveAutoSource()
    }
    if (name === "" || name === root.prompterName) {
      root.lastError = "No source display available to mirror."
      return "failed"
    }
    var region = Model.regionForOutput(Model.monitorByName(root.monitors, name))
    if (region === "") return "failed"
    root.mirrorSource = name
    root.windowAddress = ""
    root.mode = "mirror"
    root.lastError = ""
    root.launchMirror(region)
    root.persistProfile({ mode: "mirror" })
    return "ok"
  }

  // Mirror one window's region; the region follows the window while the mode lasts.
  function startWindow(address, label, isMeeting) {
    if (!root.connected) return "unavailable"
    if (root.screenOff) return root.runWhenScreenOn(function () { root.startWindow(address, label, isMeeting) })
    root.stopTeleprompter()
    root.windowAddress = String(address)
    root.windowLabel = String(label || "")
    root.mode = "window"
    root.lastError = ""
    root.meetingFollow = isMeeting === true
    root.callWasActive = root.meetingFollow && root.callActive
    meetingEndTimer.stop()
    root.refreshClients()
    root.persistProfile({ mode: "window" })
    return "ok"
  }

  function mirrorActiveWindow() {
    if (activeWindowProcess.running) return "busy"
    activeWindowProcess.running = true
    return "ok"
  }

  // A meeting window usually exists long before the call (PWAs live all day): look through the open clients.
  // action "start" mirrors what it finds, "offer" notifies.
  function scanForMeeting(action) {
    root.meetingScanAction = action === "offer" ? "offer" : "start"
    root.refreshClients()
  }

  function startRegion() {
    if (!root.connected) return "unavailable"
    if (root.screenOff) return root.runWhenScreenOn(function () { root.startRegion() })
    if (slurpProcess.running) return "busy"
    root.stopTeleprompter()
    slurpProcess.running = true
    return "ok"
  }

  function launchMirror(region) {
    root.regionValue = region
    if (mirrorProcess.running) {
      mirrorProcess.write(Model.streamRegionLine(region) + "\n")
      return
    }
    root.stopRequested = false
    var focused = Hyprland.focusedMonitor ? String(Hyprland.focusedMonitor.name) : ""
    root.pendingRefocus = focused !== "" && focused !== root.prompterName ? focused : ""
    mirrorProcess.command = Model.wlMirrorCommand({
      prompterName: root.prompterName,
      source: "",
      region: region,
      flip: root.profile.flip,
      scaling: root.profile.scaling,
      showCursor: root.profile.showCursor
    })
    mirrorProcess.running = true
  }

  // Options go to a running wl-mirror over its stdin.
  function applyMirrorOptions() {
    if (!mirrorProcess.running) return
    mirrorProcess.write(Model.streamTransformLine(root.profile.flip) + "\n")
    mirrorProcess.write(Model.streamScalingLine(root.profile.scaling) + "\n")
    mirrorProcess.write(Model.streamCursorLine(root.profile.showCursor) + "\n")
  }

  function updateWindowRegion() {
    if (root.mode !== "window" || root.windowAddress === "") return
    var client = null
    for (var i = 0; i < root.clients.length; i++) {
      if (String(root.clients[i].address) === root.windowAddress) { client = root.clients[i]; break }
    }
    if (!client) {
      root.stopEngine()
      root.lastError = "The mirrored window was closed."
      return
    }
    var monitor = Model.monitorForClient(client, root.monitors)
    if (!monitor || Model.isPrompterMonitor(monitor)) return
    var region = Model.regionForClient(client, monitor)
    if (region !== "") root.launchMirror(region)
  }

  function stopEngine() {
    if (mirrorProcess.running) {
      root.stopRequested = true
      mirrorProcess.signal(15)
    }
    root.mode = "idle"
    root.mirrorSource = ""
    root.windowAddress = ""
    root.windowLabel = ""
    root.autopilotAddress = ""
    root.meetingFollow = false
    root.callWasActive = false
    meetingEndTimer.stop()
    root.teleprompterPlaying = false
    root.persistProfile({ mode: "idle" })
  }

  // ------------------------------------------------------------------ engine: teleprompter

  function startTeleprompter() {
    if (!root.connected) return "unavailable"
    if (root.screenOff) return root.runWhenScreenOn(function () { root.startTeleprompter() })
    if (mirrorProcess.running) {
      root.stopRequested = true
      mirrorProcess.signal(15)
    }
    root.mirrorSource = ""
    root.windowAddress = ""
    root.meetingFollow = false
    meetingEndTimer.stop()
    root.mode = "teleprompter"
    root.teleprompterChapter = 0
    root.teleprompterPlaying = false
    root.lastError = ""
    root.readCurrentScript()
    root.persistProfile({ mode: "teleprompter" })
    return "ok"
  }

  function stopTeleprompter() {
    root.teleprompterPlaying = false
    if (root.mode === "teleprompter") root.mode = "idle"
  }

  // The overlay calls this when the script reaches its end.
  function teleprompterEnded() {
    root.teleprompterPlaying = false
  }

  function jumpChapter(delta) {
    var idx = Model.chapterAfter(root.scriptModel.chapters.length, root.teleprompterChapter, delta)
    if (idx >= 0) root.teleprompterChapter = idx
    return idx >= 0 ? "ok" : "failed"
  }

  function adjustSpeed(delta) {
    root.persistGlobal({ scrollSpeed: Model.stepSpeed(root.globals.scrollSpeed, delta) })
    return "ok"
  }

  function adjustFont(delta) {
    var next = Model.clampFontScale(root.globals.fontScale + Number(delta || 0))
    root.persistGlobal({ fontScale: next })
    return "ok"
  }

  function setTeleprompterFlip(value) {
    root.persistGlobal({ teleprompterFlip: value === true })
  }

  // ------------------------------------------------------------------ meeting autopilot

  onTriggerActiveChanged: {
    if (!root.triggerActive) return
    var d = Model.autopilotOnTrigger({ autopilot: root.profile.autopilot, connected: root.connected, mode: root.mode })
    if (d === "start") root.scanForMeeting("start")
    else if (d === "offer") root.scanForMeeting("offer")
  }

  onCallActiveChanged: {
    if (root.callActive) {
      if (root.meetingFollow && root.mode === "window") {
        root.callWasActive = true
        meetingEndTimer.stop()
      }
    } else {
      if (root.meetingFollow && root.mode === "window" && root.callWasActive) meetingEndTimer.restart()
      if (root.mode !== "window") root.autopilotAddress = ""
    }
  }

  // A call that was already running when the shell started: nothing rose, so offer once things settled.
  Timer {
    id: lateOfferTimer
    interval: 3000
    onTriggered: {
      if (!root.triggerActive) return
      var d = Model.autopilotOnTrigger({ autopilot: root.profile.autopilot, connected: root.connected, mode: root.mode })
      if (d === "start") root.scanForMeeting("start")
      else if (d === "offer") root.scanForMeeting("offer")
    }
  }

  // Ends 8 s after the call (camera and microphone released): remind (ask) or stop (instant).
  Timer {
    id: meetingEndTimer
    interval: 8000
    onTriggered: {
      if (root.callActive) return
      var d = Model.autopilotOnCallEnd({ meetingFollow: root.meetingFollow, mode: root.mode, autopilot: root.profile.autopilot })
      if (d === "remind") {
        root.callWasActive = false
        root.notify("Meeting ended", "The prompter is still mirroring. Stop it from the Prompter tab.")
      } else if (d === "stop") {
        root.stopEngine()
        root.notify("Meeting ended", "The prompter is back to idle.")
      }
    }
  }

  // Polls only while connected and autopilot is on (SPEC).
  Timer {
    id: cameraPoll
    interval: 3000
    repeat: true
    running: root.connected && root.profile.autopilot !== "off"
    triggeredOnStart: true
    onTriggered: { if (!cameraPollProcess.running) cameraPollProcess.running = true }
    onRunningChanged: { if (!running) root.cameraHolders = [] }
  }

  // Window follow: polls only in window mode (SPEC).
  Timer {
    id: followPoll
    interval: 1000
    repeat: true
    running: root.mode === "window"
    onTriggered: root.refreshClients()
  }

  Timer { id: followDebounce; interval: 120; onTriggered: root.refreshClients() }
  Timer { id: refocusTimer; interval: 250; onTriggered: root.refocusNow() }
  Timer { id: refreshSoon; interval: 300; onTriggered: root.refreshMonitors() }
  Timer { id: screenWait; interval: 400; repeat: true; onTriggered: root.screenWaitTick() }

  function refocusNow() {
    var name = Model.safeConnectorName(root.pendingRefocus)
    root.pendingRefocus = ""
    if (name !== "") Hyprland.dispatch('hl.dsp.focus({ monitor = "' + name + '" })')
  }

  function notify(title, body) {
    if (notifyProcess.running) return
    notifyProcess.command = Model.deadlineArgv(["notify-send", "-a", "Prompter", title, body], 5)
    notifyProcess.running = true
  }

  function handleMeetingScan(action, clientsList) {
    var meeting = root.cameraActive
      ? Model.windowForCameraHolders(clientsList, root.cameraHolders, root.monitors)
      : null
    if (!meeting) meeting = Model.findMeetingClient(clientsList, root.monitors)
    var addr = meeting ? String(meeting.address) : ""
    var d = Model.autopilotOnScan(action, meeting)
    if (d === "start") {
      root.startWindow(addr, String(meeting["class"] || meeting.title || ""), true)
    } else if (d === "offer") {
      if (root.autopilotAddress !== addr) {
        root.autopilotAddress = addr
        root.notify("Meeting call detected", "Mirror it from Gato's Prompter tab.")
      }
    } else if (action === "start") {
      root.lastError = "No meeting window found (Teams, Zoom, Meet)."
    }
  }

  // ------------------------------------------------------------------ scripts

  function listScripts() {
    if (scriptsProcess.running) return
    scriptsProcess.running = true
  }

  function selectScript(name) {
    var safe = Model.safeScriptName(name)
    if (safe === "") return "unknown"
    root.currentScriptName = safe
    root.persistGlobal({ lastScript: safe })
    root.readCurrentScript()
    return "ok"
  }

  function readCurrentScript() {
    if (root.currentScriptPath === "" || scriptReadProcess.running) return
    scriptReadProcess.command = Model.guardedReadCommand(root.currentScriptPath, 1048576)
    scriptReadProcess.running = true
  }

  // Cycles to the next script in the scripts directory.
  function nextScript() {
    var names = root.scriptFiles
    if (!names.length) return "failed"
    var i = names.indexOf(root.currentScriptName)
    return root.selectScript(names[(i + 1) % names.length])
  }

  // ------------------------------------------------------------------ setup doctor

  function runDoctor() {
    if (root.doctorIndex >= 0) return
    root.doctorResults = []
    root.doctorIndex = 0
    root.runNextCheck()
  }

  function runNextCheck() {
    var checks = Model.doctorChecks()
    if (root.doctorIndex >= checks.length) {
      root.doctorIndex = -1
      root.doctorRan = true
      return
    }
    doctorProcess.command = checks[root.doctorIndex].command
    doctorProcess.running = true
  }

  // Opens the fix in a floating terminal. The helper reports through marker files; Recheck reads them.
  function runFix(fixId) {
    var argv = Model.fixArgv(fixId, root.helperPath)
    if (!argv) return "unknown"
    root.pendingFix = String(fixId)
    fixLaunchProcess.command = argv
    fixLaunchProcess.startDetached()
    return "ok"
  }

  function recheck() {
    if (root.doctorIndex >= 0) return "busy"
    if (fixStatusProcess.running) return "busy"
    fixStatusProcess.running = true
    return "ok"
  }

  // ------------------------------------------------------------------ IPC functions (INTERFACES.md)

  function prompterStop(): string {
    root.stopEngine()
    return "ok"
  }

  function prompterMirror(): string {
    if (!root.connected) return "unavailable"
    return root.startDisplay("")
  }

  function prompterMirrorWindow(): string {
    if (!root.connected) return "unavailable"
    return root.mirrorActiveWindow()
  }

  function prompterMirrorMeeting(): string {
    if (!root.connected) return "unavailable"
    if (root.autopilotAddress !== "") return root.startWindow(root.autopilotAddress, "meeting", true)
    root.scanForMeeting("start")
    return "ok"
  }

  function prompterRegion(): string {
    return root.startRegion()
  }

  function prompterTeleprompter(): string {
    return root.startTeleprompter()
  }

  function prompterPlay(): string {
    if (root.mode !== "teleprompter") return "failed"
    root.teleprompterPlaying = true
    return "ok"
  }

  function prompterPause(): string {
    if (root.mode !== "teleprompter") return "failed"
    root.teleprompterPlaying = false
    return "ok"
  }

  function prompterPlayPause(): string {
    if (root.mode !== "teleprompter") return "failed"
    root.teleprompterPlaying = !root.teleprompterPlaying
    return "ok"
  }

  function prompterFaster(): string {
    return root.adjustSpeed(Model.SPEED_STEP)
  }

  function prompterSlower(): string {
    return root.adjustSpeed(-Model.SPEED_STEP)
  }

  function prompterNextChapter(): string {
    return root.jumpChapter(1)
  }

  function prompterPrevChapter(): string {
    return root.jumpChapter(-1)
  }

  function prompterFlip(): string {
    if (root.mode === "teleprompter") {
      root.setTeleprompterFlip(!root.teleprompterFlip)
      return "ok"
    }
    var next = !root.profile.flip
    root.persistProfile({ flip: next })
    if (mirrorProcess.running) mirrorProcess.write(Model.streamTransformLine(next) + "\n")
    return "ok"
  }

  function prompterAutopilot(mode: string): string {
    var m = Model.normalizeAutopilot(mode)
    if (m === "") return "unknown"
    root.persistProfile({ autopilot: m })
    if (m === "off") root.autopilotAddress = ""
    return "ok"
  }

  function prompterScreenOn(): string {
    return root.setScreenOn()
  }

  function prompterScreenOff(): string {
    return root.setScreenOff()
  }

  function prompterScreenToggle(): string {
    return root.screenOff ? root.setScreenOn() : root.setScreenOff()
  }

  // Changes made from the tab (the same functions the IPC uses, plus the options the tab shows).
  function toggleOption(key) {
    if (key === "flip") return root.prompterFlip()
    if (key === "scaling") {
      var next = root.profile.scaling === "cover" ? "fit" : "cover"
      root.persistProfile({ scaling: next })
      if (mirrorProcess.running) mirrorProcess.write(Model.streamScalingLine(next) + "\n")
      return "ok"
    }
    if (key === "cursor") {
      var show = !root.profile.showCursor
      root.persistProfile({ showCursor: show })
      if (mirrorProcess.running) mirrorProcess.write(Model.streamCursorLine(show) + "\n")
      return "ok"
    }
    if (key === "micTrigger") {
      root.persistProfile({ micTrigger: !root.profile.micTrigger })
      return "ok"
    }
    if (key === "pin") {
      if (root.profile.sourceStrategy === "pinned") {
        root.persistProfile({ sourceStrategy: "auto", pinnedSource: "" })
        return "ok"
      }
      var src = root.mirrorSource !== "" ? root.mirrorSource : root.resolveAutoSource()
      var mon = Model.monitorByName(root.monitors, src)
      if (!mon) return "failed"
      root.persistProfile({ sourceStrategy: "pinned", pinnedSource: Model.monitorKey(mon) })
      return "ok"
    }
    return "unknown"
  }

  // ------------------------------------------------------------------ lifecycle

  Component.onCompleted: {
    root.refreshMonitors()
    root.runDoctor()
    lateOfferTimer.start()
    root.maybeImport()
  }

  Connections {
    target: store
    function onLoadedChanged() { root.maybeImport() }
  }

  // Opening the tab refreshes what it shows (no polling).
  onAppTabChanged: {
    if (root.appTab === "prompter") {
      root.refreshMonitors()
      root.recheckDoctorQuiet()
      root.listScripts()
    }
  }

  function recheckDoctorQuiet() {
    if (root.doctorIndex < 0) root.runDoctor()
  }

  // ------------------------------------------------------------------ processes

  // Monitors: all outputs, disabled ones too (a disabled Prompter reads as Screen off, not disconnected).
  Process {
    id: monitorsProcess
    command: ["sh", "-c", "timeout 5 hyprctl -j monitors all | head -c 1048576"]
    stdout: StdioCollector { id: monitorsOutput; waitForEnd: true }
    onExited: function (exitCode) {
      if (exitCode === 0) {
        var list = Model.parseMonitors(monitorsOutput.text)
        if (list.length || monitorsOutput.text.trim() !== "") {
          root.monitorsKnown = true
          root.monitors = list
        }
      }
      if (root.monitorsQueued) {
        root.monitorsQueued = false
        root.refreshMonitors()
      }
    }
  }

  Process {
    id: clientsProcess
    command: ["sh", "-c", "timeout 5 hyprctl -j clients | head -c 4194304"]
    stdout: StdioCollector { id: clientsOutput; waitForEnd: true }
    onExited: function (exitCode) {
      if (exitCode !== 0) return
      try {
        var parsed = JSON.parse(clientsOutput.text)
        root.clients = parsed instanceof Array ? parsed : []
        root.updateWindowRegion()
        if (root.meetingScanAction !== "") {
          var action = root.meetingScanAction
          root.meetingScanAction = ""
          root.handleMeetingScan(action, root.clients)
        }
      } catch (e) { /* keep the previous list */ }
    }
  }

  Process {
    id: activeWindowProcess
    command: ["sh", "-c", "timeout 5 hyprctl -j activewindow | head -c 262144"]
    stdout: StdioCollector { id: activeWindowOutput; waitForEnd: true }
    onExited: function (exitCode) {
      if (exitCode !== 0) return
      try {
        var client = JSON.parse(activeWindowOutput.text)
        if (!client || !client.address) return
        var monitor = Model.monitorForClient(client, root.monitors)
        if (String(client["class"] || "") === Model.MIRROR_CLASS || (monitor && Model.isPrompterMonitor(monitor))) {
          root.lastError = "Focus a window on another display first."
          return
        }
        root.startWindow(String(client.address), String(client["class"] || client.title || ""), false)
      } catch (e) { /* no window */ }
    }
  }

  // wl-mirror needs a stdin pipe for live option changes, so it is a child of the shell (not uwsm-app).
  Process {
    id: mirrorProcess
    stdinEnabled: true
    property string lastStderrLine: ""
    stderr: SplitParser {
      splitMarker: "\n"
      onRead: function (line) { mirrorProcess.lastStderrLine = String(line).slice(0, 300) }
    }
    onStarted: lastStderrLine = ""
    onExited: function (exitCode) {
      if (root.stopRequested) { root.stopRequested = false; return }
      if (root.mode === "mirror" || root.mode === "window" || root.mode === "region") {
        var detail = mirrorProcess.lastStderrLine
        root.lastError = "wl-mirror exited unexpectedly (code " + exitCode + ")."
          + (detail !== "" ? " " + detail : "")
        root.mode = "idle"
      }
    }
  }

  Process {
    id: slurpProcess
    command: ["slurp", "-f", "%x,%y %wx%h"]
    stdout: StdioCollector { id: slurpOutput; waitForEnd: true }
    onExited: function (exitCode) {
      if (exitCode !== 0) return
      var region = String(slurpOutput.text || "").trim()
      if (region === "") return
      root.windowAddress = ""
      root.mode = "region"
      root.lastError = ""
      root.launchMirror(region)
      root.persistProfile({ mode: "region" })
    }
  }

  // Hyprland dispatch for Screen off/on and reload. One at a time.
  Process { id: screenProcess }

  // Which processes hold /dev/video* right now, with their ancestor chains (browsers open the device in a child).
  Process {
    id: cameraPollProcess
    command: ["sh", "-c", Model.CAMERA_POLL_SCRIPT]
    stdout: StdioCollector { id: cameraPollOutput; waitForEnd: true }
    onExited: {
      var holders = Model.parseCameraHolders(cameraPollOutput.text)
      if (JSON.stringify(holders) !== JSON.stringify(root.cameraHolders)) root.cameraHolders = holders
    }
  }

  Process {
    id: doctorProcess
    onExited: function (exitCode) {
      var checks = Model.doctorChecks()
      var check = checks[root.doctorIndex]
      if (check) {
        var results = root.doctorResults.slice()
        results.push({ id: check.id, title: check.title, ok: exitCode === 0, failure: check.failure, fix: check.fix })
        root.doctorResults = results
      }
      root.doctorIndex += 1
      root.runNextCheck()
    }
  }

  Process { id: fixLaunchProcess }

  // Reads the fix helper's marker files: 0 complete, 2 failed, 1 nothing reported.
  Process {
    id: fixStatusProcess
    command: ["sh", "-c",
      'if [ -f "${XDG_RUNTIME_DIR:-/tmp}/gato-prompter-fix.failed" ]; then exit 2; ' +
      'elif [ -f "${XDG_RUNTIME_DIR:-/tmp}/gato-prompter-fix.complete" ]; then exit 0; else exit 1; fi']
    onExited: function (exitCode) {
      if (exitCode === 2) root.lastError = "The fix did not finish. Check the terminal output."
      root.pendingFix = ""
      root.runDoctor()
    }
  }

  Process { id: notifyProcess }

  Process {
    id: importScriptsProcess
    stdout: StdioCollector { id: importOutput; waitForEnd: true }
    onExited: function (exitCode) {
      root.legacyFlagSeen = String(importOutput.text || "").indexOf("screen-off") !== -1
      importStateProcess.command = Model.guardedReadCommand(root.oldStatePath, 262144)
      importStateProcess.running = true
    }
  }

  Process {
    id: importStateProcess
    stdout: StdioCollector { id: importStateOutput; waitForEnd: true }
    onExited: function (exitCode) {
      var parsed = null
      if (exitCode === 0) {
        try { parsed = JSON.parse(importStateOutput.text || "{}") } catch (e) { parsed = null }
      }
      root.finishImport(parsed)
    }
  }

  Process {
    id: scriptsProcess
    command: ["sh", "-c",
      'dir="$1"; umask 077; mkdir -p -m 700 -- "$dir"; ' +
      'if [ -z "$(ls -A "$dir" 2>/dev/null)" ] && [ -f "$2" ]; then cp -- "$2" "$dir/welcome.md"; fi; ' +
      'timeout 5 ls -1 "$dir" | head -n 200 | head -c 16384',
      "list-scripts", root.scriptsDir, root.pluginDir + "/resources/prompter/example-script.md"]
    stdout: StdioCollector { id: scriptsOutput; waitForEnd: true }
    onExited: function (exitCode) {
      if (exitCode !== 0) return
      var names = String(scriptsOutput.text || "").split("\n")
        .map(function (n) { return Model.safeScriptName(n.trim()) })
        .filter(function (n) { return n !== "" })
      root.scriptFiles = names
      var pref = root.globals.lastScript
      var pick = names.indexOf(pref) >= 0 ? pref : (names.length ? names[0] : "")
      if (pick !== "" && root.currentScriptName !== pick) root.selectScript(pick)
    }
  }

  Process {
    id: scriptReadProcess
    stdout: StdioCollector { id: scriptReadOutput; waitForEnd: true }
    onExited: function (exitCode) {
      root.currentScriptText = exitCode === 0 ? scriptReadOutput.text : ""
    }
  }

  // The teleprompter overlay exists only while teleprompter mode runs and the output is on.
  Loader {
    id: overlayLoader
    active: root.mode === "teleprompter" && root.connected && !root.screenOff
    sourceComponent: TeleprompterOverlay {
      service: root
    }
  }

}
