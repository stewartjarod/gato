import QtQuick
import Quickshell
import Quickshell.Io
import "GatoModel.js" as GatoModel

// One JSON file, read once (unless `watch`, below) and written atomically. Shared by Service (state.json) and by the
// sub-services for their own config files (~/.config/omarchy/gato/*.json). See docs/INTERFACES.md.
//
//   - Directory is created 0700 and the file is 0600 (FileView cannot set modes, so a shell does it).
//   - Writes are debounced (400 ms), go to a temp file and are renamed over the target. The text reaches the
//     writer on stdin with its byte count on argv (GatoModel.STORE_WRITE_SCRIPT); a short read writes nothing.
//   - The path must be absolute and built from Quickshell.env("HOME"); never type a home path.
//   - `loaded` is true once the file was read or found missing. Read `doc` (the parsed document) only after that;
//     before it, `get()` returns the fallback. No write runs before that.
//   - Every load is one bounded read by a small step (GatoModel.storeSnapshotScript): a file that is not regular
//     (a FIFO is never opened) or over `maxBytes` (1 MiB; the deck store sets 4 MiB) is refused and reads as
//     broken. FileView never reads the file; it only watches it (`watch`). A store without casWrites shows its
//     defaults for a missing, broken or refused file, and its next write replaces that file, as before.
//
// Opt-in, used only by the deck store (deck.json is also written by `gato` and by hand); every other store
// leaves both off and behaves as above:
//   - `watch`: reload `doc` when the file changes on disk, unless a write is pending (then the
//     compare-and-swap below finds the change).
//   - `casWrites`: `doc` and its hash (sha256; QML never hashes) come from that one read of the file;
//     a broken or empty file after the first load keeps the last good data and hash. So does a refused file
//     (not regular, or over `maxBytes`). A write runs
//     under flock on `lockPath` (the lock `gato` takes) and renames only when the file still has the hash
//     last loaded or written (GatoModel.STORE_CAS_SCRIPT). On a mismatch it writes nothing, drops the
//     unsaved change, reloads and emits casConflict; the owner decides what to tell the user.
Item {
  id: root

  property string path: ""
  property var defaults: ({})
  property int debounceMs: 400

  property bool loaded: false
  property var doc: ({})

  property bool watch: false
  property bool casWrites: false
  // The largest file a load reads and a write produces (at most GatoModel.STORE_MAX_BYTES, 4 MiB).
  property int maxBytes: GatoModel.STORE_SMALL_MAX_BYTES
  readonly property string _capText: root.maxBytes >= 1048576 ? (root.maxBytes / 1048576) + " MiB" : (root.maxBytes / 1024) + " KiB"
  property string lockPath: root.path ? root.path + ".lock" : ""
  // sha256 of the bytes last loaded or written ("" = missing). Valid while hashKnown.
  property string lastHash: ""
  property bool hashKnown: false
  readonly property bool dirty: root._pending

  signal casStarted()                                   // a compare-and-swap write began with what was set so far
  signal casWritten(string hash)
  signal casConflict(string expectedHash, var foundHash) // foundHash null: the writer failed (e.g. lock timeout)
  signal reloaded()                                     // casWrites: a load finished and its hash is known
  signal tooLarge()                                     // a change was not saved: the document would be over maxBytes

  // Keys set before the file was read; they win over what is on disk.
  property var _early: ({})
  property bool _pending: false
  property bool _changedWhileBusy: false
  property string _flushHash: ""
  property var _flushData: ({})
  property string _flushText: ""  // casWrites: the document the running compare-and-swap writer gets on stdin
  property string _writeText: ""  // the document the running plain writer gets on stdin
  property var _good: ({})       // casWrites: data as last loaded from a valid file

  function get(key, fallback) {
    var v = root.doc[key]
    return v === undefined ? fallback : v
  }

  // Store a JSON-serialisable value. No write when the value is unchanged.
  function set(key, value) {
    if (JSON.stringify(root.doc[key]) === JSON.stringify(value)) return
    var next = Object.assign({}, root.doc)
    next[key] = value
    root.doc = next
    if (!root.loaded) {
      var early = Object.assign({}, root._early)
      early[key] = value
      root._early = early
    }
    root._pending = true
    saveTimer.restart()
  }

  // Write now instead of waiting for the debounce (call before a shutdown-sensitive action).
  function save() {
    saveTimer.stop()
    if (root.loaded && root._pending) root.flush()
  }

  function flush() {
    if (!root.path) return
    root._pending = false
    if (writer.running) {
      root._pending = true
      return
    }
    // Not before the first load, nor while a load runs (the load re-arms the timer).
    if (!root.loaded || snapshot.running) {
      root._pending = true
      return
    }
    if (root.casWrites) {
      // Wait for the running write or the load step's hash; their exit re-arms the timer.
      if (casWriter.running || snapshot.running || !root.hashKnown) {
        root._pending = true
        return
      }
      root._flushHash = root.lastHash
      root._flushData = root.doc
      // Serialised once: the same text gives the byte count on argv and goes to stdin when the writer starts.
      var w = GatoModel.storeWireText(JSON.stringify(root.doc, null, 2) + "\n")
      if (w.bytes > Math.min(root.maxBytes, GatoModel.STORE_MAX_BYTES)) {
        root._refuseTooLarge()
        return
      }
      root._flushText = w.text
      casWriter.command = ["sh", "-c", GatoModel.STORE_CAS_SCRIPT, "sh", root.path, root.lockPath, root.lastHash,
        String(w.bytes)]
      root.casStarted()
      casWriter.stdinEnabled = true
      casWriter.running = true
      return
    }
    // The document goes on stdin, never argv (world-readable in /proc, and capped at 128 KiB per argument).
    var w = GatoModel.storeWireText(JSON.stringify(root.doc, null, 2) + "\n")
    if (w.bytes > Math.min(root.maxBytes, GatoModel.STORE_MAX_BYTES)) {
      root._refuseTooLarge()
      return
    }
    root._writeText = w.text
    writer.command = ["sh", "-c", GatoModel.STORE_WRITE_SCRIPT, "sh", root.path, String(w.bytes)]
    writer.stdinEnabled = true
    writer.running = true
  }

  // A document over maxBytes is never written: the next load would refuse it and show defaults.
  // The change is dropped; casWrites reloads the file (the last saved copy shows again).
  function _refuseTooLarge() {
    console.warn("gato: " + root.path + " would be over " + root._capText + "; not saved")
    saveTimer.stop()
    root._pending = false
    if (root.casWrites) root.reload()
    root.tooLarge()
  }

  // Read the file again (casWrites: and hash it). Not while a write is pending; see _onDiskChange. No store reads
  // through FileView (it would read the whole file, and block on a FIFO): only the bounded snapshot reads.
  function reload() {
    root.hashKnown = false
    root._snapshot()
  }

  Component.onCompleted: if (root.path) root._snapshot()

  function _onDiskChange() {
    if (root._pending || saveTimer.running) return
    if (casWriter.running || writer.running || snapshot.running) {
      root._changedWhileBusy = true
      return
    }
    root.reload()
  }

  // A load for a store without casWrites (GatoModel.planPlainLoad; the hash is unused). A watched store that is
  // already loaded keeps its data when an edit is pending or the file is broken (an editor mid-save).
  function _applyPlainLoad(out) {
    var plan = GatoModel.planPlainLoad(out)
    if (plan.action === "fail") console.warn("gato: could not read " + root.path + ", using defaults")
    else if (plan.refused) console.warn("gato: " + root.path + " is not a regular file or is over " + root._capText + ", using defaults")
    else if (plan.invalid) console.warn("gato: " + root.path + " is not valid JSON, using defaults")
    var parsed = plan.action === "fail" ? null : plan.parsed
    var invalid = plan.action === "fail" || plan.invalid
    if (root.watch && root.loaded && (root._pending || invalid)) return
    var merged = root._merge(parsed)
    if (!root.watch || JSON.stringify(merged) !== JSON.stringify(root.doc)) root.doc = merged
    root.loaded = true
    root._early = ({})
    if (root._pending) saveTimer.restart()
  }

  // Every load: one bounded read of the file (GatoModel.storeSnapshotScript), started at start-up and by reload().
  // FileView never loads the file (no preload); it only watches for changes.
  function _snapshot() {
    if (snapshot.running) {
      root._changedWhileBusy = true
      return
    }
    snapshot.command = ["sh", "-c", GatoModel.storeSnapshotScript(root.maxBytes), "sh", root.path]
    snapshot.running = true
  }

  // An edit made while the file was being read is kept: `lastHash` stays the hash that edit was based on, so its
  // write is refused (and reported) when the file did change. A broken file keeps data and the old hash the same way.
  function _applySnapshot(out) {
    var plan = GatoModel.planStoreLoad(out, root.loaded)
    var why = out === GatoModel.STORE_REFUSED + "\n" ? "is not a regular file or is over " + root._capText : "is not valid JSON"
    if (plan.action === "fail") {
      console.warn("gato: could not read " + root.path + "; not writing it")
      return
    }
    if (root.loaded && (root._pending || plan.action === "keep")) {
      if (plan.action === "keep") console.warn("gato: " + root.path + " " + why + "; keeping the last good copy")
      // A dropped change (conflict) must not linger on screen: show the last good copy again.
      if (!root._pending && JSON.stringify(root._good) !== JSON.stringify(root.doc)) root.doc = root._good
      root.hashKnown = true
      if (root._pending) saveTimer.restart()
      return
    }
    if (plan.hash === null) console.warn("gato: " + root.path + " " + why + ", using defaults; not writing over it")
    var merged = root._merge(plan.parsed)
    if (JSON.stringify(merged) !== JSON.stringify(root.doc)) root.doc = merged
    root._good = merged
    root.loaded = true
    root._early = ({})
    if (plan.hash !== null) root.lastHash = plan.hash
    root.hashKnown = true
    if (plan.hash !== null) root.reloaded()
    if (root._pending) saveTimer.restart()
  }

  function _merge(parsed) {
    var out = Object.assign({}, root.defaults)
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      for (var k in parsed) out[k] = parsed[k]
    }
    for (var e in root._early) out[e] = root._early[e]
    return out
  }

  Timer {
    id: saveTimer
    interval: root.debounceMs
    repeat: false
    onTriggered: root.flush()
  }

  // Both writers get the document on stdin: written once the process runs, then stdin is closed (EOF), which
  // flushes what is buffered first. `flush` turns stdin on again before each run.
  Process {
    id: writer
    onStarted: { writer.write(root._writeText); writer.stdinEnabled = false }
    onExited: function(code) {
      if (code !== 0) console.warn("gato: could not write " + root.path + " (exit " + code + ")")
      if (root._pending) saveTimer.restart()
    }
  }

  // casWrites only: the compare-and-swap writer (prints `ok <hash>` or `conflict <hash>`) and the load step's hash.
  Process {
    id: casWriter
    onStarted: { casWriter.write(root._flushText); casWriter.stdinEnabled = false }
    stdout: StdioCollector {
      id: casOut
      waitForEnd: true
    }
    onExited: function(code) {
      var r = GatoModel.parseCasResult(casOut.text)
      if (code === 0 && r.ok) {
        root.lastHash = r.hash
        root._good = root._flushData
        root.casWritten(r.hash)
        if (root._changedWhileBusy) {
          root._changedWhileBusy = false
          if (!root._pending) root.reload()
        }
        if (root._pending) saveTimer.restart()
        return
      }
      if (code !== 0) console.warn("gato: could not write " + root.path + " (exit " + code + "); reloading it")
      var expected = root._flushHash
      saveTimer.stop()
      root._pending = false
      root._changedWhileBusy = false
      root.reload()
      root.casConflict(expected, code === 0 ? r.hash : null)
    }
  }

  Process {
    id: snapshot
    stdout: StdioCollector {
      id: snapshotOut
      waitForEnd: true
    }
    onExited: function(code) {
      if (root._changedWhileBusy) {
        root._changedWhileBusy = false
        root.reload()
        return
      }
      var out = code === 0 ? String(snapshotOut.text) : null
      if (root.casWrites) root._applySnapshot(out)
      else root._applyPlainLoad(out)
    }
  }

  // Watches only; never reads the file (the snapshot step does).
  FileView {
    id: file
    path: root.path
    printErrors: false
    preload: false
    watchChanges: root.watch
    onFileChanged: root._onDiskChange()
  }
}
