import QtQuick
import qs.Commons

// A text button for the Stream Deck tab (no text input here, so it needs no Loader).
Rectangle {
  id: root

  property string text: ""
  property bool selected: false
  property bool enabledButton: true
  signal clicked()

  implicitWidth: label.implicitWidth + Style.space(16)
  implicitHeight: Style.spacing.controlHeight
  radius: Style.cornerRadius
  color: root.selected ? Util.alpha(Color.accent, Style.selectedFillAlpha)
    : (mouse.containsMouse && root.enabledButton ? Util.alpha(Color.foreground, Style.hoverFillAlpha) : "transparent")
  border.width: Style.normalBorderWidth
  border.color: root.selected ? Color.accent : Util.alpha(Color.foreground, Style.normalBorderAlpha)
  opacity: root.enabledButton ? 1 : 0.4

  Text {
    textFormat: Text.PlainText
    id: label
    anchors.centerIn: parent
    text: root.text
    color: root.selected ? Color.accent : Color.foreground
    font.family: Style.font.family
    font.pixelSize: Style.font.body
    renderType: Text.NativeRendering
  }

  MouseArea {
    id: mouse
    anchors.fill: parent
    hoverEnabled: true
    cursorShape: root.enabledButton ? Qt.PointingHandCursor : Qt.ArrowCursor
    onClicked: if (root.enabledButton) root.clicked()
  }
}
