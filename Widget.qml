import QtQuick
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "GatoModel.js" as Model

// Gato bar icon. The bar builds one per monitor, so this file stays thin: every value comes from the
// Service (bar.shell.serviceFor). Left click: quick drawer. Right click: toggle the full app.
// Middle click: lights on/off. Wheel: light brightness. Icon state: Model.iconState.
// A replacement bar (e.g. Station) never gets a service: serviceFor() stays null by design. Then left click
// opens the full app, middle click and wheel go through the service's IPC (bar.run), and the icon reads the
// state file the service already writes under $XDG_RUNTIME_DIR (lights, camera in use, problems).
BarWidget {
  id: root
  moduleName: "stewartjarod.gato"

  // Null until the Service exists (the widget must still load).
  readonly property var service: bar?.shell?.serviceFor("stewartjarod.gato") ?? null

  // Fallback icon state when there is no service: the menu state file (lights, camera in use, problems).
  FileView {
    id: stateFile
    path: root.service === null ? Model.runtimeFile(Quickshell.env("XDG_RUNTIME_DIR"), "stewartjarod.gato.state") : ""
    watchChanges: true
    printErrors: false
    onFileChanged: reload()
    onTextChanged: root.stateTick++
  }
  property int stateTick: 0

  function ipc(method) { if (root.bar) root.bar.run("omarchy-shell " + root.pluginId + " " + method) }
  readonly property string pluginId: "stewartjarod.gato"

  readonly property var fileState: service === null && stateTick >= 0 ? Model.parseMenuState(stateFile.text()) : null

  readonly property var icon: Model.iconState({
    anyOn: service !== null ? (service.lights ? service.lights.anyOn === true : false) : (fileState?.lights === "on"),
    cameraInUse: service !== null ? (service.camera ? service.camera.inUse === true : false) : (fileState?.inuse === "yes"),
    problemTexts: fileState ? fileState.problems : [],
    statuses: service !== null ? ({
      lights: service.statusOf("lights"),
      camera: service.statusOf("camera"),
      prompter: service.statusOf("prompter"),
      deck: service.statusOf("deck")
    }) : ({})
  })

  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight

  BarIconButton {
    id: button
    anchors.verticalCenter: root.vertical ? undefined : parent.verticalCenter
    anchors.horizontalCenter: root.vertical ? parent.horizontalCenter : undefined
    bar: root.bar
    active: root.icon.accent
    activeColor: Commons.Color.accent
    foreground: root.icon.warning ? Commons.Color.urgent : (root.bar ? root.bar.barForeground : Commons.Color.foreground)
    tooltipText: root.icon.tooltip

    iconComponent: Component {
      Item {
        Text {
          textFormat: Text.PlainText
          anchors.centerIn: parent
          text: "\uf1b0"  // a paw print (Nerd Font fa-paw): Gato
          color: button.active ? button.activeColor : button.foreground
          font.family: Style.font.family
          font.pixelSize: Style.bar.iconFont
          renderType: Text.NativeRendering
        }
        Rectangle {
          visible: root.icon.dot
          anchors.right: parent.right
          anchors.top: parent.top
          width: Style.space(5)
          height: width
          radius: width / 2
          color: Commons.Color.urgent
        }
      }
    }

    onPressed: function(buttonCode) {
      if (buttonCode === Qt.LeftButton) {
        if (root.service) drawer.toggle()
        else if (root.bar) root.bar.run("omarchy-shell shell toggle stewartjarod.gato")
      } else if (buttonCode === Qt.RightButton) {
        if (root.bar) root.bar.run("omarchy-shell shell toggle stewartjarod.gato")
      } else if (buttonCode === Qt.MiddleButton) {
        if (root.service) root.service.lights.lightsToggle()
        else root.ipc("lightsToggle")
      }
    }
    onWheelMoved: function(delta) {
      if (delta === 0) return
      if (!root.service) root.ipc(delta > 0 ? "lightsBrighter" : "lightsDimmer")
      else if (delta > 0) root.service.lights.lightsBrighter()
      else root.service.lights.lightsDimmer()
    }
  }

  QuickDrawer {
    id: drawer
    bar: root.bar
    anchorItem: button
    gato: root.service
  }
}
