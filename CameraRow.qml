import QtQuick
import qs.Commons
import qs.Commons as Commons

// One row of the Camera tab: a label on the left, the control (a switch, a slider, a value) in the slot on the
// right. The row is selected by the tab's cursor (`hot`). A click activates it; a hover moves the cursor to it.
Rectangle {
  id: row

  property string rowKey: ""
  property string label: ""
  property bool hot: false
  property bool dim: false
  // The tab's key -> row map. The row registers itself so the tab can scroll to the cursor.
  property var registry: null

  default property alias slot: slotItem.data

  signal activated()
  signal hovered()

  width: parent ? parent.width : 0
  height: Style.spacing.controlHeight + Style.spacing.sm
  radius: Style.cornerRadius
  color: row.hot ? Commons.Color.menu.selectedBackground : "transparent"
  border.width: row.hot ? Style.normalBorderWidth : 0
  border.color: Commons.Color.menu.selectedBorder

  Component.onCompleted: {
    if (row.registry && row.rowKey !== "") row.registry[row.rowKey] = row
  }
  Component.onDestruction: {
    if (row.registry && row.rowKey !== "" && row.registry[row.rowKey] === row) delete row.registry[row.rowKey]
  }

  // Declared first, so the slot's controls sit above it and take their own clicks.
  MouseArea {
    anchors.fill: parent
    hoverEnabled: true
    enabled: row.rowKey !== ""
    onEntered: row.hovered()
    onClicked: row.activated()
  }

  Text {
    textFormat: Text.PlainText
    anchors.left: parent.left
    anchors.leftMargin: Style.spacing.lg
    anchors.right: slotItem.left
    anchors.rightMargin: Style.spacing.sm
    anchors.verticalCenter: parent.verticalCenter
    text: row.label
    elide: Text.ElideRight
    color: row.dim ? Commons.Color.muted : Commons.Color.menu.text
    font.family: Style.font.family
    font.pixelSize: Style.font.body
    renderType: Text.NativeRendering
  }

  Item {
    id: slotItem
    anchors.right: parent.right
    anchors.rightMargin: Style.spacing.lg
    anchors.verticalCenter: parent.verticalCenter
    width: Math.round(row.width * 0.46)
    height: parent.height
  }
}
