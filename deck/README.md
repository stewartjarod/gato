# gato-deck

The Stream Deck daemon for Gato. It drives every Elgato Stream Deck the
[`elgato-streamdeck`](https://crates.io/crates/elgato-streamdeck) 0.14 crate supports (Original, Mini, XL,
Mk2, Neo, Plus, Plus XL, Pedal and the module variants) and replaces streamdeck-ui. It renders keys, runs
the actions and live sources itself, so the deck keeps working while the shell restarts.

The client contract (socket protocol, `deck.json` and `block.json` schemas) is in `docs/SPEC.md`; `docs/BLOCKS.md` is
the short guide for writing blocks. This file covers the daemon.

## Build and install

```sh
cd deck
cargo build --release --locked          # needs the hidapi system library (installed on Omarchy)
install -Dm755 target/release/gato-deck ~/.local/bin/gato-deck
sudo install -Dm644 ../packaging/70-omagato.rules /etc/udev/rules.d/70-omagato.rules   # then replug
install -Dm644 ../packaging/gato-deck.service ~/.config/systemd/user/gato-deck.service
systemctl --user daemon-reload && systemctl --user enable --now gato-deck.service
```

Removing the unit file and the udev rule undoes it.

The unit runs in the graphical session and needs `HYPRLAND_INSTANCE_SIGNATURE` for lock detection and
hotkeys. uwsm exports it into the systemd user manager, so nothing extra is needed under Omarchy.

## Command line

| Flag | Effect |
|---|---|
| (none) | run the daemon |
| `--list` | print connected decks as JSON and exit. It never opens a device. |
| `--takeover-check` | exit 3 (and print an `error` line with code `busy`) if any deck is held by another process |
| `--socket PATH` | client socket (default `$XDG_RUNTIME_DIR/gato/deck.sock`) |
| `--config PATH` | deck config (default `$XDG_CONFIG_HOME/omarchy/gato/deck.json`, falling back to `~/.config`) |
| `--fake MODEL` | an in-process fake deck. Images go to `--fake-dir` (default `$XDG_RUNTIME_DIR/gato/fake/<serial>/`). For development and tests. |
| `-h`, `-V` | help and version |

Logs go to stderr (the journal). The default level is `warn`. Set `RUST_LOG=info` or `debug` to see
attach/detach and action details.

## The gato command

Run as `gato` (`setup.sh` links `~/.local/bin/gato` to this binary), the binary is the agent-facing command line:
`gato search|info|add|remove|show|set|unset|page|check|doctor|render|ctl|secret|registry`; `gato --help` lists them with an
example each. Global options: `--json`, `--config`, `--blocks`, `--socket`; `GATO_REGISTRY` picks the registry folder.
Exit codes: 0 ok, 1 invalid, 2 usage, 3 conflict or refused for safety, 4 not found.

- Edits go to deck.json under an exclusive lock (`deck.json.lock`, the same one the shell editor takes), as temp file
  plus rename, mode 0600, keeping key order. The first write per process keeps `deck.json.bak-gato`. The shell editor
  reloads outside changes and never saves over them.
- `gato set` REPLACES the whole control (block, `with`, label, actions); it is not a merge. `--dry-run` prints the diff.
- `gato render` draws a control with the daemon's renderer, offline. It exits 1 when the control does not resolve (the
  deck would show the alarm face), and with `--block` and no `--model` it draws dial and strip on a Plus layout.
  `--state` fakes block state and also feeds the states of inline version 1 keys.
- `gato add owner/repo#item` (a git repository, base `$GATO_GIT_BASE`) refuses with exit 3 until it is re-run with
  `--yes`; `--json` returns the `confirm` object to show the person first (files and hashes, hosts, paths, required
  programs, secrets, commands, script text). Registry items from `registry/` need no confirmation.
- `gato secret list` exits 3 when nothing is found or the keyring is locked, and lists only secrets saved by
  `gato secret set`.
