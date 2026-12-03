import QtQuick
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import "DeckModel.js" as Model
import "PrompterModel.js" as PrompterModel

// Stream Deck tab (docs/SPEC.md "Stream Deck tab", docs/INTERFACES.md "Tabs"). It receives its sub-service as
// `device` and writes deck.json only through device.saveDecks(). Keyboard hooks: moveCursor, activate,
// deleteSelected, textKey. Text inputs are DeckField instances, each open only while it is being edited.
Item {
  id: root

  property var device: null
  property var gato: null
  readonly property bool keyboardBlocked: root.editing || root.pageEditing || root.appsEditing || root.handBackEditing || root.importEditing
  property string legend: "h j k l move   Enter edit   m move / c copy   y p copy / paste   x clear   [ ] page   { } reorder   n new page   r rename   a apps   X X delete page   i identify   b back"

  // ---- selection and mode (not persisted)
  property string selSerial: ""
  property int selPage: 0
  property var cursor: ({ control: "keys", index: 0 })
  property int fieldRow: -1          // -1: moving over the picture; otherwise the inspector row
  property bool editing: false       // a text row is open
  property var grab: null            // { src: { page, control, index }, copy } while moving a slot
  property var clipboardSlot: null
  property bool pageEditing: false
  property bool appsEditing: false
  property bool armDelete: false
  property bool handBackEditing: false
  property bool importEditing: false
  property string importMode: ""
  property string importPath: ""
  property string error: ""
  property string note: ""

  // ---- derived
  readonly property var saved: root.device ? root.device.savedDecks : ({})
  readonly property var decks: root.device ? Model.deckList(root.device.devices, root.device.savedDecks) : []
  readonly property var entry: root.findEntry(root.decks, root.selSerial)
  readonly property string kind: root.entry ? root.entry.kind : "Mk2"
  readonly property bool canEdit: !!root.entry && !!root.saved && !!root.saved[root.selSerial]
  readonly property var deck: root.canEdit ? Model.normalizeDeck(root.saved[root.selSerial], root.kind) : null
  readonly property var pageObj: root.deck && root.deck.pages[root.selPage] ? root.deck.pages[root.selPage] : null
  readonly property int pageCount: root.deck ? root.deck.pages.length : 0
  readonly property var layout: Model.layoutFor(root.kind)
  readonly property var slots: Model.slotsFor(root.layout)
  readonly property var blocks: root.device ? root.device.blocks : ({})
  readonly property var rows: Model.inspectorRows(root.cursor.control, root.cursor.control === "keys" ? root.slotNow() : undefined, root.blocks)
  readonly property var appConflicts: root.deck ? Model.appConflicts(root.deck.pages).filter(function (c) { return c.page === root.selPage }) : []
  readonly property string appsText: root.pageObj && root.pageObj.apps ? root.pageObj.apps.join(", ") : ""
  readonly property string appsWarning: root.appConflicts.map(function (c) {
    return c.app + " is also on page " + (c.other + 1) + "; the first page wins"
  }).join("; ")
  readonly property string statusLine: root.device ? root.device.status.summary + (root.device.status.fix ? "  -  " + root.device.status.fix : "") : ""
  readonly property bool degraded: root.device ? root.device.status.state === "degraded" : false

  Component.onCompleted: {
    root.ensureSelection()
    if (root.device) root.device.refreshBlocks()
  }
  onDecksChanged: root.ensureSelection()

  function findEntry(list, serial) {
    for (var i = 0; i < list.length; i++) if (list[i].serial === serial) return list[i]
    return null
  }

  function ensureSelection() {
    if (!root.findEntry(root.decks, root.selSerial)) root.selSerial = root.decks.length ? root.decks[0].serial : ""
    if (root.selPage >= root.pageCount) root.selPage = Math.max(0, root.pageCount - 1)
  }

  function slotNow() {
    return Model.slotValue(root.saved, root.selSerial, root.selPage, root.cursor.control, root.cursor.index) || ({})
  }

  // Every write goes through here: the service validates the whole document before it touches the file.
  function commitDecks(next) {
    if (!root.device) return false
    if (root.device.saveDecks(next)) {
      root.error = ""
      return true
    }
    root.error = root.device.editError
    return false
  }

  function saveSlot(value) {
    root.commitDecks(Model.setSlot(root.saved, root.selSerial, root.selPage, root.cursor.control, root.cursor.index, value))
  }

  function saveDeckField(field, value) {
    root.commitDecks(Model.setDeckField(root.saved, root.selSerial, field, value))
  }

  function selectPage(i) {
    root.selPage = Math.max(0, Math.min(root.pageCount - 1, i))
    root.armDelete = false
  }

  function selectSlot(control, index) {
    root.cursor = { control: control, index: index }
  }

  // ---- keyboard hooks (App calls these; see docs/INTERFACES.md)
  function moveCursor(dx, dy) {
    if (!root.canEdit) return
    if (root.fieldRow >= 0) {
      if (dy) root.fieldRow = Math.max(0, Math.min(root.rows.length - 1, root.fieldRow + (dy > 0 ? 1 : -1)))
      if (dx) root.cycleCurrent(dx > 0 ? 1 : -1)
      return
    }
    var s = Model.cursorMove(root.slots, root.cursor, dx, dy)
    if (s) root.selectSlot(s.control, s.index)
  }

  function activate() {
    if (!root.canEdit) return
    if (root.grab) {
      root.dropGrab()
      return
    }
    if (root.fieldRow < 0) {
      root.fieldRow = 0
      return
    }
    var row = root.rows[root.fieldRow]
    if (!row) return
    if (Model.rowEditsText(row)) {
      root.editing = true
      return
    }
    if (row.kind === "action" && Model.actionType(root.slotNow()[row.id]) !== "none") {
      root.editing = true
      return
    }
    root.cycleCurrent(1)
  }

  function deleteSelected() {
    if (!root.canEdit || root.fieldRow >= 0) return
    root.saveSlot(null)
  }

  function textKey(t) {
    if (t === "i") {
      if (root.device) root.device.identify(root.selSerial)
      return
    }
    if (!root.canEdit) return
    if (t === "b") {
      root.grab = null
      root.fieldRow = -1
      root.armDelete = false
    } else if (t === "y") {
      root.clipboardSlot = Model.copySlot(root.saved, root.selSerial, root.selPage, root.cursor.control, root.cursor.index)
      root.note = root.clipboardSlot ? "Copied" : "Nothing to copy here"
    } else if (t === "p") {
      if (!root.clipboardSlot) root.note = "Copy a slot first (y)"
      else root.commitDecks(Model.pasteSlot(root.saved, root.selSerial, root.selPage, root.cursor.control, root.cursor.index, root.clipboardSlot))
    } else if (t === "m") {
      root.grabSlot(false)
    } else if (t === "c") {
      root.grabSlot(true)
    } else if (t === "x") {
      root.deleteSelected()
    } else if (t === "[") {
      root.selectPage(root.selPage - 1)
    } else if (t === "]") {
      root.selectPage(root.selPage + 1)
    } else if (t === "{") {
      root.reorderPage(-1)
    } else if (t === "}") {
      root.reorderPage(1)
    } else if (t === "n") {
      root.addPage()
    } else if (t === "r") {
      root.pageEditing = true
    } else if (t === "a") {
      root.appsEditing = true
    } else if (t === "X") {
      if (root.armDelete) root.deletePage()
      else {
        root.armDelete = true
        root.note = "Press X again to delete page " + (root.selPage + 1)
      }
    }
  }

  // ---- editing actions
  function cycleCurrent(dir) {
    var row = root.rows[root.fieldRow]
    if (!row || Model.rowEditsText(row) || !root.canEdit) return
    root.saveSlot(Model.cycleRow(root.slotNow(), row, dir))
  }

  function commitRow(text) {
    root.editing = false
    var row = root.rows[root.fieldRow]
    if (!row) return
    var r = Model.writeRow(root.slotNow(), row, text)
    if (!r.ok) {
      root.error = r.error
      return
    }
    root.error = ""
    root.saveSlot(r.value)
  }

  function grabSlot(copy) {
    if (Model.slotValue(root.saved, root.selSerial, root.selPage, root.cursor.control, root.cursor.index) === undefined) {
      root.note = "Nothing to move here"
      return
    }
    root.grab = { src: { page: root.selPage, control: root.cursor.control, index: root.cursor.index }, copy: copy }
    root.note = (copy ? "Copy" : "Move") + ": pick the target (h j k l, [ ] for another page) and press Enter; b cancels"
  }

  function dropGrab() {
    var g = root.grab
    root.grab = null
    if (!g) return
    if (g.src.control !== root.cursor.control) {
      root.note = "Keys go to keys, dials to dials, and so on"
      return
    }
    var dst = { page: root.selPage, control: root.cursor.control, index: root.cursor.index }
    root.commitDecks(Model.moveSlot(root.saved, root.selSerial, g.src, dst, g.copy))
  }

  function pickSlot(control, index) {
    if (!root.canEdit) return
    root.selectSlot(control, index)
    if (root.grab) {
      root.dropGrab()
      return
    }
    root.fieldRow = 0
    if (root.device) root.device.refreshBlocks()
  }

  function addPage() {
    var newIndex = root.pageCount
    root.grab = null
    if (root.commitDecks(Model.addPage(root.saved, root.selSerial, ""))) root.selPage = newIndex
  }

  function reorderPage(dir) {
    var to = root.selPage + dir
    if (to < 0 || to >= root.pageCount) return
    root.grab = null
    if (root.commitDecks(Model.movePage(root.saved, root.selSerial, root.selPage, to))) root.selPage = to
  }

  function deletePage() {
    root.armDelete = false
    root.grab = null
    if (root.pageCount <= 1) {
      root.note = "A deck keeps at least one page"
      return
    }
    if (root.commitDecks(Model.deletePage(root.saved, root.selSerial, root.selPage))) {
      root.selPage = Math.min(root.selPage, root.pageCount - 1)
    }
  }

  function renamePage(text) {
    root.pageEditing = false
    if (!text || !root.canEdit) return
    root.commitDecks(Model.renamePage(root.saved, root.selSerial, root.selPage, text))
  }

  function saveApps(text) {
    root.appsEditing = false
    if (!root.canEdit) return
    root.commitDecks(Model.setPageApps(root.saved, root.selSerial, root.selPage, Model.parseApps(text)))
  }

  function startEmpty() {
    root.commitDecks(Model.withDeck(root.saved, root.selSerial, Model.emptyDeck(root.kind)))
  }

  function beginImport(mode) {
    root.importMode = mode
    root.importPath = mode === "streamdeck" ? Quickshell.env("HOME") + "/.streamdeck_ui.json" : ""
    root.importEditing = true
  }

  function runImport(path) {
    root.importEditing = false
    root.importPath = String(path || "").trim()
    if (!root.importPath) {
      root.error = "Type the path of the file to import"
      return
    }
    importCat.mode = root.importMode
    importCat.command = PrompterModel.guardedReadCommand(root.importPath, 1048576)
    importCat.running = true
  }

  function finishImport(mode, code, text) {
    if (code !== 0) {
      root.error = Model.importReadError(code, root.importPath)
      return
    }
    var r = mode === "streamdeck"
      ? Model.importStreamdeckUi(text, { home: Quickshell.env("HOME"), kind: root.kind })
      : Model.importOmaGatoLayout(text, root.selSerial)
    if (!r.ok) {
      root.error = r.error
      return
    }
    var dropped = r.dropped || []
    var pages = r.deck.pages ? r.deck.pages.length : 0
    var msg = "Imported " + pages + " page" + (pages === 1 ? "" : "s")
    if (dropped.length) msg += ". Not carried over: " + dropped.slice(0, 3).join("; ") + (dropped.length > 3 ? " (+" + (dropped.length - 3) + " more)" : "")
    if (root.commitDecks(Model.withDeck(root.saved, root.selSerial, r.deck))) {
      root.selPage = 0
      root.note = msg
    }
  }

  // Reads an import file through the guarded read: at most 1 MiB, a regular file you own, no symlink followed, 5 s.
  Process {
    id: importCat
    property string mode: ""
    stdout: StdioCollector {
      id: importOut
      waitForEnd: true
    }
    onExited: function (code) { root.finishImport(importCat.mode, code, importOut.text) }
  }

  // ---- layout
  Flickable {
    id: flick
    anchors.fill: parent
    contentHeight: column.height
    clip: true

    Column {
      id: column
      width: flick.width
      spacing: Style.spacing.lg

      Text {
        textFormat: Text.PlainText
        text: "Stream Deck"
        color: Commons.Color.menu.text
        font.family: Style.font.family
        font.pixelSize: Style.font.heading
        font.bold: true
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: column.width
        text: root.statusLine
        color: root.degraded ? Commons.Color.urgent : Commons.Color.muted
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: column.width
        visible: text !== ""
        text: root.device ? root.device.actionNote : ""
        color: Commons.Color.muted
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: column.width
        visible: text !== ""
        text: root.device ? root.device.conflictNote : ""
        color: Commons.Color.urgent
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: column.width
        visible: text !== ""
        text: root.error !== "" ? root.error : root.note
        color: root.error !== "" ? Commons.Color.urgent : Commons.Color.muted
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }

      Flow {
        width: column.width
        spacing: Style.spacing.sm

        Repeater {
          model: root.decks

          DeckButton {
            required property var modelData
            text: modelData.name + (modelData.connected ? "" : " (unplugged)")
            selected: modelData.serial === root.selSerial
            onClicked: {
              root.selSerial = modelData.serial
              root.selPage = 0
              root.fieldRow = -1
              root.grab = null
            }
          }
        }

        DeckButton {
          text: "Take over Stream Deck"
          visible: !!root.device && !root.device.deckEnabled
          onClicked: if (root.device) root.device.deckTakeOver()
        }
        DeckButton {
          text: "Hand back"
          visible: !!root.device && root.device.deckEnabled
          onClicked: if (root.device) root.device.deckHandBack()
        }
        DeckButton {
          text: "Identify"
          enabledButton: !!root.device && root.device.connected && root.selSerial !== ""
          onClicked: root.textKey("i")
        }
      }

      Text {
        textFormat: Text.PlainText
        width: column.width
        visible: root.decks.length === 0
        text: "No deck connected and none saved. Plug one in; it is picked up when the daemon runs."
        color: Commons.Color.muted
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }

      // ---- a deck without a layout yet
      Column {
        width: column.width
        spacing: Style.spacing.sm
        visible: !!root.entry && !root.canEdit

        Text {
          textFormat: Text.PlainText
          width: parent.width
          text: "This deck has no layout yet. Start empty, or import one."
          color: Commons.Color.muted
          wrapMode: Text.WordWrap
          font.family: Style.font.family
          font.pixelSize: Style.font.body
          renderType: Text.NativeRendering
        }

        Flow {
          width: parent.width
          spacing: Style.spacing.sm
          DeckButton { text: "Start empty"; onClicked: root.startEmpty() }
          DeckButton { text: "Import from streamdeck-ui"; onClicked: root.beginImport("streamdeck") }
          DeckButton { text: "Import Gato layout"; onClicked: root.beginImport("layout") }
        }

        DeckField {
          width: parent.width
          editing: root.importEditing
          value: root.importPath
          placeholder: "path to the file"
          onCommitted: function (text) { root.runImport(text) }
          onCancelled: root.importEditing = false
        }
      }

      // ---- pages, settings and hand-back (a deck with a layout)
      Flow {
        width: column.width
        spacing: Style.spacing.sm
        visible: root.canEdit

        Repeater {
          model: root.deck ? root.deck.pages : []

          DeckButton {
            required property var modelData
            required property int index
            text: (index + 1) + " " + modelData.name
            selected: index === root.selPage
            onClicked: root.selectPage(index)
          }
        }
        DeckButton { text: "+ Page"; onClicked: root.addPage() }
        DeckButton { text: "Rename page"; onClicked: root.pageEditing = true }
        DeckButton {
          text: root.armDelete ? "Press again to delete" : "Delete page"
          onClicked: root.textKey("X")
        }
      }

      DeckField {
        kind: "name"
        width: column.width
        visible: root.pageEditing
        editing: root.pageEditing
        value: root.pageObj ? root.pageObj.name : ""
        onCommitted: function (text) { root.renamePage(text) }
        onCancelled: root.pageEditing = false
      }

      Row {
        width: column.width
        spacing: Style.spacing.sm
        visible: root.canEdit
        Text {
          textFormat: Text.PlainText
          id: appsLabel
          text: "Apps on this page: " + (root.appsText === "" ? "none (a manual page)" : root.appsText)
          color: Commons.Color.muted
          elide: Text.ElideRight
          width: column.width - appsButton.width - Style.spacing.sm
          font.family: Style.font.family
          font.pixelSize: Style.font.body
          renderType: Text.NativeRendering
        }
        DeckButton {
          id: appsButton
          text: "Edit apps"
          onClicked: root.appsEditing = true
        }
      }

      DeckField {
        width: column.width
        editing: root.appsEditing
        value: root.appsText
        placeholder: "window classes, comma separated: firefox, code"
        onCommitted: function (text) { root.saveApps(text) }
        onCancelled: root.appsEditing = false
      }

      Text {
        textFormat: Text.PlainText
        width: column.width
        visible: root.appsWarning !== ""
        text: root.appsWarning
        color: Commons.Color.urgent
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.caption
        renderType: Text.NativeRendering
      }

      Flow {
        width: column.width
        spacing: Style.spacing.sm
        visible: root.canEdit

        Text {
          textFormat: Text.PlainText
          text: "Brightness " + (root.deck ? root.deck.brightness : "") + "%"
          color: Commons.Color.muted
          font.family: Style.font.family
          font.pixelSize: Style.font.body
          renderType: Text.NativeRendering
        }
        DeckButton { text: "-"; onClicked: root.saveDeckField("brightness", Math.max(0, root.deck.brightness - 10)) }
        DeckButton { text: "+"; onClicked: root.saveDeckField("brightness", Math.min(100, root.deck.brightness + 10)) }
        Text {
          textFormat: Text.PlainText
          text: "Sleep after " + (root.deck && root.deck.sleepAfterMin ? root.deck.sleepAfterMin + " min" : "never")
          color: Commons.Color.muted
          font.family: Style.font.family
          font.pixelSize: Style.font.body
          renderType: Text.NativeRendering
        }
        DeckButton { text: "-"; onClicked: root.saveDeckField("sleepAfterMin", Math.max(0, root.deck.sleepAfterMin - 5)) }
        DeckButton { text: "+"; onClicked: root.saveDeckField("sleepAfterMin", root.deck.sleepAfterMin + 5) }
      }

      Row {
        width: column.width
        spacing: Style.spacing.sm
        Text {
          textFormat: Text.PlainText
          id: handBackLabel
          text: "Hand back runs: " + (root.device ? root.device.handBackCommand : "")
          color: Commons.Color.muted
          elide: Text.ElideRight
          width: column.width - handBackButton.width - Style.spacing.sm
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
          renderType: Text.NativeRendering
        }
        DeckButton {
          id: handBackButton
          text: "Change"
          onClicked: root.handBackEditing = true
        }
      }

      DeckField {
        width: column.width
        editing: root.handBackEditing
        value: root.device ? root.device.handBackText : ""
        placeholder: "for example: streamdeck -n"
        onCommitted: function (text) {
          root.handBackEditing = false
          if (root.device) root.device.setHandBack(text)
        }
        onCancelled: root.handBackEditing = false
      }

      // ---- the picture and the inspector for the selected slot
      Row {
        id: body
        width: column.width
        spacing: Style.spacing.xl
        visible: root.canEdit

        DeckPicture {
          id: picture
          width: Math.floor(body.width * 0.46)
          layout: root.layout
          page: root.pageObj
          pageIndex: root.selPage
          cursor: root.cursor
          grab: root.grab
          onPick: function (control, index) { root.pickSlot(control, index) }
        }

        DeckInspector {
          id: inspector
          width: body.width - picture.width - body.spacing
          title: {
            var names = { keys: "Key", dials: "Dial", strip: "Strip segment", pedals: "Pedal" }
            return (names[root.cursor.control] || "Slot") + " " + (root.cursor.index + 1)
          }
          control: root.cursor.control
          rows: root.rows
          slot: root.slotNow()
          version: root.device ? root.device.savedVersion : 2
          rowIndex: root.fieldRow
          editing: root.editing
          errorText: root.fieldRow >= 0 ? root.error : ""
          onEditCommitted: function (text) { root.commitRow(text) }
          onEditCancelled: root.editing = false
        }
      }
    }
  }
}
