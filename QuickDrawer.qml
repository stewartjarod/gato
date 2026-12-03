import QtQuick
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "GatoModel.js" as Model

// Left-click dropdown from the bar icon: a qs.Ui KeyboardPanel (layer-shell popup attached to the bar).
// The root is Ui.Panel with manageIpc false, so the Service keeps the only IpcHandler.
// Rows read the Service's devices and call their functions. Rows whose device is not usable are shown
// disabled with the reason. Keys: j/k move, h/l adjust, Enter activate, o open the app, Esc close.
Panel {
  id: root
  manageIpc: false

  // Injected by Widget.qml.
  property var gato: null
  property var anchorItem: null

  function statusOf(key) {
    return root.gato ? root.gato.statusOf(key) : Model.normalizeStatus(null)
  }

  // One row per control. `run` activates it, `left`/`right` adjust it. Only usable rows act.
  function buildRows() {
    var L = root.gato ? root.gato.lights : null
    var C = root.gato ? root.gato.camera : null
    var P = root.gato ? root.gato.prompter : null
    var D = root.gato ? root.gato.deck : null
    var lightsStatus = root.statusOf("lights")
    var cameraStatus = root.statusOf("camera")
    var prompterStatus = root.statusOf("prompter")
    var deckStatus = root.statusOf("deck")
    var rows = []
    rows.push({
      label: "Key Lights",
      value: L ? (L.anyOn ? "on" : "off") + (L.brightness >= 0 ? " · " + L.brightness + "%" : "") : "",
      usable: !!L && Model.isUsable(lightsStatus.state),
      reason: Model.reasonFor(lightsStatus),
      run: function() { L.lightsToggle() },
      left: function() { L.lightsDimmer() },
      right: function() { L.lightsBrighter() }
    })
    rows.push({
      label: "Prompter mirror",
      value: P ? (P.mode !== "idle" ? P.mode : "off") : "",
      usable: !!P && Model.isUsable(prompterStatus.state),
      reason: Model.reasonFor(prompterStatus),
      run: function() { if (P.mode !== "idle") P.prompterStop(); else P.prompterMirror() }
    })
    rows.push({
      label: "Prompter screen",
      value: P ? (P.screenOff ? "off" : "on") : "",
      usable: !!P && Model.isUsable(prompterStatus.state),
      reason: Model.reasonFor(prompterStatus),
      run: function() { P.prompterScreenToggle() }
    })
    rows.push({
      label: "Camera",
      value: C ? (C.off ? "off" : "on") : "",
      usable: !!C && Model.isUsable(cameraStatus.state),
      reason: Model.reasonFor(cameraStatus),
      run: function() { C.cameraToggle() }
    })
    rows.push({
      label: "Deck page",
      value: D && D.page >= 0 ? "page " + (D.page + 1) : "",
      usable: !!D && Model.isUsable(deckStatus.state),
      reason: Model.reasonFor(deckStatus),
      run: function() { D.deckNextPage() },
      left: function() { D.deckPrevPage() },
      right: function() { D.deckNextPage() }
    })
    rows.push({
      label: "Deck brightness",
      value: D && D.brightness >= 0 ? D.brightness + "%" : "",
      usable: !!D && Model.isUsable(deckStatus.state),
      reason: Model.reasonFor(deckStatus),
      left: function() { D.deckBrightness(Model.clampPct(D.brightness - 10)) },
      right: function() { D.deckBrightness(Model.clampPct(D.brightness + 10)) }
    })
    rows.push({
      label: "Open Gato",
      value: "",
      usable: !!root.gato,
      reason: "Gato service is not running",
      run: function() { root.openApp() }
    })
    return rows
  }

  property var rows: buildRows()
  property int cursor: 0

  function openApp() {
    root.close()
    if (root.gato) root.gato.openApp(root.gato.lastTab)
  }

  function moveCursor(dy) {
    root.cursor = Math.max(0, Math.min(root.rows.length - 1, root.cursor + dy))
  }

  function runRow(index) {
    var row = root.rows[index]
    if (!row || !row.usable) return
    if (row.run) row.run()
  }

  function adjustRow(dx) {
    var row = root.rows[root.cursor]
    if (!row || !row.usable) return
    if (dx < 0 && row.left) row.left()
    else if (dx > 0 && row.right) row.right()
  }

  KeyboardPanel {
    id: panel
    anchorItem: root.anchorItem
    owner: root
    bar: root.bar
    open: root.opened
    focusTarget: keys
    contentWidth: panel.fittedContentWidth(Style.space(340))
    contentHeight: panel.fittedContentHeight(column.implicitHeight, Style.space(520))

    PanelKeyCatcher {
      id: keys
      anchors.fill: parent
      onCloseRequested: root.close()
      onMoveRequested: function(dx, dy) {
        if (dy !== 0) root.moveCursor(dy)
        else if (dx !== 0) root.adjustRow(dx)
      }
      onActivateRequested: root.runRow(root.cursor)
      onTextKey: function(text) {
        if (text === "o" || text === "O") root.openApp()
      }

      Column {
        id: column
        width: parent.width
        spacing: Style.spacing.sm

        Text {
          textFormat: Text.PlainText
          text: "Gato"
          color: Commons.Color.popups.text
          font.family: Style.font.family
          font.pixelSize: Style.font.subtitle
          font.bold: true
          renderType: Text.NativeRendering
        }

        Repeater {
          model: root.rows

          delegate: Rectangle {
            id: rowRect
            required property var modelData
            required property int index

            width: column.width
            height: Style.spacing.popupRowHeight
            radius: Style.cornerRadius
            color: index === root.cursor ? Commons.Color.menu.selectedBackground : "transparent"
            opacity: modelData.usable ? 1.0 : 0.5

            Text {
              textFormat: Text.PlainText
              anchors.left: parent.left
              anchors.leftMargin: Style.spacing.controlPaddingX
              anchors.verticalCenter: parent.verticalCenter
              text: rowRect.modelData.label
              color: Commons.Color.popups.text
              font.family: Style.font.family
              font.pixelSize: Style.font.body
              renderType: Text.NativeRendering
            }

            Text {
              textFormat: Text.PlainText
              anchors.right: parent.right
              anchors.rightMargin: Style.spacing.controlPaddingX
              anchors.verticalCenter: parent.verticalCenter
              width: Math.min(implicitWidth, rowRect.width * 0.55)
              elide: Text.ElideRight
              horizontalAlignment: Text.AlignRight
              text: rowRect.modelData.usable ? rowRect.modelData.value : rowRect.modelData.reason
              color: rowRect.modelData.usable ? Commons.Color.popups.text : Commons.Color.muted
              font.family: Style.font.family
              font.pixelSize: Style.font.bodySmall
              renderType: Text.NativeRendering
            }

            MouseArea {
              anchors.fill: parent
              hoverEnabled: true
              onEntered: root.cursor = rowRect.index
              onClicked: root.runRow(rowRect.index)
            }
          }
        }

        Text {
          textFormat: Text.PlainText
          width: column.width
          topPadding: Style.spacing.sm
          text: Model.DRAWER_LEGEND
          color: Commons.Color.muted
          wrapMode: Text.WordWrap
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
          renderType: Text.NativeRendering
        }
      }
    }
  }
}
