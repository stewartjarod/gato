# Gato interfaces

The contract between the shell (`Service.qml`, the app, its tabs, the quick drawer, the bar widget and the
overview) and the four device sub-services (Lights, Camera, Prompter, Deck). SPEC is `docs/SPEC.md`; this file
is the working detail. Change it here first, then in every file that reads it.

## File map

| Area | Files | Tests |
|---|---|---|
| Shell | `Service.qml`, `App.qml`, `QuickDrawer.qml`, `Widget.qml`, `OverviewTab.qml`, `GatoStore.qml`, `GatoModel.js`, `manifest.json` | `tests/gato.test.js` |
| Lights | `LightsService.qml`, `LightsTab.qml`, `LightRow.qml`, `LightsModel.js`, `bin/gato-keylight` | `tests/lights.test.js` |
| Camera | `CameraService.qml`, `CameraTab.qml`, `CameraPreview.qml`, `CameraModel.js`, `bin/gato-webcam` | `tests/camera.test.js` |
| Prompter | `PrompterService.qml`, `PrompterTab.qml`, `TeleprompterOverlay.qml`, `PrompterModel.js`, `bin/gato-prompter-*` | `tests/prompter.test.js` |
| Stream Deck | `DeckService.qml`, `DeckTab.qml`, `Deck*.qml`, `DeckModel.js`, and the daemon and `gato` CLI in `deck/` | `tests/deck.test.js`, `deck/tests/` |

A sub-service reaches the shell only through the contract below, never by editing shell files for its own needs.
A new `TextField`/`TextInput` must sit behind a `Loader` that is active only while needed, and its file name
must be added to `ALLOW` in `tests/run-all.sh`.

## Injected by Service

Service sets these on every sub-service (`LightsService`, `CameraService`, `PrompterService`, `DeckService`).
Sub-services must not reach for `Service` or for each other except through `peers`.

| Property | Type | Meaning |
|---|---|---|
| `session` | `GatoStore` | `~/.local/state/gato/state.json`. Use `session.get(key, fallback)` / `session.set(key, value)` with flat, namespaced keys, e.g. `"prompter.screenOff"`. Check `session.loaded` before trusting a read. |
| `uiOpen` | bool | The app or the quick drawer is open. Use it for polling intervals (lights 5 s while open, 15 s otherwise). |
| `appTab` | string | The tab key the app shows (`""` when the app is closed). Camera polls only while `appTab === "camera"`. |
| `peers` | object | `{ lights, camera, prompter, deck }` sub-service objects. Deck reads `peers.lights.anyOn`, etc., for native state. |

## The status object (every sub-service)

`readonly property var status: { state, summary, problem, fix, lastSeen }`

| Field | Type | Meaning |
|---|---|---|
| `state` | `"ok" \| "degraded" \| "missing" \| "unavailable" \| "off"` | See the rules below. Anything else is read as `"unavailable"`. |
| `summary` | string | One line for the overview card, e.g. `"2 lights, 1 on"`. |
| `problem` | string | Why it is not fine (empty when `ok`). |
| `fix` | string | One line the user can act on, e.g. `"Switch the KVM away and back"`. |
| `lastSeen` | number | Epoch milliseconds the device was last observed. `0` means never. Overview shows it as absolute local time. |

State rules (`GatoModel.js` relies on these):
- `ok`: working.
- `degraded`: something is wrong and `fix` says what to do. **Only `degraded` tints the bar icon** and shows
  in the tooltip.
- `missing`: the device is not there (not plugged in, no daemon, not configured). Not a fault, no tint.
- `unavailable`: not built yet, or the backend cannot answer. No tint. Stubs use this.
- `off`: the user switched it off on purpose. No tint.

Drawer rows are usable in `ok`, `degraded` and `off` (so a switched-off camera can be switched back on).

## Snapshot

`function snapshot(): var` returns a plain, JSON-serialisable object: `{ status: <status object>, ...the
device fields below }`. `Service.status` (IPC) concatenates these. Do not include secrets or host names in it.

## Function naming and return values

Every IPC method on the `stewartjarod.gato` target has a sub-service function **with the same name and the
same parameters**. `Service.qml` only delegates, e.g. `function lightsOn(): string { return root.lights.lightsOn() }`.

Return values are strings: `"ok"` on success, otherwise one short lowercase reason: `"unavailable"` (device not
there or not built), `"unknown"` (bad argument), `"busy"`, `"failed"`. IPC callers see the same string.

Functions with arguments are typed in QML and parsed by Quickshell: `deckPage(serial: string, page: int)`,
`deckBrightness(pct: int)`, `prompterAutopilot(mode: string)`. Inside a sub-service, treat a `serial` of `""`
as "the first connected deck".

