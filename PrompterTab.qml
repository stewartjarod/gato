// Ported from io.github.dominicboettger.prompter 0.9.3 (MIT, Dominic Boettger)
import QtQuick
import qs.Commons
import qs.Commons as Commons
import "PrompterModel.js" as Model

// Prompter tab. Receives its sub-service as `device` (PrompterService) and touches nothing else.
// One flat list of rows with section headers: Mode, Teleprompter, Mirror options, Setup doctor. j/k (or h/l)
// move the cursor, Enter runs the row; p, +/-, [ ], n/b, s, m, w, r, t, o, f, c, a are direct keys.
Item {
  id: root

  property var device: null
  property var gato: null
  property bool keyboardBlocked: false
  property string legend: "p play · +/- speed · [ ] font · n/b chapter · s stop · m w r t mode · o screen"

  readonly property var st: root.device ? root.device.status : null
  property int cursor: 0
  property string feedback: ""

  function say(result) {
    root.feedback = (result === undefined || result === "ok") ? "" : "Could not run: " + result
  }

  function autopilotNext(mode) {
    return mode === "off" ? "ask" : (mode === "ask" ? "instant" : "off")
  }

  // Each row: { section, label, value, run }. run returns "ok" or a reason (or nothing).
  readonly property var rows: root.device ? root.buildRows() : []

  function buildRows() {
    var d = root.device
    var list = []
    var meeting = d.autopilotAddress !== "" ? "detected" : ""
    var mode = [
      { label: "Stop", value: Model.modeLabel(d.mode), run: function () { return d.prompterStop() } },
      { label: "Mirror display", value: "", run: function () { return d.prompterMirror() } },
      { label: "Mirror active window", value: "", run: function () { return d.prompterMirrorWindow() } },
      { label: "Mirror meeting window", value: meeting, run: function () { return d.prompterMirrorMeeting() } },
      { label: "Mirror region", value: "", run: function () { return d.prompterRegion() } },
      { label: "Teleprompter", value: "", run: function () { return d.prompterTeleprompter() } },
      { label: d.screenOff ? "Screen on" : "Screen off", value: d.connected ? "" : "not connected",
        run: function () { return d.prompterScreenToggle() } }
    ]
    var chapters = d.scriptModel.chapters.length
    var tele = [
      { label: "Play / pause", value: d.teleprompterPlaying ? "playing" : "paused",
        run: function () { return d.prompterPlayPause() } },
      { label: "Speed", value: d.scrollSpeed + " px/s", run: function () { return d.adjustSpeed(Model.SPEED_STEP) } },
      { label: "Font size", value: Math.round(d.fontScale * 100) + "%", run: function () { return d.adjustFont(0.1) } },
      { label: "Script", value: d.currentScriptName !== "" ? d.currentScriptName : "none",
        run: function () { return d.nextScript() } },
      { label: "Chapter", value: chapters ? (d.teleprompterChapter + 1) + " / " + chapters : "no chapters",
        run: function () { return d.prompterNextChapter() } },
      { label: "Flip the text", value: d.teleprompterFlip ? "on" : "off",
        run: function () { d.setTeleprompterFlip(!d.teleprompterFlip); return "ok" } }
    ]
    var options = [
      { label: "Mirror flip", value: d.profile.flip ? "on" : "off", run: function () { return d.toggleOption("flip") } },
      { label: "Fit or cover", value: d.profile.scaling, run: function () { return d.toggleOption("scaling") } },
      { label: "Show cursor", value: d.profile.showCursor ? "on" : "off", run: function () { return d.toggleOption("cursor") } },
      { label: "Pin source display", value: d.profile.sourceStrategy === "pinned" ? "pinned" : "follows focus",
        run: function () { return d.toggleOption("pin") } },
      { label: "Meeting autopilot", value: Model.autopilotLabel(d.profile.autopilot),
        run: function () { return d.prompterAutopilot(root.autopilotNext(d.profile.autopilot)) } },
      { label: "Microphone also starts it", value: d.profile.micTrigger ? "on" : "off",
        run: function () { return d.toggleOption("micTrigger") } }
    ]
    var doctor = []
    var failures = d.doctorFailures
    for (var i = 0; i < failures.length; i++) {
      var f = failures[i]
      if (f.fix) {
        doctor.push({ label: Model.fixLabel(f.fix), value: f.title,
          run: (function (fixId) { return function () { return d.runFix(fixId) } })(f.fix) })
      } else {
        doctor.push({ label: f.title, value: "fix by hand", run: null })
      }
    }
    doctor.push({ label: "Recheck", value: d.doctorRan ? (failures.length ? failures.length + " to fix" : "all good") : "running",
      run: function () { return d.recheck() } })
    var sections = [["Mode", mode], ["Teleprompter", tele], ["Mirror options", options], ["Setup doctor", doctor]]
    for (var s = 0; s < sections.length; s++) {
      for (var r = 0; r < sections[s][1].length; r++) {
        var row = sections[s][1][r]
        list.push({ section: sections[s][0], label: row.label, value: row.value, run: row.run,
          first: r === 0 })
      }
    }
    return list
  }

  function moveCursor(dx, dy) {
    var n = root.rows.length
    if (n === 0) return
    var step = dy !== 0 ? dy : dx
    root.cursor = Math.max(0, Math.min(n - 1, root.cursor + step))
    root.reveal()
  }

  function activate() {
    var row = root.rows[root.cursor]
    if (!row || typeof row.run !== "function") return
    root.say(row.run())
  }

  // Direct keys. Digits and Tab/Esc are App's; anything else lands here.
  function textKey(t) {
    var d = root.device
    if (!d) return
    var r = null
    switch (t) {
    case "p": r = d.prompterPlayPause(); break
    case "+":
    case "=": r = d.adjustSpeed(Model.SPEED_STEP); break
    case "-": r = d.adjustSpeed(-Model.SPEED_STEP); break
    case "]": r = d.adjustFont(0.1); break
    case "[": r = d.adjustFont(-0.1); break
    case "n": r = d.prompterNextChapter(); break
    case "b": r = d.prompterPrevChapter(); break
    case "s": r = d.prompterStop(); break
    case "m": r = d.prompterMirror(); break
    case "w": r = d.prompterMirrorWindow(); break
    case "r": r = d.prompterRegion(); break
    case "t": r = d.prompterTeleprompter(); break
    case "o": r = d.prompterScreenToggle(); break
    case "f": r = d.prompterFlip(); break
    case "c": r = d.toggleOption("cursor"); break
    case "a": r = d.prompterAutopilot(root.autopilotNext(d.profile.autopilot)); break
    default: return
    }
    root.say(r)
  }

  // Keep the cursor row inside the scroll view.
  function reveal() {
    var item = repeater.itemAt(root.cursor)
    if (!item) return
    var top = item.y
    var bottom = item.y + item.height
    if (top < flick.contentY) flick.contentY = Math.max(0, top - Style.spacing.lg)
    else if (bottom > flick.contentY + flick.height) flick.contentY = bottom - flick.height + Style.spacing.lg
  }

  Flickable {
    id: flick
    anchors.fill: parent
    contentWidth: width
    contentHeight: listColumn.implicitHeight
    clip: true
    boundsBehavior: Flickable.StopAtBounds

    Column {
      id: listColumn
      width: flick.width
      spacing: Style.spacing.xs

      // ---------------------------------------------------------- header
      Text {
        textFormat: Text.PlainText
        text: "Prompter"
        color: Commons.Color.menu.text
        font.family: Style.font.family
        font.pixelSize: Style.font.heading
        font.bold: true
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: root.device !== null
        text: {
          if (!root.device) return ""
          if (!root.device.connected) return "NOT CONNECTED"
          return "ELGATO PROMPTER · " + root.device.prompterName
        }
        color: Commons.Color.muted
        font.family: Style.font.family
        font.pixelSize: Style.font.caption
        font.bold: true
        font.letterSpacing: 1.2
        elide: Text.ElideRight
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
        color: Commons.Color.urgent
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.bodySmall
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: root.device !== null && (root.device.lastError !== "" || root.feedback !== "")
        text: root.feedback !== "" ? root.feedback : (root.device ? root.device.lastError : "")
        color: Commons.Color.urgent
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.bodySmall
        renderType: Text.NativeRendering
      }

      // ---------------------------------------------------------- rows
      Repeater {
        id: repeater
        model: root.rows

        delegate: Column {
          id: rowDelegate
          required property var modelData
          required property int index

          width: listColumn.width
          spacing: Style.spacing.xxs

          Text {
            textFormat: Text.PlainText
            visible: rowDelegate.modelData.first === true
            topPadding: Style.spacing.md
            bottomPadding: Style.spacing.xxs
            text: String(rowDelegate.modelData.section || "").toUpperCase()
            color: Commons.Color.muted
            font.family: Style.font.family
            font.pixelSize: Style.font.caption
            font.bold: true
            font.letterSpacing: 1.2
            renderType: Text.NativeRendering
          }

          Rectangle {
            id: rowBox
            readonly property bool selected: rowDelegate.index === root.cursor
            width: rowDelegate.width
            height: Style.spacing.controlHeight
            radius: Style.cornerRadius
            color: rowBox.selected ? Commons.Color.menu.selectedBackground : "transparent"
            border.width: Style.normalBorderWidth
            border.color: rowBox.selected ? Commons.Color.menu.selectedBorder : "transparent"

            Text {
              textFormat: Text.PlainText
              anchors.left: parent.left
              anchors.leftMargin: Style.spacing.md
              anchors.verticalCenter: parent.verticalCenter
              text: String(rowDelegate.modelData.label || "")
              color: rowBox.selected ? Commons.Color.menu.selectedText : (rowDelegate.modelData.run ? Commons.Color.menu.text : Commons.Color.muted)
              font.family: Style.font.family
              font.pixelSize: Style.font.body
              renderType: Text.NativeRendering
            }

            Text {
              textFormat: Text.PlainText
              anchors.right: parent.right
              anchors.rightMargin: Style.spacing.md
              anchors.verticalCenter: parent.verticalCenter
              text: String(rowDelegate.modelData.value || "")
              color: rowBox.selected ? Commons.Color.menu.selectedText : Commons.Color.muted
              font.family: Style.font.family
              font.pixelSize: Style.font.bodySmall
              renderType: Text.NativeRendering
            }

            MouseArea {
              anchors.fill: parent
              onClicked: {
                root.cursor = rowDelegate.index
                root.activate()
              }
            }
          }
        }
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: root.device === null
        text: "Prompter service not running."
        color: Commons.Color.muted
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }
    }
  }
}
