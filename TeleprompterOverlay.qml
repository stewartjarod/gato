import QtQuick
import Quickshell
import Quickshell.Wayland
import qs.Commons
import qs.Commons as Commons
import "PrompterModel.js" as Model

// Ported from io.github.dominicboettger.prompter 0.9.3 (MIT, Dominic Boettger)
// Fullscreen teleprompter on the Prompter's own output. The layer-shell surface takes no keyboard focus, so the
// app keeps every key. All control state (script, speed, playing, chapter, flip) lives on PrompterService; this
// window only renders it.
PanelWindow {
  id: overlay

  required property var service

  readonly property var prompterScreen: {
    var screens = Quickshell.screens || []
    for (var i = 0; i < screens.length; i++) {
      if (String(screens[i].name) === overlay.service.prompterName) return screens[i]
    }
    return null
  }

  screen: prompterScreen
  visible: prompterScreen !== null
  anchors { top: true; bottom: true; left: true; right: true }
  color: "transparent"
  WlrLayershell.namespace: "gato-prompter"
  WlrLayershell.layer: WlrLayer.Overlay
  WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
  exclusionMode: ExclusionMode.Ignore

  readonly property real eyelineY: height * overlay.service.eyelinePosition
  readonly property real baseFontSize: Math.round(30 * overlay.service.fontScale)
  property int countdown: 0

  function chapterY(index) {
    var item = chapterRepeater.itemAt(index)
    return item ? item.y : 0
  }

  function jumpToChapter(index) {
    scroller.contentY = Math.max(0, Math.min(overlay.chapterY(index), scroller.contentHeight - scroller.height))
  }

  Connections {
    target: overlay.service
    function onTeleprompterChapterChanged() { overlay.jumpToChapter(overlay.service.teleprompterChapter) }
    function onTeleprompterPlayingChanged() {
      if (overlay.service.teleprompterPlaying && scroller.contentY <= 1) overlay.countdown = 3
    }
    function onCurrentScriptTextChanged() {
      scroller.contentY = 0
      overlay.service.teleprompterChapter = 0
    }
  }

  Timer {
    interval: 1000
    running: overlay.countdown > 0
    repeat: true
    onTriggered: overlay.countdown -= 1
  }

  // Scroll driver: a fixed cadence, speed in logical pixels per second. Runs only while playing.
  Timer {
    interval: 16
    running: overlay.service.teleprompterPlaying && overlay.countdown === 0
    repeat: true
    onTriggered: {
      var max = Math.max(0, scroller.contentHeight - scroller.height)
      var next = scroller.contentY + overlay.service.scrollSpeed * (interval / 1000)
      if (next >= max) {
        scroller.contentY = max
        overlay.service.teleprompterEnded()
      } else {
        scroller.contentY = next
      }
    }
  }

  Rectangle {
    anchors.fill: parent
    color: Commons.Color.background

    // The beam splitter shows a mirrored image: flip the whole content so the text reads through the glass.
    transform: Scale {
      xScale: overlay.service.teleprompterFlip ? -1 : 1
      origin.x: overlay.width / 2
    }

    Flickable {
      id: scroller
      anchors.fill: parent
      contentWidth: width
      contentHeight: scriptColumn.implicitHeight
      interactive: false
      clip: true

      Column {
        id: scriptColumn
        width: scroller.width
        // Text enters at the eyeline and the last line can scroll up to it.
        topPadding: overlay.eyelineY
        bottomPadding: overlay.height - overlay.eyelineY
        spacing: Math.round(overlay.baseFontSize * 0.8)

        Repeater {
          id: chapterRepeater
          model: overlay.service.scriptModel.chapters
          delegate: Column {
            width: scriptColumn.width
            spacing: Math.round(overlay.baseFontSize * 0.3)

            Text {
              textFormat: Text.PlainText
              visible: String(modelData.title || "") !== ""
              width: parent.width
              leftPadding: Math.round(overlay.width * 0.06)
              rightPadding: leftPadding
              text: String(modelData.title || "")
              color: Commons.Color.accent
              font.family: Style.font.family
              font.pixelSize: Math.round(overlay.baseFontSize * 0.7)
              font.bold: true
              font.letterSpacing: 1.5
              wrapMode: Text.WordWrap
            }

            Text {
              textFormat: Text.PlainText
              width: parent.width
              leftPadding: Math.round(overlay.width * 0.06)
              rightPadding: leftPadding
              text: String(modelData.text || "")
              color: Commons.Color.foreground
              font.family: Style.font.family
              font.pixelSize: overlay.baseFontSize
              font.bold: true
              lineHeight: 1.25
              wrapMode: Text.WordWrap
            }
          }
        }
      }
    }

    // Fade everything above the reading zone so the eye stays anchored.
    Rectangle {
      anchors.top: parent.top
      anchors.left: parent.left
      anchors.right: parent.right
      height: Math.max(0, overlay.eyelineY - overlay.baseFontSize)
      gradient: Gradient {
        GradientStop { position: 0.0; color: Commons.Color.background }
        GradientStop { position: 1.0; color: Qt.alpha(Commons.Color.background, 0) }
      }
    }

    Rectangle {
      anchors.bottom: parent.bottom
      anchors.left: parent.left
      anchors.right: parent.right
      height: overlay.height * 0.35
      gradient: Gradient {
        GradientStop { position: 0.0; color: Qt.alpha(Commons.Color.background, 0) }
        GradientStop { position: 1.0; color: Commons.Color.background }
      }
    }

    // Eyeline marker
    Text {
      textFormat: Text.PlainText
      x: Math.round(overlay.width * 0.012)
      y: overlay.eyelineY - height / 2
      text: "󰍟"
      color: Commons.Color.accent
      font.family: Style.font.family
      font.pixelSize: Math.round(overlay.baseFontSize * 0.8)
    }

    // Progress and remaining time
    Text {
      textFormat: Text.PlainText
      anchors.right: parent.right
      anchors.bottom: parent.bottom
      anchors.margins: Math.round(overlay.height * 0.02)
      text: {
        var max = Math.max(1, scroller.contentHeight - scroller.height)
        var pct = Math.round(Math.min(1, scroller.contentY / max) * 100)
        var remaining = Model.remainingSeconds(max - scroller.contentY, overlay.service.scrollSpeed)
        return pct + "% · " + (remaining < 0 ? "–" : Model.formatDuration(remaining))
      }
      color: Qt.darker(Commons.Color.foreground, 1.6)
      font.family: Style.font.family
      font.pixelSize: Math.round(overlay.baseFontSize * 0.45)
    }

    // Countdown before the scroll starts
    Rectangle {
      visible: overlay.countdown > 0
      anchors.fill: parent
      color: Qt.alpha(Commons.Color.background, 0.85)

      Text {
        textFormat: Text.PlainText
        anchors.centerIn: parent
        text: String(overlay.countdown)
        color: Commons.Color.accent
        font.family: Style.font.family
        font.pixelSize: Math.round(overlay.height * 0.5)
        font.bold: true
      }
    }

    // Idle hint while stopped at the top
    Text {
      textFormat: Text.PlainText
      visible: !overlay.service.teleprompterPlaying && scroller.contentY <= 1 && overlay.countdown === 0
      anchors.horizontalCenter: parent.horizontalCenter
      anchors.bottom: parent.bottom
      anchors.bottomMargin: Math.round(overlay.height * 0.04)
      text: "Press play in the Gato Prompter tab"
      color: Qt.darker(Commons.Color.foreground, 1.8)
      font.family: Style.font.family
      font.pixelSize: Math.round(overlay.baseFontSize * 0.4)
    }
  }
}
