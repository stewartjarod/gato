import QtQuick
import qs.Commons
import qs.Commons as Commons
import "DeckModel.js" as Model

// Key, dial, strip segment or pedal editor for the selected slot. A view: the tab owns the keyboard state and
// writes the result. Text rows open a DeckField (the only text input) while `editing` is true for that row.
Column {
  id: root

  property string title: ""
  property string control: "keys"
  property var slot: ({})
  // The document's schema version (warnings differ for a v1 deck.json).
  property int version: 2
  property int rowIndex: -1
  property bool editing: false
  property string errorText: ""
  signal editCommitted(string text)
  signal editCancelled()

  property var rows: []

  spacing: Style.spacing.xs

  Text {
    textFormat: Text.PlainText
    width: root.width
    text: root.title
    color: Commons.Color.menu.text
    font.family: Style.font.family
    font.pixelSize: Style.font.subtitle
    font.bold: true
    elide: Text.ElideRight
    renderType: Text.NativeRendering
  }

  Repeater {
    model: root.rows

    Rectangle {
      id: line
      required property var modelData
      required property int index
      width: root.width
      height: Style.spacing.controlHeight
      radius: Style.cornerRadius
      color: line.index === root.rowIndex ? Util.alpha(Commons.Color.accent, Style.selectedFillAlpha) : "transparent"

      readonly property string shown: Model.rowText(root.slot, line.modelData)
      readonly property string warn: Model.rowWarning(root.slot, line.modelData, root.version >= 2)

      Text {
        textFormat: Text.PlainText
        id: labelText
        anchors.left: parent.left
        anchors.leftMargin: Style.spacing.sm
        anchors.verticalCenter: parent.verticalCenter
        width: Style.space(96)
        text: line.modelData.label
        color: Commons.Color.muted
        elide: Text.ElideRight
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        anchors.left: labelText.right
        anchors.right: parent.right
        anchors.rightMargin: Style.spacing.sm
        anchors.verticalCenter: parent.verticalCenter
        visible: !(line.index === root.rowIndex && root.editing)
        text: line.shown !== "" ? line.shown : (line.warn !== "" ? line.warn : "-")
        color: line.warn !== "" ? Commons.Color.urgent : (line.shown === "" ? Util.alpha(Commons.Color.foreground, 0.4) : Commons.Color.foreground)
        elide: Text.ElideRight
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }

      DeckField {
        anchors.left: labelText.right
        anchors.right: parent.right
        anchors.rightMargin: Style.spacing.sm
        anchors.verticalCenter: parent.verticalCenter
        editing: root.editing && line.index === root.rowIndex
        value: line.modelData.kind === "action" ? Model.actionText(root.slot[line.modelData.id]) : line.shown
        onCommitted: function (text) { root.editCommitted(text) }
        onCancelled: root.editCancelled()
      }
    }
  }

  Text {
    textFormat: Text.PlainText
    width: root.width
    visible: root.rowIndex >= 0 && root.rows[root.rowIndex] !== undefined
    text: visible ? root.rows[root.rowIndex].hint : ""
    color: Commons.Color.muted
    wrapMode: Text.WordWrap
    font.family: Style.font.family
    font.pixelSize: Style.font.caption
    renderType: Text.NativeRendering
  }

  Text {
    textFormat: Text.PlainText
    width: root.width
    visible: text !== ""
    text: root.rowIndex >= 0 && root.rows[root.rowIndex] !== undefined ? Model.rowWarning(root.slot, root.rows[root.rowIndex], root.version >= 2) : ""
    color: Commons.Color.urgent
    wrapMode: Text.WordWrap
    font.family: Style.font.family
    font.pixelSize: Style.font.caption
    renderType: Text.NativeRendering
  }

  Text {
    textFormat: Text.PlainText
    width: root.width
    visible: root.errorText !== ""
    text: root.errorText
    color: Commons.Color.urgent
    wrapMode: Text.WordWrap
    font.family: Style.font.family
    font.pixelSize: Style.font.body
    renderType: Text.NativeRendering
  }
}
