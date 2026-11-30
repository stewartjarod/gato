# Gato spec

Gato (`stewartjarod.gato`) is one Omarchy shell plugin for Elgato gear:
Key Lights, the Facecam (any V4L2 camera), the Elgato Prompter and every Stream Deck model including
the Pedal. It replaces four separate tools, which we absorb (port and own) rather than wrap:

| Retired tool | Upstream | What Gato takes over |
|---|---|---|
| Key Lights plugin | `io.github.milofax.keylights` 1.4.4 (MIT, Milofax) | Lights tab, light IPC |
| Camera tuning plugin | `io.github.phil-bowens.camera-tuning` 1.0.0 (MIT, Phil Bowens) | Camera tab, restore service |
| Prompter plugin | `io.github.dominicboettger.prompter` 0.9.3 (MIT, Dominic Boettger) | Prompter tab, mirror/teleprompter engine |
| streamdeck-ui | streamdeck-ui 4.1.5 | Rust deck daemon + Stream Deck tab |

Each upstream's LICENSE notice is kept in
`NOTICE` and the README credits the authors. Ported code keeps a one-line `// Ported from <id> <version>` header.

Status: decisions settled 2026-10-29.

## Product decisions

- **Name:** display name `Gato`; id `stewartjarod.gato`; repo `https://github.com/stewartjarod/gato`.
  Built to marketplace quality from the first commit (template guard rails).
- **Version:** starts at 0.1.0 via `scripts/release.sh`. Minimum Omarchy 4.0.4 (template default).
- **Scope:** Key Lights, camera, Prompter, Stream Deck (all models the crate supports, incl. Plus dials and
  touch strip, Neo, Pedal; several decks connected at once, configured per serial). Tested hardware is
  only Key Light Air, Facecam, Prompter, Stream Deck MK.2. README says "tested on" honestly.
- **No hardcoded hardware.** No hostnames, serials or IPs in code. Discovery finds devices; per-device
  state is keyed by serial at runtime.

## Surfaces

### Bar icon (`Widget.qml`, one per monitor, thin)
- One icon. States: accent colour when any light is on; a dot when the camera is in use; warning tint when
  a device is degraded (Facecam enumerated at USB 2 as `USB3-REQUIRED-FOR-FACECAM`, deck daemon not
  running / no permission, Prompter disconnected, Key Light unreachable). Tooltip names the problem.
- **Left click:** quick drawer (a `qs.Ui` `KeyboardPanel` dropdown, `manageIpc: false`): lights on/off +
  brightness, Prompter mirror on/off (+ Screen on/off), camera off switch, current deck page + deck
  brightness. Key legend line at the bottom.
- **Right click:** toggles the full app. Middle click: lights toggle. Scroll: light brightness.

### Full app (`App.qml`, manifest kind `panel`)
- Monitor-Manager-style: shell-hosted panel item that draws its own layer-shell `PanelWindow` (Overlay
  layer, `ExclusionMode.Ignore`), 35% backdrop, centered card about `min(1280, w-48) x min(800, h-48)`
  in `Style.space` units. Esc or click outside closes. **Keyboard focus is `OnDemand`, not `Exclusive`**
  (AGENTS.md bans exclusive overlays; recorded in DESIGN.md Decisions).
- Summoned by `omarchy-shell shell toggle stewartjarod.gato` (bound to **SUPER + CTRL + G**, toggle) and
  `omarchy-shell shell summon stewartjarod.gato '{"tab":"deck"}'` (payload may name a tab).
- Left sidebar tabs: **Overview, Lights, Camera, Prompter, Stream Deck.** Keyboard: 1–5 / Tab switch tabs,
  j/k/h/l inside lists, Esc closes. One-line key legend at the bottom.
- Overview: one card per device family with status, last-seen time, and a one-line fix for any warning
  (e.g. "Facecam on USB 2: switch the KVM away and back", "Deck daemon not installed → Set up").
- Each tab is a separate file loaded by a `Loader`; tabs only talk to their own sub-service.

## Architecture

```
Service.qml                 one instance; composes the sub-services and owns the single IpcHandler
  LightsService.qml         Key Light discovery + HTTP control, polling
  CameraService.qml         V4L2 controls, restore on plug-in/wake with retries, who-has-camera, off switch
  PrompterService.qml       mirror / teleprompter engine, autopilot, profiles, doctor, Screen off
  DeckService.qml           client of the deck daemon socket; pushes native state + theme
App.qml                     panel-kind overlay, sidebar, tab Loaders
  OverviewTab.qml  LightsTab.qml  CameraTab.qml  PrompterTab.qml  DeckTab.qml (+ their row/part files)
QuickDrawer.qml             the left-click dropdown
Widget.qml                  bar icon
<Device>Model.js            pure logic per device (`.pragma library` + module.exports guard), node-tested
bin/                        shell helpers (ported keylights / webcam-ctl, prompter helpers)
deck/                       Rust crate `gato-deck` (the daemon)
setup.sh, packaging/        opt-in setup: udev rule, user unit, binary fetch/verify, menu rows
```

- `Service.qml` declares **every IPC method up front** (below) and delegates to the sub-service, so device
  work never edits `Service.qml`. Sub-services expose the documented functions/properties; until a device
  milestone lands, its sub-service is a stub returning `"unavailable"`.
- Paths are resolved with `Qt.resolvedUrl` (never a hardcoded plugin dir).
- Polling lives in services only (Key Lights polled once, not per bar). Intervals: lights 5 s while the app
  or drawer is open, 15 s otherwise, only while lights are known; camera list 3 s only while Camera tab is
  open; Prompter camera-trigger poll 3 s only while the Prompter is connected and autopilot is on.

### IPC (target `stewartjarod.gato`, owned by Service.qml)
`status` (JSON of all devices) ·
lights: `lightsOn`, `lightsOff`, `lightsToggle`, `lightsBrighter`, `lightsDimmer`, `lightsWarmer`,
`lightsCooler`, `lightsRefresh`, `lightsSetup` ·
camera: `cameraOff`, `cameraOn`, `cameraToggle`, `cameraApply`, `cameraReset` ·
prompter: `prompterStop`, `prompterMirror`, `prompterMirrorWindow`, `prompterMirrorMeeting`,
`prompterRegion`, `prompterTeleprompter`, `prompterPlay`, `prompterPause`, `prompterPlayPause`,
`prompterFaster`, `prompterSlower`, `prompterNextChapter`, `prompterPrevChapter`, `prompterFlip`,
`prompterAutopilot(mode)`, `prompterScreenOn`, `prompterScreenOff`, `prompterScreenToggle` ·
deck: `deckPage(serial, page)`, `deckNextPage`, `deckPrevPage`, `deckBrightness(pct)`, `deckSleep`,
`deckWake`, `deckTakeOver`, `deckHandBack` ·
app: `open(tab)`, `close`, `toggle`.
No aliases for the old targets (`prompter`, `io.github.milofax.keylights`); their only callers (the user's
Trigger → Elgato menu rows) are repointed.

