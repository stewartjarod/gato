import QtQuick
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "LightsModel.js" as Model

// Ported from io.github.milofax.keylights 1.4.4 (MIT, Milofax)

// One Key Light in the Lights tab: drag handle (mouse reorder), name and state, rename, and a switch.
// The name editor is a TextField that exists only while `editing` (a Loader active only then).
// The tab owns the selection, the rename state and every action; this row only reports them.
Item {
  id: root

  property var light: ({})
  property int rowIndex: 0
  property int count: 1
  property bool selected: false
  property bool editing: false

  signal activated()
  signal toggleRequested()
  signal moveRequested(int to)
  signal renameRequested()
  signal renameAccepted(string name)
  signal renameCancelled()

  implicitHeight: Style.space(52)
  height: implicitHeight

  readonly property bool reachable: root.light.reachable === true
  readonly property string statusLine: {
    if (!root.reachable) return "Not reachable"
    var parts = [root.light.on === true ? "On" : "Off"]
    parts.push(root.light.brightness >= 0 ? root.light.brightness + "%" : "brightness unknown")
    if (root.light.temperature > 0) parts.push(Model.miredToKelvin(root.light.temperature) + " K")
    return parts.join(" · ")
  }

  // Row background: the tab's selection.
  Rectangle {
    anchors.fill: parent
    radius: Style.cornerRadius
    color: root.selected ? Commons.Color.menu.selectedBackground : "transparent"
  }

  // Clicking the row selects it. Declared first so the controls on top take their own clicks.
  MouseArea {
    anchors.fill: parent
    onClicked: root.activated()
  }

  // Drag handle: drag up or down to move the light. Keyboard reorder is J/K in the tab.
  Item {
    id: handle
    width: Style.space(24)
    height: parent.height
    anchors.left: parent.left
    anchors.leftMargin: Style.spacing.sm

    Text {
      textFormat: Text.PlainText
      anchors.centerIn: parent
      text: "☰"
      color: Commons.Color.muted
      font.family: Style.font.family
      font.pixelSize: Style.font.body
      renderType: Text.NativeRendering
    }

    DragHandler {
      id: reorderDrag
      target: null
      enabled: root.count > 1 && !root.editing
      xAxis.enabled: false
      yAxis.enabled: true
      property real travel: 0
      onTranslationChanged: if (active) reorderDrag.travel = translation.y
      onActiveChanged: {
        if (active) {
          reorderDrag.travel = 0
          return
        }
        var destination = Math.max(0, Math.min(root.count - 1,
          root.rowIndex + Math.round(reorderDrag.travel / Math.max(1, root.height))))
        if (destination !== root.rowIndex) root.moveRequested(destination)
        reorderDrag.travel = 0
      }
    }
  }

  // Name and state. The editor replaces the name while renaming.
  Column {
    id: textColumn
    anchors.left: handle.right
    anchors.leftMargin: Style.spacing.sm
    anchors.right: renameButton.left
    anchors.rightMargin: Style.spacing.sm
    anchors.verticalCenter: parent.verticalCenter
    spacing: 0

    Loader {
      id: editor
      width: parent.width
      active: root.editing
      sourceComponent: Component {
        GatoTextField {
          id: nameField
          kind: "name"
          width: parent.width
          text: root.light.name !== undefined ? String(root.light.name) : ""
          Keys.onEscapePressed: root.renameCancelled()
          onAccepted: root.renameAccepted(text)
          Component.onCompleted: {
            nameField.forceActiveFocus()
            nameField.selectAll()
          }
        }
      }
    }

    Text {
      textFormat: Text.PlainText
      visible: !root.editing
      width: parent.width
      text: root.light.name !== undefined ? String(root.light.name) : ""
      color: Commons.Color.menu.text
      elide: Text.ElideRight
      font.family: Style.font.family
      font.pixelSize: Style.font.body
      font.bold: true
      renderType: Text.NativeRendering
    }

    Text {
      textFormat: Text.PlainText
      visible: !root.editing
      width: parent.width
      text: root.statusLine
      color: root.reachable ? Commons.Color.muted : Commons.Color.urgent
      elide: Text.ElideRight
      font.family: Style.font.family
      font.pixelSize: Style.font.caption
      renderType: Text.NativeRendering
    }

    Text {
      textFormat: Text.PlainText
      visible: !root.editing && root.light.via === "address"
      width: parent.width
      text: "found by address"
      color: Commons.Color.muted
      elide: Text.ElideRight
      font.family: Style.font.family
      font.pixelSize: Style.font.caption
      renderType: Text.NativeRendering
    }
  }

  // Rename (mouse). Keyboard: r in the tab.
  Item {
    id: renameButton
    visible: !root.editing
    width: Style.space(26)
    height: width
    anchors.right: lightSwitch.left
    anchors.rightMargin: Style.spacing.sm
    anchors.verticalCenter: parent.verticalCenter

    Text {
      textFormat: Text.PlainText
      anchors.centerIn: parent
      text: "✎"
      color: Commons.Color.menu.text
      font.family: Style.font.family
      font.pixelSize: Style.font.body
      renderType: Text.NativeRendering
    }
    MouseArea {
      anchors.fill: parent
      cursorShape: Qt.PointingHandCursor
      onClicked: root.renameRequested()
    }
  }

  ToggleSwitch {
    id: lightSwitch
    anchors.right: parent.right
    anchors.rightMargin: Style.spacing.sm
    anchors.verticalCenter: parent.verticalCenter
    checked: root.light.on === true && root.reachable
    enabled: root.reachable
    opacity: root.reachable ? 1 : 0.45
    hasCursor: root.selected
    onToggled: root.toggleRequested()
  }
}
