import QtQuick
import Quickshell
import Quickshell.Io
import "LightsModel.js" as Model
import "PrompterModel.js" as PrompterModel

// Ported from io.github.milofax.keylights 1.4.4 (MIT, Milofax)

// Key Lights sub-service. Discovery (avahi-browse -rtp _elg._tcp, plus a direct probe of each known light's last address), per-light state through bin/gato-keylight,
// names and order in ~/.config/omarchy/gato/lights.json. The pure logic is in LightsModel.js.
// Contract: docs/INTERFACES.md ("Lights"). Polling lives here only: 5 s while the app or drawer is open,
// 15 s otherwise, and only while lights are known.
Item {
  id: root

  // Injected by Service (docs/INTERFACES.md, "Injected by Service").
  property var session: null
  property bool uiOpen: false
  property string appTab: ""
  property var peers: ({})

  readonly property string tool: decodeURIComponent(String(Qt.resolvedUrl("bin/gato-keylight")).replace(/^file:\/\//, ""))

  // ---- persisted: names, order, the known lights, and the migrated marker
  GatoStore {
    id: store
    path: Quickshell.env("HOME") + "/.config/omarchy/gato/lights.json"
    defaults: ({ names: ({}), order: [], known: [], migrated: false })
    onLoadedChanged: root._tryReady()
  }

  // ---- one-time import of the keylights preferences (read only; the file is never written). A guarded read:
  // at most 256 KiB of a regular file you own, no symlink followed, 5 s. Any failure is "nothing to import".
  Process {
    id: prefsRead
    command: PrompterModel.guardedReadCommand(Quickshell.env("HOME") + "/.config/omarchy/keylights/preferences.json", 262144)
    running: true
    stdout: StdioCollector { id: prefsOut; waitForEnd: true }
    onExited: function(code) {
      root._prefsCode = code
      root._prefsText = code === 0 ? String(prefsOut.text) : ""
      root._prefsRead = true
      root._tryReady()
    }
  }

  property bool _ready: false
  property bool _prefsRead: false
  property string _prefsText: ""
  property int _prefsCode: -1

  // ---- runtime state (not persisted)
  property var _known: []
  property var _rows: []
  property var _addressIds: []
  property var _backoff: ({})
  property bool discovered: false
  property string lookupError: ""
  property bool setupSupported: false
  property bool setupAvailable: false
  property real lastSeen: 0

  property bool _polling: false
  property bool _pollAfterControl: false
  property bool _controlling: false
  property var _queue: []

  // ---- public, read by the tabs, the drawer and the Overview
  readonly property var lights: Model.lightsView(root._known, root._names, root._order)
  readonly property var _sum: Model.summary(root._known)
  readonly property bool anyOn: root._sum.anyOn === true
  readonly property int brightness: root._sum.brightness
  readonly property int temperature: root._sum.temperature
  readonly property var status: Model.status({
    known: root._known,
    discovered: root.discovered,
    lookupError: root.lookupError,
    setupAvailable: root.setupAvailable,
    lastSeen: root.lastSeen
  })

  readonly property var _names: store.loaded ? store.get("names", ({})) : ({})
  readonly property var _order: store.loaded ? store.get("order", []) : []

  function snapshot() {
    return {
      status: root.status,
      anyOn: root.anyOn,
      brightness: root.brightness,
      temperature: root.temperature,
      lights: root.lights
    }
  }

  // ---------------------------------------------------------------- startup

  function _tryReady() {
    if (root._ready || !store.loaded || !root._prefsRead) return
    var imported = null
    var merged = null
    var plan = null
    if (store.get("migrated", false) !== true) {
      plan = PrompterModel.guardedImportPlan(root._prefsCode)
      if (plan.reason) console.warn("gato: keylights preferences.json: " + plan.reason)
      imported = plan.read ? Model.parsePreferences(root._prefsText) : null
      if (imported) {
        merged = Model.mergeImport({ names: store.get("names", ({})), order: store.get("order", []), known: store.get("known", []) }, imported)
        store.set("names", merged.names)
        store.set("order", merged.order)
        store.set("known", merged.known)
      }
      // Not marked done after a refused or slow read (exit 4/124): it tries again next start.
      if (plan.migrate) {
        store.set("migrated", true)
        store.save()
      }
    }
    root._ready = true
    root._setKnown(Model.hydrate(store.get("known", [])))
    root.poll()
  }

  // Keep the known list and persist its identities (id, discovery id, label, last address); a no-op write is skipped.
  function _setKnown(list) {
    root._known = list
    if (store.loaded) store.set("known", Model.persistKnown(list))
  }

  // ---------------------------------------------------------------- polling

  Timer {
    id: pollTimer
    interval: root.uiOpen ? 5000 : 15000
    repeat: true
    running: root._ready && root._known.length > 0
    onTriggered: root.poll()
  }

  onUiOpenChanged: if (uiOpen && root._ready) root.poll()

  // One poll: discovery, then one probe of every discovered light. Returns "ok", "busy" or "unavailable".
  function poll(): string {
    if (!root._ready) return "unavailable"
    if (avahi.busy || probe.busy) return "busy"
    if (root._controlling) {
      root._pollAfterControl = true
      return "ok"
    }
    avahi.launch(["timeout", "8", "avahi-browse", "-rtp", "_elg._tcp"])
    return "ok"
  }

  function _endPoll() {
    if (root._pollAfterControl && !root._controlling) {
      root._pollAfterControl = false
      root.poll()
    }
  }

  // mDNS: an active query (-t ends it after "all for now"). `timeout` ends avahi-browse if it never finishes.
  LightsRun {
    id: avahi
    maxBytes: 262144
    timeoutMs: 12000
    onFinished: function(code, output, errors) {
      if (code !== 0 && output.trim() === "") {
        root.lookupError = "Key Light lookup failed"
        root._endPoll()
        return
      }
      // A cut dump (over 256 KiB: a flooding responder) is parsed up to its last whole line.
      if (avahi.truncated) console.warn("gato: avahi-browse output over 256 KiB; the rest is ignored")
      root._rows = Model.parseAvahi(avahi.truncated ? Model.completeLines(output) : output)
      // Known lights discovery missed are probed at their last address (checked by serial in reconcile).
      // A light whose address failed is skipped for a growing number of polls (Model.updateBackoff).
      root._addressIds = Model.addressOnlyIds(root._rows, root._known, root._backoff)
      probe.launch([root.tool, "probe", JSON.stringify(Model.probeTargets(root._rows, root._known, root._backoff))])
    }
  }

  // Read-only GET of every discovered light, in parallel inside the helper (at most 8 at once).
  LightsRun {
    id: probe
    maxBytes: 1048576
    timeoutMs: 45000
    onFinished: function(code, output, errors) {
      var parsed = probe.truncated ? null : Model.parseProbe(output)
      if (!parsed) {
        root.lookupError = probe.truncated ? "Key Light lookup failed: helper output over 1 MiB" : "Key Light lookup failed"
        root._endPoll()
        return
      }
      var now = Date.now()
      var next = Model.reconcile(root._known, root._rows, parsed.devices, now, root._addressIds)
      root._backoff = Model.updateBackoff(root._backoff, next, root._addressIds)
      root._setKnown(next)
      root.setupSupported = parsed.setupSupported
      root.setupAvailable = parsed.setupAvailable
      root.discovered = true
      root.lookupError = ""
      if (root._sum.reachable > 0) root.lastSeen = now
      root._endPoll()
    }
  }

  // ---------------------------------------------------------------- control

  // Queue one control command for the given light ids (null = every reachable light). The shown state
  // changes at once; the helper confirms or corrects it. Returns false when no light is reachable.
  function _enqueue(action, value, ids): bool {
    var targets = Model.targetsFor(root._known, ids)
    if (targets.length === 0) return false
    var targetIds = targets.map(function(t) { return t.id })
    root._setKnown(Model.applyOptimistic(root._known, targetIds, action, value))
    root._queue = root._queue.concat([{ action: action, value: value, targets: targets }])
    root._runNext()
    return true
  }

  function _runNext() {
    if (root._controlling || root._queue.length === 0) return
    var next = root._queue[0]
    root._queue = root._queue.slice(1)
    root._controlling = true
    var value = next.value === undefined || next.value === null ? "-" : String(Math.round(next.value))
    control.launch([root.tool, "control", next.action, value, JSON.stringify(next.targets)])
  }

  LightsRun {
    id: control
    maxBytes: 1048576
    timeoutMs: 25000
    onFinished: function(code, output, errors) {
      var parsed = Model.parseControl(output)
      if (parsed) root._setKnown(Model.applyResults(root._known, parsed.results, Date.now()))
      root._controlling = false
      // A failed command drops the rest of the queue; the poll below resynchronises the shown state.
      if (!parsed || code !== 0) root._queue = []
      if (root._queue.length > 0) {
        root._runNext()
        return
      }
      root._pollAfterControl = false
      root.poll()
    }
  }

  // Step every reachable light together. kind: "brightness" (percent) or "temperature" (kelvin).
  function _stepAll(kind, dir): string {
    if (!root._ready) return "unavailable"
    var base = Model.baseOf(root._known, kind)
    if (base < 0) return "unavailable"
    var value = kind === "brightness" ? Model.stepBrightness(base, dir) : Model.stepKelvin(base, dir)
    return root._enqueue(kind, value, null) ? "ok" : "unavailable"
  }

  // ---------------------------------------------------------------- setup (factory-reset lights)

  LightsRun {
    id: setup
    maxBytes: 1048576
    timeoutMs: 900000
    onFinished: function(code, output, errors) { root.poll() }
  }

  // ---------------------------------------------------------------- IPC functions (docs/INTERFACES.md)

  function lightsOn(): string { return root._ready && root._enqueue("on", null, null) ? "ok" : "unavailable" }
  function lightsOff(): string { return root._ready && root._enqueue("off", null, null) ? "ok" : "unavailable" }
  function lightsToggle(): string { return root.anyOn ? root.lightsOff() : root.lightsOn() }
  function lightsBrighter(): string { return root._stepAll("brightness", 1) }
  function lightsDimmer(): string { return root._stepAll("brightness", -1) }
  function lightsWarmer(): string { return root._stepAll("temperature", -1) }
  function lightsCooler(): string { return root._stepAll("temperature", 1) }
  function lightsRefresh(): string { return root.poll() }

  function lightsSetup(): string {
    if (!root._ready) return "unavailable"
    if (setup.busy) return "busy"
    if (!root.setupSupported) return "unavailable"
    return setup.launch([root.tool, "setup"]) ? "ok" : "busy"
  }

  // ---------------------------------------------------------------- tab actions (not IPC)

  function setAll(kind: string, value: int): string {
    if (!root._ready) return "unavailable"
    if (kind === "brightness") return root._enqueue("brightness", Model.clampBrightness(value), null) ? "ok" : "unavailable"
    if (kind === "temperature") return root._enqueue("temperature", Model.clampKelvin(value), null) ? "ok" : "unavailable"
    return "unknown"
  }

  function toggleAll(): string { return root.lightsToggle() }

  function stepAll(kind: string, dir: int): string {
    if (kind !== "brightness" && kind !== "temperature") return "unknown"
    return root._stepAll(kind, dir > 0 ? 1 : -1)
  }

  function toggleLight(id: string): string {
    var entry = root.lights.find(function(l) { return l.id === id })
    if (!entry) return "unknown"
    return root._enqueue(entry.on ? "off" : "on", null, [id]) ? "ok" : "unavailable"
  }

  function stepLight(id: string, dir: int): string {
    var entry = root.lights.find(function(l) { return l.id === id })
    if (!entry || entry.brightness < 0) return "unknown"
    var value = Model.stepBrightness(entry.brightness, dir > 0 ? 1 : -1)
    return root._enqueue("brightness", value, [id]) ? "ok" : "unavailable"
  }

  // Rename a light. An empty name goes back to the discovered label.
  function renameLight(id: string, name: string): string {
    if (!root._ready || !root.lights.some(function(l) { return l.id === id })) return "unknown"
    store.set("names", Model.renamed(store.get("names", ({})), id, name))
    return "ok"
  }

  // Move the light at `from` to position `to` in the visible order.
  function moveLight(from: int, to: int): string {
    var ids = root.lights.map(function(l) { return l.id })
    if (from < 0 || from >= ids.length || to < 0 || to >= ids.length) return "unknown"
    store.set("order", Model.moveItem(ids, from, to))
    return "ok"
  }
}