### Persisted state
| What | Where | Writer |
|---|---|---|
| Light names/order, each light's last LAN address and port | `~/.config/omarchy/gato/lights.json` | LightsService |
| Camera controls per camera (keyed by `ID_SERIAL`, only changed controls) | `~/.config/omarchy/gato/camera.json` | CameraService |
| Prompter profiles + global | `~/.config/omarchy/gato/prompter.json` | PrompterService |
| Teleprompter scripts | `~/.local/share/omarchy-gato/scripts/` | user / PrompterTab |
| Deck config (decks by serial → model → pages → keys/dials/strip/pedals; brightness; sleep timeout; top-level `handBack`) | `~/.config/omarchy/gato/deck.json` | DeckService's store; written by the DeckTab editor and by the `gato` command, which share `deck.json.lock` |
| Session memory (last tab, Screen-off flag) | `~/.local/state/gato/state.json` | Service |
| Daemon variables (`var` state, `set`/`toggle`/`add` actions, the `var` op); a file that cannot be read as variables is renamed `vars.json.bad` and the daemon starts with none | `$XDG_STATE_HOME/gato/vars.json` (default `~/.local/state/gato/`) | gato-deck, within about a second of a change (at most one write a second) and on SIGTERM/SIGINT |
Dirs 0700, files 0600, writes atomic (tmp + rename), debounced 400 ms.

**One-time imports on first run** (read-only on the old files, never modify them): keylights
`~/.config/omarchy/keylights/preferences.json`, camera-tuning `~/.config/omarchy/webcam.json`, Prompter
`~/.local/state/omarchy-prompter/state.json` and `~/.local/share/omarchy-prompter/scripts/` (copied),
streamdeck-ui `~/.streamdeck_ui.json` (once per serial, from the Stream Deck tab). Each import is guarded: Lights and Prompter keep a `migrated` key in their own store file (`lights.json`, `prompter.json`), Camera keeps `camera.migrated` in state.json. The Stream Deck import is per serial.

## Devices

### Lights (port of keylights)
- mDNS `_elg._tcp` discovery (`avahi-browse -rtp`), HTTP `:9123` `/elgato/lights` and
  `/elgato/accessory-info`, RFC1918/link-local addresses only, ≤8 parallel requests, every request with a timeout.
- Per-light on/off, shared brightness/temperature ("Mixed" when they differ), drag reorder, inline rename,
  unreachable lights stay listed. Wi-Fi setup flow for factory-reset lights (nmcli, `192.168.62.1:9123`,
  opens Elgato's page). **Dropped:** the Python D-Bus tray helper (Gato's icon is always present).

### Camera (port of camera-tuning)
- Every V4L2 control (switch/slider/menu), saved per camera, reset to defaults, live preview
  (QtMultimedia), who-has-the-camera (`fuser` → process → window), real off switch (`pkexec tee
  …/authorized`, USB de-authorize; back on at reboot or `cameraOn`).
