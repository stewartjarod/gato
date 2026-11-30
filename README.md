# Gato

![Gato: a Stream Deck with clock, volume, mic, music and CI keys next to the Gato panel](preview.png)

One control center for Elgato gear on Omarchy: **Key Lights**, any **V4L2 camera** (Facecam included),
the **Elgato Prompter**, and every **Stream Deck** model the `elgato-streamdeck` crate supports (Original,
Mini, XL, Mk2, Neo, Plus, Plus XL, Pedal and the module variants).

It replaces four separate tools: the Key Lights, camera tuning and Prompter plugins, and streamdeck-ui.
See [Credits](#credits).

## Tested on

As of 2026-11-29.

| Device | Status |
|---|---|
| Elgato Key Light Air | Tested |
| Elgato Facecam | Tested |
| Elgato Prompter | Tested |
| Elgato Stream Deck MK.2 | Tested on real hardware: keys, pages, auto page switching, blocks and the `gato` command |
| Other Stream Deck models (Original, Mini, XL, Neo, Plus, Plus XL, Pedal, modules) | Supported by the daemon, untested on hardware. Dials and the LCD strip have only run against the fake device |
| Other Key Lights, other V4L2 cameras | Supported, untested |

## Requirements

Minimum Omarchy: **4.0.4** (`OMARCHY_MIN_VERSION`).

| Feature | Needs | Notes |
|---|---|---|
| Everything | `python` (`python3`), `curl`, `jq`, `util-linux` (`flock`), `xdg-utils` (`xdg-open`), `wl-clipboard` (`wl-paste`, for paste), `libnotify` (`notify-send`) | `python3` runs two small file checks: the one-time imports and the menu rows. `flock` guards writes to `deck.json`. `xdg-open` opens the light's setup page. |
| Key Lights | `avahi` (`avahi-browse`), `curl`, `jq` | Discovery is an active mDNS query; a light it misses is tried at its last known address. Setup of a factory-reset light also needs `networkmanager` (`nmcli`), `zenity` and `xdg-utils` (`xdg-open`). |
| Camera (any V4L2 camera) | `v4l-utils` (`v4l2-ctl`), `usbutils` (`lsusb`), `inotify-tools` (`inotifywait`), `psmisc` (`fuser`), `polkit` (`pkexec`), `jq` | `pkexec` is used only for the real off switch. `psmisc` is also needed by the Prompter's camera poll. |
| Prompter | `wl-mirror`, `slurp`, `jq`, `psmisc`. For the Prompter display: `displaylink` and `evdi` (DisplayLink driver) | Mirror, region and teleprompter use `wl-mirror` and `slurp`. |
| Stream Deck | `hidapi`, `libudev` (both ship with Omarchy), a Stream Deck USB device, `polkit` (`pkexec`) for the udev rule | The daemon `gato-deck` is installed by `setup.sh`. |
| Stream Deck rendering | `fontconfig` (`fc-match`) and a Nerd Font | Without a Nerd Font, glyph icons and text are not drawn. |
| Stream Deck blocks | `pipewire` (`pw-dump`, `pw-play`) and `wireplumber` (`wpctl`) for the volume, mute, `audio-output` and `sound` blocks, `libnotify` (`notify-send`) for `timer`, `xdg-utils` (`xdg-open`) for `open-url`, `libsecret` (`secret-tool`) for `gato secret` and `secret:` inputs, `git` for `gato add`, `gh` (GitHub CLI, signed in) for the `github-ci` block, `playerctl` for `media-control`, `curl` for `http` sources and actions (`home-assistant`, `webhook`) | Each is needed only by the feature it names. |
| Stream Deck OBS keys | OBS Studio 28 or later, which has obs-websocket built in: turn it on in Tools → WebSocket Server Settings (port 4455). Keep its password in the keyring with `gato secret` | Only for blocks with an `obs` state or action. OBS may run on this machine or another one on your network |
| Building the daemon (only if no release matches) | `cargo` and `rustc` (Arch `rust` package), `hidapi` | `setup.sh` skips a `cargo` that does not run. |

Install the missing Arch packages with `pacman -S <package>`. Nothing needs Node, Python packages or Elgato software;
Python 3 itself is used for two small file checks.
The one-time imports (Deck import, keylights and webcam preferences, the Prompter script and state) read files through
`python3`: a regular file you own, and a symlink is **refused, not followed** (give the real file's path). Size caps:
256 KiB for the keylights preferences, `webcam.json` and the Prompter state, 1 MiB for a Deck import (and for each
Prompter script, at most 200 of them copied).

## Install

```sh
omarchy plugin add https://github.com/stewartjarod/gato.git --enable
```

Then add the widget to the bar: **Setup > Bar**, or `omarchy bar move stewartjarod.gato right`.

Stream Deck support is opt-in. Lights, camera and Prompter work without it. For the deck, run
`./setup.sh` from the plugin directory (see [Stream Deck](#stream-deck)).

### Shortcut

Add a bind to `~/.config/hypr/bindings.lua`:

```lua
o.bind("SUPER + CTRL + G", "Gato", "omarchy-shell shell toggle stewartjarod.gato")
```

### Bar icon

| Action | Result |
|---|---|
| Left click | Quick drawer: lights, Prompter mirror and Screen, camera off, deck page and brightness |
| Right click | Open or close the full app |
| Middle click | Lights on or off |
| Scroll | Light brightness |

The icon is accent-coloured when a light is on, shows a dot while the camera is in use, and tints warning
colour when a device is degraded. The tooltip names the problem.

## The app

Open it with the bar icon, the shortcut, or `omarchy-shell shell summon stewartjarod.gato '{"tab":"deck"}'`.
Esc closes it. The keyboard focus is `OnDemand`, so other apps keep their keys.

| Tab | Key | Shows |
|---|---|---|
| Overview | `1` | One card per device family: status, last seen, and a one-line fix for any warning |
| Lights | `2` | Key Lights: on/off, brightness, colour temperature, reorder, rename, Wi-Fi setup |
| Camera | `3` | Every V4L2 control of the camera, live preview, saved per camera, reset |
| Prompter | `4` | Mirror, region, teleprompter, Screen off, meeting autopilot, profiles, setup doctor |
| Stream Deck | `5` | Deck picker, key layout, page tabs, key inspector, live sources |

Tab / Shift+Tab move between tabs. Each tab shows its keys in a one-line legend at the bottom.

| Tab | Key legend |
|---|---|
| App | `1-5` tabs · `Tab` / `Shift+Tab` next · `Esc` close |
| Drawer | `j/k` move · `h/l` adjust · `Enter` toggle · `o` open app · `Esc` close |
| Lights | `j/k` move · `h/l` adjust · `Space` toggle · `r` rename · `J/K` reorder · `w/c` colour · `R` refresh · `s` set up |
| Camera | `j/k` move · `h/l` adjust · `Enter` toggle · `p` preview · `x` reset control |
| Prompter | `p` play · `+/-` speed · `[ ]` font · `n/b` chapter · `s` stop · `m w r t` mode · `o` screen |
| Stream Deck | `h j k l` move · `Enter` edit · `m` move / `c` copy (then `Enter` drops, `b` cancels) · `y p` copy / paste · `x` clear · `[ ]` page · `{ }` reorder · `n` new page · `r` rename · `X X` delete page · `i` identify · `b` back |

### Prompter setup doctor

The Prompter tab checks the DisplayLink pieces and offers one fix per missing piece. A fix runs in a floating
terminal you can see: it prints exactly what it will change and asks `Continue? [y/N]`. Anything but `y` changes
nothing.

| Fix | What it changes on your system |
|---|---|
| Packages | `omarchy pkg add linux-headers`, then `omarchy pkg aur add evdi-dkms displaylink` (pacman and the AUR; a DKMS module is built) |
| Service | `sudo systemctl enable --now displaylink.service`: starts the DisplayLink service now and at every boot |
| Login snippet (`drm-env`) | Writes `~/.config/uwsm/env.d/50-omarchy-prompter-drm.sh`, which sets `AQ_DRM_DEVICES` at every login; takes effect after you log out and in. An existing different file is shown as a diff and replaced only on `y`; a symlink is refused |
| `wl-mirror` | `omarchy pkg add wl-mirror` |

To undo them, see [Removal](#removal).

## IPC reference

Target: `stewartjarod.gato`. Call with `omarchy-shell stewartjarod.gato <method> [args]` or
`quickshell ipc -p /usr/share/omarchy/shell call stewartjarod.gato <method>`. Each call returns `ok`, or a short
reason (`unavailable`, `unknown`, `busy`, `failed`).

| Method | Does |
|---|---|
| `ping` | Returns `ok` when the service is up |
| `status` | Returns a JSON report of every device |
| `open(tab)` | Opens the app on `tab` (empty or unknown: the last tab) |
| `close` | Closes the app |
| `toggle` | Opens or closes the app |
| `lightsOn` | Turns every light on |
| `lightsOff` | Turns every light off |
| `lightsToggle` | Turns the lights on if any is off, otherwise off |
| `lightsBrighter` | Raises brightness |
| `lightsDimmer` | Lowers brightness |
| `lightsWarmer` | Warms colour temperature |
| `lightsCooler` | Cools colour temperature |
| `lightsRefresh` | Polls the lights now |
| `lightsSetup` | Starts the Wi-Fi setup flow for a factory-reset light |
| `cameraOff` | Switches the camera off (de-authorises the USB device) |
| `cameraOn` | Switches the camera back on |
| `cameraToggle` | Toggles the camera switch |
| `cameraApply` | Re-applies the saved controls |
| `cameraReset` | Resets the camera controls to their defaults |
| `prompterStop` | Stops mirror or teleprompter |
| `prompterMirror` | Mirrors the working display |
| `prompterMirrorWindow` | Mirrors the focused window, following it |
| `prompterMirrorMeeting` | Mirrors the meeting window |
| `prompterRegion` | Mirrors a region picked with `slurp` |
| `prompterTeleprompter` | Starts the teleprompter |
| `prompterPlay` | Starts teleprompter scrolling |
| `prompterPause` | Pauses teleprompter scrolling |
| `prompterPlayPause` | Toggles scrolling |
| `prompterFaster` | Scrolls faster |
| `prompterSlower` | Scrolls slower |
| `prompterNextChapter` | Jumps to the next `#` or `##` chapter |
| `prompterPrevChapter` | Jumps to the previous chapter |
| `prompterFlip` | Flips the image |
| `prompterAutopilot(mode)` | Sets meeting autopilot: `off`, `ask` or `instant` |
| `prompterScreenOn` | Turns the Prompter output on |
| `prompterScreenOff` | Disables the Prompter output (Screen off) |
| `prompterScreenToggle` | Toggles Screen off and on |
| `deckPage(serial, page)` | Shows `page` on a deck (`""` serial: the first connected deck) |
| `deckNextPage` | Next page on every deck |
| `deckPrevPage` | Previous page on every deck |
| `deckBrightness(pct)` | Sets deck brightness (0-100) on every deck |
| `deckSleep` | Darkens the decks |
| `deckWake` | Wakes the decks |
| `deckTakeOver` | Stops streamdeck-ui and starts `gato-deck` |
| `deckHandBack` | Stops `gato-deck` and starts streamdeck-ui again |

## Stream Deck

### Take over and hand back

Deck support starts **off**. It is on once the daemon runs (set up with `./setup.sh`, see below).

- **Take over Stream Deck** (Stream Deck tab, or `deckTakeOver`): stops streamdeck-ui, then starts the
  `gato-deck.service` user unit. It refuses before anything is stopped when the unit is not installed.
- **Hand back** (or `deckHandBack`): stops `gato-deck` and starts streamdeck-ui with its command. The default
  command is `streamdeck -n`. Set the top-level `handBack` key in `deck.json` to override it.

The daemon runs as a systemd user unit, not a child of the shell, so the deck keeps working when the shell
restarts. A deck that is only held by streamdeck-ui shows **busy** (see Troubleshooting).

### Config: `deck.json`

Location: `~/.config/omarchy/gato/deck.json`. The editor in the Stream Deck tab writes it, and so does the `gato`
command (`gato set`, `gato add`); the daemon only reads it and reloads on change. A file the daemon refuses to read
(over 4 MiB, or invalid) keeps the last good config active.

The editor always writes schema **v2**; v1 files still load. This README gives the shape only. The full schema
is in [docs/SPEC.md](docs/SPEC.md), the daemon's side in [deck/README.md](deck/README.md), and block authoring
(`use` / `with` keys, block inputs, the `toggle`, `sequence` and `block` actions) in [docs/BLOCKS.md](docs/BLOCKS.md).

| Key | Meaning |
|---|---|
| `version` | Schema version: `2` (the editor and `gato` write it), `1` still loads |
| `handBack` | Optional. Command used by Hand back |
| `decks` | Object keyed by serial. Each deck has `name`, `brightness`, `sleepAfterMin`, `model` (written on first connect, so an unplugged deck keeps its layout) and `pages` |
| `pages[]` | Each page has `name` and `keys`, `dials`, `strip` and `pedals`, keyed by slot index |

A key is either hand-written (`icon`, `label`, `color`, `action`, `stateFrom`, `source`) or places a block with
`use` and `with`. Icons: `glyph:X` (a Nerd Font character) or `file:PATH` (PNG, JPEG, BMP, WebP, SVG or GIF);
`|` separates candidates tried in order.

| Action type | Example |
|---|---|
| `command` | `{"type":"command","run":"omarchy-toggle-nightlight"}` |
| `page` | `{"type":"page","to":1}` or `"next"` / `"prev"` |
| `gato` | `{"type":"gato","method":"lightsToggle"}` |
| `hotkey` | `{"type":"hotkey","keys":"SUPER, Return"}` |
| `hotkey` to a window | `{"type":"hotkey","keys":"CTRL SHIFT, M","window":"discord"}` |

A `hotkey` with `window` (v2) sends the keys to a window of that class while another app keeps the focus, for example
mute in a voice app from any workspace (the `meeting-mute` block). The keys go to the window of that class focused most
recently, down and up again like Omarchy's own bindings, which keeps modifiers from sticking. If no window of that
class is open, nothing is sent (never to the focused window instead) and the key shows its error face. Some apps
ignore keys while they are not focused: Google Meet in Firefox is confirmed; Discord, Zoom and Teams are apps to test,
not proven ones: check each app by hand before you rely on it. A key name Hyprland doesn't know, or a window that closes mid-send, is not reported
(`hyprctl eval` still exits 0). In `deck.json` the class is written out; see
[docs/BLOCKS.md](docs/BLOCKS.md#a-hotkey-sent-to-a-window).

`toggle`, `sequence`, `back`, `block`, `http`, `obs` and the variable actions `set`, `toggle` with `var` and `add` are v2
actions; see [docs/BLOCKS.md](docs/BLOCKS.md#actions-beyond-command).

### Live sources

A key can run a command on a timer and show its output. The command runs as your user, every `every` seconds,
with a timeout of at most 20 s. It prints one JSON object; every field is optional. A failing run shows `!`.

A key is a tile with four slots, top to bottom:

1. **Title.** This is `title`, or the key's label.
2. **Middle.** This is a large `value` (text or a number), or the `icon` (`glyph:X` or `file:PATH`) in `iconColor`.
3. **Captions.** These come from `text`, with lines separated by `\n`. At most two are drawn.
4. **Band.** This is a coloured strip along the bottom edge, holding `band` in `bandColor`.

`color` sets the key background.

The label is never dropped silently:
- It becomes the title when the output has a `value` or a `band`. A ticker reads SPY over its price.
- Otherwise it becomes the first caption. A toggle reads Mic over ON.
- A `title` or a two-line `text` replaces it.

A bool `state` lights the key (`true`) or fades it (`false`). Any other `state` is for your scripts and is never drawn.

When you press a key, its source runs again as soon as the key's command ends, and once more a second later. A toggle
shows its new state right away, even with a long `every`.

```sh
#!/bin/sh
# ~/.local/bin/gato-src-uptime
printf '{"value":"%s","text":"uptime"}\n' "$(uptime -p | sed 's/^up //')"
```

```json
{"value": "759.72", "band": "-1.25%", "bandColor": "#ff5c5c"}
{"title": "ci", "icon": "glyph:\uf00c", "text": "pass", "color": "#2e7d4f"}
{"icon": "glyph:\uf130", "text": "ON", "color": "#2e7d4f", "state": true}
```

```json
"source": { "run": "~/.local/bin/gato-src-uptime", "every": 60 }
```

### Import from streamdeck-ui

The Stream Deck tab imports `~/.streamdeck_ui.json` once per serial. Gato reads that file and never writes it.

## Agents

Everything on the Stream Deck can be driven from the command line, by you or by an AI agent. `setup.sh` links
`~/.local/bin/gato` to the daemon binary (the `gato` step), so `gato search`, `gato add`, `gato set`, `gato check`
and `gato render` work in any terminal. The same command is the agent surface: the `gato` skill
(`skills/gato/SKILL.md`, linked into `~/.claude/skills` only if you answer yes to the `skill` step) and `llms.txt`
teach an agent the loop of finding a block, placing it and rendering the key to a PNG to look at. A block from a git
repository is never installed without showing you what it contains and running only after you agree. When
something is not working, an agent runs `gato doctor --json` first (see Troubleshooting). Details:
`deck/README.md` ("The gato command") and `AGENTS.md`.

Registry blocks (`gato add <name>`): `clock`, `github-ci`, `mic-toggle`, `now-playing`, `volume`, `launch` (focus an
app or start it; `deck.json` is the trust boundary, so it runs the program you configure with the arguments you give),
`open-url`, `media-control` (play/pause, next, previous or stop, for the active player or one you name with `player`; also
a dial), `audio-output` (shows the output and cycles to the next one), `sound` (plays a file, detached, until it ends; hold
stops it), `screenshot` (Omarchy screenshot), `system-stats` (CPU, RAM or temperature with a bar), `timer` (press starts
or pauses, hold resets; 25 minutes by default, one clock per key unless keys share an `id`; it keeps running from any
page of the deck and notifies once when it reaches zero), `weather` (temperature and condition from Open-Meteo, no key),
`world-clock` (the time in another zone), `counter` (counts presses, hold resets; a dial counts up and down) and
`toggle-var` (an on/off switch), both kept in daemon variables that survive restarts, the OBS keys `obs-scene` (lit
while it is the program scene, press switches), `obs-record` and `obs-stream` (red while recording or live, press
toggles) and `obs-mute` (an OBS audio input's mute), `home-assistant` (an entity's state on your network, press toggles
it), `webhook` (a POST to a service on your network), `meeting-mute` (sends an app's mute shortcut to its window without
focusing it; Discord by default, check each app by hand), and
the Gato-native `lights` (on/off, brighter, warmer and more, press toggles), `lights-dial` (brightness dial),
`camera-switch` (the Facecam off switch; switching asks for your password) and `prompter` (teleprompter play, faster,
slower, stop and more). The scripts in these blocks are POSIX sh plus coreutils/util-linux.

## Settings and files

| What | Where | Written by |
|---|---|---|
| Light names and order, and each light's last LAN address and port | `~/.config/omarchy/gato/lights.json` | Lights tab |
| Camera controls per camera (changed controls only) | `~/.config/omarchy/gato/camera.json` | Camera tab |
| Prompter profiles and global settings | `~/.config/omarchy/gato/prompter.json` | Prompter tab |
| Deck layout and settings | `~/.config/omarchy/gato/deck.json` | Stream Deck tab |
| Teleprompter scripts | `~/.local/share/omarchy-gato/scripts/` | You, or the Prompter tab |
| Session memory (last tab, Screen off) | `~/.local/state/gato/state.json` | Gato |
| Deck variables (`var` blocks, `gato ctl var`; a broken file is kept as `vars.json.bad`) | `~/.local/state/gato/vars.json` | The daemon |
| Installed blocks (`gato add`) | `~/.config/omarchy/gato/blocks/` | `gato add` |
| Cover-art cache | `~/.cache/gato/art` | The daemon |
| `gato add` fetch folder (emptied after each run) | `~/.cache/gato/fetch` | `gato add` |
| Daemon build output | `~/.cache/omagato/target` | `setup.sh` (cargo build only) |
| Daemon binary | `~/.local/bin/gato-deck` | `setup.sh` |
| User unit | `~/.config/systemd/user/gato-deck.service` | `setup.sh` |
| udev rule | `/etc/udev/rules.d/70-omagato.rules` | `setup.sh` (with `pkexec`) |
| Menu rows | `~/.config/omarchy/extensions/omarchy-menu.jsonc` (Trigger > Elgato) | `setup.sh` / `menu-entry.sh` |

Directories are created `0700`, files `0600`, and writes are atomic. Gato imports, read only, from the
retired tools' files (`~/.config/omarchy/keylights/preferences.json`, `~/.config/omarchy/webcam.json`,
the Prompter state and scripts, `~/.streamdeck_ui.json`) once, and never modifies them.

## Setup (Stream Deck daemon)

Gato's Stream Deck support is opt-in. `setup.sh` walks through the Stream Deck pieces one step at a time
and asks before each one:

```sh
cd ~/.config/omarchy/plugins/stewartjarod.gato
./setup.sh --dry-run          # print the plan, change nothing
./setup.sh                    # ask y/N for each step
```

1. **udev rule** (`/etc/udev/rules.d/70-omagato.rules`). Lets your login user open Stream Deck devices (USB vendor
   `0fd9`, and only the Stream Deck product ids the daemon supports; the Facecam, Key Lights and Wave mics need
   no rule) without root. A copy of the file is printed, then that same copy is installed with
   `/usr/bin/pkexec /usr/bin/install`, and udev is reloaded with `/usr/bin/pkexec /usr/bin/udevadm`. No shell
   runs as root, and pkexec asks for your password for each of the (up to three) calls.
   It has to exist before streamdeck-ui is removed, because that package owns the rule it uses today.
2. **Daemon** (`~/.local/bin/gato-deck`). If `deck/gato-deck.pin` names a release for your architecture and its
   source hash matches this checkout, the release binary is downloaded from GitHub and its sha256 is checked
   against the pin **before** the file is installed. Otherwise, if `cargo` works, the daemon is built with
   `cargo build --release --locked` (output in `~/.cache/omagato/target`).
3. **User unit** (`~/.config/systemd/user/gato-deck.service`). Installed and reloaded, but not started. Deck
   support stays off until you press **Take over Stream Deck**, or pass `./setup.sh --enable-deck`.
4. **Menu rows** (Trigger > Elgato). The old `trigger.elgato*` rows in `omarchy-menu.jsonc` are replaced by
   Gato's submenu. The file is backed up next to it first, and restored if the result does not parse.
   Every row is a toggle, and a ✓ shows what is on now: Lights, Camera, Prompter Screen, Mirror Display,
   Mirror Window and Teleprompter. Script Playing shows while the teleprompter runs. The ✓ marks read
   `$XDG_RUNTIME_DIR/stewartjarod.gato.state`, which the plugin keeps current.

5. **gato command** (`~/.local/bin/gato`). A symlink to `gato-deck`; an existing `gato` that is not that link is
   never overwritten.
6. **Agent skill** (`~/.claude/skills/gato`). Opt-in: links `skills/gato` so Claude Code agents know the command.
   No answer means no, and `--yes` does not cover it: use an interactive `y`, `--yes --with-skill`, or `--only skill`.

Run one step with `./setup.sh --only udev|daemon|gato|unit|menu|skill`. `--yes` answers yes to every prompt except the
agent skill (add `--with-skill` for that; not recommended for the first run).

## Removal

```sh
./setup.sh --remove           # asks y/N for each step, in reverse order
omarchy plugin remove stewartjarod.gato
```

`setup.sh --remove` stops and disables `gato-deck.service`, deletes the unit file, `~/.local/bin/gato-deck` and the `gato`
link, removes the agent skill link and the udev rule (with `pkexec`), and deletes Gato's Trigger > Elgato rows. It
does not restore the old `trigger.elgato` rows, which pointed at the retired plugins; the backup written by setup
holds them. Your `deck.json` and `lights.json` are kept.

The Prompter login snippet is removed too, but only when it is still byte for byte our copy, and only on an explicit
`y`: `--yes` alone does not delete it. Use `./setup.sh --remove --only prompter-env` or `--yes --with-prompter-env`.
It is the one thing that keeps affecting every login until it is gone, so check it first:
`~/.config/uwsm/env.d/50-omarchy-prompter-drm.sh` (it sets `AQ_DRM_DEVICES`; log out and in afterwards).

To remove just the menu rows: `./menu-entry.sh remove`.

Files and settings to remove yourself if you want them gone too:

- `~/.config/omarchy/gato/` (settings, including `deck.json`; remote blocks added with `gato add` live in
  `~/.config/omarchy/gato/blocks/`)
- `~/.local/state/gato/` (session memory and deck variables)
- `~/.local/share/omarchy-gato/scripts/` (teleprompter scripts)
- `~/.local/bin/gato-src-*` (your live-source scripts)
- `~/.cache/gato/` (cover-art cache and the empty `gato add` fetch folder)
- `~/.cache/omagato/target` (the cargo build output of the daemon, which can be gigabytes)
- Keyring entries from `gato secret set`: `secret-tool clear gato <name>` for each secret name you stored
- The menu backups `~/.config/omarchy/extensions/omarchy-menu.jsonc.bak.*` that `setup.sh` and `menu-entry.sh` wrote
- Prompter packages a fix may have installed: `evdi-dkms`, `displaylink`, `linux-headers` and `wl-mirror`
  (`omarchy pkg remove <name>` or `pacman -Rns <name>`), and the service: `sudo systemctl disable --now displaylink.service`

If streamdeck-ui is still installed when you remove the udev rule, the deck may need root again until the rule
is reinstalled or streamdeck-ui is removed.

## Text fields and the clipboard

Text fields (the Stream Deck import path, page name, apps list, hand-back command and inspector values,
and a light's name) exist only while you are editing: each sits in a loader that is active just then, so
nothing listens to the clipboard otherwise. Paste (Ctrl+V or Shift+Insert) reads the clipboard through
`wl-paste` and is capped at 60 KiB and 2 seconds; middle-click paste is disabled, and the right-click menu
(also the Menu key and Shift+F10) does not open, since its Paste would not be capped. Fields hold at most 4096
characters (64 for names). Plugin text is always drawn as plain text, never as markup.

## Privacy

Everything below is what the code does today. Gato has no telemetry and no background tracking.

### Network

| Traffic | Where | When |
|---|---|---|
| Key Light control | HTTP to each light on your LAN, port `9123` (`/elgato/lights`, `/elgato/accessory-info`). Private and link-local addresses only | While lights are known: every 5 s with the app or drawer open, otherwise every 15 s. Each request has a timeout |
| Key Light discovery | An active mDNS query for `_elg._tcp` through `avahi-browse -rtp`, on your LAN, plus a direct HTTP request (port `9123`, private addresses only) to the last known address of each light the query did not find | Every poll tick: each 5 s with the app or drawer open, otherwise each 15 s (`avahi-browse` runs each time), and on start |
| Key Light Wi-Fi setup | The light's own setup access point, `192.168.62.1:9123`, opened by the setup flow | Only when you press Set up for a factory-reset light |
| Deck `http` sources | `curl` to the hosts a block lists under `hosts` in its `block.json` (hand-written keys in `deck.json` cannot use `http` sources), **https only**, except that plain http is allowed to a host on your network (below). No redirects, 5 s and 256 KiB per request. The host list is checked before every request. Secrets go over stdin, never on a command line | Only for a key that uses an `http` source, on its `every` interval and right after a press on that key |
| LAN hosts you choose | A block may let you pick its host (`"hosts": ["{input.host}"]`, as the `home-assistant` and `webhook` blocks do, shown by `gato info` and `gato add` as "a host you choose on your network"). Your value must be `localhost`, a private IPv4 address (`10.x`, `172.16-31.x`, `192.168.x`, `169.254.x` except the cloud metadata address `169.254.169.254`, `127.x`) or a `.local` name, never a public host, a CGNAT `100.64.x` address, a port or an IPv6 literal (a URL you type in `deck.json` may use `[::1]`). A `.local` name is looked up by the daemon once per request (2 s, at most 4 lookups at once); if any address it returns is outside your network the request is refused and nothing is contacted, otherwise curl is pinned to that address (no DNS rebinding). Plain http goes only to such hosts, never through a proxy | Only when a key using such a block polls or is pressed |
| Deck `http` action | One `POST` or `PUT` per press (at most one in flight per key), through `curl`, to a host in the block's `hosts` (literal, or one you chose on your network as above); an action you write in `deck.json` must spell out its URL (checked when the file loads) and may name any `https` host, or a host on your network over plain http. The URL, headers, body and secret headers go over stdin, never on a command line; secrets only in headers. 5 s, no redirects, body up to 64 KiB, the reply read up to 64 KiB and thrown away (only the status is kept). A failure logs the host and status, never the path, query, headers or body | Only when you press a key (or a sequence step runs) with an `http` action |
| Deck OBS (`obs` state and action) | A websocket (obs-websocket v5, plain `ws://`) to OBS on this machine (`127.0.0.1:4455` by default) or a host on your network you set in a block input: `localhost`, a private IPv4 address or a `.local` name, which is looked up on every connect and refused, never contacted, if any address it returns is outside your network. Never a public host. The password comes only from your keyring (a `secret:` input), is used only to answer OBS's challenge (sent as a hash, never as is) and never reaches a command line, an environment or a log. One connection per OBS, open only while a key using it is shown (an open one checks its socket 10 times a second); it reconnects after 1 s, doubling to 5 minutes (a key press retries at once, at most every 5 s). An `obs` action with no open connection to share (a key with no `obs` state, or one not shown) opens a short-lived connection of its own for that one request and closes it after the answer (10 s at most). A key may follow one input's mute (OBS's input events). Messages up to 1 MiB, 5 s to connect, 10 s for the handshake and per request, at most 64 requests waiting; a server that floods or never finishes the handshake is dropped. Actions send only switch scene, start/stop/toggle stream or recording, toggle an input's mute and studio mode on/off | While a key with an `obs` state is shown (or `background`), and when you press a key with an `obs` action |
| Cover art | An `https` image URL named by the media player (MPRIS) that a Now Playing key shows. https only; plain http, `localhost`, `*.local`, dotless names and literal loopback, private or link-local IPs are refused. The host name is judged as text; Gato does not resolve it first. Same 5 s limit, no redirects, images over 2 MiB are dropped. Cached in `~/.cache/gato/art` (200 files) | When a track with art plays, only while a key uses an `mpris` source |
| Key icons from a URL | An `https` image a block names as `url:https://…`, possibly filled in from the block's inputs or state; its host must be in the block's `hosts` (checked on the final URL). An icon you type in `deck.json` on a block key may name any host. Same rules as cover art: https only; plain http, `localhost`, `*.local`, dotless names and literal loopback, private or link-local IPs are refused; the host name is judged as text, not resolved. 5 s, no redirects, at most 2 MiB, PNG or JPEG up to 1024 x 1024. Downloaded once into `~/.cache/gato/art`, at most 4 at a time and one new URL per key every 10 s; a failed URL is tried again after 5 minutes | When a key with a `url:` icon is drawn and the image is not cached yet |
| `gato doctor` | One HTTP request (`/elgato/accessory-info`, private addresses only, 3 s, no redirects, no proxy) to each remembered Key Light's last address, at most 16 lights, and one `avahi-browse -rtp _elg._tcp` (8 s) when a light does not answer | Only when you run it |
| `gato add owner/repo` | `git` fetches `https://github.com/owner/repo`, pinned to one full commit, with no hooks and no user git config. It shows every file, hash, host and command first and does nothing without your yes (`--yes` for scripts) | Only when you run that command |
| Daemon build | `cargo build --release --locked` downloads the crates in `deck/Cargo.lock` from crates.io and runs their build scripts as your user | Only in `setup.sh`, when no verified pinned release matches this checkout and you say yes |
| Release download | One binary from this project's GitHub release, over HTTPS | Only in `setup.sh`, when you say yes. Its sha256 is checked against `deck/gato-deck.pin` before install. `setup.sh` never runs a downloaded script |
| Live sources and blocks | The commands you wrote (or a block you installed) run as your user | On the interval you set. Their network use is theirs |
| Camera, Prompter, decks | Local devices only (V4L2, Hyprland, USB HID) | Nothing leaves the machine |

### Root

Nothing runs as root unless it is on this list, and none of it runs without a prompt.

| Step | What runs | When |
|---|---|---|
| udev rule | Three calls, each its own `/usr/bin/pkexec` prompt: `/usr/bin/install` of the rule shown to you, then `/usr/bin/udevadm control --reload` and `/usr/bin/udevadm trigger`. No shell runs as root | `setup.sh`, after you answer y. Removal is `/usr/bin/pkexec /usr/bin/rm -f` plus the same reload |
| Camera off and on | `/usr/bin/pkexec /usr/bin/tee`, writing `0` or `1` to the USB port's `authorized` file. The target is checked first (same device, USB, a port name that matches) | When you switch the camera off or on |
| Prompter fixes | `sudo systemctl enable --now displaylink.service`, and `omarchy pkg add` / `omarchy pkg aur add` (which use sudo), each in a terminal you can see, after you answer y at `Continue? [y/N]` | Only when you press a fix in the Prompter tab |

### Files on disk

Gato's own data files (the settings, state and cache listed there) are written with directories `0700`, files `0600` and atomic renames. The paths are in [Settings and files](#settings-and-files).
No credentials are written to files, command lines or logs. Secrets for `secret:` inputs live in your keyring and
are read through `/usr/bin/secret-tool`, passed over stdin only.

### Clipboard

Only while you edit a text field, and only on a paste key. See
[Text fields and the clipboard](#text-fields-and-the-clipboard). Gato writes the clipboard only when you do it
in a text field: Ctrl+C or Ctrl+X copies the selected text (Qt's own copy), and selecting text with the mouse
may set the primary selection. Nothing else writes it.

### Local socket

The Stream Deck daemon talks to the shell over `$XDG_RUNTIME_DIR/gato/deck.sock` (mode `0600`). The daemon accepts
connections from your own user only, checked with the peer's uid. Limits: a line over 64 KiB closes the connection,
at most 16 clients at once, at most 16 unhandled lines per client (16 MiB in all), and a client that stops reading is
dropped once 4 MiB of events wait for it.

## Troubleshooting

### gato doctor

Run `gato doctor` first. It checks, in order: the daemon (the `gato-deck` service is active and answers), deck
permissions, the udev rule (installed and the same as the plugin's copy), `deck.json`, the programs installed blocks
need, each remembered Key Light (it answers at its last address, or an mDNS browse sees it) and the camera. Each line
says `ok`, `warn`, `fail` or `fixed`, then come the suggested commands. `gato doctor --fix` runs only the safe one,
`systemctl --user restart gato-deck`. Stream Deck support starts off: until you choose Take over in the Stream Deck tab
and after Hand back, a stopped daemon and a missing udev rule are `ok`, and `--fix` never starts the daemon. (Before the
first Take over or Hand back, a gato-deck unit enabled with `setup.sh --enable-deck` counts as deck support on.) A
light found at a new address needs nothing: Gato updates it on its next poll, so check again in a minute. No camera
connected is `ok` too. Anything that needs your password, such as
`./setup.sh --only udev`, is printed for you to run, never run for you. `--json` gives the same report to an agent.
Exit 0 means nothing is left to fix, 1 means problems remain.

| Symptom | Fix |
|---|---|
| Facecam shows `USB3-REQUIRED-FOR-FACECAM` (USB 2) | It is behind a KVM on a USB 2 port. Switch the KVM away and back. |
| Stream Deck status `busy` | streamdeck-ui is still running and holds the deck. Take over the deck, or stop streamdeck-ui. |
| Stream Deck status `nohid` | The USB device has no HID driver bound. Replug the deck. |
| Stream Deck status `permission` | The udev rule is missing. Run `./setup.sh --only udev`. |
| Stream Deck `config` error | `deck.json` is invalid. The last good config stays active; fix the file, the daemon reloads it. |
| Prompter panel says Disconnected | Expected while Screen off is on. The output is disabled, not gone. |
| Prompter mirror does not appear | Run the setup doctor from the Prompter tab (DisplayLink and evdi checks). |
| Prompter Screen off lost after a monitor change | Gato re-applies it on every monitor change. Hyprland 0.56 has no `configreloaded` event, so this is handled without it. |
| Key Lights not found | Check the lights are on the same LAN and that `avahi-browse -rt _elg._tcp` finds them. A light Gato has seen before is also tried at its last address and shows "found by address". |

## Credits

Gato ports code from three MIT-licensed Omarchy plugins. Their authors and licences are in [NOTICE](NOTICE).

- **Key Lights** (`io.github.milofax.keylights`, Milofax): light discovery, control and the Lights tab.
- **Camera tuning** (`io.github.phil-bowens.camera-tuning`, Phil Bowens): camera controls, preview and the restore service.
- **Prompter** (`io.github.dominicboettger.prompter`, Dominic Boettger): mirror and teleprompter engine.
- **Stream Deck** support uses the [`elgato-streamdeck`](https://crates.io/crates/elgato-streamdeck) crate (MPL-2.0).

## Development

```sh
tests/run-all.sh        # lint, theme + token checks, privacy, unit tests (no desktop needed)
tests/smoke.sh          # live check against the running shell
scripts/release.sh      # cut a release from Conventional Commits
```

See [CONTRIBUTING.md](CONTRIBUTING.md), [AGENTS.md](AGENTS.md) and [docs/SPEC.md](docs/SPEC.md).

## License

MIT. See [LICENSE](LICENSE).