- `gato ctl press` runs the real action.
- `gato doctor [--fix]` checks the daemon, deck permissions, the udev rule, deck.json, block requirements, Key Lights
  and the camera, and exits 1 while a `warn` or `fail` is left. `--fix` runs only `systemctl --user restart gato-deck`
  (the mDNS browse for lights runs in every mode and only diagnoses); everything else (setup.sh steps that need a password) is printed, never run. The test hooks
  `GATO_PLUGIN_DIR` and `GATO_TEST_UDEV_RULE` count only with `GATO_TEST=1`.

The agent skill is `skills/gato/SKILL.md`; `llms.txt` at the repository root is the short version. `setup.sh` links it
into `~/.claude/skills` only on an interactive `y`, `--yes --with-skill` or `--only skill`; plain `--yes` skips it.

## Devices and errors

Decks are keyed by serial. Hotplug comes from udev's netlink events (hidraw add, remove, change), so a KVM
switch reconnects and redraws by itself. A scan costs about 50 ms, so without events it runs only every 30 s;
while a deck reports a problem (busy, permission, no HID node), or when udev events are unavailable, it runs
every 2 s.
When a deck cannot be used, the daemon sends one `error` event per change, with the deck `serial`:

| code | meaning |
|---|---|
| `busy` | another process holds the deck. streamdeck-ui (`streamdeck -n`) claims an MK.2 over libusb, so the kernel creates no hidraw node and the daemon sees it as busy. |
| `permission` | the hidraw node is not accessible. Install the udev rule. |
| `nohid` | the USB device has no HID driver bound. Replug the deck, or stop the process that claimed it. |
| `open` | the device could not be opened; the message says why. |
| `config` | `deck.json` is invalid. The last good config stays active. |

Clients that connect later get the current device errors and config error again.

A key's `set`, `toggle` or `add` that the daemon refuses (bad name, wrong type, past the variable caps; nothing is stored)
sends `{"ev":"error","code":"var","message":…}` without a `serial` (the deck itself is fine), once until the message changes
or a change succeeds.

## Lock detection

Omarchy locks through its own shell (`omarchy-shell lock lock`, an `ext-session-lock`). That never goes
through logind: `loginctl lock-session` is not used and hypridle is not configured. So a logind `Lock`
signal would never fire here. The daemon instead polls Hyprland every 2 s. A `LOCK` entry in any monitor's
`solitaryBlockedBy` means locked, which is the check `omarchy-hyprland-session-locked` makes. A running
`hyprlock` process also counts. A locked deck goes dark and its presses do nothing until unlock, then it
wakes on its own. It does not poll the display power state, so DPMS-off without a lock does not sleep the
deck.

## Sleep

- `sleepAfterMin` in the deck config: after that many minutes without input the deck goes dark (brightness
  0). The first press wakes it and is swallowed, along with its release.
- `{"op":"sleep"}` and `{"op":"wake"}` do the same on demand.
- Lock sleep (above) is separate: while locked, presses are ignored.

## deck.json