## App (`App.qml`, owned by Service)

IPC `open(tab: string)`, `close()`, `toggle()` go through the shell (`shell.summon` / `shell.hide` /
`shell.toggle` for `stewartjarod.gato`). `open` with an empty or unknown tab opens the last tab
(`session.lastTab`). `status()` returns the JSON report; `ping()` returns `"ok"` (used by `tests/smoke.sh`).
App calls `Service.setAppState(open, tab)` when it opens or closes, which sets `uiOpen` / `appTab`.

## Lights (`LightsService.qml`)

Properties:
| Name | Type | Meaning |
|---|---|---|
| `anyOn` | bool | At least one light is on. |
| `brightness` | int | Shared brightness 0–100 (the value all lights report when they agree); `-1` when unknown. |
| `temperature` | int | Shared colour temperature in the device's own unit; `-1` when unknown. |
| `lights` | array | `[{ id, name, on, brightness, temperature, reachable, via }]`. `id` is stable (the serial or the mDNS name). `via` is `"address"` for a light found at its last address (the row shows "found by address"), `"discovery"` for one found by mDNS, `""` when unreachable. No addresses or ports. |

Functions (IPC names): `lightsOn()`, `lightsOff()`, `lightsToggle()`, `lightsBrighter()`, `lightsDimmer()`,
`lightsWarmer()`, `lightsCooler()`, `lightsRefresh()`, `lightsSetup()`.

Snapshot fields: `status, anyOn, brightness, temperature, lights`.

## Camera (`CameraService.qml`)

| Name | Type | Meaning |
|---|---|---|
| `present` | bool | A camera is enumerated (a `/dev/video*` exists). |
| `inUse` | bool | A process holds the camera. Drives the bar dot. |
| `off` | bool | The camera is de-authorised by the off switch. |
| `cameraName` | string | Display name, `""` when none. |
| `users` | array | `[{ pid, name }]` who has the camera (empty when unknown). |
| `controls` | array | V4L2 controls for the Camera tab (shape set by `CameraModel.js`). |

Functions: `cameraOff()`, `cameraOn()`, `cameraToggle()`, `cameraApply()` (re-apply the saved controls),
`cameraReset()` (defaults).

Snapshot fields: `status, present, inUse, off, cameraName, users, controls`.

## Prompter (`PrompterService.qml`)

| Name | Type | Meaning |
|---|---|---|
| `connected` | bool | The Prompter output is connected (EDID `IDI` / "Elgato Prom"). |
| `screenOff` | bool | The Prompter output is disabled (Screen off). Persisted in `session` by PrompterService. |
| `mode` | string | `"idle"`, `"mirror"`, `"window"`, `"region"` or `"teleprompter"`. |
| `playing` | bool | Teleprompter is scrolling. |
| `autopilot` | string | `"off"`, `"ask"` or `"instant"`. |

Functions: `prompterStop()`, `prompterMirror()`, `prompterMirrorWindow()`, `prompterMirrorMeeting()`,
`prompterRegion()`, `prompterTeleprompter()`, `prompterPlay()`, `prompterPause()`, `prompterPlayPause()`,
`prompterFaster()`, `prompterSlower()`, `prompterNextChapter()`, `prompterPrevChapter()`, `prompterFlip()`,
`prompterAutopilot(mode: string)`, `prompterScreenOn()`, `prompterScreenOff()`, `prompterScreenToggle()`.

Snapshot fields: `status, connected, screenOff, mode, playing, autopilot`.

## Stream Deck (`DeckService.qml`)

| Name | Type | Meaning |
|---|---|---|
| `deckEnabled` | bool | Deck support is on (take-over done). Named `deckEnabled` because `enabled` clashes with `Item.enabled`. |
| `connected` | bool | The `gato-deck` daemon socket is up. |
| `devices` | array | `[{ serial, kind, keys, cols, rows, dials, strip, pedals, page, brightness, connected }]`. |
| `page` | int | Page of the first connected deck; `-1` when none. |
| `brightness` | int | Brightness (0–100) of the first connected deck; `-1` when none. |

Functions: `deckPage(serial: string, page: int)`, `deckNextPage()`, `deckPrevPage()`,
`deckBrightness(pct: int)` (all decks), `deckSleep()`, `deckWake()`, `deckTakeOver()`, `deckHandBack()`.

Snapshot fields: `status, deckEnabled, connected, devices, page, brightness`.

## Tabs (`LightsTab.qml`, `CameraTab.qml`, `PrompterTab.qml`, `DeckTab.qml`, `OverviewTab.qml`)

App loads one tab at a time with a `Loader` and sets these properties on the loaded item:

