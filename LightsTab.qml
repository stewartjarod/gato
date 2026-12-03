import QtQuick
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "LightsModel.js" as Model

// Ported from io.github.milofax.keylights 1.4.4 (MIT, Milofax)

// Key Lights tab. Rows: 0 All lights (brightness slider, Space toggles every light), 1 Colour (temperature
// slider), then one row per light. Keys: j/k move, h/l adjust the row (brightness, or colour on row 1),
// Space/Enter toggle, r rename, J/K move the light, w/c warmer/cooler for every light, R look again,
// s set up a factory-reset light. Only this tab's device is touched (`device`).
Item {
  id: root

  // Injected by App.qml (docs/INTERFACES.md, "Tabs").
  property var device: null
  property var gato: null

  // True while the name editor has focus: App stops taking keys.
  readonly property bool keyboardBlocked: root.renamingId !== ""
  property string legend: "j/k move · h/l adjust · Space toggle · r rename · J/K reorder · w/c colour · R refresh · s set up"

  readonly property var st: root.device ? root.device.status : null
  readonly property var lights: root.device ? root.device.lights : []
  // Shared settings over the reachable lights (Mixed when they differ). Same function as the service uses.
  readonly property var sum: Model.summary(root.lights)
  readonly property int rowCount: 2 + root.lights.length
  readonly property int lightsCount: root.lights.length

  property int cursor: 0
  property string renamingId: ""

  onRowCountChanged: root.cursor = Math.max(0, Math.min(root.rowCount - 1, root.cursor))

  function lightAt(row) {
    return row >= 2 && row - 2 < root.lights.length ? root.lights[row - 2] : null
  }

  // App calls these for j/k/h/l, Space/Enter, and every other single character.
  function moveCursor(dx, dy) {
    if (root.renamingId !== "" || !root.device) return
    if (dy !== 0) {
      root.cursor = Math.max(0, Math.min(root.rowCount - 1, root.cursor + (dy > 0 ? 1 : -1)))
      return
    }
    if (dx === 0) return
    var dir = dx > 0 ? 1 : -1
    var light = root.lightAt(root.cursor)
    if (root.cursor === 0) root.device.stepAll("brightness", dir)
    else if (root.cursor === 1) root.device.stepAll("temperature", dir)
    else if (light) root.device.stepLight(light.id, dir)
  }

  function activate() {
    if (root.renamingId !== "" || !root.device) return
    var light = root.lightAt(root.cursor)
    if (root.cursor === 0) root.device.toggleAll()
    else if (light) root.device.toggleLight(light.id)
  }

  function textKey(t) {
    if (root.renamingId !== "" || !root.device) return
    var light = root.lightAt(root.cursor)
    if (t === "r") {
      if (light) root.renamingId = light.id
    } else if (t === "J") root.reorder(1)
    else if (t === "K") root.reorder(-1)
    else if (t === "w") root.device.stepAll("temperature", -1)
    else if (t === "c") root.device.stepAll("temperature", 1)
    else if (t === "R") root.device.lightsRefresh()
    else if (t === "s") root.device.lightsSetup()
  }

  function reorder(dir) {
    var from = root.cursor - 2
    var to = from + dir
    if (from < 0 || to < 0 || to >= root.lights.length) return
    root.device.moveLight(from, to)
    root.cursor = root.cursor + dir
  }

  Column {
    id: column
    anchors.left: parent.left
    anchors.right: parent.right
    anchors.top: parent.top
    spacing: Style.spacing.sm

    Text {
      textFormat: Text.PlainText
      text: "Key Lights"
      color: Commons.Color.menu.text
      font.family: Style.font.family
      font.pixelSize: Style.font.heading
      font.bold: true
      renderType: Text.NativeRendering
    }

    Text {
      textFormat: Text.PlainText
      width: parent.width
      visible: root.st !== null
      text: root.st ? root.st.summary : ""
      color: Commons.Color.menu.text
      wrapMode: Text.WordWrap
      font.family: Style.font.family
      font.pixelSize: Style.font.body
      renderType: Text.NativeRendering
    }

    Text {
      textFormat: Text.PlainText
      width: parent.width
      visible: root.st !== null && root.st.problem !== ""
      text: root.st ? root.st.problem + (root.st.fix !== "" ? " · " + root.st.fix : "") : ""
      color: root.st && root.st.state === "degraded" ? Commons.Color.urgent : Commons.Color.muted
      wrapMode: Text.WordWrap
      font.family: Style.font.family
      font.pixelSize: Style.font.caption
      renderType: Text.NativeRendering
    }

    // Row 0: every light. Slider is the shared brightness; Mixed when the lights differ.
    Item {
      id: allRow
      width: column.width
      height: Style.space(52)

      Rectangle {
        anchors.fill: parent
        radius: Style.cornerRadius
        color: root.cursor === 0 ? Commons.Color.menu.selectedBackground : "transparent"
      }
      MouseArea { anchors.fill: parent; onClicked: root.cursor = 0 }

      Column {
        id: allLabel
        anchors.left: parent.left
        anchors.leftMargin: Style.spacing.sm
        anchors.verticalCenter: parent.verticalCenter
        width: Style.space(120)
        spacing: 0

        Text {
          textFormat: Text.PlainText
          text: "All lights"
          color: Commons.Color.menu.text
          font.family: Style.font.family
          font.pixelSize: Style.font.body
          font.bold: true
          renderType: Text.NativeRendering
        }
        Text {
          textFormat: Text.PlainText
          text: root.sum.anyOn ? (root.sum.onCount + " on") : "all off"
          color: Commons.Color.muted
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
          renderType: Text.NativeRendering
        }
      }

      Text {
        textFormat: Text.PlainText
        id: brightnessValue
        anchors.right: allSlider.left
        anchors.rightMargin: Style.spacing.sm
        anchors.verticalCenter: parent.verticalCenter
        width: Style.space(64)
        horizontalAlignment: Text.AlignRight
        text: allSlider.dragging ? Math.round(allSlider.liveValue) + "%"
          : (root.sum.brightnessMixed ? "Mixed" : (root.sum.reachable > 0 ? root.sum.avgBrightness + "%" : "-"))
        color: Commons.Color.menu.text
        font.family: Style.font.family
        font.pixelSize: Style.font.caption
        font.bold: true
        renderType: Text.NativeRendering
      }

      PanelSlider {
        id: allSlider
        anchors.right: parent.right
        anchors.rightMargin: Style.spacing.sm
        anchors.verticalCenter: parent.verticalCenter
        width: Style.space(200)
        minimum: 1
        maximum: 100
        step: 1
        integer: true
        value: root.sum.avgBrightness >= 0 ? root.sum.avgBrightness : 50
        enabled: root.sum.reachable > 0
        opacity: enabled ? 1 : 0.45
        onReleased: function(v) { if (root.device) root.device.setAll("brightness", Math.round(v)) }
      }
    }

    // Row 1: colour temperature, shown in kelvin. Mixed when the lights differ.
    Item {
      id: colourRow
      width: column.width
      height: Style.space(52)

      readonly property int baseKelvin: root.sum.avgMired > 0 ? Model.miredToKelvin(root.sum.avgMired) : 4500

      Rectangle {
        anchors.fill: parent
        radius: Style.cornerRadius
        color: root.cursor === 1 ? Commons.Color.menu.selectedBackground : "transparent"
      }
      MouseArea { anchors.fill: parent; onClicked: root.cursor = 1 }

      Column {
        anchors.left: parent.left
        anchors.leftMargin: Style.spacing.sm
        anchors.verticalCenter: parent.verticalCenter
        width: Style.space(120)
        spacing: 0

        Text {
          textFormat: Text.PlainText
          text: "Colour"
          color: Commons.Color.menu.text
          font.family: Style.font.family
          font.pixelSize: Style.font.body
          font.bold: true
          renderType: Text.NativeRendering
        }
        Text {
          textFormat: Text.PlainText
          text: "warm to cool"
          color: Commons.Color.muted
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
          renderType: Text.NativeRendering
        }
      }

      Text {
        textFormat: Text.PlainText
        anchors.right: kelvinSlider.left
        anchors.rightMargin: Style.spacing.sm
        anchors.verticalCenter: parent.verticalCenter
        width: Style.space(64)
        horizontalAlignment: Text.AlignRight
        text: kelvinSlider.dragging ? Math.round(kelvinSlider.liveValue) + " K"
          : (root.sum.temperatureMixed ? "Mixed" : (root.sum.reachable > 0 ? colourRow.baseKelvin + " K" : "-"))
        color: Commons.Color.menu.text
        font.family: Style.font.family
        font.pixelSize: Style.font.caption
        font.bold: true
        renderType: Text.NativeRendering
      }

      PanelSlider {
        id: kelvinSlider
        anchors.right: parent.right
        anchors.rightMargin: Style.spacing.sm
        anchors.verticalCenter: parent.verticalCenter
        width: Style.space(200)
        minimum: 2900
        maximum: 7000
        step: 50
        integer: true
        value: colourRow.baseKelvin
        enabled: root.sum.reachable > 0
        opacity: enabled ? 1 : 0.45
        onReleased: function(v) { if (root.device) root.device.setAll("temperature", Math.round(v)) }
      }
    }

    // One row per light, in the service's display order. The model is the count, so a poll that changes
    // values does not rebuild the rows (the name editor keeps its text while open).
    Repeater {
      model: root.lightsCount

      LightRow {
        width: column.width
        light: root.lights[index]
        rowIndex: index
        count: root.lightsCount
        selected: root.cursor === index + 2
        editing: root.renamingId !== "" && root.renamingId === light.id

        onActivated: root.cursor = index + 2
        onToggleRequested: root.device.toggleLight(light.id)
        onMoveRequested: function(to) {
          root.device.moveLight(index, to)
          root.cursor = to + 2
        }
        onRenameRequested: root.renamingId = light.id
        onRenameAccepted: function(name) {
          root.device.renameLight(light.id, name)
          root.renamingId = ""
        }
        onRenameCancelled: root.renamingId = ""
      }
    }

    Text {
      textFormat: Text.PlainText
      width: column.width
      visible: root.lightsCount === 0
      text: "Press R to look for Key Lights on this network."
      color: Commons.Color.muted
      wrapMode: Text.WordWrap
      font.family: Style.font.family
      font.pixelSize: Style.font.body
      renderType: Text.NativeRendering
    }
  }
}