Schema v1 or v2 as in `docs/SPEC.md` (v1 loads exactly as it always did; v2 adds blocks, page `apps` and more actions). The
daemon only reads the file. Changes are picked up through inotify
(read 200 ms after the last write, so an editor's partial write settles first). A file that fails
validation is rejected in full and the last good config stays in use. A deck that is not in the config
shows a blank page named `Home` with the serial's last four characters as a hint on key 0.

Actions:

- `command`: `sh -c <run>`, 10 s timeout, output discarded, process group killed on timeout.
- `gato`: `omarchy-shell stewartjarod.gato <method> <args…>`, found on `$PATH` (falls back to
  `/usr/share/omarchy/bin/omarchy-shell`). Method names are plain identifiers.
- `hotkey`: `"SUPER, Return"`, `"CTRL SHIFT, T"` or `"ctrl+shift, t"` (no comma means no modifiers). Sent
  as `hyprctl -q eval "hl.dispatch(hl.dsp.send_shortcut({ mods = 'SUPER', key = 'Return' }))"`.
  On this Hyprland (0.56, Lua config) the old `hyprctl dispatch sendshortcut …` form is rejected.
  The Lua call is the same one the user's `bindings.lua` already uses. Only letters, digits and `_` are
  accepted in keys and modifiers. In v2, `"window": "<class>"` sends the keys to the window of that class focused
  most recently, without focusing it (`hyprctl -j clients`, then `send_key_state` down, 50 ms, up, to its address),
  which keeps modifiers from sticking, as Omarchy's bindings do. No such window sends nothing and shows the error face;
  a key name Hyprland doesn't know, or a window that closes mid-send, is not reported (`hyprctl eval` exits 0). In
  `deck.json` the class is written out; a block may fill it from `{input.*}`. A hotkey has only `type`, `keys` and
  `window`; any other key is ignored as before, and `gato check` and the editor warn about it. Discord, Meet and Zoom are apps to test, not proven: check each by hand. See
  docs/BLOCKS.md.
- `page`: `N`, `"next"` or `"prev"` (wraps).

Schema v2 adds `toggle` (pick an action by an expression on `state`), `sequence` (steps and `wait`s, 10 s in all, two
levels deep), `back` (the page before the last page change) and `block` (run the block's own script as
`<script> act <input> [ticks]`). Their deadline is the same 10 s, and the whole process group is killed on timeout.

Dials: `cw`/`ccw` run once per tick (a twist of 3 runs 3 times, capped at 20). `press`/`release` as
given. A strip tap runs that dial's `press`. A strip swipe changes page: left is next, right is previous.

Live sources (`source`): the command runs every `every` seconds (minimum 1) with a timeout of
`min(every, 20 s)`. It must print a JSON object; every field is optional. The fields are:
`title`, `value`, `text` (caption lines, `\n`-separated), `icon`, `iconColor`, `color` (background),
`band` and `bandColor` (bottom strip), and `state`. Where the key label goes is described in
`render::key_visual`. A bool `state` lights or fades the key, and other states are not drawn. When a key's own action ends, its
source runs at once and again 1 s later, so a toggle shows its new state without waiting for `every`. A failed run
(non-zero exit, timeout or bad JSON) shows the `!` alarm on the key.

## Blocks and sources

A control can use a block: `{"use": "github-ci", "with": {"repo": "owner/name"}}`. A block is a folder under
`$XDG_CONFIG_HOME/omarchy/gato/blocks/<name>/` with a `block.json` (inputs, one state source, render slots, `on` actions,
`hosts`, `act`) and optional scripts. The daemon watches the folder, so a new or edited block shows up without a restart.
A missing or broken block, a bad input or a block for the wrong control kind disables only that control: it draws `!` and the
daemon sends a `block-error` event. The deck itself keeps running.

State sources: `program` (poll or stream), `pipewire`, `mpris`, `hyprland`, `file`, `http`, `clock`, `obs`, `var` and `gato`
(the shell's pushed state). Only `program` and `http` poll; `pipewire`, `mpris` and `file` share one subscription each (`pw-dump
--monitor`, `busctl --user monitor`, one inotify watcher) and `obs` one websocket per OBS, each existing only while some
source uses it; `clock` ticks on the
minute or second its format shows. The Hyprland event reader always runs: auto page switching needs it too.

Limits, enforced as errors and never as truncation (except the one row that says "cut"):

| What | Limit |
|---|---|
| poll output / stream line | 64 KiB / 16 KiB |
| poll deadline | min(`every`, 20) s |
| `command`, `gato`, `hotkey`, `block` action; a whole `sequence` | 10 s |
| `hotkey` with `window` | window lookup `hyprctl -j clients` 2 s and 1 MiB; each `hyprctl eval` 2 s; keys held 50 ms; at most one in flight per control, a slot shared with `http` and `obs` (a sequence mixing them on one control runs only the first; window hotkeys in one sequence share it) |
| `file` source | 64 KiB, regular file, no symlink at the end |
| `http` source | `https` (or `http` to a LAN host), host in `hosts`, 5 s, 256 KiB, no redirects, at least 10 s between polls, and right after a press on that key |
| `http` action | `POST`/`PUT`, same host rules (a `deck.json` action: literal url, any `https` host or a LAN host), 5 s, body 64 KiB, response read up to 64 KiB and discarded (status only), no redirects, one request per press, at most one in flight per control; no `Host`/`Content-Length`/`Transfer-Encoding` headers; a failure shows the error face for 1.5 s |
| input-bound host (`"{input.host}"`) | `localhost`, a private IPv4 literal (not `169.254.169.254`) or a `.local` name; no port, user name or IPv6 literal; trimmed |
| `.local` name lookup | once per request, 2 s, at most 4 at once; every address loopback/private, else refused; curl pinned to the checked IPv4 address, no proxy |
| `obs` connection | obs-websocket v5 over plain `ws://` to a LAN host only (default `127.0.0.1:4455`; `.local` looked up on every connect, every address private); password only from a `secret:` input; 1 MiB per message and frame, 5 s TCP connect, 10 s to upgrade and identify, 10 s per request, 64 requests waiting, a ping after 30 s of silence (10 s to answer), over 1000 messages a second for 2 s is a flood; one per `(host, port, sha256(password))`, reconnect 1 s doubling to 5 min (a press while down retries at once, at most every 5 s); `input` (≤ 256 bytes) adds `muted` |
| `obs` action | only `SetCurrentProgramScene`, `ToggleStream`, `ToggleRecord`, `StartStream`, `StopStream`, `StartRecord`, `StopRecord`, `ToggleInputMute`, `SetStudioModeEnabled`; data text from `{input.*}` only, 256 bytes; 10 s; at most one in flight per control; a failure shows the error face for 1.5 s |
| cover art | 2 MiB, PNG or JPEG signature, newest 200 cached |
| cover art URL | `https` from a public host only: plain `http`, literal loopback/private/link-local IPs, dotless names (`localhost`, LAN names), `*.localhost` and `*.local` are refused; at most 1024 × 1024 px |
| `block.json` | 256 KiB |
| `deck.json` | 4 MiB, regular file (the shell's other settings files: 1 MiB) |
| socket line / clients | 64 KiB a line (longer closes the connection); 16 clients at once |
| socket backlog per client | 16 unhandled lines (16 MiB in all); 4 MiB of queued events, then the client is dropped |
| deck and page name / error message | 64 characters (longer is refused) / cut to 4 KiB in `error` and `block-error` events |
| stream restart backoff | 1 s doubling to 5 min, reset after a 60 s run |
| stream updates | coalesced to the newest, about 20 a second; over 1000 lines a second for 2 s restarts it |
| variables (`var`, `set`/`toggle`/`add`, the `var` op) | 256 names of `[a-z0-9_.-]{1,64}`, 64 KiB in all, a text value 256 bytes; past a cap a change is refused and nothing stored |
| `vars.json` | `$XDG_STATE_HOME/gato/vars.json`, 0700 `gato` folder (a symlink is refused) / 0600 file, atomic, at most one write a second and on SIGTERM/SIGINT; read capped at 80 KiB, no symlink, at start (a broken one is renamed `vars.json.bad`, an unreadable one is left alone and not saved over) |
| `background` sources | 8 per daemon (a shared source counts once; `var` is not a source); the rest run only while shown |

Sources run only while a control using them is on the current page of a connected deck (or on any of its pages when the
block's state says `background: true`), and a sleeping deck keeps them running. Identical `(block, inputs)` pairs share one source. A stream stops 5 s after nothing wants it, and a poll keeps its
schedule and last result for 10 minutes, so a quick page flip does not re-run it.

Secrets: a string input `"secret:<name>"` is looked up with `secret-tool lookup gato <name>` and reaches only the child's
environment (`GATO_INPUT_<NAME>`), an `http` header or the daemon's answer to OBS's auth challenge, never argv, logs or the
render. `file` paths must resolve inside `$HOME`
or `$XDG_RUNTIME_DIR` and stay out of `~/.ssh`, `~/.gnupg`, `~/.local/share/keyrings`, `~/.password-store` and other blocks'
folders. Templates (`{state.x}`, `{input.x}`, filters) exist in v2 documents and `block.json` only, and `{{` is a literal `{`.
A `command.run` with a placeholder runs without a shell: it is split into words and exec'd directly, each value one literal
argument, so pipes, redirects and variables there are a validation error (use a block `act` script). Lines run by `sh -c` take no
placeholders. A value from outside (`http`, `mpris`, `file`, a program) can still look like an option: never make it the first
word after a program that takes options or hand it to an interpreter (`sh -c`, `env`, `xargs`, `find -exec`, `ssh`); put it
after a fixed prefix (`xdg-open https://github.com/{input.repo}/actions`) or after `--`.

## Auto page switching

A v2 page may list `"apps": ["firefox"]` (Hyprland window classes, case-insensitive). The deck shows that page while a listed
app is focused and returns to the page last picked by hand when focus moves elsewhere. Details: bursts settle for 150 ms; a
manual page change wins until the next focus event; while a deck sleeps or the session is locked nothing switches, and on wake
the latest focus is applied once (waking is not a focus event); the first page listing an app wins; no Hyprland socket turns it
off. `devices` reports `pageSource` (`manual` or `app`).

## Rendering

- Keys are tiles on the old 72 px grid: a title, then a value or icon, then up to two
  caption lines, then a coloured band. Sizes are em sizes, scaled to the model, in JetBrainsMono Nerd Font
  Bold. Keys stay dark in a light desktop theme (`Palette::for_keys`); accent, muted and urgent follow the theme.
- Keys at the model's size: 72 px (Original, Mk2), 80 px (Mini), 96 px (XL, Neo), 120 px (Plus, Plus XL).
  `elgato-streamdeck` does rotation, mirroring and the JPEG/BMP encoding per model.
- Icons: `glyph:X` (a Nerd Font character), `file:PATH` (PNG, JPEG, BMP, WebP, SVG or GIF). Candidates
  separated by `|` are tried in order. `~` expands. Animated GIFs run at most 15 fps per key.
- Text and glyphs use the first Nerd Font that fontconfig reports (`fc-match`). With none, plain
  monospace text is drawn and glyph icons are skipped. No font path is hardcoded.
- Colours: the theme palette pushed with `{"op":"theme"}` gives the key background, accent and text.
  Lit bool state uses the accent. An explicit `color` overrides the background.
- Plus: four strip segments (label on top, value below); Plus XL: six. Neo: the page name on the info bar.

## Protocol quick reference

Daemon events: `hello`, `devices`, `input`, `page`, `error`, `block-error`. Client ops: `hello`, `devices`, `page`,
`brightness`, `state`, `theme`, `sleep`, `wake`, `reload`, `identify`. The full contract is in `docs/SPEC.md`.
Additions beyond SPEC: `devices` entries carry `name`, `pages`, `brightness`, `sleeping`, and
`strip` is `{"segments","w","h"}` (or null) and `pageSource` is `manual` or `app`; `error` may carry `serial`;
`page` accepts `"next"`/`"prev"`. `block-error` is `{"ev","serial","control","index","block","message"}`, sent once per change
of a control's message. The protocol is still version 1.

## Tests

```sh
cd deck
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

Everything runs without hardware. The socket tests start a real daemon on a temp socket with the fake
deck. They cover the protocol round trip, unknown ops keeping the connection, config reload on file
change, invalid-config errors, a live-source alarm, sleep and the swallowed wake press. The render tests
check key, strip and info-bar sizes for every model and decode the bytes the crate sends. The action tests
check that a timeout kills the whole process group.

## Trying a block without hardware

```sh
cd deck
cargo build --release --locked
work=$(mktemp -d -p "$XDG_RUNTIME_DIR")
mkdir -p "$work/cfg/omarchy/gato/blocks"
cp -r ../tests/fixtures/blocks/clock "$work/cfg/omarchy/gato/blocks/"
echo '{"version":2,"decks":{"FAKE0001":{"pages":[{"keys":{"0":{"use":"clock"}}}]}}}' > "$work/deck.json"
XDG_CONFIG_HOME="$work/cfg" target/release/gato-deck --fake Mk2 --config "$work/deck.json" \
  --socket "$work/s.sock" --fake-dir "$work/out"
# key images land in $work/out/FAKE0001/key-NN.png; connect to $work/s.sock to see devices and block-error events
```

`docs/BLOCKS.md` has the full recipe.

## Status

Tested on hardware: an Elgato Stream Deck MK.2 (`--list` only, since streamdeck-ui holds it).
The button, dial and LCD paths compile and run against the fake device only; they have not been driven on
a real deck yet.
