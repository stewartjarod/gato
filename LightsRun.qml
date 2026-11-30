import QtQuick
import Quickshell.Io
import "LightsModel.js" as Model

// One helper call for LightsService. Runs `command`, collects stdout and stderr, and reports once
// the exit code and both streams are in (`finished`). A watchdog ends the call after `timeoutMs` when the
// process never reports, so a stuck helper cannot stop polling for good. With `maxBytes`, stdout stops after
// that many bytes and stderr after 64 KiB (LightsModel.cappedCommand); `truncated` tells the handler stdout was cut.
Item {
  id: run

  property var command: []
  property int timeoutMs: 20000
  property int maxBytes: 0
  readonly property bool busy: _busy
  property bool truncated: false

  signal finished(int code, string output, string errors)

  property bool _busy: false
  property bool _exited: false
  property bool _outDone: false
  property bool _errDone: false
  property int _code: -1
  property string _out: ""
  property string _err: ""

  function launch(argv) {
    if (run._busy) return false
    run._busy = true
    run._exited = false
    run._outDone = false
    run._errDone = false
    run._code = -1
    run._out = ""
    run._err = ""
    run.truncated = false
    // The command's own deadline is 1 s under the watchdog's, so it ends before the watchdog has to.
    run.command = run.maxBytes > 0 ? Model.cappedCommand(argv, run.maxBytes, Math.max(1, Math.floor(run.timeoutMs / 1000) - 1)) : argv
    proc.running = true
    return true
  }

  function _check() {
    if (run._busy && run._exited && run._outDone && run._errDone) run._done(run._code)
  }

  function _done(code) {
    run._busy = false
    run.truncated = run.maxBytes > 0 && Model.outputTruncated(run._out, run.maxBytes)
    run.finished(code, run._out, run._err)
  }

  Process {
    id: proc
    command: run.command
    running: false
    stdout: StdioCollector {
      waitForEnd: true
      onStreamFinished: {
        run._out = text
        run._outDone = true
        run._check()
      }
    }
    stderr: StdioCollector {
      waitForEnd: true
      onStreamFinished: {
        run._err = text
        run._errDone = true
        run._check()
      }
    }
    onExited: function(exitCode) {
      run._code = exitCode
      run._exited = true
      run._check()
    }
  }

  Timer {
    id: watchdog
    interval: run.timeoutMs
    running: run._busy
    repeat: false
    onTriggered: {
      if (!run._busy) return
      proc.running = false
      run._done(-1)
    }
  }
}
