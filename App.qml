import Quickshell
import Quickshell.Wayland
import QtQuick
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "GatoModel.js" as Model

// Gato full app: a shell-hosted panel (manifest kind "panel", keepLoaded). The host calls
// open(payloadJson) / close(), reads `opened`, and injects `shell` and `service`. The window is our own
// layer-shell surface (Overlay layer, ExclusionMode.Ignore). Keyboard focus is OnDemand, never Exclusive:
// an exclusive overlay takes every key from every other app (AGENTS.md, DESIGN.md Decisions).
// Tabs are Loaders of their own files; they talk only to their device (see docs/INTERFACES.md).
Item {
  id: root

  readonly property string selfId: "stewartjarod.gato"

  property bool opened: false
  property var shell: null
  property var service: null

  // Current tab key (Model.TABS). The sidebar and the tab Loader follow it.
  property string tab: "overview"
  // The loaded tab, typed as var so the tab-specific properties resolve at run time.
  readonly property var tabItem: tabLoader.item

  readonly property int tabPos: Math.max(0, Model.tabIndex(root.tab))
  readonly property string legend: Model.APP_LEGEND
    + (tabLoader.item && tabLoader.item.legend ? "  ·  " + tabLoader.item.legend : "")

  // The shell summons a panel that was requested before this item existed (after a plugin reload).
  onShellChanged: {
    if (!root.opened && root.shell && root.shell.openPanelIds
        && root.shell.openPanelIds[root.selfId] === true)
      root.open("{}")
  }
  onServiceChanged: root.injectTab()

  function deviceFor(key) {
    if (!root.service) return null
    return root.service.peers[key] || null
  }

  // Tabs get their device and, for the overview, the Service. Re-run after every load.
  function injectTab() {
    var item = root.tabItem
    if (!item) return
    if ("device" in item) item.device = root.deviceFor(root.tab)
    if ("gato" in item) item.gato = root.service
  }

  function announce() {
    if (root.service && typeof root.service.setAppState === "function")
      root.service.setAppState(root.opened, root.tab)
  }

  function setTab(key) {
    var next = Model.tabKey(key)
    if (!next) return
    root.tab = next
    root.announce()
  }

  function focusKeys() { if (root.opened) keys.forceActiveFocus() }

  // Host contract. Payload: {"tab":"deck"} selects a tab; anything else opens the last tab.
  function open(payloadJson) {
    if (!root.service && root.shell && typeof root.shell.serviceFor === "function")
      root.service = root.shell.serviceFor(root.selfId)
    var requested = Model.parsePayload(payloadJson).tab
    var remembered = root.service ? root.service.lastTab : ""
    root.tab = requested || Model.tabKey(remembered) || "overview"
    root.opened = true
    root.announce()
    Qt.callLater(root.focusKeys)
  }

  function close() {
    if (!root.opened) return
    root.opened = false
    root.announce()
    if (root.shell && typeof root.shell.hide === "function") root.shell.hide(root.selfId)
  }

  function toggle() {
    if (root.opened) root.close()
    else root.open("{}")
  }

  PanelWindow {
    id: win
    visible: root.opened
    anchors { top: true; bottom: true; left: true; right: true }
    color: "transparent"
    exclusionMode: ExclusionMode.Ignore
    WlrLayershell.namespace: "stewartjarod-gato"
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: root.opened ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None

    // Backdrop: click outside the card to close.
    Rectangle {
      anchors.fill: parent
      color: Util.alpha(Commons.Color.background, 0.35)
    }
    MouseArea {
      anchors.fill: parent
      onClicked: root.close()
    }

    Rectangle {
      id: card
      anchors.centerIn: parent
      width: Math.min(Style.space(1280), parent.width - Style.space(48))
      height: Math.min(Style.space(800), parent.height - Style.space(48))
      radius: Style.cornerRadius
      color: Commons.Color.menu.background
      border.width: Style.normalBorderWidth
      border.color: Commons.Color.menu.border

      // Swallow clicks on the card so they do not reach the backdrop.
      MouseArea { anchors.fill: parent }

      PanelKeyCatcher {
        id: keys
        anchors.fill: parent
        blocked: tabLoader.item ? tabLoader.item.keyboardBlocked === true : false
        // A tab's text field takes focus while editing; give it back when the field goes away.
        onBlockedChanged: if (!blocked) root.focusKeys()
        onCloseRequested: root.close()
        onTabRequested: function(direction) { root.setTab(Model.cycleTab(root.tab, direction)) }
        onMoveRequested: function(dx, dy) {
          if (tabLoader.item && typeof tabLoader.item.moveCursor === "function") tabLoader.item.moveCursor(dx, dy)
        }
        onActivateRequested: {
          if (tabLoader.item && typeof tabLoader.item.activate === "function") tabLoader.item.activate()
        }
        onDeleteRequested: {
          if (tabLoader.item && typeof tabLoader.item.deleteSelected === "function") tabLoader.item.deleteSelected()
        }
        onTextKey: function(text) {
          var digit = Model.digitTab(text)
          if (digit) {
            root.setTab(digit)
            return
          }
          if (tabLoader.item && typeof tabLoader.item.textKey === "function") tabLoader.item.textKey(text)
        }

        // Sidebar
        Rectangle {
          id: sidebar
          anchors.left: parent.left
          anchors.top: parent.top
          anchors.bottom: footer.top
          anchors.margins: Style.spacing.panelPadding
          width: Style.space(200)
          color: "transparent"

          Column {
            anchors.left: parent.left
            anchors.right: parent.right
            spacing: Style.spacing.xs

            Text {
              textFormat: Text.PlainText
              text: "Gato"
              color: Commons.Color.menu.text
              font.family: Style.font.family
              font.pixelSize: Style.font.title
              font.bold: true
              bottomPadding: Style.spacing.sm
              renderType: Text.NativeRendering
            }

            Repeater {
              model: Model.TABS
              delegate: Rectangle {
                required property var modelData
                required property int index
                width: sidebar.width
                height: Style.spacing.controlHeight
                radius: Style.cornerRadius
                color: index === root.tabPos ? Commons.Color.menu.selectedBackground : "transparent"
                border.width: index === root.tabPos ? Style.normalBorderWidth : 0
                border.color: Commons.Color.menu.selectedBorder

                Text {
                  textFormat: Text.PlainText
                  anchors.left: parent.left
                  anchors.leftMargin: Style.spacing.controlPaddingX
                  anchors.verticalCenter: parent.verticalCenter
                  text: modelData.label
                  color: index === root.tabPos ? Commons.Color.menu.selectedText : Commons.Color.menu.text
                  font.family: Style.font.family
                  font.pixelSize: Style.font.body
                  renderType: Text.NativeRendering
                }
                Text {
                  textFormat: Text.PlainText
                  anchors.right: parent.right
                  anchors.rightMargin: Style.spacing.controlPaddingX
                  anchors.verticalCenter: parent.verticalCenter
                  text: String(index + 1)
                  color: Commons.Color.muted
                  font.family: Style.font.family
                  font.pixelSize: Style.font.caption
                  renderType: Text.NativeRendering
                }
                MouseArea {
                  anchors.fill: parent
                  onClicked: root.setTab(modelData.key)
                }
              }
            }
          }
        }

        // Tab content: one Loader, one file per tab.
        Loader {
          id: tabLoader
          anchors.left: sidebar.right
          anchors.right: parent.right
          anchors.top: parent.top
          anchors.bottom: footer.top
          anchors.margins: Style.spacing.panelPadding
          anchors.leftMargin: Style.spacing.panelGap
          source: Model.tabFile(root.tab)
          onLoaded: root.injectTab()
        }

        // Key legend
        Text {
          textFormat: Text.PlainText
          id: footer
          anchors.left: parent.left
          anchors.right: parent.right
          anchors.bottom: parent.bottom
          anchors.margins: Style.spacing.panelPadding
          text: root.legend
          color: Commons.Color.muted
          elide: Text.ElideRight
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
          renderType: Text.NativeRendering
        }
      }
    }
  }
}