- Restore on plug-in **and** wake (logind `PrepareForSleep`), with a retry-and-verify policy: wait 3 s after
  the add event, write each control up to 6 times verifying the value (the Facecam answers EPIPE),
  debounce 2 s. Single restore path (replaces camera-tuning's `watch`).
- Facecam on USB 2 (`USB3-REQUIRED-FOR-FACECAM`, no /dev/video) is a named degraded state.

### Prompter (port of the Prompter plugin)
- Modes: mirror display (follow focus or pinned), mirror window (follows the window), mirror region (slurp),
  teleprompter (Markdown, `#`/`##` chapters, 5–300 px/s, font scale, eyeline marker, flip). Mirror options:
  flip, fit/cover, cursor. Uses `wl-mirror --stream`.
- Meeting autopilot (camera trigger via `fuser /dev/video*`, optional PipeWire mic trigger, window-class
  fallback; ask or instant; stop/remind 8 s after the call). Profiles per monitor-set fingerprint. Hotplug.
  Setup doctor (DisplayLink/evdi checks and fixes in a floating terminal, as upstream).
- Prompter detected by EDID make `IDI`, model starting "Elgato Prom". Monitor lists use **`monitors all`** so a
  disabled output reads as **Screen off**, not Disconnected.
- **Two controls:** *Stop* (stop mirror/teleprompter) and *Screen off/on* (disable the output with
  `hl.monitor({disabled=true})`). Screen off persists in state.json and is re-applied on every monitor change
  (Quickshell.Hyprland monitor events; Hyprland 0.56 emits no `configreloaded`). See DESIGN.md. Mirror and
  teleprompter actions turn the screen on first.

### Stream Deck
**Daemon `gato-deck` (Rust, `deck/`)**
- Crate `elgato-streamdeck` 0.14 (MPL-2.0, hidapi). Rendering with `image` + `ab_glyph`; GIF frames decoded
  and animated (frame rate capped at 15 fps per key); PNG/JPEG/SVG (`resvg`) images; Nerd Font glyphs;
  text label; live-source text/state.
- Runs as a **systemd user unit** `gato-deck.service` (survives shell restarts). Socket
  `$XDG_RUNTIME_DIR/gato/deck.sock` (0600). Reads `deck.json` and reloads on change (inotify); never writes it.
- Handles hotplug (KVM switches) from udev events, not a fast poll: reconnect and redraw by itself. Several decks at once, keyed by serial.
- Executes key/dial/pedal actions itself (commands via `sh -c` with a timeout; native Gato actions are
  commands `omarchy-shell stewartjarod.gato <method>`), runs live sources itself, so the deck works while
  the shell restarts. Native-state keys show the last pushed state.
- Sleep: goes dark on lock / screen power-off and wakes on unlock (the trigger source follows how Omarchy
  locks; also exposed as `sleep`/`wake` commands), plus the idle timeout in deck.json.
- `--takeover-check`: refuses to start while another process holds the deck (streamdeck-ui); reports it.

**Socket protocol (contract between daemon and DeckService; JSON lines, UTF-8, one object per line)**
Client → daemon: `{"op":"hello","client":"gato","version":1}` · `{"op":"devices"}` ·
`{"op":"palette"}` (read-only; answered to the requesting client only) ·
`{"op":"page","serial":S,"page":N}` · `{"op":"brightness","serial":S|null,"pct":N}` ·
`{"op":"state","key":"lights.on","value":true}` (native state, any JSON value) ·
`{"op":"theme","palette":{"background":"#…","foreground":"#…","accent":"#…","muted":"#…","urgent":"#…"}}` ·
`{"op":"sleep"}` · `{"op":"wake"}` · `{"op":"reload"}` · `{"op":"identify","serial":S}` (flash the deck) ·
`{"op":"press","serial":S,"control":"key|dial|strip|pedal","index":N}` (runs the real action: the same path as a hardware press,
a tap of down then up, so sleep, lock, gestures and `input` events apply; an unknown serial or an index the model lacks gets an `error` event with code `bad-request`) ·
`{"op":"var","action":"get","name":N}` (answered with `{"ev":"var","name":N,"value":V|null,"exists":B}`) ·
`{"op":"var","action":"list"}` (answered with `{"ev":"vars","vars":{N:V,…}}`, at most 64 KiB of variables) ·
`{"op":"var","action":"set","name":N,"value":V}` · `{"op":"var","action":"unset","name":N}` (daemon variables, see "Variables"; a bad name, a bad value or a change past a cap gets `bad-request` and stores nothing).
Daemon → client: `{"ev":"hello","version":1,"daemon":"x.y.z","caps":["v2"]}` (`caps` lists optional capabilities; `v2` = reads deck.json version 2; daemons without `caps` do not read v2) ·
`{"ev":"palette","palette":{"background":"#…","foreground":"#…","accent":"#…","muted":"#…","urgent":"#…"}}` (the keys palette the daemon draws with, `#rrggbb`, reply to `palette`) ·
`{"ev":"devices","devices":[{"serial":S,"kind":"Mk2","keys":15,"cols":5,"rows":3,"dials":0,"strip":null,"pedals":0,"page":0,"connected":true}]}` ·
`{"ev":"input","serial":S,"control":"key|dial|strip|pedal","index":N,"action":"down|up|cw|ccw|press|release|tap|swipe-left|swipe-right","ticks":N}` ·
`{"ev":"page","serial":S,"page":N}` · `{"ev":"error","code":"permission|busy|config|…","message":"…"}`.
Unknown ops get an `error` event, never a disconnect. Version bump on any breaking change.
Limits (the daemon disconnects, it never grows or waits): only clients running as the daemon's own uid are served (`SO_PEERCRED`); the socket is the only access control, so any process of that user may connect, and there is no idle timeout. A line over 64 KiB closes the connection; the daemon stops reading a client while 16 of its lines wait to be handled (the socket then pushes back on the sender; so at most 16 × 16 × 64 KiB = 16 MiB of unhandled input in all); at most 16 clients at once (the 17th gets `{"ev":"error","code":"busy","message":"too many clients"}` and is closed; `gato` reports "gato-deck is busy (too many clients)"); events wait in a per-client queue that never holds up the event loop, and a client with over 4 MiB queued (it stopped reading) is dropped. `state` keeps at most 256 keys and 1 MiB in all (`bad-request` beyond); `var` at most 256 variables and 64 KiB in all. The socket folder is created 0700 and must be a real directory owned by the user.
Additions made by the daemon (backwards-compatible): `devices` entries also carry `name`, `pages`,
`brightness`, `sleeping`, and `status` (`ok|busy|nohid|permission`); `strip` is `{"segments","w","h"}` or null;
Pedal reports `keys:0, pedals:3`; `error` may carry `serial`; codes `busy|permission|nohid|open|config|bad-request|unknown-op|var`;
`page` accepts `"next"|"prev"`; strip swipe-left = next page (unless the segment's `on` defines the swipe). Lock detection: Omarchy locks via the shell's
ext-session-lock (logind never sees it), so the daemon polls `hyprctl -j monitors` for the `LOCK` blocker
(as `omarchy-hyprland-session-locked` does). Hotkeys use `hyprctl -q eval "hl.dispatch(hl.dsp.send_shortcut({...}))"`
(Hyprland 0.56 rejects `dispatch sendshortcut`). streamdeck-ui holds the deck via libusb, so no hidraw node exists
while it runs; after it is retired the deck may need a replug.

**deck.json (schema v2, written by the editor; v1 still loads exactly as before)**
```json
{ "version": 2,
  "handBack": "streamdeck -n",
  "decks": { "<serial>": { "name": "Desk", "brightness": 70, "sleepAfterMin": 10, "model": "Mk2",
    "pages": [ { "name": "Home", "apps": [],
      "keys":   { "0": { "icon": "glyph:󰌵|file:~/x.png|file:~/x.gif", "label": "Lights",
                         "color": null, "action": {"type":"gato","method":"lightsToggle"},
                         "stateFrom": "lights.on", "source": null },
                  "5": { "use": "github-ci", "with": { "repo": "owner/name" }, "label": "ci",
                         "on": { "hold": {"type":"page","to":1} } } },
      "dials":  { "0": { "label": "Bright", "cw": {...}, "ccw": {...}, "press": {...}, "valueFrom": "lights.brightness" },
                  "1": { "use": "volume", "with": { "step": 2 } } },
      "strip":  { "0": { "label": "…", "valueFrom": "…" } },
      "pedals": { "0": { "press": {...}, "release": {...} } } } ] } } }
```
`version` is 1 or 2; anything else rejects the file. The daemon never rewrites the file, and the editor writes v2
only when it saves. A v1 document is read as it always was: its inline fields behave exactly as before, and the
v2-only fields (`use`, `with`, `on`, page `apps`, the actions `toggle`, `sequence`, `wait`, `back` and `block`) are
rejected in it with "needs version 2". A deck or page `name` holds at most 64 characters ("name is over 64 characters"
otherwise). The file is at most 4 MiB. A schema error in `deck.json` itself rejects the whole file and the last good
config stays in use, except for keys 0.3.0 ignored, which never do: a v1 inline source's `per_control`/`background`
and a toggle's stray `var` are warnings, and a hotkey `window` problem disables only its control. A missing block or a bad input does not: it disables that one control (see Blocks).

*Inline controls* (a key with no `use`; the v1 shape) are read as they always were:
- Action types: `command` (`{"type":"command","run":"…"}`), `page` (`{"type":"page","to":N|"next"|"prev"}`),
  `gato` (`{"type":"gato","method":"…","args":[…]}`, runs `omarchy-shell stewartjarod.gato <method>`), `hotkey`
  (`{"type":"hotkey","keys":"SUPER, Return"}`, sent as `hyprctl -q eval "hl.dispatch(hl.dsp.send_shortcut({...}))"`).
- Live source: `{"run":"cmd","every":60}` printing a JSON object of optional
  `{"title","value","text","icon","iconColor","color","band","bandColor","state","progress"}`. Keys are tiles laid out on the
  old 72 px grid: title, then value or icon, then up to two caption lines, then the band. The key label is the
  title when there is a value or band, and the first caption otherwise. Only a bool state is drawn, as lit or faded.
  Timeout = min(every, 20) s; a failing source shows a "!" state. When a key's action ends, its source re-runs at once and
  again 1 s later. An inline source maps to a `program` poll (`sh -c`), `stateFrom` to the `gato` behavior.
- Default colours come from the pushed theme; explicit `color`/images override.

**Templates (v2 documents and `block.json` only).** A string with `{state.a.b}` and `{input.x}` placeholders, optionally
filtered: `{input.repo|basename}`. Filters: `basename`, `upper`, `lower`, `round`, `pct` (a 0-100 value rounded and
clamped, no `%` sign), `default:'text'`; they chain left to right. A placeholder must read `state` or `input.<name>`
and use only those filters: anything else (`${HOME}`, `{}`, `{ cmd; }`, `{input.x|shout}`) is a validation error in
every template (shell lines, render slots and their `when` results, block state params); `{{` writes a literal brace.
A missing field renders as an empty string. `{{` is a literal `{` (a lone `}` is already literal). In a v1 document braces are never
special: `command.run`, `hotkey.keys` and `source.run` pass verbatim (ruling R1), so the editor escapes every `{` to
`{{` in those strings when it saves a v1 document as v2. **A templated command never reaches a shell.** A `command.run`
(top level, toggle branch, sequence step or `on`) with at least one placeholder is an argv command: it is split with
shell-words rules (blanks separate words; single quotes are literal; double quotes allow only `\"` and `\\`; a
backslash outside quotes escapes the next character), each placeholder is replaced by its raw value inside its word
(no quoting, no splitting), and the words are exec'd directly with the usual cwd, environment, timeout and process
group. A value is therefore one literal argument whatever it contains (`'; rm -rf ~; '`, `$(id)`, backticks, spaces).
Validation (daemon and editor, same messages) rejects in such a command any unquoted ``| & ; < > ( ) $ ` * ? [ ] { } ~ #``
or a line break ("commands that use {…} values run without a shell: move pipes, redirects and variables into a script
and pass values as arguments"; a block does that in its `act` script, fired by a `block` action), a `$` or backtick inside double quotes, an unterminated quote, a trailing backslash, and a
placeholder in the program word ("a {…} value cannot choose the program"). A `command.run` without placeholders runs as
`sh -c` exactly as before, with `{{` as `{`. Strings always run by `sh -c` (an inline v2 `source.run`, a block `program`
with `shell: true`) may use `{{` but no placeholder, and a `program`'s `run` takes none either: values go in `args`
(argv, no shell). `hotkey.keys` is rendered, then validated as usual (only key and modifier names reach Hyprland).

**Blocks.** A block is a folder `~/.config/omarchy/gato/blocks/<name>/` (`$XDG_CONFIG_HOME`; names `[a-z0-9-]+`, unique)
holding `block.json`, optional scripts (any language, executable) and `assets/`. The daemon watches the folder and
reloads when a `block.json` or a block folder changes. A control uses a block with `use` and `with`:
`"5": { "use": "github-ci", "with": { "repo": "owner/name" }, "label": "ci" }`. Keys, dials, strip segments and pedals
all take `use`/`with`/`on`. Fields set on the control override the block for that control: `label` (the `title` slot),
`icon`, `color`, and `on` entries (`action` is `on.press`; `on` wins over `action`; dials' `cw`/`ccw`/`press`/`release`
and pedals' `press`/`release` are `on` entries too). A control that cannot resolve (no such block, a bad `block.json`, a
block for another control kind, a bad or missing input, a `block` action with no script) draws the `!` face and the
daemon sends one `block-error` event; every other control carries on.

`block.json` fields (any other key is an error):

| Field | Meaning |
|---|---|
| `schema` | must be `1` |
| `name` | must equal the folder name |
| `description` | one line, required |
| `controls` | non-empty list of `key`, `dial`, `strip`, `pedal` the block suits; using it elsewhere is a config error |
| `inputs` | `{ "<name>": { "type": "string\|number\|bool\|enum\|color", "required", "default", "values" (enum only), "description" } }`. A `color` is `#rrggbb` or a theme word. Errors name the block, the input and the reason. |
| `state` | at most one state source: `{ "use": "<behavior>", …params }` |
| `render` | slots, below |
| `on` | `{ "<input>": <action> }`, below |
| `hosts` | hosts an `http` source, an `http` action or a `url:` icon may reach: a literal host, or exactly `"{input.<name>}"` for a declared string input (any other `{`/`}` in an entry, or an undeclared or non-string input, is an error). The control's value for an input-bound entry must be a LAN host (see HTTP scope) |
| `act` | the script a `block` action runs: a literal path inside the folder (no `..`, no placeholders) |

`block.json` is read only if it is a regular file of at most 256 KiB. Defaults are applied, inputs are type-checked
against their spec, and an input a block does not declare is rejected.

**State behaviors** (`state.use`). The source's result is the control's `state` for templates and expressions.

| `use` | Params | `state` |
|---|---|---|
| `program` | `run` (required), `args` (list of templates), `mode` `poll` (default) or `stream`, `every` (seconds, default 60, at least 1), `shell` (default false), `per_control` (default false: one source per control, with `GATO_CONTROL`) | the JSON object the program printed |
| `pipewire` | `target`: `sink` (default), `source` or a `node.name` | `volume` (0-100), `muted`, `name` |
| `mpris` | `player`: `active` (default) or a bus-name suffix such as `spotify` | `title`, `artist`, `album`, `status`, `art` (a cached local image file), `position` and `length` (whole seconds), `player`; no player gives `{"status":"Stopped"}` |
| `hyprland` | `event` (required), `field` | `activewindow`: `class`, `title`; `workspace`: `workspace`; any other event: `event`, `data`. With `field`, that field plus `value` |
| `file` | `path` (template), `format` `json` (default), `kv` or `text` | the parsed contents (`text`: `{"text": …}`; a non-object JSON value: `{"value": …}`); dotted keys such as `a.b` are also nested |
| `http` | `url` (template), `path` (dot path into the JSON), `every` (default 60, at least 10), `headers` (name to template) | the JSON object at `path` (anything else: `{"value": …}`) |
| `clock` | `format` (default `%H:%M`), `date` (default `%a %d %b`); a strftime subset: `%H %M %S %I %p %a %b %d %Y %%`; `tz` (template; an IANA zone from `/usr/share/zoneinfo`, default local time) | `time`, `date` |
| `gato` | `key`, a native state key pushed by the shell | `{"value": <pushed value>}` (the daemon reads its pushed states; there is no process) |
| `obs` | `host` (template of `{input.*}`; default `127.0.0.1`; must be a LAN host, see HTTP scope), `port` (default 4455), `password` (exactly `{input.<name>}`, an input that is empty or `secret:<name>`), `input` (template of `{input.*}`, an OBS input name, at most 256 bytes) | `connected`, `scene`, `streaming`, `recording`, `studio`, `preview`, and `muted` with `input` (see OBS) |
| `var` | `name` (template of `{input.*}` only; a secret or empty input is refused; must render to `[a-z0-9_.-]{1,64}`, else the control is an error) | `{"value": <variable>}` (`null` when unset; held by the daemon, no process) |

Any `state` may also say **`background: true`**: the source keeps running, and its state current, while the block is on any
page of a connected deck, not only the shown one (no action fires off-page; a source script may do its own side effect).
At most 8 background sources per daemon, counted as distinct sources (a source shared by several controls counts once,
while each control of a `per_control` source is its own source, with its own slot and its own stream off-page;
`var` and `gato` are not sources); the first 8 in control order (deck serial, page, control kind, index) keep running, the
rest run only while shown, with one log line each time that list changes. Background sources stop on deck disconnect and
reload exactly like shown ones (a stream 5 s later). `background` on an inline source in a v2 `deck.json` is a validation error; a v1 file ignores it with a warning (`live
source: 'background' is ignored in version 1 (it only works in a block's state)`), and saving the file as v2 (editor or
`gato`) drops it.

Rules a block author must know:
- `program` without `shell` runs `run` as a program with `args` as argv and no shell. `run` is a bare name looked up on
  `PATH` or a relative path (`./ci.sh`) inside the block folder, and names the program itself: no placeholder. With
  `shell: true`, `run` is an `sh -c` line that may use `{{` but no placeholder, and `args` is not allowed.
  Scripts run with cwd = the block folder, `PATH` = the daemon's plus `~/.local/bin`, and every input in
  `GATO_INPUT_<NAME>` (upper case, `-` becomes `_`).
- **`GATO_CONTROL`** = `<serial>:<page-index>:<kind>:<index>` (page and index from 0, kind `key`, `dial`, `strip` or
  `pedal`), stable while the deck layout is unchanged (reordering pages renumbers it). Act scripts always get it. A
  `program` source gets it only with `per_control: true`, which also adds it to the source's identity, so each control
  runs its own source; without the flag identical `(block, inputs)` controls keep sharing one source and no control id is
  set (a shared source has no single control). The serial keeps only `[A-Za-z0-9._-]` (others become `_`).
  `per_control` on an inline source in a v2 `deck.json` is a validation error; a v1 file ignores it with a warning
  (`live source: 'per_control' is ignored in version 1 (it only works in a block's program state)`), and saving the file
  as v2 drops it.
- `poll` prints one JSON object (at most 64 KiB) and has a deadline of min(every, 20) s. `stream` keeps running and
  prints one JSON object per line (at most 16 KiB per line); it has no deadline and restarts when it ends or floods,
  after 1 s doubling to 5 min (reset after a 60 s run). Output over a cap, or that is not a JSON object, is an error
  (the `!` face), never truncated. Stream updates are coalesced to the newest, about 20 a second; more than 1000 lines a
  second for 2 s in a row counts as a flood and restarts the stream.
- Sources run only while a control using them is on the current page of a connected deck (or, with `background: true`,
  on any page of one; see above). A sleeping deck keeps its
  sources running, so it wakes to fresh values. Identical `(block, inputs)` pairs share one source across keys and decks.
  A stream no longer wanted stops after 5 s; a poll no longer wanted keeps its schedule and last result for 10 minutes, so
  flipping back within `every` does not run it again. `pipewire`, `mpris` and `file` share one subscription each (one
  `pw-dump --monitor`, one `busctl --user monitor`, one inotify watcher) that exists only while some source uses it. The
  Hyprland event reader always runs (auto page switching needs it). `obs` sources share one websocket per
  `(host, port, sha256(password))`, open only while some source uses it.
- **Secrets.** A string input may be `"secret:<name>"`. It is resolved at run time with `secret-tool lookup gato <name>`
  (2 s deadline, 4 KiB cap, cached 5 minutes) and goes only into `GATO_INPUT_<NAME>` or an `http` header, of a source or
  an `http` action (a header value
  of exactly `secret:<name>`, or a template using the input), or into the daemon's own answer to OBS's auth challenge
  (an `obs` `password`; resolved in-process on a worker, never in argv, an environment or a log). In `run`, `args`, `url` and every other template it renders
  as an empty string, so it never reaches argv, logs or a render. Never put a secret in `deck.json` or `with`.
- **File scope.** A `file` path (`~/` is expanded) must resolve, after symlinks, inside `$HOME` or `$XDG_RUNTIME_DIR`. It is
  refused under `~/.ssh`, `~/.gnupg`, `~/.local/share/keyrings`, `~/.password-store` and another block's folder. The file
  is opened with no symlink at the end, must be a regular file and at most 64 KiB, and is re-read on every change.
- **OBS.** An `obs` state talks obs-websocket v5 over plain `ws://` (tungstenite, no TLS; the HTTP upgrade and its
  `Sec-WebSocket-Accept` check are the daemon's own) to a LAN host only (HTTP scope's rule; `localhost` means 127.0.0.1; a
  `.local` name is looked up on every connect, within 2 s, and refused if any address is public). Hello → Identify
  (`authentication` = base64(sha256(base64(sha256(password + salt)) + challenge)) when OBS asks; `eventSubscriptions` =
  Scenes | Outputs | Ui) → Identified, then `GetCurrentProgramScene`, `GetStreamStatus`, `GetRecordStatus`,
  `GetStudioModeEnabled` (and `GetCurrentPreviewScene` while studio mode is on); after that only the events
  `CurrentProgramSceneChanged`, `CurrentPreviewSceneChanged`, `StreamStateChanged`, `RecordStateChanged` and
  `StudioModeStateChanged` change the state (no request polling; the open socket is read with a 100 ms timeout, so an up connection wakes at
  10 Hz). Subscribers get the newest state at most every 50 ms (`FORWARD_EVERY`, as for streams): a burst of events is
  coalesced and its last state always delivered; coming up and going down are sent at once. Until identified and read, and whenever the connection is down,
  the state is `{connected: false, scene: "", streaming: false, recording: false, studio: false, preview: ""}`; scene
  names are cut to 256 bytes. With `input`, the connection also subscribes to Inputs events (via Reidentify when a
  following source joins a live connection), reads `GetInputMute` once per followed input and applies
  `InputMuteStateChanged` for it; `muted` is false until read or when OBS has no such input. One connection per `(host, port, sha256(password))`, on its own thread, alive while a source
  uses it; it reconnects after 1 s doubling to 5 min (reset after a 60 s connection) and logs each new reason once (host
  and port only). A press of an `obs` action while it is down ends the current wait at once (at most once per 5 s per
  connection). A source stopped by a page change (after the 5 s grace) or a reload drops its connection; the next one
  looks the password up again (cached 5 minutes), so a changed keyring password is used from then on. Caps: 1 MiB per message and frame, 5 s TCP connect, 10 s for upgrade + Hello + Identified, 10 s per
  request (a request past it drops the connection), 64 requests waiting, a ping after 30 s of silence and 10 s to hear
  back, more than 1000 messages a second for 2 s is a flood; each ends the connection and backs off.
- **Helper tools.** `curl`, `busctl`, `pw-dump` and `hyprctl` are found on the daemon's own `PATH` (the one systemd or the
  shell started it with), not a fixed path; so is `secret-tool`, except that `/usr/bin/secret-tool` is preferred when it
  exists. Whoever controls the daemon's `PATH` controls these tools.
- **HTTP scope.** Requests go out through `curl` (the URL, headers, body and any pin are fed on stdin, never argv; no
  redirects; 5 s timeout; 256 KiB body cap for a source). The URL must be `https`, or `http` to a LAN host, and its host
  must be in the block's `hosts` (both rules apply; case-insensitive). Anything else is refused.
  - A **LAN host** is `localhost`, a loopback or private IPv4 literal (`127/8`, `10/8`, `172.16/12`, `192.168/16`,
    link-local `169.254/16` except `169.254.169.254`, so plain http never reaches the cloud metadata address, not even
    as a literal `hosts` entry or a deck.json url), `[::1]`, or a `<labels>.local` name (`100.64/10` is not). An input-bound `hosts` entry takes
    the control's value (trimmed once at resolve time, so templates render the trimmed value), which must be a bare LAN
    host (no scheme, user name, port, path or IPv6 literal; lower-cased; never `169.254.169.254`); otherwise, or when the input holds a
    secret or is unset, the control is an error. A public host needs a literal entry.
  - A `.local` name is resolved by the daemon (`getaddrinfo`) once per request on the worker thread, 2 s deadline, at most
    4 lookups in flight. Every address must be loopback or private and not `169.254.169.254` (IPv4 as above; IPv6 `::1`,
    `fe80::/10`, `fc00::/7`;
    IPv4-mapped by its IPv4 address), else the request is refused without contacting anything. curl is then pinned to the
    first IPv4 address (`resolve = "host:port:addr"`), so it never resolves the name itself (no DNS rebinding). Requests
    to any LAN host set `noproxy = "*"` (a proxy from the environment is never used for them) and `--proto =http,https`;
    other requests keep `--proto =https`.
- **Cover art** (`mpris`) is shown only from the art cache (`~/.cache/gato/art`, 0700 folder and 0600 files, newest 200
  kept). `https` art from a public host (the player picks the URL, not the block; a web page's Media Session artwork, for a
  browser) is downloaded once; `file://` art from anywhere (players use `/tmp`) is copied in if it is a regular file we own.
  Art is never fetched over plain `http`, from a literal loopback, private, link-local, unspecified or reserved IP (IPv4,
  IPv6, IPv4-mapped or IPv4-compatible IPv6, in any form curl accepts), from a name without a dot (`localhost`,
  `localhost6`, LAN names), or from `*.localhost` or `*.local`; names are not resolved.
  Either way the image is at most 2 MiB, must start with a PNG or JPEG signature, and its header must say at most
  1024 x 1024 pixels (checked before anything is cached or decoded).
- **Clock zones.** `tz` must be `[A-Za-z0-9_+-]` segments joined by `/` (no empty, `.` or `..` segment, not absolute,
  at most 128 bytes), resolve after symlinks to a regular file inside `/usr/share/zoneinfo`, be at most 256 KiB and be
  TZif. The daemon reads the file itself (transitions plus the POSIX footer); it never sets `TZ`. A bad zone is the `!` face.
- **URL icons.** `url:<https url>` (templated) is shown only from the art cache. A block's `url:` host must be in its
  `hosts`, checked on the rendered URL at draw time (state may fill in any part of it). It is fetched under the cover-art
  rules above (https, public hosts only, 2 MiB, PNG/JPEG, at most 1024 x 1024, 5 s, no redirects), off the daemon thread:
  at most 4 downloads at once, one per URL, one new URL per control per 10 s, a failed URL retried after 5 minutes; log
  lines name the host only. Until it is cached, the next `|` candidate
  shows. `deck.json` accepts `url:` (v2) only on a key that uses a block, as a fixed `https://` address (a `deck.json`
  icon is never templated; placeholders work in a block's `render.icon`); that typed icon may name any public host.
- **Icons.** Every icon file is opened with `O_NONBLOCK` and must be a regular file (`fstat`), so a FIFO is skipped, never
  waited on. Decoding is capped at 2048 x 2048 pixels and 64 MiB of memory; an SVG file at 4 MiB. A `file:` path that a
  block provides (fixed in `render` or templated from state, e.g. `file:{state.art}`) must be in the art cache or pass the
  file scope above (its own folder allowed). `asset:<file>` is a file inside the block's own folder: relative, no `..`,
  still inside after symlinks. An `icon` typed in `deck.json` (inline or on a `use` key) keeps the v1 rule: any regular
  file. `asset:` needs version 2.

**Variables.** Daemon-held values, global to the daemon and keyed by name (`[a-z0-9_.-]{1,64}`), so several controls can
share one (`counter` with different `name` inputs keeps separate counts). A value is `true`, `false`, a number or text of at
most 256 bytes (UTF-8); at most 256 variables and 64 KiB in all, measured as the compact JSON object `vars.json` holds. A
change past a cap (a new name at 256, or one that would pass 64 KiB), a wrong type (`toggle` on a non-bool, `add` on a
non-number, a sum that is not finite) or a bad rendered name stores nothing: a key's change is reported as
`{"ev":"error","code":"var","message":…}` (no `serial`: the deck is fine; sent and logged once until the message changes
or a key's change succeeds), a socket change as
`bad-request`. A change redraws every shown control whose `var` source has that name, at once (no polling). In a `sequence`
a variable step applies when the sequence reaches it, after earlier waits. There is no automatic clean-up: manage them with
`gato ctl var list|get|set|unset` or the `var` op. Persisted to `$XDG_STATE_HOME/gato/vars.json` (folder 0700, file 0600,
temp file + rename, then the folder is synced; at most one write a second: the first change after a quiet second is
written at once, later ones within a second, a failed write is retried a second later, and SIGTERM/SIGINT write what is
left before the process ends by that signal as before; the catch is one-shot, so a second SIGTERM/SIGINT ends a
wedged daemon at once). Missing parent folders get the default mode; only the `gato`
folder is made 0700, and a `gato` that is a symlink or not a folder is refused (nothing written). Read at start through the
capped regular-file reader (80 KiB, `O_NONBLOCK`, `O_NOFOLLOW`, a regular file); a file that is not an object of valid
names and values within the caps is renamed to `vars.json.bad` (replacing an older one, logged) and the daemon starts with
none; one that cannot be read at all (permissions, I/O error, a symlink) is left alone and nothing is saved that run.

**Render** (`render.<slot>`): `icon` (`glyph:X`, `file:PATH`, `asset:FILE`, `url:https://…` or candidates joined by `|`, the first that
exists wins),
`title`, `value`, `caption` (one or two lines separated by `\n`), `band`, `bandColor`, `color` (key background),
`progress` (a number 0-100, a bar along the bottom edge). Each slot is a fixed value, a template string, or a `when`
list `{ "when": [ { "if": "<expr>", "then": <value> } ], "else": <value> }` (first true arm wins; a `then`/`else` string
with `{` is a template). Expressions are a tiny fixed grammar: a field (`state.x`, `input.x`), a comparison
(`== != < <= > >=`) against a literal (number, `'string'`, `true`, `false`, `null`) or another field
(`state.workspace == input.n`), `and`, `or`, `not`, parentheses and truthiness; at most 1024 bytes and 32 levels deep.
No functions, no loops. A missing field is falsy and fails every ordering comparison. Field against field: numbers or
numeric strings on both sides compare as numbers, other scalars as text, null or missing only by `==`/`!=`. Theme words (`accent`,
`muted`, `urgent`, `foreground`, `background`) resolve from the pushed palette. A block control draws only its slots; a
v1 inline key draws exactly as before.

**Actions** (`on.<input>`; `action` of an inline key is `on.press`). Existing: `command`, `page`, `hotkey`, `gato`. New in v2:
- `toggle`: `{ "type": "toggle", "if": "<expr>", "then": <action>, "else": <action> }`, decided against `state` at press time.
- `sequence`: `{ "type": "sequence", "steps": [ <action>, { "type": "wait", "ms": 300 }, <action> ] }`. `wait` is valid only
  as a step. Nesting is at most 2 deep, the waits sum to at most 10 000 ms, and the whole sequence is killed at 10 s.
- `back`: the page shown before the last page change on that deck (including a change made by auto page switching).
- `block`: `{ "type": "block", "input": "<name>" }` runs the block's own script as `<script> act <input> [ticks]`
  (cwd = the block folder, inputs in `GATO_INPUT_*`, the control in `GATO_CONTROL`, no shell; `input` defaults to the input that fired, `ticks` is the dial
  turn count). The script is the block's `act`; if there is none, a `program` state whose `run` is a literal relative path
  (not `shell`, no placeholders) is used; otherwise the control is a config error.
- `set`: `{ "type": "set", "var": "<name>", "value": <true|false|number|text> }`; `toggle` with `var` (and no
  `if`/`then`/`else`): `{ "type": "toggle", "var": "<name>" }` flips a `true`/`false` variable (absent becomes `true`);
  `add`: `{ "type": "add", "var": "<name>", "by": <number> }` (absent starts from 0; a dial turn of N ticks adds N × `by`).
  `var` may use only `{input.*}` placeholders (no `{state.*}`); an input that is a secret, or that renders empty (missing, optional without a default, `""`), is refused rather than collapsing several controls into one variable such as `count.`; the result must be a variable name. A dial turn of N ticks flips a `toggle` with `var` once. A repeated
  key in an action object is not an error (the last one counts). `{ "type": "toggle" }` with neither form is an error;
  a `var` next to `if`/`then`/`else` is ignored (a classic toggle) with the warning `toggle: 'var' next to 'if', 'then'
  and 'else' is ignored (a classic toggle)` in `gato check` and the editor. See "Variables".
- `http`: `{ "type": "http", "method": "POST"|"PUT", "url": "<template>", "headers": { "<name>": "<template>" }, "body": <json>|"<text>" }`.
  Unknown keys are an error. `url`, header values and every string in `body` (not object keys) are templates of `{input.*}`
  only. `body` JSON is sent compact as `application/json`, text as `text/plain; charset=utf-8` (a `Content-Type` header
  wins), at most 64 KiB as written and as rendered, with curl's `data-raw` (no `@file`); no `body` sends no body and no
  `Content-Type`. Header names are HTTP tokens other than `Host`, `Content-Length` and `Transfer-Encoding`
  (case-insensitive), values one line; a value of exactly `secret:<name>` or a template using a secret input is resolved on the worker right
  before the request. A secret input in `url` or `body` makes the control an error. Host rules: HTTP scope above, against
  the block's `hosts`. Written in `deck.json`, the `url` must have no placeholder, must pass the URL check at load (the
  error is `http 'url': <reason>`, the editor's too), and is not held to any `hosts` list
  (`https` to any host, `http` to a LAN host, `.local` pinned as above). 5 s (`--max-time`), plus at most 2 s for a name
  lookup; the response is read up to 64 KiB (`--max-filesize`) into `/dev/null` and only `%{http_code}` is kept; no
  redirects. One request per press (dial ticks do not repeat it) and at most one in flight per control: a press (or a
  sequence step) while one is pending sends nothing and logs once. A status outside 200-299, a refusal or a curl failure
  logs `http action to <host>: status <code>` or `… failed: <reason>` (no path, query, headers or body) and shows the key's
  error face (`!`) for 1.5 s (a config reload clears it); other controls only log. The `gato add` confirmation lists each
  as `http <METHOD> <url as written>` under the commands.
- `obs`: `{ "type": "obs", "request": "<request>", "data": { … } }`. Unknown keys are an error. `request` is one of
  `SetCurrentProgramScene` (`sceneName`), `ToggleStream`, `ToggleRecord`, `StartStream`, `StopStream`, `StartRecord`,
  `StopRecord`, `ToggleInputMute` (`inputName`), `SetStudioModeEnabled` (`studioModeEnabled`); each listed field is
  required and no other is allowed. Text fields are templates of `{input.*}` only (no secret input: the control is an
  error), non-empty, at most 256 bytes as written and as rendered; `studioModeEnabled` is `true`, `false` or a template
  rendering to one of them. It goes to the control's own `obs` state's target (host, port, password), or `127.0.0.1:4455`
  without a password when the control has no `obs` state, through the shared connection when one exists (while it is
  down the press triggers an immediate retry, rate-limited, and waits for it), else on a connection of its own (closed
  after the answer), 10 s in all. At most one in flight per control (shared with `http`).
  A refusal (`requestStatus.result` false), a timeout or an unreachable OBS logs `obs action <request> to <host>:<port>
  failed: <reason>` (never the password) and shows the key's error face for 1.5 s. The `gato add` confirmation lists each
  as `obs <request> <data>` under the commands, and `gato info` and the confirmation show an `obs` state as "OBS
  websocket (ws://) at <host>, port <port>" with the hosts.
- `hotkey` with `window`: `{ "type": "hotkey", "keys": "CTRL SHIFT, M", "window": "<class>" }` sends the keys to a window
  of that class without focusing it. v2 only (`hotkey 'window' needs version 2`); a non-text value is `hotkey 'window'
  must be text`. In `deck.json` every `window` problem (those two, a placeholder, a bad class) refuses that control only:
  it resolves to an error `<field>: <problem>` (`action: …`, `cw: …`, `on 'hold': …`; the `!` face, a `block-error`
  event and a `gato check` error), the rest of the file loads, and nothing is ever sent to the focused window instead
  (ruling F11; the editor shows it on the action row). A `hotkey` object has only `type`, `keys` and `window`; any other key is ignored, as in 0.3.0
  (deck.json and block.json, v1 and v2: it never refuses the file or the control). `gato check` (a warning, the exit
  code unchanged) and the editor (the action row's warning) report each one as `hotkey: unknown key '<k>' (ignored)`,
  or `hotkey: unknown key '<k>' (ignored — did you mean 'window'?)` when `<k>` is within edit distance 2 of `window`;
  `gato check` prefixes the JSON pointer of the action. In deck.json `window` must be written out (any
  placeholder is `hotkey 'window' in deck.json must be written out`); in block.json it is a template of `{input.*}`
  only (`hotkey 'window' may only use {input.…} values`). Written out, and again once rendered, it must be
  `[A-Za-z0-9._-]`, at most 128 characters, not starting with `.` or `-`, without `..` (the launch block's class rule;
  the editor uses the same messages). On the action worker: `hyprctl -j clients` (2 s, 1 MiB, through the bounded
  runner) is parsed as a JSON array, windows with `"mapped": false` or an address other than `0x` plus 1-16 hex digits
  are skipped, the class matches exactly ignoring ASCII case, and among several the lowest non-negative `focusHistoryID`
  wins (none or negative comes last). Then `hyprctl -q eval "hl.dispatch(hl.dsp.send_key_state({ mods = '…', key =
  '…', state = 'down', window = 'address:0x…' }))"`, 50 ms, and the same with `state = 'up'` (the up is sent even when
  the down failed, or past the action's cap). Only the checked address and the hotkey's key and modifier names reach the
  Lua source. No match is "not running": nothing is sent (never the focused window), the log line names the class only,
  and the key's error face shows for 1.5 s; a rendered class or key spec that fails the check is refused the same way
  before `hyprctl` runs at all. A dial turn of N ticks looks the window up once and sends N down/up pairs. One request
  claim per planned action: the first request step (`http`, `obs` or window hotkey) of a control takes it when the
  steps are planned, and every later request step of the same action shares it, so a sequence mixing them sends all of
  them in step order. Only the last one reports (`RequestDone`), failed when any of them failed (the key's error face). A
  press while the claim is held is dropped with one log line; the claim is released by that report, when a sequence
  stops at its cap before the reporting step (reported as failed), on a config reload, or after 15 s. Each claim has a
  number the report carries, so the end of requests sent under a claim that is gone (a reload, or a later press's claim)
  is ignored: no stale error face, no freed slot. `hyprctl eval` exits 0 even when
  Hyprland does not know a key name or the window closed mid-send, so neither shows the error face. `hyprctl` is a
  `PATH` lookup, as for the other hotkeys.
`command`, `gato`, `hotkey` and `block` have a 10 s deadline; the whole process group is killed on timeout. A dial turn of N
ticks (at most 20) repeats `command`, `gato` and `hotkey` N times; a `block` action gets the ticks as an argument instead
and a `sequence` runs once. In a v2 document `{input.*}` and `{state.*}` are available in `command.run` (which then runs without a shell, see
Templates) and `hotkey.keys`.

**Inputs** (`on` keys): keys `press`, `release`, `hold`, `double`; dials `cw`, `ccw`, `press`, `release`; strip segments
`tap`, `swipe-left`, `swipe-right`; pedals `press`, `release`. Any other event name is a validation error: in a deck.json
control's `on` it must be an input of that control; in a `block.json` `on` it must fit at least one of its `controls`, and
a control using the block only gets the entries for its own kind. Gestures are for keys only. `hold` fires after
500 ms down; when a key defines `hold`, its `press` fires on release if the hold did not fire, so exactly one of the two fires.
`double` is a second press within 300 ms of the first; when defined, a single `press` waits out the window. A key that defines
neither fires `press` on down with no delay, as in v1. `release` fires on up, once per gesture. Sleep, lock, a page change or a
reload cancels a pending gesture: nothing fires for it (a press during sleep onset is dropped, as sleep already swallows
presses). A strip segment's `tap` and `swipe-left`/`swipe-right` run its own `on` entries (deck.json or its block's).
Without one, as in v1, a tap presses the segment's dial and a swipe changes page (left next, right previous).

**Auto page switching.** A page may carry `"apps": ["firefox", "com.mitchellh.ghostty"]`, matched exactly and
case-insensitively against the focused window's Hyprland class (needs version 2).
- The daemon reads Hyprland's event socket (`$XDG_RUNTIME_DIR/hypr/<signature>/.socket2.sock`, re-found on every
  reconnect, which backs off 1 s doubling to 5 min). On every (re)connect it asks `hyprctl -j activewindow` once, so decks
  follow the app focused at startup. With no Hyprland folder the feature is off and logged once.
- A focus event is a change of the focused window's class (the text before the first comma of `activewindow`; title
  changes of the same window are not). Bursts (alt-tab) settle first: only the latest class after 150 ms is acted on.
- When a linked app gains focus, each deck with a page linked to it shows that page. When focus moves to an unlinked app,
  or to no window (an empty class), the deck returns to the page last picked **by hand**. That page starts as the page shown
  when the daemon starts and is not saved across restarts. If two pages list the same app, the first wins (the editor warns).
- A manual page change (page key, swipe, `back`, the `page` op, the editor) becomes the new "last by hand" page and wins until
  the next focus event.
- While a deck sleeps or the session is locked, focus changes wait. On wake the latest one that came in meanwhile is applied
  once. Waking is not itself a focus event: a page picked by hand survives a sleep with the same app still focused. A
  config change re-applies the current focus unless a page was picked by hand since.
- `devices` entries say what put the deck on its page in `pageSource` (`manual` or `app`).

**Protocol additions (v1 stays version 1; additive).** `devices` entries carry `pageSource: "manual"|"app"`. New event
`{"ev":"block-error","serial":S,"control":"key|dial|strip|pedal","index":N,"block":"<name>"|null,"message":"…"}`, sent once per
change of a control's message, and again to a client that connects later.

Keys the editor writes beyond the shape above (see `DeckModel.js`, `DeckService.qml`):
- **`handBack`** (top level, optional text): the command "Hand back" runs after stopping `gato-deck`. Default
  `streamdeck -n` (`DEFAULT_HAND_BACK`). Run with `setsid -f uwsm-app -- sh -c`.
- **`model`** (per deck, optional): the layout name (a key of `Model.LAYOUTS`, e.g. `Mk2`, `Plus`, `PlusXl`). It is
  written the first time a deck is seen, so an unplugged saved deck keeps its layout. The daemon takes the model
  from the hardware and ignores this key.

**Editing in the Stream Deck tab (keyboard, no mouse needed):** a move is click-to-grab, click-to-drop. Select a
slot and press `m` to grab it for a move or `c` to grab it for a copy; move the cursor and press Enter to drop
(`b` cancels, `y`/`p` copy and paste a slot). Mouse: click a slot to select it; while a grab is active, the next click on a slot drops it. A grab starts only from the keyboard (`m`/`c`).

**Stream Deck tab (editor)**
- Deck picker (connected + saved decks), picture of the selected model (keys grid sized to the model, dials,
  strip, pedals), page tabs, key inspector (icon, label, colour, action, state binding, live source).
  Drag keys between slots/pages, copy/paste. Editing works for unplugged saved decks.
- Import `~/.streamdeck_ui.json` once (per serial). Status tiles (tickers,
  GitHub reviews, CI, packages) are live-source scripts the user writes (for example `~/.local/bin/gato-src-*`);
  none are shipped in the plugin.
- Coexistence: deck support starts **disabled**. "Take over Stream Deck" stops streamdeck-ui and starts
  `gato-deck`; "Hand back" reverses it.

## Setup and distribution
- `setup.sh` (opt-in, shows each step before running it): installs the udev rule
  `/etc/udev/rules.d/70-omagato.rules` via `pkexec` (a shown copy is installed with `/usr/bin/pkexec /usr/bin/install`, no root shell; vendor `0fd9`
  and the Stream Deck product ids of the elgato-streamdeck crate only, `hidraw` + `usb`, `TAG+="uaccess"`;
  must exist **before** streamdeck-ui is removed, since its package owns the current rule), fetches the
  `gato-deck` binary from the repo's GitHub release and **verifies its sha256 against the value pinned in the
  commit before anything executes it**, falling back to `cargo build --release --locked` when cargo exists;
  installs and enables the user unit; optional menu rows. `setup.sh --remove` undoes all of it.
- `setup.sh` also links `~/.local/bin/gato` to `gato-deck` (the `gato` step; never overwrites a `gato` that is not
  our symlink) and, only on an explicit yes (an interactive `y`, `--yes --with-skill`, or `--only skill`; plain `--yes` skips it), `~/.claude/skills/gato` to `skills/gato` (the `skill` step). Dry-run lists
  both. The `gato` command (`deck/src/cli/`) is the agent surface: SKILL.md, `llms.txt` and AGENTS.md teach one flow.
  A remote block is added with `gato add owner/repo#item --json` first (exit 3 plus a `confirm` object), `--yes` only
  after the person agrees. `gato set` replaces the whole control; `gato render` exits 1 on a control that does not
  resolve and draws dial and strip on a Plus layout when `--model` is absent; `--state` also feeds inline v1 keys;
  `gato secret list` exits 3 when nothing is found or the keyring is locked and lists only secrets saved by `gato
  secret set`.
- `menu-entry.sh`-style opt-in for Trigger → Elgato rows (label stays "Elgato", existing aliases), rows repointed
  to `stewartjarod.gato` IPC. Every row is a toggle that carries a ✓ while it is on: Lights, Camera, Prompter Screen,
  Mirror Display, Mirror Window, Teleprompter, Script Playing (shown only while the teleprompter runs), plus
  Deck Next Page and Open Gato. The ✓ comes from `checked:` guards that `grep` the plugin's state file
  `$XDG_RUNTIME_DIR/stewartjarod.gato.state`, which the Service rewrites on every change. The menu re-runs its
  guards each time it opens, so they must be instant.
- Release: `scripts/release.sh` bumps manifest and `deck/Cargo.toml` together; CI builds x86_64 (aarch64 if
  cheap) and attaches the binary + `.sha256`. `deck/target/` is git-ignored; no ELF is ever committed.
- `marketplace-expected.json` lists the accepted capabilities: installer, privilege, service-management and
  package-manager. There is no remote-build: the daemon release download is checked against its sha256 before
  install. Expected outcome: review-required.

## Migrating from the tools Gato replaces
Each step is the user's call, with a backup first. Verify parity on your own hardware, then uninstall the old tool:
Key Lights plugin (repoint menu rows), camera-tuning plugin (and any separate restore service or script you
ran), the Prompter plugin (and any separate screen-toggle script), then streamdeck-ui once the udev rule is
installed, take over works and the import is verified.

## Non-goals (v1)
Stream Deck plugin ecosystems (OpenAction/Elgato SDK plugins); Elgato Wave/Cam Link/capture cards;
Light Strip colour (Key Light family only); remote/multi-host control.
