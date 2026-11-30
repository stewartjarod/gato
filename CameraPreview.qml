import QtQuick
import QtMultimedia
import qs.Commons

// Live frame from the Facecam, drawn by the shell through Qt Multimedia. Loaded by CameraTab only while the
// tab is open and the preview is on; destroying this item stops the stream.
// Ported from io.github.phil-bowens.camera-tuning 1.0.0 (MIT, Phil Bowens): Preview.qml.
Item {
  id: root

  property string device: ""
  property string cameraName: ""

  // Qt did not offer the camera under its device node or its name: no picture, never another camera.
  property bool missing: false
  readonly property bool failed: missing || camera.error !== Camera.NoError
  readonly property string problem: missing ? "No picture: the camera is not offered to Qt Multimedia"
    : failed
      ? (/in use|busy/i.test(String(camera.errorString || ""))
        ? "Another app has the camera" : "No picture: " + camera.errorString)
      : ""

  // True once a frame has been drawn.
  property bool hasFrame: false

  function pickDevice() {
    var inputs = mediaDevices.videoInputs
    for (var i = 0; i < inputs.length; i++)
      if (String(inputs[i].id) === root.device) return inputs[i]
    for (var j = 0; j < inputs.length; j++)
      if (root.cameraName && String(inputs[j].description) === root.cameraName) return inputs[j]
    return null
  }

  // The smallest mode still worth looking at: a preview this size does not need 1080p.
  function pickFormat(dev) {
    if (!dev || !dev.videoFormats) return null
    var best = null
    var formats = dev.videoFormats
    for (var i = 0; i < formats.length; i++) {
      var f = formats[i]
      var w = f.resolution.width
      if (w < 480) continue
      if (!best) { best = f; continue }
      var area = w * f.resolution.height
      var bestArea = best.resolution.width * best.resolution.height
      if (area < bestArea || (area === bestArea && f.maxFrameRate > best.maxFrameRate)) best = f
    }
    return best
  }

  MediaDevices { id: mediaDevices }

  CaptureSession {
    camera: Camera {
      id: camera
      onErrorOccurred: function(error, errorString) {
        console.warn("camera preview: " + errorString)
      }
    }
    videoOutput: output
  }

  function open() {
    camera.stop()
    var dev = pickDevice()
    if (!dev) { root.missing = true; return }
    root.missing = false
    camera.cameraDevice = dev
    var format = pickFormat(dev)
    if (format) camera.cameraFormat = format
    camera.start()
  }

  onDeviceChanged: { root.hasFrame = false; open() }

  Component.onCompleted: open()
  Component.onDestruction: camera.stop()

  VideoOutput {
    id: output
    anchors.fill: parent
    fillMode: VideoOutput.PreserveAspectFit
  }

  Connections {
    target: output.videoSink
    function onVideoFrameChanged() { if (!root.hasFrame) root.hasFrame = true }
  }

  // Should the sink's signal not reach us on some backend, the mark still clears once the camera runs.
  Timer {
    interval: 1500
    running: camera.active && !root.hasFrame && !root.failed
    onTriggered: root.hasFrame = true
  }
}
