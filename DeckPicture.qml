import QtQuick
import qs.Commons
import qs.Commons as Commons

// A picture of one Stream Deck model with the selected page drawn on it. Sized from the model layout (keys grid,
// dials, strip segments, pedals). Clicking a slot reports it; the tab decides what a click does.
Item {
  id: root

  property var layout: null        // Model.layoutFor(kind)
  property var page: null          // the normalised page being edited
  property int pageIndex: 0
  property var cursor: null        // { control, index }
  property var grab: null          // { src: { page, control, index }, copy }
  signal pick(string control, int index)

  readonly property int cols: root.layout && root.layout.cols ? root.layout.cols : 1
  readonly property real gap: Style.spacing.sm
  readonly property real cellSize: Math.max(Style.space(24), Math.min(Style.space(96), (root.width - root.gap * (root.cols - 1)) / root.cols))
  readonly property bool hasKeys: !!root.layout && root.layout.keys > 0
  readonly property int dialCount: root.layout ? root.layout.dials : 0
  readonly property int pedalCount: root.layout ? root.layout.pedals : 0
  readonly property var strip: root.layout ? root.layout.strip : null

  implicitWidth: root.width
  implicitHeight: body.implicitHeight

  function slotOf(control, index) {
    if (!root.page || !root.page[control]) return null
    return root.page[control][String(index)] || null
  }

  function isCursor(control, index) {
    return !!root.cursor && root.cursor.control === control && root.cursor.index === index
  }

  function isGrab(control, index) {
    var g = root.grab
    return !!g && g.src.page === root.pageIndex && g.src.control === control && g.src.index === index
  }

  // First glyph of the first `glyph:` candidate, or "".
  function glyphOf(s) {
    if (!s || !s.icon) return ""
    var parts = String(s.icon).split("|")
    for (var i = 0; i < parts.length; i++) {
      var c = parts[i].trim()
      if (c.indexOf("glyph:") === 0) {
        var g = c.slice(6)
        return g.length ? Array.from(g)[0] : ""
      }
    }
    return ""
  }

  Column {
    id: body
    width: root.width
    spacing: Style.spacing.lg

    Grid {
      id: keyGrid
      visible: root.hasKeys
      columns: root.cols
      spacing: root.gap

      Repeater {
        model: root.hasKeys ? root.layout.keys : 0

        Rectangle {
          id: keyCell
          required property int index
          readonly property var s: root.slotOf("keys", keyCell.index)
          width: root.cellSize
          height: root.cellSize
          radius: Style.cornerRadius
          // theme-ok: a colour the user set on this key in deck.json (data, not chrome)
          color: keyCell.s && keyCell.s.color ? keyCell.s.color : Util.alpha(Commons.Color.foreground, 0.06)
          border.width: root.isCursor("keys", keyCell.index) ? Style.space(2) : Style.normalBorderWidth
          border.color: root.isCursor("keys", keyCell.index) ? Commons.Color.accent
            : (root.isGrab("keys", keyCell.index) ? Commons.Color.urgent : Util.alpha(Commons.Color.foreground, Style.normalBorderAlpha))

          Text {
            textFormat: Text.PlainText
            anchors.fill: parent
            anchors.margins: Style.spacing.xs
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
            wrapMode: Text.WordWrap
            elide: Text.ElideRight
            maximumLineCount: 3
            text: keyCell.s ? (root.glyphOf(keyCell.s) && !keyCell.s.label ? root.glyphOf(keyCell.s) : (keyCell.s.label || "")) : String(keyCell.index + 1)
            color: keyCell.s ? Commons.Color.foreground : Util.alpha(Commons.Color.foreground, 0.3)
            font.family: Style.font.family
            font.pixelSize: keyCell.s && root.glyphOf(keyCell.s) && !keyCell.s.label ? Style.font.displayLarge : Style.font.caption
            renderType: Text.NativeRendering
          }

          MouseArea {
            anchors.fill: parent
            onClicked: root.pick("keys", keyCell.index)
          }
        }
      }
    }

    Row {
      id: dialRow
      visible: root.dialCount > 0
      spacing: root.gap

      Repeater {
        model: root.dialCount

        Rectangle {
          id: dialCell
          required property int index
          readonly property var s: root.slotOf("dials", dialCell.index)
          width: root.cellSize * 0.8
          height: root.cellSize * 0.8
          radius: width / 2
          color: Util.alpha(Commons.Color.foreground, 0.06)
          border.width: root.isCursor("dials", dialCell.index) ? Style.space(2) : Style.normalBorderWidth
          border.color: root.isCursor("dials", dialCell.index) ? Commons.Color.accent : Util.alpha(Commons.Color.foreground, Style.normalBorderAlpha)

          Text {
            textFormat: Text.PlainText
            anchors.centerIn: parent
            width: parent.width - Style.spacing.xs * 2
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.WordWrap
            elide: Text.ElideRight
            text: dialCell.s && dialCell.s.label ? dialCell.s.label : "D" + (dialCell.index + 1)
            color: dialCell.s ? Commons.Color.foreground : Util.alpha(Commons.Color.foreground, 0.3)
            font.family: Style.font.family
            font.pixelSize: Style.font.caption
            renderType: Text.NativeRendering
          }

          MouseArea {
            anchors.fill: parent
            onClicked: root.pick("dials", dialCell.index)
          }
        }
      }
    }

    Row {
      id: stripRow
      visible: !!root.strip
      width: root.width
      spacing: root.gap

      Repeater {
        model: root.strip ? root.strip.segments : 0

        Rectangle {
          id: segCell
          required property int index
          readonly property var s: root.slotOf("strip", segCell.index)
          width: root.strip ? (stripRow.width - root.gap * (root.strip.segments - 1)) / root.strip.segments : 0
          height: Style.space(28)
          radius: Style.cornerRadius
          color: Util.alpha(Commons.Color.foreground, 0.06)
          border.width: root.isCursor("strip", segCell.index) ? Style.space(2) : Style.normalBorderWidth
          border.color: root.isCursor("strip", segCell.index) ? Commons.Color.accent : Util.alpha(Commons.Color.foreground, Style.normalBorderAlpha)

          Text {
            textFormat: Text.PlainText
            anchors.centerIn: parent
            width: parent.width - Style.spacing.xs * 2
            horizontalAlignment: Text.AlignHCenter
            elide: Text.ElideRight
            text: segCell.s && segCell.s.label ? segCell.s.label : "S" + (segCell.index + 1)
            color: segCell.s ? Commons.Color.foreground : Util.alpha(Commons.Color.foreground, 0.3)
            font.family: Style.font.family
            font.pixelSize: Style.font.caption
            renderType: Text.NativeRendering
          }

          MouseArea {
            anchors.fill: parent
            onClicked: root.pick("strip", segCell.index)
          }
        }
      }
    }

    Row {
      id: pedalRow
      visible: root.pedalCount > 0
      spacing: root.gap * 3

      Repeater {
        model: root.pedalCount

        Rectangle {
          id: pedalCell
          required property int index
          readonly property var s: root.slotOf("pedals", pedalCell.index)
          width: root.cellSize * 1.2
          height: root.cellSize * 0.6
          radius: Style.cornerRadius
          color: Util.alpha(Commons.Color.foreground, 0.06)
          border.width: root.isCursor("pedals", pedalCell.index) ? Style.space(2) : Style.normalBorderWidth
          border.color: root.isCursor("pedals", pedalCell.index) ? Commons.Color.accent : Util.alpha(Commons.Color.foreground, Style.normalBorderAlpha)

          Text {
            textFormat: Text.PlainText
            anchors.centerIn: parent
            text: pedalCell.s && pedalCell.s.press ? "P" + (pedalCell.index + 1) : "Pedal " + (pedalCell.index + 1)
            color: pedalCell.s ? Commons.Color.foreground : Util.alpha(Commons.Color.foreground, 0.3)
            font.family: Style.font.family
            font.pixelSize: Style.font.caption
            renderType: Text.NativeRendering
          }

          MouseArea {
            anchors.fill: parent
            onClicked: root.pick("pedals", pedalCell.index)
          }
        }
      }
    }
  }
}