| Property | Type | Set by App | Meaning |
|---|---|---|---|
| `device` | sub-service object | yes (`null` on Overview) | The tab's own sub-service. Tabs must not touch other devices. |
| `gato` | Service object | yes (Overview only) | Overview reads `gato.statusOf(key)`. |
| `keyboardBlocked` | bool | read by App | `true` while the tab has a text editor focused. App then stops handling keys (it binds `PanelKeyCatcher.blocked`). |
| `legend` | string | read by App | Tab key hints appended to the one-line legend at the bottom. |

Optional functions App calls when present:
- `moveCursor(dx, dy)`: `j`/`k` (dy) and `h`/`l` (dx) move the selection.
- `activate()`: Enter / Space.
- `deleteSelected()`: `x`.
- `textKey(t)`: any other single character. The digits `1`–`5` and `Tab`/`Shift+Tab`/`Esc` are reserved for App.

App sends the sidebar tab keys; a tab only receives keys App does not handle.

## Quick drawer and Overview (read-only consumers)

`QuickDrawer.qml` and `OverviewTab.qml` read: `lights.anyOn`, `lights.brightness`, `prompter.mode`,
`prompter.connected`, `prompter.screenOff`, `camera.off`, `camera.present`, `deck.page`, `deck.brightness`,
and `statusOf(key)`. A device node that renames any of these must update the drawer in the same commit.

## Persisted files and the helper

`GatoStore.qml` is the shell's writer. Use it for every JSON file the plugin keeps. The one other writer is the `gato`
command, which edits `deck.json` under the same `deck.json.lock` (the store takes it too) and the shell reloads:

```qml
GatoStore {
  id: store
  path: Quickshell.env("HOME") + "/.config/omarchy/gato/lights.json"
  defaults: ({ names: ({}), order: [] })
}
// read:  store.loaded ? store.get("order", []) : []
// write: store.set("order", list)       (debounced 400 ms, then atomic)
// now:   store.save()                   (flush immediately)
```

- Directories are created `0700`, files written `0600`, via a temp file and rename. The write is one `sh -c` that
  reads the document from stdin; argv holds only the path, the lock path, the expected hash and the byte count
  (argv is world-readable in `/proc`). A short or empty read writes nothing.
- Every store loads through one bounded read (a snapshot step, never FileView): only a regular file (a FIFO is never
  opened), at most `maxBytes` (1 MiB; deck.json sets 4 MiB), under `timeout 5`. A refused file reads like a broken
  one: deck.json keeps its last good copy and refuses writes; the other stores show their defaults, and their next
  write replaces the file. No write runs before the first load, and none produces a file over `maxBytes`.
- `path` must be built with `Quickshell.env("HOME")`. Never type a home path, serial or host name in a committed file.
- Config lives in `~/.config/omarchy/gato/` (user settings). Session memory lives in `~/.local/state/gato/`.
- `loaded` turns true after the first read (missing file counts). Do not read `doc` (the parsed document) before it.
- Opt-in, for a file that something else writes too (only deck.json: `gato` and hand edits). Other stores leave both off.
  - `watch: true` reloads `doc` when the file changes on disk and no write is pending.
  - `casWrites: true` loads data and its hash (`lastHash`, sha256 via `sha256sum`) from one read of the file; a broken or
    empty file after the first load keeps the last good data and hash, so a write over it is refused. Writes run under
    `flock` on `lockPath` (default `<path>.lock`, the lock `gato` takes). They rename only while the file still has
    that hash. On a mismatch nothing is written, the unsaved change is dropped, the store reloads and emits
    `casConflict(expectedHash, foundHash)`. DeckService turns that into `DeckModel.casOutcome`: it re-applies a
    model auto-correct, or shows `conflictNote` in the deck tab for a lost editor edit (a distinct message when the
    lock could not be taken).
- Imports from the retired tools (SPEC "One-time imports") are read-only on the old file and must be
  guarded by a `migrated` key in the device's own store or in `session`.

## Processes, timers and polling

- The sub-service owns its own `Process`, `Timer`, `Socket` and `FileView` objects. Service, App and the
  widgets never start device work directly.
- Polling intervals and conditions are in SPEC (Architecture, "Intervals"). Read `uiOpen` / `appTab` to pick them.
- Every external command runs with a timeout (`Timer` that kills the process, or the tool's own `timeout`).
- Long-running helpers are started with `setsid -f uwsm-app -- <cmd>` (AGENTS.md).

## Tests

- Each device node adds `tests/<device>.test.js` for its `*Model.js` (node-only logic). `tests/gato.test.js`
  covers the shared model and must stay green.
- qmllint each QML file it owns with `timeout 120`.
- Theme tokens only (`tests/theme-lint.sh`), no hard-coded paths (`tests/privacy.sh`).
