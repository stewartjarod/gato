import QtQuick
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "CameraModel.js" as Model

// Camera tab (the Facecam, or any V4L2 camera): the off switch, live preview, who has the camera, the camera's
// controls grouped by section, reset. Ported from io.github.phil-bowens.camera-tuning 1.0.0 (MIT, Phil Bowens).
// It talks only to its sub-service (`device`, CameraService). Keys: j/k move, h/l adjust, Enter activates,
// p previews, x resets the selected control to its default.
Item {
  id: root

  property var device: null
  property var gato: null
  property bool keyboardBlocked: false
  property string legend: "j/k move · h/l adjust · Enter toggle · p preview · x reset control"

  readonly property bool present: root.device ? root.device.present === true : false
  readonly property bool off: root.device ? root.device.off === true : false
  readonly property var st: root.device ? root.device.status : null
  readonly property var controls: root.device && root.device.controls ? root.device.controls : []
  readonly property var cameras: root.device && root.device.cameras ? root.device.cameras : []
  readonly property string structureKey: root.device && root.device.structureKey ? root.device.structureKey : ""
  readonly property string cameraName: root.device && root.device.cameraName ? root.device.cameraName : "Facecam"
  readonly property string userName: root.device && root.device.users && root.device.users.length > 0
    ? root.device.users[0].name + (root.device.users[0].window ? " · " + root.device.users[0].window : "") : ""

  property bool previewing: false
  property string cursorKey: "power"
  property bool cursorActive: false
  property var _rows: ({})
  property var _sections: []

  // Theme for PanelSlider (it reads foreground and background from `bar`).
  QtObject {
    id: barTheme
    property color foreground: Commons.Color.foreground
    property color background: Commons.Color.background
  }

  // The sections are rebuilt only when the set of controls changes. Values change on every drag, and a rebuilt
  // Repeater would drop the slider being dragged.
  onStructureKeyChanged: root.syncSections()
  Component.onCompleted: root.syncSections()

  function syncSections() {
    root._sections = Model.sections(root.controls)
  }

  function controlNamed(name) {
    for (var i = 0; i < root.controls.length; i++)
      if (root.controls[i].name === name) return root.controls[i]
    return null
  }

  function cursorKeys() {
    var keys = ["power"]
    if (root.present) keys.push("preview", "reset")
    if (root.cameras.length > 1)
      for (var c = 0; c < root.cameras.length; c++) keys.push("camera:" + root.cameras[c].id)
    for (var s = 0; s < root._sections.length; s++) {
      var list = root._sections[s].controls
      for (var i = 0; i < list.length; i++) {
        var live = root.controlNamed(list[i].name)
        if (live && Model.isEditable(live)) keys.push("control:" + live.name)
      }
    }
    return keys
  }

  function setCursor(key) {
    root.cursorActive = true
    root.cursorKey = key
  }

  function ensureCursorVisible() {
    var item = Model.has(root._rows, root.cursorKey) ? root._rows[root.cursorKey] : null
    if (!item) return
    var top = item.mapToItem(body, 0, 0).y
    if (top < flick.contentY) flick.contentY = Math.max(0, top - Style.spacing.lg)
    else if (top + item.height > flick.contentY + flick.height) flick.contentY = top + item.height - flick.height
  }

  // j/k (dy) move the cursor; h/l (dx) adjust the selected control.
  function moveCursor(dx, dy) {
    if (dx !== 0) root.adjust(dx > 0 ? 1 : -1)
    if (dy !== 0) {
      var keys = root.cursorKeys()
      if (keys.length === 0) return
      var index = keys.indexOf(root.cursorKey)
      if (index < 0) index = dy > 0 ? -1 : keys.length
      root.cursorKey = keys[Math.max(0, Math.min(keys.length - 1, index + (dy > 0 ? 1 : -1)))]
      root.cursorActive = true
      Qt.callLater(root.ensureCursorVisible)
    }
  }

  function setValue(ctrl, value) {
    if (root.device && ctrl) root.device.setControl(ctrl.name, value)
  }

  function adjust(delta) {
    if (root.cursorKey.indexOf("control:") !== 0) return
    var ctrl = root.controlNamed(root.cursorKey.slice(8))
    if (!ctrl || !Model.isEditable(ctrl)) return
    if (ctrl.type === "bool") root.setValue(ctrl, delta > 0 ? 1 : 0)
    else if (ctrl.type === "menu" || ctrl.type === "intmenu") root.setValue(ctrl, Model.menuStep(ctrl, delta))
    else root.setValue(ctrl, Model.clampValue(ctrl, ctrl.value + delta * Model.keyStep(ctrl)))
  }

  function activate() {
    root.cursorActive = true
    var key = root.cursorKey
    if (key === "power") root.togglePower()
    else if (key === "preview") root.togglePreview()
    else if (key === "reset") { if (root.device) root.device.cameraReset() }
    else if (key.indexOf("camera:") === 0) { if (root.device) root.device.selectCamera(key.slice(7)) }
    else if (key.indexOf("control:") === 0) {
      var ctrl = root.controlNamed(key.slice(8))
      if (!ctrl || !Model.isEditable(ctrl)) return
      if (ctrl.type === "bool") root.setValue(ctrl, ctrl.value ? 0 : 1)
      else if (ctrl.type === "menu" || ctrl.type === "intmenu") root.setValue(ctrl, Model.menuStep(ctrl, 1))
    }
  }

  function deleteSelected() {
    if (root.cursorKey.indexOf("control:") !== 0 || !root.device) return
    root.device.resetControl(root.cursorKey.slice(8))
  }

  // Any other single character: p toggles the preview.
  function textKey(t) {
    if (t === "p") root.togglePreview()
  }

  function togglePower() {
    if (root.device) root.device.cameraToggle()
  }

  function togglePreview() {
    if (root.present) root.previewing = !root.previewing
  }

  Component {
    id: previewComponent
    CameraPreview {
      width: parent ? parent.width : 0
      height: parent ? parent.height : 0
      device: root.device ? root.device.cameraDevice : ""
      cameraName: root.cameraName
    }
  }

  Flickable {
    id: flick
    anchors.fill: parent
    contentWidth: width
    contentHeight: body.implicitHeight
    clip: true
    boundsBehavior: Flickable.StopAtBounds

    Column {
      id: body
      width: flick.width
      spacing: Style.spacing.sm

      Text {
        textFormat: Text.PlainText
        width: parent.width
        text: root.cameraName
        color: Commons.Color.menu.text
        elide: Text.ElideRight
        font.family: Style.font.family
        font.pixelSize: Style.font.heading
        font.bold: true
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: root.st !== null
        text: root.st ? root.st.summary : ""
        color: root.st && root.st.state === "degraded" ? Commons.Color.urgent : Commons.Color.muted
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: root.st !== null && root.st.problem !== ""
        text: root.st ? root.st.problem : ""
        color: Commons.Color.urgent
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: root.st !== null && root.st.fix !== ""
        text: root.st ? root.st.fix : ""
        color: Commons.Color.menu.text
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.body
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: root.device !== null && root.device.lastError !== ""
        text: root.device ? root.device.lastError : ""
        color: Commons.Color.urgent
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.bodySmall
        renderType: Text.NativeRendering
      }

      CameraRow {
        id: powerRow
        rowKey: "power"
        registry: root._rows
        label: "Camera"
        hot: root.cursorActive && root.cursorKey === rowKey
        onActivated: root.activate()
        onHovered: root.setCursor(rowKey)

        ToggleSwitch {
          anchors.right: parent.right
          anchors.verticalCenter: parent.verticalCenter
          checked: root.present
          interactive: root.present || root.off
          hasCursor: powerRow.hot
          onToggled: root.togglePower()
        }
      }

      CameraRow {
        id: previewRow
        rowKey: "preview"
        registry: root._rows
        label: "Live preview"
        visible: root.present
        hot: root.cursorActive && root.cursorKey === rowKey
        onActivated: root.activate()
        onHovered: root.setCursor(rowKey)

        ToggleSwitch {
          anchors.right: parent.right
          anchors.verticalCenter: parent.verticalCenter
          checked: root.previewing
          hasCursor: previewRow.hot
          onToggled: root.togglePreview()
        }
      }

      CameraRow {
        id: whoRow
        label: "In use by"
        dim: true

        Text {
          textFormat: Text.PlainText
          anchors.right: parent.right
          anchors.verticalCenter: parent.verticalCenter
          width: parent.width
          horizontalAlignment: Text.AlignRight
          elide: Text.ElideRight
          text: root.userName !== "" ? root.userName : (root.present ? "Nobody" : "No camera")
          color: Commons.Color.menu.text
          font.family: Style.font.family
          font.pixelSize: Style.font.body
          renderType: Text.NativeRendering
        }
      }

      CameraRow {
        id: resetRow
        rowKey: "reset"
        registry: root._rows
        label: "Reset to defaults"
        visible: root.present
        hot: root.cursorActive && root.cursorKey === rowKey
        onActivated: root.activate()
        onHovered: root.setCursor(rowKey)

        Text {
          textFormat: Text.PlainText
          anchors.right: parent.right
          anchors.verticalCenter: parent.verticalCenter
          text: "Enter"
          color: Commons.Color.muted
          font.family: Style.font.family
          font.pixelSize: Style.font.bodySmall
          renderType: Text.NativeRendering
        }
      }

      Repeater {
        model: root.cameras.length > 1 ? root.cameras : []

        delegate: CameraRow {
          id: camRow
          required property var modelData
          rowKey: "camera:" + modelData.id
          registry: root._rows
          label: modelData.name
          hot: root.cursorActive && root.cursorKey === rowKey
          onActivated: root.activate()
          onHovered: root.setCursor(rowKey)

          Text {
            textFormat: Text.PlainText
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            text: root.device && root.device.selectedId === camRow.modelData.id ? "Shown" : ""
            color: Commons.Color.muted
            font.family: Style.font.family
            font.pixelSize: Style.font.bodySmall
            renderType: Text.NativeRendering
          }
        }
      }

      // The live frame: loaded only while the preview is on and the camera is there.
      Loader {
        id: previewLoader
        width: body.width
        height: active ? Math.round(width * 9 / 16) : 0
        active: root.previewing && root.present
        sourceComponent: previewComponent
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: root.device !== null && root.device.unreadable > 0
        text: root.device ? root.device.unreadable + " control(s) the camera could not read are not shown." : ""
        color: Commons.Color.muted
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.bodySmall
        renderType: Text.NativeRendering
      }

      Text {
        textFormat: Text.PlainText
        width: parent.width
        visible: root.device !== null && root.device.controlsTruncated
        text: "The camera's list was cut short; some controls are not shown."
        color: Commons.Color.muted
        wrapMode: Text.WordWrap
        font.family: Style.font.family
        font.pixelSize: Style.font.bodySmall
        renderType: Text.NativeRendering
      }

      Repeater {
        model: root._sections

        delegate: Column {
          id: section
          required property var modelData
          width: body.width
          spacing: Style.spacing.sm

          // A Column positions its children, so the indent sits inside a wrapper.
          Item {
            width: section.width
            height: sectionTitle.implicitHeight + Style.spacing.sm

            Text {
              textFormat: Text.PlainText
              id: sectionTitle
              anchors.left: parent.left
              anchors.leftMargin: Style.spacing.lg
              anchors.bottom: parent.bottom
              text: section.modelData.title
              color: Commons.Color.muted
              font.family: Style.font.family
              font.pixelSize: Style.font.caption
              font.letterSpacing: 1
              renderType: Text.NativeRendering
            }
          }

          Repeater {
            model: section.modelData.controls

            delegate: CameraRow {
              id: crow
              required property var modelData
              readonly property var ctrl: root.controlNamed(modelData.name)
              readonly property bool editable: !!ctrl && Model.isEditable(ctrl)
              rowKey: "control:" + modelData.name
              registry: root._rows
              label: Model.label(modelData.name)
              dim: !editable
              hot: root.cursorActive && root.cursorKey === rowKey
              onActivated: root.activate()
              onHovered: root.setCursor(rowKey)

              // Switch (bool)
              ToggleSwitch {
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                visible: !!crow.ctrl && crow.ctrl.type === "bool"
                checked: !!crow.ctrl && !!crow.ctrl.value
                interactive: crow.editable
                hasCursor: crow.hot
                onToggled: root.setValue(crow.ctrl, crow.ctrl.value ? 0 : 1)
              }

              // Menu: the value, with arrows when it can be stepped.
              Text {
                textFormat: Text.PlainText
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                visible: !!crow.ctrl && (crow.ctrl.type === "menu" || crow.ctrl.type === "intmenu")
                text: crow.ctrl ? (crow.editable ? "‹  " + Model.valueText(crow.ctrl) + "  ›" : Model.valueText(crow.ctrl)) : ""
                color: crow.editable ? Commons.Color.menu.text : Commons.Color.muted
                elide: Text.ElideRight
                width: parent.width
                horizontalAlignment: Text.AlignRight
                font.family: Style.font.family
                font.pixelSize: Style.font.body
                renderType: Text.NativeRendering
              }

              // Range (int): a slider and its value.
              PanelSlider {
                anchors.left: parent.left
                anchors.right: valueLabel.left
                anchors.rightMargin: Style.spacing.sm
                anchors.verticalCenter: parent.verticalCenter
                visible: !!crow.ctrl && crow.ctrl.type === "int" && crow.editable
                bar: barTheme
                integer: true
                minimum: crow.ctrl ? crow.ctrl.min : 0
                maximum: crow.ctrl ? crow.ctrl.max : 1
                step: crow.ctrl ? crow.ctrl.step : 1
                value: crow.ctrl ? crow.ctrl.value : 0
                tickCount: 0
                onMoved: function(v) { root.setValue(crow.ctrl, Model.clampValue(crow.ctrl, v)) }
              }

              Text {
                textFormat: Text.PlainText
                id: valueLabel
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                visible: !!crow.ctrl && crow.ctrl.type === "int"
                text: crow.ctrl ? String(crow.ctrl.value) : ""
                color: crow.editable ? Commons.Color.menu.text : Commons.Color.muted
                width: Math.round(parent.width * 0.2)
                horizontalAlignment: Text.AlignRight
                font.family: Style.font.family
                font.pixelSize: Style.font.body
                renderType: Text.NativeRendering
              }
            }
          }
        }
      }

      Item { width: 1; height: Style.spacing.lg }
    }
  }
}
