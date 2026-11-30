import QtQuick
import qs.Commons
import qs.Ui

// The only text input of the Stream Deck editor. It exists only while `editing` is true (AGENTS.md: a text
// input that is always alive listens to the clipboard). Enter commits, Esc cancels.
Loader {
  id: root

  property string value: ""
  property string placeholder: ""
  property string kind: "command"
  property bool editing: false
  signal committed(string text)
  signal cancelled()

  active: root.editing
  sourceComponent: GatoTextField {
    id: field
    kind: root.kind
    width: root.width
    text: root.value
    placeholderText: root.placeholder
    Component.onCompleted: {
      forceActiveFocus()
      selectAll()
    }
    onAccepted: root.committed(text)
    Keys.onEscapePressed: root.cancelled()
  }
}
