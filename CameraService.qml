import QtQuick
import Quickshell
import Quickshell.Io
import "CameraModel.js" as Model
import "PrompterModel.js" as PrompterModel

// Facecam sub-service (any V4L2 camera). Owns the camera list, the controls, the remembered settings
// (camera.json, written only through GatoStore), the one restore path (plug-in and wake), the off switch
// and who has the camera. The helper is bin/gato-webcam. Ported from io.github.phil-bowens.camera-tuning
// 1.0.0 (MIT, Phil Bowens), with an earlier facecam script's retry rule. Contract: docs/INTERFACES.md.
Item {
  id: root

  // Injected by Service (docs/INTERFACES.md, "Injected by Service").
  property var session: null
  property bool uiOpen: false
  property string appTab: ""
  property var peers: ({})

  readonly property string toolPath: decodeURIComponent(String(Qt.resolvedUrl("bin/gato-webcam")).replace(/^file:\/\//, ""))

  // ---- remembered settings: ~/.config/omarchy/gato/camera.json, keyed by ID_SERIAL, changed controls only
  GatoStore {
    id: cameraStore
    path: Quickshell.env("HOME") + "/.config/omarchy/gato/camera.json"
    defaults: ({})
    onLoadedChanged: root.maybeImport()
  }

  // One-time import of ~/.config/omarchy/webcam.json, never written. A guarded read: at most 256 KiB of a regular
  // file you own, no symlink followed, 5 s. Any failure is "nothing to import".
  property string _legacyText: ""
  property bool _legacyRead: false
  property bool _legacyDone: false
  property int _legacyCode: -1
  Process {
    id: legacyRead
    command: PrompterModel.guardedReadCommand(Quickshell.env("HOME") + "/.config/omarchy/webcam.json", 262144)
    running: true
    stdout: StdioCollector { id: legacyOut; waitForEnd: true }
    onExited: function(code) { root._legacyCode = code; root._legacyText = code === 0 ? String(legacyOut.text) : ""; root._legacyRead = true; root.maybeImport() }
  }
  Connections {
    target: root.session
    function onLoadedChanged() { root.maybeImport() }
  }

  function maybeImport() {
    if (root._legacyDone || !root._legacyRead || !cameraStore.loaded || !root.session || !root.session.loaded) return
    root._legacyDone = true
    if (root.session.get("camera.migrated", false) === true) return
    var plan = PrompterModel.guardedImportPlan(root._legacyCode)
    if (plan.reason) console.warn("gato: webcam.json: " + plan.reason)
    // Not marked done after a refused or slow read (exit 4/124): it tries again next start.
    if (!plan.migrate) return
    var legacy = null
    try { legacy = JSON.parse(root._legacyText || "null") } catch (e) { console.warn("gato: webcam.json is not valid JSON, not imported") }
    var merged = Model.importLegacy(legacy, cameraStore.data)
    for (var id in merged)
      if (!Model.has(cameraStore.data, id)) cameraStore.set(id, merged[id])
    root.session.set("camera.migrated", true)
  }

  // ---- state from the helper
  property var _cameras: []
  property bool listed: false
  property bool toolFailed: false
  property bool usb2: false
  property double lastSeenMs: 0
  property string selectedId: ""
  property string lastError: ""

  property var _controlsRaw: []
  property bool controlsTruncated: false
  property string _controlsFor: ""
  property bool _controlsAgain: false
  // Values sent to the camera and not yet read back. The controls show these, so two quick nudges build on each
  // other rather than on the value the camera reported before either (camera-tuning's sentValues).
  property var _sent: ({})
  property var _pending: ({})
  property int unreadable: 0
  property var _setTarget: null
  property var _offTarget: null
  property var _onTarget: null
  property var _resetTarget: null
  property var _restoreQueue: []
  property bool _restoreAfterList: false

  readonly property var cameras: root._cameras
  readonly property var camera: Model.pickCamera(root._cameras, root.selectedId)
  readonly property bool present: camera !== null
  readonly property var offInfo: {
    var list = Model.offEntries(cameraStore.data)
    return list.length > 0 ? list[0] : null
  }
  readonly property bool off: !present && offInfo !== null
  readonly property string cameraName: camera ? camera.name : (offInfo ? offInfo.name : "")
  readonly property string cameraDevice: camera ? camera.device : ""
  readonly property var users: camera ? camera.users : []
  readonly property bool inUse: users.length > 0

  // Controls of the shown camera; a value being written shows at once.
  readonly property var controls: {
    var out = []
    for (var i = 0; i < root._controlsRaw.length; i++) {
      var c = root._controlsRaw[i]
      out.push(Model.has(root._sent, c.name) ? Object.assign({}, c, { value: root._sent[c.name] }) : c)
    }
    return out
  }
  readonly property string structureKey: root._controlsRaw.map(function(c) { return c.name }).join(",")

  readonly property var status: Model.deriveStatus({
    toolFailed: root.toolFailed,
    present: root.present,
    cameraName: root.cameraName,
    userName: root.users.length > 0 ? root.users[0].name : "",
    inUse: root.inUse,
    off: root.off,
    usb2: root.usb2 && !root.present,
    lastSeen: root.lastSeenMs
  })

  function snapshot() {
    return {
      status: root.status, present: root.present, inUse: root.inUse, off: root.off,
      cameraName: root.cameraName, users: root.users, controls: root.controls
    }
  }

  // A copy: GatoStore.set compares against what it holds, so an entry must never be edited in place.
  function entryOf(id) {
    var e = cameraStore.get(id, null)
    return e && typeof e === "object" ? JSON.parse(JSON.stringify(e)) : { name: "", usb: "", controls: {} }
  }

  function selectCamera(id) {
    if (id === root.selectedId) return
    root.selectedId = String(id || "")
    root._controlsRaw = []
    root.refreshControls()
  }

  // ---- list: every 3 s only while the Camera tab is open, and on every watch event
  function refresh() {
    if (!listProc.running) listProc.running = true
  }

  Process {
    id: listProc
    command: ["/bin/bash", root.toolPath, "list"]
    stdout: StdioCollector {
      id: listOut
      waitForEnd: true
      onStreamFinished: {
        if (listDeadline.expired) root.onListTimedOut()
        else root.onListed(text)
      }
    }
    stderr: SplitParser { onRead: function(line) { if (line) console.warn("camera: " + line) } }
  }
  ProcessDeadline { id: listDeadline; process: listProc; ms: 30000; label: "camera list" }


  Timer {
    id: pollTimer
    interval: 3000
    repeat: true
    running: root.appTab === "camera"
    onTriggered: root.refresh()
  }

  // A list that ran past its deadline: keep the last list, and let a waiting restore finish instead of
  // holding restoreBusy until the next list.
  function onListTimedOut() {
    if (!root._restoreAfterList) return
    root._restoreAfterList = false
    root.finishRestore()
  }

  function onListed(text) {
    var raw = String(text || "").trim()
    if (raw === "") {
      root.toolFailed = true
      root._cameras = []
      root.listed = true
      return
    }
    root.toolFailed = false
    var cams = Model.parseCameraList(raw)
    root._cameras = cams
    root.listed = true
    var ids = cams.map(function(c) { return c.id })
    if (cams.length > 0) {
      root.lastSeenMs = Date.now()
      root.usb2 = false
      // A camera marked off that is back anyway (the kernel authorizes everything at boot) is simply on.
      var stale = Model.offPresent(cameraStore.data, ids)
      for (var s = 0; s < stale.length; s++)
        cameraStore.set(stale[s], Model.withoutOff(cameraStore.get(stale[s], {})))
    } else if (!usb2Proc.running) {
      usb2Proc.running = true
    }
    var picked = Model.pickCamera(cams, root.selectedId)
    var pickedId = picked ? picked.id : ""
    if (pickedId !== root.selectedId) root.selectedId = pickedId
    if (root._restoreAfterList) {
      root._restoreAfterList = false
      root.startQueue(cams)
    }
    if (root.appTab === "camera" && root.cameraDevice !== root._controlsFor) root.refreshControls()
  }

  Process {
    id: usb2Proc
    command: ["/bin/bash", root.toolPath, "usb2"]
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: {
        if (usb2Deadline.expired) return
        root.usb2 = Model.usbRequired(text)
      }
    }
    stderr: SplitParser { onRead: function(line) { if (line) console.warn("camera: " + line) } }
  }
  ProcessDeadline { id: usb2Deadline; process: usb2Proc; ms: 15000; label: "camera usb2" }


  // ---- controls of the shown camera (read only while the tab is open)
  // Sent values are dropped once nothing is pending or in flight; the read that follows shows the truth.
  function settle() {
    if (Object.keys(root._pending).length === 0 && !setProc.running) root._sent = ({})
  }

  function refreshControls() {
    if (!root.present || root.appTab !== "camera") {
      root._controlsRaw = []
      root.controlsTruncated = false
      root.unreadable = 0
      root._controlsFor = ""
      root.settle()
      return
    }
    if (controlsProc.running) { root._controlsAgain = true; return }
    root._controlsFor = root.cameraDevice
    controlsProc.command = ["/bin/bash", root.toolPath, "controls", root.cameraDevice]
    controlsProc.running = true
  }

  Process {
    id: controlsProc
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: {
        if (controlsDeadline.expired) return
        var parsed = Model.parseControlsDetailed(text)
        root._controlsRaw = parsed.controls.filter(Model.isRenderable)
        root.controlsTruncated = parsed.truncated
        root.unreadable = parsed.unreadable
        root.settle()
      }
    }
    stderr: SplitParser { onRead: function(line) { if (line) console.warn("camera: " + line) } }
    onExited: function(code) {
      if (root._controlsAgain) { root._controlsAgain = false; root.refreshControls() }
    }
  }
  ProcessDeadline { id: controlsDeadline; process: controlsProc; ms: 15000; label: "camera controls" }


  // ---- watch: the producer; it writes no config and applies nothing itself
  Process {
    id: watchProc
    command: ["/bin/bash", root.toolPath, "watch"]
    property double startedAt: 0
    onStarted: startedAt = Date.now()
    stdout: SplitParser {
      onRead: function(line) { root.onWatchLine(String(line || "").trim()) }
    }
    stderr: SplitParser { onRead: function(line) { if (line) console.warn("camera: watch: " + line) } }
    onExited: function(code) {
      // A watcher that ran a while was healthy; only one that keeps dying backs off.
      if (Date.now() - startedAt > 60000) watchRestart.interval = 5000
      if (code !== 0) console.warn("camera: watch exited " + code)
      watchRestart.restart()
    }
  }

  // The watcher lives for the life of the shell: back after 5 s, then doubling up to 10 minutes.
  Timer {
    id: watchRestart
    interval: 5000
    repeat: false
    onTriggered: {
      if (!watchProc.running) watchProc.running = true
      interval = Math.min(interval * 2, 600000)
    }
  }

  function onWatchLine(ev) {
    if (ev.indexOf("added ") === 0 || ev === "resumed") {
      root.refresh()
      root.requestRestore(3000)
    } else if (ev.indexOf("removed ") === 0 || ev === "changed") {
      root.refresh()
    }
  }

  // ---- who has the camera, event-driven: inotifywait on the present video nodes (open and close), re-armed when
  // the set of nodes changes. Each event starts a 500 ms quiet window; when it has passed, one fuser holder
  // check (`gato-webcam users`) updates `users`. No polling: the bar dot, the Overview and the Stream Deck key
  // depend on `inUse` while the tab is closed. Our own processes are filtered in CameraModel.js.
  readonly property var openDevices: Model.openWatchDevices(root._cameras)
  readonly property string openKey: root.openDevices.join(" ")
  property bool _openStopping: false
  property double _holderLast: 0
  property bool _holderAgain: false
  property string _holderDevice: ""

  onOpenKeyChanged: openRearm.restart()

  // Coalesce node changes (a plug-in makes several) into one re-arm.
  Timer {
    id: openRearm
    interval: 300
    repeat: false
    onTriggered: {
      if (openWatchProc.running) { root._openStopping = true; openWatchProc.running = false }
      if (root.openDevices.length > 0) {
        openWatchProc.command = ["stdbuf", "-oL", "inotifywait", "-m", "-q", "-e", "open", "-e", "close",
          "--format", "%e"].concat(root.openDevices)
        openWatchProc.running = true
      }
    }
  }

  Process {
    id: openWatchProc
    stdout: SplitParser { onRead: function(line) { root.onOpenEvent() } }
    stderr: SplitParser { onRead: function(line) { if (line) console.warn("camera: open watch: " + line) } }
    onExited: function(code) {
      if (root._openStopping) { root._openStopping = false; return }
      // Died on its own (a node went away between arm and start, say): try again in a while, if still wanted.
      if (root.openDevices.length > 0) openBackoff.restart()
    }
  }

  Timer {
    id: openBackoff
    interval: 5000
    repeat: false
    onTriggered: openRearm.restart()
  }

  function onOpenEvent() {
    root._holderLast = Date.now()
    if (!holderTimer.running) { holderTimer.interval = 500; holderTimer.start() }
  }

  Timer {
    id: holderTimer
    interval: 500
    repeat: false
    onTriggered: {
      var wait = Model.waitMs(root._holderLast, Date.now(), 500)
      if (wait > 0) { holderTimer.interval = wait; holderTimer.restart(); return }
      root.checkHolders()
    }
  }

  function checkHolders() {
    if (!root.present) return
    if (holderProc.running) { root._holderAgain = true; return }
    root._holderDevice = root.cameraDevice
    holderProc.command = ["/bin/bash", root.toolPath, "users", root._holderDevice]
    holderProc.running = true
  }

  Process {
    id: holderProc
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: {
        if (holderDeadline.expired) return
        root.setHolders(root._holderDevice, text)
      }
    }
    stderr: SplitParser { onRead: function(line) { if (line) console.warn("camera: " + line) } }
    onExited: function(code) {
      if (root._holderAgain) { root._holderAgain = false; root.checkHolders() }
    }
  }
  ProcessDeadline { id: holderDeadline; process: holderProc; ms: 15000; label: "camera users" }


  function setHolders(device, text) {
    var users = Model.parseUsers(text)
    var next = []
    for (var i = 0; i < root._cameras.length; i++) {
      var c = root._cameras[i]
      next.push(c.device === device ? Object.assign({}, c, { users: users }) : c)
    }
    root._cameras = next
  }

  // ---- the one restore path: plug-in and wake (and start-up, and cameraApply). Wait 3 s after the event
  // (the Facecam needs it), restore every present camera that has remembered controls, then ignore further
  // events for 2 s (a plug-in or wake sends a burst of them).
  property bool restoreBusy: false

  function requestRestore(delayMs): string {
    if (root.restoreBusy) return "busy"
    root.restoreBusy = true
    restoreWait.interval = delayMs === undefined ? 3000 : delayMs
    restoreWait.restart()
    return "ok"
  }

  Timer {
    id: restoreWait
    interval: 3000
    repeat: false
    onTriggered: {
      if (!cameraStore.loaded) { restoreWait.interval = 500; restoreWait.restart(); return }
      root._restoreAfterList = true
      root.refresh()
    }
  }

  function startQueue(cams) {
    var queue = []
    for (var i = 0; i < cams.length; i++) {
      var saved = cameraStore.get(cams[i].id, null)
      var args = saved && saved.controls ? Model.argsFor(saved.controls) : []
      if (args.length > 0) queue.push({ device: cams[i].device, args: args })
    }
    root._restoreQueue = queue
    root.runNextRestore()
  }

  function runNextRestore() {
    if (restoreProc.running) return
    if (root._restoreQueue.length === 0) { root.finishRestore(); return }
    var job = root._restoreQueue[0]
    root._restoreQueue = root._restoreQueue.slice(1)
    restoreProc.command = ["/bin/bash", root.toolPath, "restore", job.device].concat(job.args)
    restoreProc.running = true
  }

  Process {
    id: restoreProc
    stderr: SplitParser { onRead: function(line) { if (line) { console.warn("camera: " + line); root.lastError = "Some remembered controls did not stick" } } }
    onExited: function(code) {
      if (code === 0) root.lastError = ""
      root.runNextRestore()
    }
  }
  ProcessDeadline { id: restoreDeadline; process: restoreProc; ms: 15000; label: "camera restore" }


  function finishRestore() {
    restoreCooldown.restart()
    root.refreshControls()
  }

  Timer {
    id: restoreCooldown
    interval: 2000
    repeat: false
    onTriggered: root.restoreBusy = false
  }

  // ---- setting controls: one at a time, the latest value per control wins
  function setControl(name, value): string {
    if (!root.present || !Model.isControlName(name) || !Model.isControlValue(value)) return "unknown"
    var next = Object.assign({}, root._pending)
    next[name] = value
    root._pending = next
    var sent = Object.assign({}, root._sent)
    sent[name] = value
    root._sent = sent
    root.pumpSets()
    return "ok"
  }

  function pumpSets() {
    if (setProc.running) return
    var names = Object.keys(root._pending)
    if (names.length === 0) { root.refreshControls(); return }   // refreshControls settles the sent values
    var name = names[0]
    var value = root._pending[name]
    var rest = Object.assign({}, root._pending)
    delete rest[name]
    root._pending = rest
    if (!root.present) return
    root._setTarget = { device: root.camera.device, id: root.camera.id, name: root.camera.name, usb: root.camera.usb, control: name, value: value }
    setProc.command = ["/bin/bash", root.toolPath, "set", root.camera.device, name + "=" + value]
    setProc.running = true
  }

  Process {
    id: setProc
    stderr: SplitParser { onRead: function(line) { if (line) console.warn("camera: " + line) } }
    onExited: function(code) {
      var t = root._setTarget
      if (t) {
        if (code === 0) {
          var def = null
          for (var i = 0; i < root._controlsRaw.length; i++)
            if (root._controlsRaw[i].name === t.control) def = root._controlsRaw[i].defaultValue
          var entry = Object.assign(root.entryOf(t.id), { name: t.name, usb: t.usb })
          cameraStore.set(t.id, Model.storeControl(entry, t.control, t.value, def))
          root.lastError = ""
        } else {
          root.lastError = "Could not set " + t.control
          var sent = Object.assign({}, root._sent)
          delete sent[t.control]
          root._sent = sent
        }
      }
      root.pumpSets()
    }
  }
  ProcessDeadline { id: setDeadline; process: setProc; ms: 15000; label: "camera set" }


  // Forget one control: back to its default and out of the memory.
  function resetControl(name): string {
    for (var i = 0; i < root._controlsRaw.length; i++) {
      var c = root._controlsRaw[i]
      if (c.name === name && Model.isEditable(c) && c.defaultValue !== null) return root.setControl(name, c.defaultValue)
    }
    return "unknown"
  }

  // ---- IPC functions (docs/INTERFACES.md)
  function cameraOff(): string {
    if (!root.present) return root.off ? "ok" : "unavailable"
    if (offProc.running) return "busy"
    if (!root.camera.usb) return "unavailable"
    root._offTarget = { id: root.camera.id, name: root.camera.name, usb: root.camera.usb, device: root.camera.device }
    offProc.command = ["/bin/bash", root.toolPath, "off", root.camera.device]
    offProc.running = true
    return "ok"
  }

  property string _switchErr: ""

  Process {
    id: offProc
    onRunningChanged: if (running) root._switchErr = ""
    stderr: SplitParser { onRead: function(line) { if (line) { console.warn("camera: " + line); root._switchErr = Model.appendTail(root._switchErr, line, 2048) } } }
    onExited: function(code) {
      var t = root._offTarget
      if (code === 0 && t) {
        cameraStore.set(t.id, Object.assign(root.entryOf(t.id), { name: t.name, usb: t.usb, off: true }))
        root.lastError = ""
      } else if (code !== 0) {
        root.lastError = Model.switchError(code, root._switchErr, "off")
      }
      root.refresh()
    }
  }
  // 120 s: `off` asks for the password through pkexec; a short deadline would end the dialog mid-typing.
  ProcessDeadline { id: offDeadline; process: offProc; ms: 120000; label: "camera off" }


  function cameraOn(): string {
    var o = root.offInfo
    if (!o) return root.present ? "ok" : "unavailable"
    if (onProc.running) return "busy"
    root._onTarget = o
    onProc.command = ["/bin/bash", root.toolPath, "on", o.usb]
    onProc.running = true
    return "ok"
  }

  Process {
    id: onProc
    onRunningChanged: if (running) root._switchErr = ""
    stderr: SplitParser { onRead: function(line) { if (line) { console.warn("camera: " + line); root._switchErr = Model.appendTail(root._switchErr, line, 2048) } } }
    onExited: function(code) {
      var t = root._onTarget
      if (code === 0 && t) {
        cameraStore.set(t.id, Model.withoutOff(root.entryOf(t.id)))
        root.lastError = ""
      } else if (code !== 0) {
        root.lastError = Model.switchError(code, root._switchErr, "on")
      }
      // The camera re-enumerates; the watcher then restores its controls.
      root.refresh()
    }
  }
  ProcessDeadline { id: onDeadline; process: onProc; ms: 120000; label: "camera on" }


  function cameraToggle(): string {
    return root.off ? root.cameraOn() : root.cameraOff()
  }

  function cameraApply(): string {
    if (!root.present) return "unavailable"
    return root.requestRestore(0)
  }

  function cameraReset(): string {
    if (!root.present) return "unavailable"
    if (resetProc.running) return "busy"
    root._resetTarget = root.camera.id
    root._pending = ({})
    resetProc.command = ["/bin/bash", root.toolPath, "reset", root.camera.device]
    resetProc.running = true
    return "ok"
  }

  Process {
    id: resetProc
    stderr: SplitParser { onRead: function(line) { if (line) console.warn("camera: " + line) } }
    onExited: function(code) {
      // The memory is forgotten even when a control refused its default: a control that cannot be
      // written must not be restored on the next plug-in.
      var id = root._resetTarget
      if (id) cameraStore.set(id, Object.assign(root.entryOf(id), { controls: {} }))
      root.lastError = code === 0 ? "" : "Some controls did not return to their defaults"
      root.refreshControls()
    }
  }
  ProcessDeadline { id: resetDeadline; process: resetProc; ms: 15000; label: "camera reset" }


  onAppTabChanged: {
    if (root.appTab === "camera") {
      root.refresh()
      root.refreshControls()
    } else {
      root._controlsRaw = []
      root._controlsFor = ""
      root.settle()
    }
  }

  Component.onCompleted: {
    refresh()
    watchProc.running = true
    requestRestore(3000)
  }
}
