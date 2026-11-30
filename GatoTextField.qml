import QtQuick
import Quickshell.Io
import qs.Commons
import qs.Ui
import "TextFieldModel.js" as Model

// The one text field of the plugin. Create it only from a Loader that is active while editing (AGENTS.md:
// a text input that is always alive listens to the clipboard).
//
// Qt's own paste (Ctrl+V, Shift+Insert, middle click) reads the whole clipboard offer into memory before
// `maximumLength` cuts it. So the paste keys are handled here through a bounded read (60 KiB, 2 s, see
// TextFieldModel.js), and middle-click paste is blocked. Qt's context menu (right click, the Menu key,
// Shift+F10) has its own uncapped Paste, so it never opens: the right button and those keys are swallowed.
// (Not the ContextMenu attached property: it exists only from Qt 6.9, and an unknown one breaks this file.)
// Nothing reads the clipboard unless a key asks.
TextField {
  id: field

  // "command" (4096 characters: commands, paths, lists) or "name" (64 characters)
  property string kind: "command"

  maximumLength: Model.maxLength(field.kind)

  // The selection when the paste started; the read result goes there (TextFieldModel.pastePlan).
  property var _pasteFrom: null

  function pasteFromClipboard() {
    if (pasteProc.running) return
    field._pasteFrom = { selectionStart: field.selectionStart, selectionEnd: field.selectionEnd, cursorPosition: field.cursorPosition }
    pasteProc.running = true
  }

  Keys.onPressed: function(event) {
    if (Model.isPasteKey(event.key, event.modifiers, event.matches(StandardKey.Paste))) {
      event.accepted = true
      field.pasteFromClipboard()
    } else if (Model.isContextMenuKey(event.key, event.modifiers)) {
      event.accepted = true
    }
  }

  // Swallow the middle button (primary-selection paste) and the right button (the context menu, whose Paste is
  // uncapped); the left button still reaches the field.
  MouseArea {
    anchors.fill: parent
    acceptedButtons: Qt.MiddleButton | Qt.RightButton
    onPressed: function(mouse) { mouse.accepted = true }
  }

  Process {
    id: pasteProc
    command: Model.pasteCommand()
    stdout: StdioCollector {
      onStreamFinished: {
        var plan = Model.pastePlan(field._pasteFrom, { focused: field.activeFocus, length: field.length, maximumLength: field.maximumLength })
        field._pasteFrom = null
        if (!plan) return
        var s = Model.sanitizePaste(text, field.kind, plan.room)
        if (s === "") return
        if (plan.removeTo > plan.removeFrom) field.remove(plan.removeFrom, plan.removeTo)
        field.insert(plan.insertAt, s)
      }
    }
  }
}
