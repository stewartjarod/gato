import QtQuick
import Quickshell
import Quickshell.Io
import "GatoModel.js" as Model

// stewartjarod.gato service: one instance per shell. It owns the single IpcHandler, the session memory
// (state.json) and the four device sub-services. Device logic lives in the sub-services, never here.
// The IPC table below is the SPEC list; every method delegates to a sub-service (or to the shell for
// open/close/toggle). Contract: docs/INTERFACES.md.
Item {
  id: root

  readonly property string pluginId: "stewartjarod.gato"

  // Injected by the shell (the plugin's own summon / hide / toggle).
  property var shell: null

  // ---- session memory: ~/.local/state/gato/state.json (dir 0700, file 0600, atomic, debounced)
  GatoStore {
    id: sessionStore
    path: Quickshell.env("HOME") + "/.local/state/gato/state.json"
    defaults: ({ lastTab: "overview" })
  }
  readonly property string lastTab: Model.tabKey(sessionStore.doc.lastTab) || "overview"

  // ---- state for the Omarchy menu's ✓ marks (menu-entry.sh rows grep this file; runtime dir, gone at logout)
  readonly property string menuState: Model.menuState({
    lightsOn: lightsService.anyOn,
    cameraPresent: cameraService.present,
    cameraOff: cameraService.off,
    prompterConnected: prompterService.connected,
    screenOff: prompterService.screenOff,
    mode: prompterService.mode,
    playing: prompterService.teleprompterPlaying,
    cameraInUse: cameraService.inUse === true,
    statuses: ({ lights: root.statusOf("lights"), camera: root.statusOf("camera"), prompter: root.statusOf("prompter"), deck: root.statusOf("deck") })
  })
  onMenuStateChanged: Qt.callLater(root.writeMenuState)
  Component.onCompleted: root.writeMenuState()
  function writeMenuState() { if (menuStateFile.path !== "") menuStateFile.setText(root.menuState) }
  FileView {
    id: menuStateFile
    path: Model.runtimeFile(Quickshell.env("XDG_RUNTIME_DIR"), "stewartjarod.gato.state")
    atomicWrites: true
    printErrors: false
  }

  // ---- app state, written by App.qml through setAppState()
  property bool uiOpen: false
  property string appTab: ""

  // ---- device sub-services (one file each, replaced wholesale by their milestone node)
  readonly property var lights: lightsService
  readonly property var camera: cameraService
  readonly property var prompter: prompterService
  readonly property var deck: deckService
  readonly property var peers: ({ lights: lightsService, camera: cameraService, prompter: prompterService, deck: deckService })

  LightsService {
    id: lightsService
    session: sessionStore
    uiOpen: root.uiOpen
    appTab: root.appTab
    peers: root.peers
  }
  CameraService {
    id: cameraService
    session: sessionStore
    uiOpen: root.uiOpen
    appTab: root.appTab
    peers: root.peers
  }
  PrompterService {
    id: prompterService
    session: sessionStore
    uiOpen: root.uiOpen
    appTab: root.appTab
    peers: root.peers
  }
  DeckService {
    id: deckService
    session: sessionStore
    uiOpen: root.uiOpen
    appTab: root.appTab
    peers: root.peers
  }

  // Normalised status of one device ("lights", "camera", "prompter", "deck").
  function statusOf(key) {
    var d = root.peers[key]
    return Model.normalizeStatus(d ? d.status : null)
  }

  // JSON for IPC `status`: overall state, problems with fixes, and each device's snapshot().
  function statusJson() {
    var snaps = {}
    for (var i = 0; i < Model.DEVICES.length; i++) {
      var key = Model.DEVICES[i]
      var d = root.peers[key]
      try {
        snaps[key] = d && typeof d.snapshot === "function" ? d.snapshot() : {}
      } catch (e) {
        snaps[key] = { status: { state: "degraded", problem: key + " status failed", fix: "See the shell log" } }
        console.warn("gato: " + key + ".snapshot() threw: " + e)
      }
    }
    return JSON.stringify(Model.statusReport(snaps))
  }

  // Called by App.qml when it opens or closes, so sub-services can poll less when nobody is looking.
  function setAppState(open, tab) {
    root.uiOpen = open === true
    root.appTab = open === true ? Model.tabKey(tab) : ""
    if (root.appTab) sessionStore.set("lastTab", root.appTab)
  }

  function openApp(tab) {
    if (!root.shell || typeof root.shell.summon !== "function") return "unavailable"
    return root.shell.summon(root.pluginId, Model.payloadFor(tab)) ? "ok" : "unavailable"
  }

  function closeApp() {
    if (!root.shell || typeof root.shell.hide !== "function") return "unavailable"
    return root.shell.hide(root.pluginId) ? "ok" : "unavailable"
  }

  function toggleApp() {
    if (!root.shell || typeof root.shell.toggle !== "function") return "unavailable"
    return root.shell.toggle(root.pluginId, "{}") ? "ok" : "unavailable"
  }

  IpcHandler {
    target: "stewartjarod.gato"

    function ping(): string { return "ok" }
    function status(): string { return root.statusJson() }

    // App
    function open(tab: string): string { return root.openApp(tab) }
    function close(): string { return root.closeApp() }
    function toggle(): string { return root.toggleApp() }

    // Key Lights
    function lightsOn(): string { return root.lights.lightsOn() }
    function lightsOff(): string { return root.lights.lightsOff() }
    function lightsToggle(): string { return root.lights.lightsToggle() }
    function lightsBrighter(): string { return root.lights.lightsBrighter() }
    function lightsDimmer(): string { return root.lights.lightsDimmer() }
    function lightsWarmer(): string { return root.lights.lightsWarmer() }
    function lightsCooler(): string { return root.lights.lightsCooler() }
    function lightsRefresh(): string { return root.lights.lightsRefresh() }
    function lightsSetup(): string { return root.lights.lightsSetup() }

    // Facecam
    function cameraOff(): string { return root.camera.cameraOff() }
    function cameraOn(): string { return root.camera.cameraOn() }
    function cameraToggle(): string { return root.camera.cameraToggle() }
    function cameraApply(): string { return root.camera.cameraApply() }
    function cameraReset(): string { return root.camera.cameraReset() }

    // Prompter
    function prompterStop(): string { return root.prompter.prompterStop() }
    function prompterMirror(): string { return root.prompter.prompterMirror() }
    function prompterMirrorWindow(): string { return root.prompter.prompterMirrorWindow() }
    function prompterMirrorMeeting(): string { return root.prompter.prompterMirrorMeeting() }
    function prompterRegion(): string { return root.prompter.prompterRegion() }
    function prompterTeleprompter(): string { return root.prompter.prompterTeleprompter() }
    function prompterPlay(): string { return root.prompter.prompterPlay() }
    function prompterPause(): string { return root.prompter.prompterPause() }
    function prompterPlayPause(): string { return root.prompter.prompterPlayPause() }
    function prompterFaster(): string { return root.prompter.prompterFaster() }
    function prompterSlower(): string { return root.prompter.prompterSlower() }
    function prompterNextChapter(): string { return root.prompter.prompterNextChapter() }
    function prompterPrevChapter(): string { return root.prompter.prompterPrevChapter() }
    function prompterFlip(): string { return root.prompter.prompterFlip() }
    function prompterAutopilot(mode: string): string { return root.prompter.prompterAutopilot(mode) }
    function prompterScreenOn(): string { return root.prompter.prompterScreenOn() }
    function prompterScreenOff(): string { return root.prompter.prompterScreenOff() }
    function prompterScreenToggle(): string { return root.prompter.prompterScreenToggle() }

    // Stream Deck
    function deckPage(serial: string, page: int): string { return root.deck.deckPage(serial, page) }
    function deckNextPage(): string { return root.deck.deckNextPage() }
    function deckPrevPage(): string { return root.deck.deckPrevPage() }
    function deckBrightness(pct: int): string { return root.deck.deckBrightness(pct) }
    function deckSleep(): string { return root.deck.deckSleep() }
    function deckWake(): string { return root.deck.deckWake() }
    function deckTakeOver(): string { return root.deck.deckTakeOver() }
    function deckHandBack(): string { return root.deck.deckHandBack() }
  }
}
