# Changelog

All notable changes to this plugin are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the plugin follows
[Semantic Versioning](https://semver.org/). `manifest.json` holds the current version.

## [Unreleased]

## [0.4.3] - 2026-12-08

### Fixed
- **obs:** bound every websocket send by the caller's deadline

## [0.4.2] - 2026-12-07

### Fixed
- **widget:** work without a service under a replacement bar
- **widget:** show camera dot and warning tint under a replacement bar
- **obs:** hold the request deadline across queueing and slow reads

## [0.4.1] - 2026-12-02

### Fixed
- **shell:** Omarchy 4.5 / 4.6+ (Qt 6.12) ships its own `QtQuick.Color`, which shadows the bare `Color` singleton. Every colour reference is now `Commons.Color.*` (`import qs.Commons as Commons`)
- **bar:** the bar icon centres itself on vertical (left/right) bars

## [0.4.0] - 2026-11-30

### Added
- **deck:** `when` expressions may compare two fields (`state.workspace == input.n`); numbers and numeric strings compare as numbers, everything else as text. Field-to-literal comparisons are unchanged
- **deck:** `GATO_CONTROL` (`<serial>:<page-index>:<kind>:<index>`) for block act scripts, and for `program` sources that set `per_control: true` (one source per control; other sources keep sharing)
- **deck:** `clock` takes a `tz` param, an IANA zone name read from `/usr/share/zoneinfo`; a bad zone shows the `!` face
- **deck:** key icons from `url:https://…` (templated, with a `|` fallback; a block's icon host must be in its `hosts`), downloaded through the cover-art cache under the cover-art rules (https, public hosts only, 2 MiB, 1024 px, PNG/JPEG); the editor accepts `url:` on block keys
- **deck:** daemon variables: a `var` state behavior (`state.value`), `set`, `toggle` with `var` and `add` actions (names may use `{input.*}`), redrawn at once on change; at most 256 variables and 64 KiB, kept in `~/.local/state/gato/vars.json` (0600, at most one write a second and on SIGTERM/SIGINT; a broken file is kept as `vars.json.bad`); names may use only `{input.*}` and never render empty; the editor validates the new actions like the daemon
- **deck:** `background: true` on a block's `state` keeps its source running while the block is on any page of a connected deck (at most 8 per daemon; the rest run only while shown); it stops on unplug and reload like any source
- **cli:** `gato ctl var list|get|set|unset` and the socket `var` op to read and manage daemon variables
- **deck:** a block's `hosts` entry may be `"{input.host}"`: the person using it picks a host on their network (`localhost`, a private IPv4 address or a `.local` name); `.local` names are looked up by the daemon and every address must be private, and curl is pinned to it, so a name pointing at a public address is refused (no DNS rebinding)
- **deck:** the `http` action sends one `POST` or `PUT` (url, headers and body from `{input.*}`; secrets in headers only, over stdin) under the `http` source's host rules; 5 s, 64 KiB each way, no redirects, at most one in flight per key; a status outside 2xx shows the key's error face for a moment; `gato add` lists it among the commands a block can run. A `deck.json` http action spells out its url and may reach any `https` host or a host on your network. The editor validates it like the daemon
- **cli:** `gato info` and the `gato add` confirmation show an input-bound host as "a host you choose on your network (input `host`)"; `--json` adds `hosts_described`
- **deck:** an `obs` state behavior (`connected`, `scene`, `streaming`, `recording`, `studio`, `preview`, and `muted` for an `input` it follows) over obs-websocket v5, kept current by OBS's events, and an `obs` action for an allowlist of requests (switch scene, start/stop/toggle stream and recording, toggle an input's mute, studio mode). OBS on `127.0.0.1:4455` or a host on your network chosen in an input; the password only from the keyring; one shared connection per OBS that reconnects with backoff (a key press retries at once); 1 MiB messages, 10 s requests. `gato info` and `gato add` show the OBS connection and each `obs` action, and the editor validates both like the daemon
- **deck:** a `hotkey` action may name a `window` class (from `{input.*}` in a block, written out in `deck.json`; letters, digits, `.`, `_`, `-`): the keys go to the window of that class focused most recently, without focusing it (`hyprctl -j clients`, 2 s and 1 MiB, then key down, 50 ms, key up to that window's address, which keeps modifiers from sticking, as Omarchy's bindings do). No such window sends nothing, logs "not running" and shows the key's error face; it never falls back to the focused window. A bad `window` in `deck.json` (not text, in a version 1 file, with a placeholder, or not a class) disables only that control (`!`, a `gato check` error), never the whole file. A key name Hyprland doesn't know, or a window that closes mid-send, is not reported (`hyprctl eval` exits 0). Some apps ignore keys while unfocused: Google Meet in Firefox is confirmed; Discord, Zoom and Teams are apps to test, not proven ones, so check each app by hand. All `http`, `obs` and window hotkey steps of one action share the control's request slot and are sent in step order (a "go live" key can switch scene, start the stream and send a hotkey); any of them failing shows the error face, and a press while they are in flight is dropped. `gato` saves a `deck.json` with one as version 2. The editor validates `window` like the daemon and keeps it when the keys are edited; `gato add` and `gato show` list it as `hotkey <keys> to window <class>`
- **registry:** new blocks `obs-scene`, `obs-record`, `obs-stream` and `obs-mute` (live OBS state with on, off and no-OBS faces; OBS on this machine or your network, password from the keyring), `home-assistant` (an entity's state on your network, press toggles it through `homeassistant/toggle` with a keyring token), `webhook` (a POST to a service on your network; a public webhook needs a block with its host written out), `counter` and `toggle-var` (daemon variables that survive restarts), `meeting-mute` (an app's mute shortcut sent to its window, Discord by default, check each app by hand) and `world-clock` (another time zone with a label)
- **cli:** `gato check` warns about a `hotkey` key other than `type`, `keys` and `window` (`hotkey: unknown key 'windw' (ignored — did you mean 'window'?)`), in `deck.json` and blocks; the key is still ignored as before and the exit code is unchanged, and the editor shows the same warning on the action's row. Other keys 0.3.0 ignored never refuse a file either: a version 1 inline `source` with `per_control` or `background` and a `toggle` with a stray `var` next to `if`/`then`/`else` load as before, with a warning (the editor drops the source keys when it saves the file as version 2)

### Changed
- **deck:** plain `http` now reaches any host on your network, not only loopback: an input-bound host as above, and a private IPv4 literal host (`10.x`, `172.16-31.x`, `192.168.x`, `169.254.x`) or a `.local` name written in a block's `hosts` or a `deck.json` url. Never the cloud metadata address `169.254.169.254`, which plain http refuses even as a literal host
- **registry:** `timer` keeps one clock per key (keyed by `GATO_CONTROL`; a manual `id` still wins and lets keys share one clock) and keeps running from any page of a connected deck as a background source, so it notifies when it reaches zero even while another page is shown; two keys on one `id` notify only once

### Fixed
- **registry:** `camera-switch`, `lights-dial` and the `lights` toggle key show a muted "–" until Gato has pushed their state (and in `gato render` without `--state`), instead of "On", "Idle" or a bare "%"

## [0.3.0] - 2026-11-30

### Added
- **deck:** blocks, reusable controls defined by a `block.json` folder under `~/.config/omarchy/gato/blocks/`, used from `deck.json` with `use` and `with`; a bad block disables only its own control (the `!` face and a `block-error` socket event)
- **deck:** native state sources with no process per key: `pipewire`, `mpris` (with cached cover art), `hyprland`, `file`, `http`, `clock` and `gato`, next to `program` in poll and stream modes
- **deck:** template placeholders and `when` expressions for render slots; a command that uses a placeholder runs as an argument list with no shell, so a value can never run as code
- **deck:** `hold` and `double` key inputs, and the `toggle`, `sequence`, `back` and `block` actions
- **deck:** pages that list `apps` follow the focused window's class, and `devices` reports `pageSource`
- **deck:** `secret:<name>` inputs read from the keyring into the environment only, `file` scope rules, `http` host lists and size and time caps on every source
- **editor:** the key inspector picks a block and its inputs, and pages get an Apps row; `deck.json` v2 is validated like the daemon does
- **docs:** `docs/BLOCKS.md`, a short guide to writing blocks
- **cli:** the `gato` command (the gato-deck binary run as `gato`) for people and agents: `search`, `info`, `add` (first-party `registry/` or `owner/repo#item` pinned to a commit, shown before install), `remove`, `set`, `unset`, `page`, `check`, `show`, `render` (offline PNG preview), `ctl` and `secret`, all with `--json`
- **registry:** first-party blocks: clock, github-ci, mic-toggle, now-playing, volume, launch, open-url, media-control, audio-output, sound, screenshot, system-stats, timer, weather, lights, lights-dial, camera-switch and prompter
- **agents:** an agent skill (`skills/gato`, opt-in link from `setup.sh`), `llms.txt` and an agent section in `AGENTS.md`
- **cli:** `gato doctor [--fix] [--json]` checks the daemon, deck permissions, udev rule, deck.json, block requirements, Key Lights and camera; `--fix` only restarts gato-deck

### Changed
- The plugin is now called Gato (it was OmaGato); the id `stewartjarod.gato` and the files on disk are unchanged
- **editor:** reloads `deck.json` when it changes outside the editor and never saves over a newer file (a shared lock with `gato`)
- **security:** every text label is plain text; reads, process output, downloads and the daemon socket are bounded in size and time; the socket accepts only your own user; cover art comes only over https from public hosts; the udev rule covers Stream Decks only and installs without a root shell; the Prompter fixes ask before changing anything
- **deck:** `deck.json` schema v2; v1 files load and behave exactly as before, and the editor escapes `{` as `{{` when it saves one as v2

### Fixed
- **lights:** lights are found with an active mDNS query, and a light it misses is found at its last address (serial-checked, with backoff); the row shows "found by address"

## Before the public repository

These versions were released before this repository was published, so they have no tags or compare links here.

### 0.2.1 - 2026-10-30

#### Changed
- **deck:** learn about plugged decks from udev events, not a 2 s scan

### 0.2.0 - 2026-10-30

#### Added
- **bar:** a paw print for the bar icon instead of a lightbulb
- **menu:** one toggle row per Elgato thing, with a check mark for its state

#### Fixed
- **deck:** stop three loops that kept live data off the keys
- **deck:** take over even when streamdeck-ui ignores SIGTERM
- **deck:** draw keys as the old status tiles, with title, value and band
- **deck:** match the old tiles in size and stay dark under a light theme
- **deck:** refresh a key's live source as soon as its action ends
- **deck:** centre icon glyphs on their ink
- **camera:** say when no password prompt can appear
- **drawer:** name the camera row Camera, not Facecam off

### 0.1.0 - 2026-10-30

#### Added
- add the OmaGato app shell, bar icon, quick drawer and service skeleton
- **deck:** add the gato-deck Stream Deck daemon
- **lights:** port Key Lights control into OmaGato
- **prompter:** port the Elgato Prompter engine into OmaGato
- **camera:** port Camera tuning into OmaGato with retrying restore
- **deck:** add the Stream Deck tab, editor and daemon client
- **setup:** add setup.sh, menu rows and the pinned deck binary release flow

#### Fixed
- **prompter:** re-apply a remembered Screen off at shell start and replug
- **prompter:** re-apply Screen off on every monitor change
- **prompter:** handle monitor changes after derived bindings update
- **deck:** drop the read-only implicitHeight assignment on DeckField's Loader

[Unreleased]: https://github.com/stewartjarod/gato/compare/v0.4.3...HEAD
[0.4.3]: https://github.com/stewartjarod/gato/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/stewartjarod/gato/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/stewartjarod/gato/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/stewartjarod/gato/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/stewartjarod/gato/releases/tag/v0.3.0
