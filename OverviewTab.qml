import QtQuick
import qs.Commons
import qs.Commons as Commons
import "GatoModel.js" as Model

// Overview: one card per device family. Status, the absolute last-seen time, and the problem and the
// one-line fix when a device needs attention. Reads only the Service (gato.statusOf) and nothing else.
Item {
  id: root

  // Injected by App.qml. Overview takes the whole Service, not one device.
  property var device: null
  property var gato: null

  property bool keyboardBlocked: false
  property string legend: ""

  Column {
    id: column
    anchors.left: parent.left
    anchors.right: parent.right
    anchors.top: parent.top
    spacing: Style.spacing.lg

    Text {
      textFormat: Text.PlainText
      text: "Devices"
      color: Commons.Color.menu.text
      font.family: Style.font.family
      font.pixelSize: Style.font.heading
      font.bold: true
      renderType: Text.NativeRendering
    }

    Repeater {
      model: Model.DEVICES

      delegate: Rectangle {
        id: card
        required property string modelData

        readonly property var st: root.gato ? root.gato.statusOf(modelData) : Model.normalizeStatus(null)
        readonly property string tone: Model.tone(st.state)
        readonly property color stateColor: tone === "warn" ? Commons.Color.urgent : (tone === "ok" ? Commons.Color.menu.text : Commons.Color.muted)

        width: column.width
        height: cardColumn.implicitHeight + Style.spacing.panelPadding * 2
        radius: Style.cornerRadius
        color: "transparent"
        border.width: Style.normalBorderWidth
        border.color: Commons.Color.menu.border

        Column {
          id: cardColumn
          anchors.left: parent.left
          anchors.right: parent.right
          anchors.top: parent.top
          anchors.margins: Style.spacing.panelPadding
          spacing: Style.spacing.sm

          Row {
            width: parent.width
            spacing: Style.spacing.lg

            Text {
              textFormat: Text.PlainText
              text: Model.DEVICE_LABELS[card.modelData]
              color: Commons.Color.menu.text
              font.family: Style.font.family
              font.pixelSize: Style.font.subtitle
              font.bold: true
              renderType: Text.NativeRendering
            }
            Text {
              textFormat: Text.PlainText
              text: Model.stateLabel(card.st.state)
              color: card.stateColor
              font.family: Style.font.family
              font.pixelSize: Style.font.body
              renderType: Text.NativeRendering
            }
          }

          Text {
            textFormat: Text.PlainText
            width: parent.width
            visible: card.st.summary !== ""
            text: card.st.summary
            color: Commons.Color.menu.text
            wrapMode: Text.WordWrap
            font.family: Style.font.family
            font.pixelSize: Style.font.body
            renderType: Text.NativeRendering
          }

          Text {
            textFormat: Text.PlainText
            width: parent.width
            text: "Last seen: " + Model.lastSeenText(card.st.lastSeen)
            color: Commons.Color.muted
            font.family: Style.font.family
            font.pixelSize: Style.font.caption
            renderType: Text.NativeRendering
          }

          Text {
            textFormat: Text.PlainText
            width: parent.width
            visible: card.st.problem !== ""
            text: card.st.problem
            color: Commons.Color.urgent
            wrapMode: Text.WordWrap
            font.family: Style.font.family
            font.pixelSize: Style.font.body
            renderType: Text.NativeRendering
          }

          Text {
            textFormat: Text.PlainText
            width: parent.width
            visible: card.st.fix !== ""
            text: "Fix: " + card.st.fix
            color: Commons.Color.accent
            wrapMode: Text.WordWrap
            font.family: Style.font.family
            font.pixelSize: Style.font.body
            renderType: Text.NativeRendering
          }
        }
      }
    }
  }
}
