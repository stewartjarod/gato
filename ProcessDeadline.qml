import QtQuick

// A watchdog for one one-shot Process (the LightsRun pattern): when the process is still running after `ms`, it is
// ended and `expired` is set until its next run, so the owner can ignore the partial output. The process still
// exits, so `onExited` handlers (queues, "again" flags) advance as after any failure.
Timer {
  id: d

  property var process: null
  property int ms: 15000
  property string label: ""
  property bool expired: false

  interval: d.ms
  repeat: false
  running: d.process !== null && d.process.running
  onRunningChanged: if (running) d.expired = false
  onTriggered: {
    if (!d.process || !d.process.running) return
    d.expired = true
    console.warn("gato: " + d.label + " ran past " + (d.ms / 1000) + " s; ended")
    d.process.running = false
  }
}
