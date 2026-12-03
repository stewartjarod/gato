import QtQuick
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import "DeckModel.js" as Model

// Stream Deck sub-service: the client of the gato-deck daemon socket, the shell's writer of deck.json (the
// editor's file, see docs/SPEC.md; `gato` and hand edits write it too, see deckStore), and the take-over / hand-back steps. Contract: docs/INTERFACES.md ("Stream Deck").
// The daemon reads deck.json and never writes it. All pure logic is in DeckModel.js.
Item {
  id: root

  // Injected by Service (INTERFACES "Injected by Service").
  property var session: null
  property bool uiOpen: false
  property string appTab: ""
  property var peers: ({})

  // ---- config: ~/.config/omarchy/gato/deck.json (GatoStore keeps it atomic, 0600, debounced)
  // `gato` and hand edits write it too: the store reloads outside changes and writes only over the bytes it last
  // saw (under the lock `gato` takes). A write that finds the file changed is dropped; see onCasConflict.
  GatoStore {
    id: deckStore
    path: Quickshell.env("HOME") + "/.config/omarchy/gato/deck.json"
    defaults: ({ version: Model.SCHEMA_VERSION, decks: ({}) })
    watch: true
    casWrites: true
    maxBytes: 4194304  // deck.json may be up to 4 MiB (the daemon's cap too); other stores keep 1 MiB
    onCasStarted: {
      root._inFlightKind = root._strongerKind(root._inFlightKind, root._pendingKind)
      root._inFlightFix = root._inFlightFix || root._pendingFix
      root._pendingKind = "none"
      root._pendingFix = false
    }
    onCasWritten: {
      root._inFlightKind = "none"
      root._inFlightFix = false
    }
    onCasConflict: function (expectedHash, foundHash) {
      var lost = root._strongerKind(root._inFlightKind, root._pendingKind)
      root._lostWrite(Model.casOutcome(expectedHash, foundHash, lost), true)
    }
    // Over 4 MiB: dropped, named, and an auto-correct is not re-applied (it would only be refused again).
    onTooLarge: root._lostWrite(Model.casOutcome("", null, "none", true), false)
    onReloaded: {
      if (!root._reapplyKinds) return
      root._reapplyKinds = false
      if (root.linked) root.adoptKinds(root.live)
    }
  }
  // What the unsaved deck.json change carries: "none", "autocorrect" (adoptKinds) or "user" (the editor).
  property string _pendingKind: "none"
  property string _inFlightKind: "none"
  property bool _pendingFix: false   // an auto-correct is among the unsaved changes
  property bool _inFlightFix: false
  property bool _reapplyKinds: false
  // Set when an editor edit was dropped because deck.json changed outside the editor; the deck tab shows it.
  property string conflictNote: ""
  // A write that was dropped: clear what it carried, show its message, and re-apply a lost auto-correct when
  // `mayReapply` (even when a user edit, which decides the message, was lost with it).
  function _lostWrite(out, mayReapply) {
    var lostFix = root._inFlightFix || root._pendingFix
    root._inFlightKind = "none"
    root._pendingKind = "none"
    root._inFlightFix = false
    root._pendingFix = false
    if (out.message) root.conflictNote = out.message
    if (mayReapply && (out.action === "reload-reapply" || (out.action !== "write" && lostFix))) root._reapplyKinds = true
  }
  function _strongerKind(a, b) {
    var rank = { none: 0, autocorrect: 1, user: 2 }
    return (rank[b] || 0) > (rank[a] || 0) ? b : a
  }
  function _markPending(kind) {
    if (!deckStore.dirty) return
    root._pendingKind = root._strongerKind(root._pendingKind, kind)
    if (kind === "autocorrect") root._pendingFix = true
  }
  readonly property bool configLoaded: deckStore.loaded
  readonly property var savedDecks: deckStore.loaded ? deckStore.get("decks", ({})) : ({})
  readonly property string handBackText: deckStore.loaded ? String(deckStore.get("handBack", "")) : ""
  readonly property string handBackCommand: Model.handBackCommand({ handBack: root.handBackText })
  readonly property int savedVersion: deckStore.loaded ? Number(deckStore.get("version", 1)) : Model.SCHEMA_VERSION
  readonly property var savedDocument: ({ version: root.savedVersion, decks: root.savedDecks, handBack: root.handBackText })
  readonly property string savedError: root.configLoaded && root.savedDecks ? (Model.validateDocument(root.savedDocument)[0] || "") : ""

  // Write a whole decks map. Refused (returns false, editError set) when the result would not validate.
  // Always writes schema v2; a file that is still v1 has its inline `{` escaped as `{{` so nothing changes meaning.
  property string editError: ""
  function saveDecks(next): bool {
    return root._saveDecks(next, "user")
  }
  function _saveDecks(next, kind): bool {
    var out = Model.documentForSave(next, root.savedVersion, root.handBackText)
    var errs = Model.validateDocument(out)
    if (errs.length) {
      root.editError = errs[0]
      return false
    }
    root.editError = ""
    if (kind === "user") root.conflictNote = ""
    deckStore.set("decks", out.decks)
    deckStore.set("version", out.version)
    root._markPending(kind)
    return true
  }
  function setHandBack(text): bool {
    root.conflictNote = ""
    deckStore.set("handBack", String(text || "").trim())
    root._markPending("user")
    return true
  }

  // ---- installed blocks: ${XDG_CONFIG_HOME:-~/.config}/omarchy/gato/blocks/*/block.json (the daemon's folder), read by a
  // bounded command (5 s, 256 KiB per file like the daemon, 4 MiB in all, regular files or links to them, RS/US bytes in
  // a file turned into SOH so it cannot fake an entry). A bad block is a list entry with its error; the editor never breaks.
  property var blockList: []
  readonly property var blocks: Model.indexBlocks(root.blockList)
  function refreshBlocks() {
    if (!blocksCat.running) blocksCat.running = true
  }
  Process {
    id: blocksCat
    command: ["timeout", "5", "sh", "-c",
      "for f in \"${XDG_CONFIG_HOME:-$HOME/.config}\"/omarchy/gato/blocks/*/block.json; do " +
      "[ -f \"$f\" ] || continue; d=${f%/block.json}; " +
      "printf '\\036%s\\037' \"${d##*/}\"; head -c 262145 \"$f\" | tr '\\036\\037' '\\001\\001'; done | head -c 4194304"]
    stdout: StdioCollector {
      id: blocksOut
      waitForEnd: true
    }
    onExited: function (code) { root.blockList = code === 0 ? Model.parseBlockListing(blocksOut.text) : [] }
  }

  // ---- session memory: deck.enabled (take-over done). Starts false.
  property bool deckEnabled: false
  readonly property string socketPath: Quickshell.env("XDG_RUNTIME_DIR") ? Quickshell.env("XDG_RUNTIME_DIR") + "/gato/deck.sock" : ""

  function readSession() {
    if (root.session && root.session.loaded) root.deckEnabled = root.session.get("deck.enabled", false) === true
  }
  Connections {
    target: root.session
    function onLoadedChanged() { root.readSession() }
  }

  function setEnabled(on) {
    root.deckEnabled = on
    if (root.session) root.session.set("deck.enabled", on)
  }

  // ---- daemon state
  property bool linked: false          // the daemon answered hello
  property var installedFlag: null     // null = not probed yet, else true/false
  property var live: []                // normalised devices from the daemon's `devices` event
  property var deviceErrors: ({})      // serial -> { code, message }
  property string daemonConfigError: ""
  property double lastSeen: 0
  property string actionNote: ""       // last take-over / hand-back step, for the tab's status line
  property var brightnessOverride: null

  readonly property bool wantLink: root.deckEnabled || root.appTab === "deck"
  readonly property var firstDevice: Model.firstConnected(root.live)
  readonly property bool connected: root.linked
  readonly property var devices: root.live
  readonly property int page: root.firstDevice ? root.firstDevice.page : -1
  readonly property int brightness: root.brightnessOverride !== null ? root.brightnessOverride
    : (root.firstDevice ? root.firstDevice.brightness : -1)

  // Status for the overview. Devices carry the daemon's own status; a serial error event refines it.
  readonly property var statusDevices: root.live.map(function (d) {
    var e = root.deviceErrors[d.serial]
    var st = d.status !== "ok" ? d.status : (e && (e.code === "busy" || e.code === "permission" || e.code === "nohid" || e.code === "open") ? e.code : "ok")
    return Object.assign({}, d, { status: st })
  })
  readonly property var status: Model.deckStatus({
    enabled: root.deckEnabled,
    linked: root.linked,
    installed: root.installedFlag,
    devices: root.statusDevices,
    configError: root.daemonConfigError || root.savedError,
    lastSeen: root.lastSeen
  })

  // ---- socket client. A Socket never retries after a failed connect, so the link is a Loader that is
  // recreated from a timer. Each attempt must see `hello` within 3 s, or it is dropped and retried with a
  // backoff of 1 s doubling to 30 s.
  property bool linkOpen: false
  property int backoffMs: 1000

  Loader {
    id: linkLoader
    active: root.linkOpen && root.socketPath !== ""
    sourceComponent: Component {
      Socket {
        path: root.socketPath
        connected: true
        parser: SplitParser {
          splitMarker: "\n"
          onRead: function (line) {
            // Cut the link on an oversized line; later, outside this handler (it belongs to the Socket that goes).
            if (Model.lineTooLong(line)) { console.warn("gato: deck daemon sent a line over 1 MiB; reconnecting"); Qt.callLater(root.dropOversized); return }
            root.onLine(String(line))
          }
        }
        onConnectedChanged: root.onSocketState(connected)
      }
    }
  }

  function openLink() {
    if (root.linkOpen) return
    root.linkOpen = true
    helloTimer.restart()
  }

  function dropLink() {
    root.linkOpen = false
    root.linked = false
    helloTimer.stop()
    stateTimer.stop()
    retryTimer.interval = root.backoffMs
    retryTimer.restart()
    root.backoffMs = Math.min(root.backoffMs * 2, 30000)
  }

  function dropOversized() {
    if (root.linkOpen) root.dropLink()
  }

  function closeLink() {
    retryTimer.stop()
    helloTimer.stop()
    stateTimer.stop()
    root.linked = false
    root.linkOpen = false
    root.live = []
    root.pushed = ({})
  }

  // Start again now (after the daemon was started), without waiting out the backoff.
  function reconnectNow() {
    root.backoffMs = 1000
    retryTimer.stop()
    root.linkOpen = false
    root.openLink()
  }

  function onSocketState(up) {
    if (up) {
      sendRaw(Model.msgHello())
      return
    }
    if (root.linkOpen) root.dropLink()
  }

  function sendRaw(obj) {
    var sock = linkLoader.item
    if (!sock) return false
    sock.write(JSON.stringify(obj) + "\n")
    sock.flush()
    return true
  }

  function send(obj) {
    if (!root.linked) return false
    return sendRaw(obj)
  }

  function onLine(line) {
    var ev = Model.parseEvent(line)
    if (!ev) return
    if (ev.ev === "hello") {
      root.linked = true
      root.backoffMs = 1000
      helloTimer.stop()
      root.lastSeen = Date.now()
      root.pushed = ({})
      sendRaw(Model.msgDevices())
      root.pushTheme()
      stateTimer.restart()
      pushState()
    } else if (ev.ev === "devices") {
      applyDevices(ev.devices || [])
    } else if (ev.ev === "page") {
      root.live = root.live.map(function (d) {
        return d.serial === ev.serial ? Object.assign({}, d, { page: ev.page }) : d
      })
    } else if (ev.ev === "error") {
      root.recordError(ev)
    }
  }

  // A config error is shown in the status; a device error is kept per serial until the device is fine again.
  function recordError(ev) {
    if (ev.code === "config") {
      root.daemonConfigError = String(ev.message || "")
      return
    }
    if (!ev.serial) {
      console.warn("gato: deck daemon: " + ev.code + ": " + ev.message)
      return
    }
    var next = Object.assign({}, root.deviceErrors)
    next[ev.serial] = { code: ev.code, message: ev.message || "" }
    root.deviceErrors = next
  }

  function applyDevices(list) {
    var next = list.map(Model.normalizeDevice)
    var before = root.firstDevice ? root.firstDevice.brightness : -1
    root.live = next
    var after = Model.firstConnected(next)
    // The daemon reports the configured brightness, not the live one. A change in it means the config changed.
    if (after && after.brightness !== before) root.brightnessOverride = null
    root.lastSeen = Date.now()
    // A device that is fine again drops its serial error.
    var errs = Object.assign({}, root.deviceErrors)
    var dirty = false
    next.forEach(function (d) {
      if (d.status === "ok" && errs[d.serial]) { delete errs[d.serial]; dirty = true }
    })
    if (dirty) root.deviceErrors = errs
    if (root.linked) adoptKinds(next)
  }

  // Remember a deck's model in its config entry the first time it is seen, so an unplugged deck keeps its layout.
  function adoptKinds(devs) {
    var decks = Object.assign({}, root.savedDecks)
    var changed = false
    devs.forEach(function (d) {
      var saved = decks[d.serial]
      if (saved && d.kind && Model.LAYOUTS.hasOwnProperty(d.kind) && saved.model !== d.kind) {
        decks[d.serial] = Object.assign({}, saved, { model: d.kind })
        changed = true
      }
    })
    if (changed) root._saveDecks(decks, "autocorrect")
  }

  Timer {
    id: helloTimer
    interval: 3000
    repeat: false
    onTriggered: if (!root.linked && root.linkOpen) root.dropLink()
  }
  Timer {
    id: retryTimer
    repeat: false
    onTriggered: if (root.wantLink) root.openLink()
  }

  // Open or close the link as the user needs it (take-over done, or the Stream Deck tab is open).
  onWantLinkChanged: {
    if (root.wantLink) {
      root.openLink()
    } else {
      root.closeLink()
    }
  }

  // ---- native state and theme pushed to the daemon
  property var pushed: ({})
  function pushState() {
    if (!root.linked) return
    var next = Model.nativeStateFrom(root.peers)
    var changes = Model.changedStates(root.pushed, next)
    changes.forEach(function (c) { send(Model.msgState(c.key, c.value)) })
    root.pushed = next
  }

  Timer {
    id: stateTimer
    interval: 1000
    repeat: true
    running: false
    onTriggered: root.pushState()
  }

  // Shell colour tokens, reduced to the daemon's palette. A theme change re-pushes it (onPaletteChanged).
  readonly property var themePalette: Model.paletteFrom({
    background: Commons.Color.background,
    foreground: Commons.Color.foreground,
    accent: Commons.Color.accent,
    muted: Commons.Color.muted,
    urgent: Commons.Color.urgent
  })

  function pushTheme() {
    if (root.linked) send(Model.msgTheme(root.themePalette))
  }

  onThemePaletteChanged: root.pushTheme()

  // ---- take over and hand back (streamdeck-ui and gato-deck never hold the deck together)
  Process {
    id: stopUi
    command: ["timeout", "15", "sh", "-c", Model.STREAMDECK_UI_STOP + "; true"]
    onExited: function () {
      root.actionNote = "streamdeck-ui stopped; starting the daemon"
      waitTimer.restart()
    }
  }
  Timer {
    id: waitTimer
    interval: 1500
    repeat: false
    onTriggered: startUnit.running = true
  }
  Process {
    id: startUnit
    command: ["timeout", "10", "systemctl", "--user", "start", Model.DAEMON_UNIT]
    onExited: function (code) {
      root.actionNote = code === 0 ? "Stream Deck taken over" : "The daemon did not start (systemctl exit " + code + ")"
      root.reconnectNow()
      probe.running = true
    }
  }
  Process {
    id: stopUnit
    command: ["timeout", "10", "systemctl", "--user", "stop", Model.DAEMON_UNIT]
    onExited: function () {
      handBackStart.running = true
    }
  }
  Process {
    id: handBackStart
    command: ["setsid", "-f", "uwsm-app", "--", "sh", "-c", Model.DEFAULT_HAND_BACK]
    onExited: function (code) {
      root.actionNote = code === 0 ? "Handed back: streamdeck-ui is starting" : "Could not start streamdeck-ui (exit " + code + ")"
    }
  }

  // Is the gato-deck unit installed? (`systemctl --user cat` exits 0 only when it exists.)
  Process {
    id: probe
    command: ["timeout", "5", "systemctl", "--user", "cat", Model.DAEMON_UNIT]
    onExited: function (code) { root.installedFlag = code === 0 }
  }

  // Take over: stop streamdeck-ui, then start gato-deck. Refused before anything is stopped when the unit is
  // missing, so a missing daemon never leaves the deck dark. Returns "unavailable" for that case.
  function deckTakeOver(): string {
    if (root.installedFlag === false) {
      root.actionNote = "Not installed: run setup.sh first"
      return "unavailable"
    }
    root.actionNote = "Stopping streamdeck-ui"
    root.setEnabled(true)
    stopUi.running = true
    return "ok"
  }

  // Hand back: stop gato-deck, start streamdeck-ui again with the configured command.
  function deckHandBack(): string {
    root.actionNote = "Handing back to streamdeck-ui"
    handBackStart.command = ["setsid", "-f", "uwsm-app", "--", "sh", "-c", root.handBackCommand]
    root.setEnabled(false)
    root.closeLink()
    stopUnit.running = true
    return "ok"
  }

  // ---- functions behind IPC and the tab
  function targetSerial(serial) {
    if (serial) return serial
    return root.firstDevice ? root.firstDevice.serial : ""
  }

  function deckPage(serial: string, page: int): string {
    if (!root.linked) return "unavailable"
    if (page < 0) return "unknown"
    var s = root.targetSerial(serial)
    if (!s) return "unavailable"
    return root.send(Model.msgPage(s, page)) ? "ok" : "unavailable"
  }

  function deckNextPage(): string {
    var s = root.targetSerial("")
    if (!root.linked || !s) return "unavailable"
    return root.send(Model.msgPage(s, "next")) ? "ok" : "unavailable"
  }

  function deckPrevPage(): string {
    var s = root.targetSerial("")
    if (!root.linked || !s) return "unavailable"
    return root.send(Model.msgPage(s, "prev")) ? "ok" : "unavailable"
  }

  function deckBrightness(pct: int): string {
    if (!root.linked) return "unavailable"
    var v = Model.msgBrightness(null, pct)
    root.brightnessOverride = v.pct
    return root.send(v) ? "ok" : "unavailable"
  }

  function deckSleep(): string {
    return root.send(Model.msgSleep()) ? "ok" : "unavailable"
  }

  function deckWake(): string {
    return root.send(Model.msgWake()) ? "ok" : "unavailable"
  }

  function identify(serial): string {
    var s = root.targetSerial(serial)
    if (!s) return "unavailable"
    return root.send(Model.msgIdentify(s)) ? "ok" : "unavailable"
  }

  function snapshot() {
    return { status: root.status, deckEnabled: root.deckEnabled, connected: root.connected, devices: root.devices, page: root.page, brightness: root.brightness }
  }

  Component.onCompleted: {
    root.readSession()
    root.refreshBlocks()
    probe.running = true
    if (root.wantLink) root.openLink()
  }
}
