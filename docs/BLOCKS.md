# Writing Gato blocks

A guide for agents (and people) who write blocks for the Gato Stream Deck daemon. The full contract is in
`docs/SPEC.md` ("deck.json" and the block sections); the daemon is `deck/` (`gato-deck`). This file is the short
version with one working example per behavior.

## Layout

```
~/.config/omarchy/gato/blocks/<name>/        $XDG_CONFIG_HOME is honored; <name> is [a-z0-9-]+
  block.json                                 required; "name" must equal the folder name
  <script>                                   optional, executable, any language
  assets/                                    optional images, used as "icon": "asset:assets/on.png"
```

The daemon watches the folder: a new or edited block shows up on the deck without a restart. A control uses a block from
`deck.json` (schema `"version": 2`):

```json
"keys": { "5": { "use": "disk-free", "with": { "path": "/" }, "label": "disk" } }
```

`~` is not expanded for program inputs (the script gets the literal text); only `file` paths expand a leading `~/`.

`use` and `with` work on keys, dials, strip segments and pedals. Fields set on the control (`label`, `icon`, `color`, `on`)
override the block for that control.

## block.json

Unknown keys are errors. Every field:

| Field | Required | Meaning |
|---|---|---|
| `schema` | yes | `1` |
| `name` | yes | equals the folder name |
| `description` | yes | one line |
| `controls` | yes | non-empty list of `key`, `dial`, `strip`, `pedal`; the block can be used only on those |
| `inputs` | no | `{ name: { "type": "string" \| "number" \| "bool" \| "enum" \| "color", "required": bool, "default": v, "values": [...] (enum only), "description": "..." } }`. A `color` is `#rrggbb` or `accent`, `muted`, `urgent`, `foreground`, `background`. |
| `state` | no | one state source, `{ "use": "<behavior>", ...params }` (below); add `"background": true` to keep it running off-page (see "Background sources") |
| `render` | no | slots `icon`, `title`, `value`, `caption`, `band`, `bandColor`, `color`, `progress` |
| `on` | no | `{ input: action }`; inputs `press`, `release`, `hold`, `double` (keys), `cw`, `ccw`, `press`, `release` (dials), `press`, `release` (pedals) |
| `hosts` | no | hosts an `http` source, an `http` action or a `url:` icon may reach: a literal host, or exactly `"{input.<name>}"` for a string input, whose value must be a host on your network (see "Hosts on your network") |
| `act` | no | script (a literal path inside the folder) a `block` action runs |
| `tags` | no | list of text labels for finding the block (`["github", "ci"]`) |
| `requires` | no | programs the block needs on PATH, bare names matching `[A-Za-z0-9._+-]+` (`["gh"]`); no slashes |

A slot is a fixed value, a template, or a `when` list:

```json
"title": "{input.repo|basename}",
"value": "{state.volume|round}%",
"color": { "when": [ { "if": "state.status == 'failure'", "then": "urgent" },
                     { "if": "state.muted and state.volume > 0", "then": "#2e7d4f" } ],
           "else": "muted" }
```

- Templates: `{state.a.b}`, `{input.x}`; filters `basename`, `upper`, `lower`, `round`, `pct` (0-100 rounded and clamped, no `%`),
  `default:'text'`. A missing field is an empty string. `{{` is a literal `{`. Any other placeholder (`${HOME}`, `{}`,
  `{ cmd; }`) or an unknown filter is a validation error: write `{{` for a literal brace.
- Expressions: a field, a comparison (`== != < <= > >=`) of a field with a literal or with another field
  (`state.workspace == input.n`, `state.x > state.y`), `and`, `or`, `not`, parentheses. Nothing else; at most 1024 bytes
  and 32 levels deep. Field with literal: numbers compare with numbers and strings with strings (`state.n == '3'` is false
  for the number 3); a missing field equals only `null`. Field with field: when both sides are numbers or numeric strings
  (`"10"`) they compare as numbers, other text, numbers and booleans compare as text, and a null or missing field is only
  `==` another null or missing one (no `<`/`>`).
- `caption` is one or two lines (`\n` between them). `progress` is 0-100. `icon` is `glyph:X` (a Nerd Font character),
  `asset:FILE` (a file in the block folder: relative, no `..`), `url:https://…` (an image downloaded through the cover-art
  cache, templated, so `url:https://img.example.org/{state.id}.png|glyph:X` works) or `file:PATH`; `a|b` tries candidates in
  order. A block's `url:` icon host must be listed in the block's `hosts`, checked on the URL after templating, so state can
  never send it elsewhere. It also follows the cover-art rules: `https` from a public host only (no loopback, private,
  link-local or `.local` addresses), at most 2 MiB, PNG or JPEG, at most 1024 × 1024 px, 5 s, no redirects. It is fetched
  in the background; until it is in the cache (or when it fails, retried after 5 minutes) the next candidate shows. A
  control starts at most one new download every 10 s (a faster-changing URL keeps its fallback until then). In `deck.json`,
  `url:` works only on a key that uses a block and is a fixed `https://` address (deck.json icons are not templated;
  placeholders work in a block's `render.icon`); since you typed it, it may name any public host, not only the block's
  `hosts`. A block's
  `file:` path must be in the cover-art cache or inside the file scope (`$HOME`/`$XDG_RUNTIME_DIR`, not private folders or
  other blocks). Icon files must be regular files; pictures larger than 2048 x 2048 are not drawn.
- Actions: `command`, `page`, `hotkey`, `gato`, `toggle`, `sequence` (with `wait` steps), `back`, `block`, `http` (see
  "The http action"), `obs` (see "The obs action"), and the variable actions `set`, `toggle` with `var`, `add` (see
  "Variables").

## One example per behavior

Each example is a complete `block.json` (plus its script where it has one).

### program, poll

`disk-free/block.json`

```json
{
  "schema": 1, "name": "disk-free", "description": "Free space on a path, as a percentage.",
  "controls": ["key"],
  "inputs": { "path": { "type": "string", "default": "/" } },
  "state": { "use": "program", "run": "./free.sh", "every": 60 },
  "render": {
    "title": "Disk", "value": "{state.free}%", "caption": "{input.path}", "progress": "{state.used}",
    "color": { "when": [ { "if": "state.free < 10", "then": "urgent" } ], "else": "muted" }
  }
}
```

`disk-free/free.sh` (`chmod +x`). The path arrives in the environment, not on argv:

```sh
#!/bin/sh
used=$(df --output=pcent "$GATO_INPUT_PATH" | tail -n 1 | tr -dc '0-9')
printf '{"used":%s,"free":%s}\n' "$used" "$((100 - used))"
```

Rules: print one JSON object (at most 64 KiB) and exit within min(`every`, 20) seconds. The object is `state`.

### program, stream

`load-live/block.json`

```json
{
  "schema": 1, "name": "load-live", "description": "1-minute load average, pushed every 2 seconds.",
  "controls": ["key", "strip"],
  "state": { "use": "program", "run": "./watch.sh", "mode": "stream" },
  "render": { "title": "Load", "value": "{state.load}" }
}
```

`load-live/watch.sh`

```sh
#!/bin/sh
while :; do
  printf '{"load":"%s"}\n' "$(cut -d' ' -f1 /proc/loadavg)"
  sleep 2
done
```

One JSON object per line, at most 16 KiB each, and flush every line. The daemon coalesces to the newest (about 20 a second) and
restarts a script that exits (1 s backoff doubling to 5 min) or prints over 1000 lines a second for 2 s.

### pipewire

```json
{
  "schema": 1, "name": "mic-toggle", "description": "Microphone mute state; press toggles it.",
  "controls": ["key"],
  "inputs": { "target": { "type": "string", "default": "source", "description": "source, sink or a node.name" } },
  "state": { "use": "pipewire", "target": "{input.target}" },
  "render": {
    "title": "Mic", "value": "{state.volume}%",
    "icon": { "when": [ { "if": "state.muted", "then": "glyph:󰍭" } ], "else": "glyph:󰍬" },
    "color": { "when": [ { "if": "state.muted", "then": "urgent" } ], "else": "background" }
  },
  "on": { "press": { "type": "command", "run": "wpctl set-mute @DEFAULT_AUDIO_SOURCE@ toggle" } }
}
```

State: `volume` (0-100), `muted`, `name`. `target` is `sink` (default), `source` or a PipeWire `node.name`. No polling.

### mpris

```json
{
  "schema": 1, "name": "now-playing", "description": "What a media player is playing, with its cover.",
  "controls": ["key", "strip"],
  "inputs": { "player": { "type": "string", "default": "active", "description": "active, or a name such as spotify" } },
  "state": { "use": "mpris", "player": "{input.player}" },
  "render": {
    "icon": "file:{state.art}|glyph:󰝚", "title": "{state.artist}", "caption": "{state.title}",
    "color": { "when": [ { "if": "state.status == 'Playing'", "then": "accent" } ], "else": "muted" }
  },
  "on": { "press": { "type": "command", "run": "playerctl play-pause" } }
}
```

State: `title`, `artist`, `album`, `status`, `art` (always a local file in the daemon's art cache), `position`, `length`
(whole seconds, as of the last change), `player`. No player gives `{"status":"Stopped"}`.

### hyprland

```json
{
  "schema": 1, "name": "active-app", "description": "The focused window's class.",
  "controls": ["key"],
  "state": { "use": "hyprland", "event": "activewindow", "field": "class" },
  "render": { "title": "Focus", "value": "{state.class|default:'none'}" }
}
```

`activewindow` gives `class` and `title`; `workspace` gives `workspace`; any other Hyprland event name gives `event` and
`data`. With `field`, the control redraws only when that field changes.

### file

```json
{
  "schema": 1, "name": "status-file", "description": "One value from a JSON file that another tool keeps up to date.",
  "controls": ["key"],
  "inputs": {
    "path": { "type": "string", "required": true, "description": "file under $HOME, e.g. ~/.cache/build-status.json" }
  },
  "state": { "use": "file", "path": "{input.path}", "format": "json" },
  "render": { "title": "Build", "value": "{state.status|default:'?'}" }
}
```

`format` is `json` (default), `kv` (`KEY=value` lines, `#` comments) or `text` (`{"text": ...}`). It re-reads on every change. The
file must resolve inside `$HOME` or `$XDG_RUNTIME_DIR`, be a regular file of at most 64 KiB and not sit under `~/.ssh`,
`~/.gnupg`, `~/.local/share/keyrings`, `~/.password-store` or another block's folder.

### http

```json
{
  "schema": 1, "name": "api-quota", "description": "Remaining GitHub API calls.",
  "controls": ["key"],
  "inputs": { "token": { "type": "string", "required": true, "description": "secret:<name> holding a token" } },
  "state": {
    "use": "http", "url": "https://api.github.com/rate_limit", "path": "resources.core", "every": 300,
    "headers": { "Authorization": "Bearer {input.token}", "Accept": "application/json" }
  },
  "render": { "title": "API", "value": "{state.remaining}" },
  "hosts": ["api.github.com"]
}
```

`https`, or plain `http` to a host on your network (below); the host must be in `hosts`, 5 s timeout, 256 KiB body, no
redirects, `every` at least 10 (default 60). `path` is a dot path into the JSON (`a.b.0.c`).

### Hosts on your network

A block for a LAN service (Home Assistant, a NAS, n8n) cannot know its address, so a `hosts` entry may be exactly
`"{input.<name>}"` for a string input, and the person using the block picks the host:

```json
"inputs": { "host": { "type": "string", "required": true, "description": "homeassistant.local or 192.168.1.20" } },
"hosts": ["{input.host}"],
"state": { "use": "http", "url": "http://{input.host}:8123/api/states/{input.entity}", "headers": { "Authorization": "Bearer {input.token}" } }
```

- The value must be on your network: `localhost`, a loopback or private IPv4 address (`127.x`, `10.x`, `172.16.x`-`172.31.x`,
  `192.168.x`, link-local `169.254.x` except the cloud metadata address `169.254.169.254`) or a `.local` name. Not CGNAT
  `100.64.x`. A bare host only: no scheme, user name, port (the URL carries the port, 1-65535), path or IPv6 address.
  Spaces around it are trimmed, and the URL uses the trimmed value. Anything else (a public name, `8.8.8.8`, a secret) makes that control an error
  (`!` and `block-error`).
- A placeholder must be the whole entry: `"{input.sub}.example.com"` is refused, so an input can never pick a public host.
  A public endpoint still needs a literal entry.
- Plain `http` reaches only such hosts (literal or input-bound); `https` reaches them too, and any literal host.
- A `.local` name is looked up by the daemon once per request (2 s deadline), every address it gives must be loopback or
  private (IPv4 as above, never `169.254.169.254`; IPv6 `::1`, `fe80::/10`, `fc00::/7`), and curl is pinned to the first IPv4 address
  (`--resolve`), so a name that points at a public address, now or later (DNS rebinding), is refused and never contacted.
  Requests to these hosts never use a proxy from the environment.
- `gato info` and the `gato add` confirmation show such an entry as "a host you choose on your network (input `host`)",
  and the confirmation lists every `http` action as `http <METHOD> <url as written>` under the commands it can run. A
  block with an `obs` state also shows "OBS websocket (ws://) at …" with its host and port, and each `obs` action as
  `obs <request> <data>`.

### obs

```json
{
  "schema": 1, "name": "obs-record", "description": "OBS recording: red while recording, press to toggle.",
  "controls": ["key"],
  "inputs": {
    "host": { "type": "string", "default": "127.0.0.1", "description": "where OBS runs: localhost, a LAN address or a .local name" },
    "password": { "type": "string", "description": "secret:<name> holding the obs-websocket password" }
  },
  "state": { "use": "obs", "host": "{input.host}", "password": "{input.password}" },
  "render": {
    "icon": "glyph:󰑊", "title": "REC",
    "color": { "when": [ { "if": "not state.connected", "then": "muted" }, { "if": "state.recording", "then": "urgent" } ], "else": "accent" }
  },
  "on": { "press": { "type": "obs", "request": "ToggleRecord" } }
}
```

State: `{connected, scene, streaming, recording, studio, preview}` (`scene` and `preview` are scene names, `preview` only
in studio mode). It is read once when the connection opens (current program scene, stream and record status, studio
mode and its preview scene) and then kept current by OBS's events, never asked again. A burst of events reaches keys as
the newest state at most every 50 ms (about 20 redraws a second, the last state always arrives). An open connection
checks its socket 10 times a second (a wake-up every 100 ms while idle). While OBS is not reachable the state is
`connected: false` with the other fields empty or false, so a block can grey itself out.

- Params, all optional and all templates of `{input.…}` values: `host` (default `127.0.0.1`), `port` (default `4455`, 1-65535),
  `password`, and `input`: the name of an OBS audio input (at most 256 bytes) whose mute the state then follows as
  `muted` (`true`/`false`; `false` until read or when OBS has no such input). Without `input` there is no `muted`
  field. Following an input also subscribes the connection to OBS's input events and reads `GetInputMute` once. obs-websocket is built into OBS 28 and later (Tools → WebSocket Server Settings); Gato talks its v5
  protocol over plain `ws://` (no TLS, which obs-websocket does not offer either).
- `host` must be on your network, the same rule as an input-bound `hosts` entry (see "Hosts on your network"): `localhost`,
  a loopback or private IPv4 address, or a `.local` name, which is looked up on every connect and refused, never
  contacted, when any address it gives is public. No `hosts` entry is needed for it.
- `password` must be exactly `{input.<name>}`, and that input must be empty (OBS without a password) or
  `"secret:<name>"`: the password is looked up in the keyring by the daemon itself, used only to answer OBS's challenge
  (SHA-256, never sent as is), and never reaches a command line, an environment or a log. A plain-text password makes the
  control an error.
- Every `obs` source with the same host, port and password shares one connection, open only while a control using it is
  shown (or `background`); while up, its thread reads the socket 10 times a second. It reconnects after 1 s, doubling to 5 minutes, back to 1 s once a connection lasted a minute;
  each new reason is logged once (host and port, never the password). Pressing a key with an `obs` action while it is
  down cuts the wait short (at most once every 5 s), so keys come back as soon as OBS does.
- A page change away and back (past the 5 s grace) or a config reload closes the connection and opens a new one; that is
  also when a password changed in the keyring is picked up (a looked-up password is cached for up to 5 minutes).
- Caps: 1 MiB per message, 10 s to connect and identify, 10 s per request, at most 64 requests waiting, a ping after 30 s
  of silence (10 s to answer); a server that sends too much, floods, or never finishes the handshake is dropped and retried
  with the backoff.

### clock

```json
{
  "schema": 1, "name": "clock", "description": "The local time, and the date as a caption.",
  "controls": ["key", "strip"],
  "inputs": { "format": { "type": "string", "default": "%H:%M" } },
  "state": { "use": "clock", "format": "{input.format}" },
  "render": { "value": "{state.time}", "caption": "{state.date}" }
}
```

State: `time` and `date`. Supported specifiers: `%H %M %S %I %p %a %b %d %Y %%`. It ticks each minute, or each second when a format
shows seconds. `date` is a second param (default `%a %d %b`).

`tz` (optional, templated, so `"tz": "{input.tz}"` works) shows another zone: an IANA name such as `Europe/Paris` or
`America/Argentina/Buenos_Aires`, read from `/usr/share/zoneinfo`. The name is `A-Z a-z 0-9 _ + -` segments joined by `/`
(no `.`/`..` segment, not an absolute path) and must name a regular zone file inside that folder. An unknown or malformed
zone draws the `!` face, never local time. Empty or absent: local time.

### gato

```json
{
  "schema": 1, "name": "lights-toggle", "description": "Key Lights on or off.",
  "controls": ["key"],
  "state": { "use": "gato", "key": "lights.on" },
  "render": {
    "title": "Lights", "icon": "glyph:󰌵",
    "color": { "when": [ { "if": "state.value", "then": "accent" } ], "else": "muted" }
  },
  "on": { "press": { "type": "gato", "method": "lightsToggle" } }
}
```

The value Gato's shell pushes under `key` (`lights.on`, `lights.brightness`, `lights.temperature`, `camera.present`,
`camera.inUse`, `camera.off`, `prompter.connected`, `prompter.mode`, `prompter.screenOff`, `prompter.playing`,
`prompter.autopilot`) arrives as `state.value`. No process runs.

### var

```json
{
  "schema": 1, "name": "tally", "description": "Counts presses; hold resets it.",
  "controls": ["key", "dial"],
  "inputs": { "name": { "type": "string", "default": "count" } },
  "state": { "use": "var", "name": "tally.{input.name}" },
  "render": { "title": "{input.name}", "value": "{state.value|default:'0'}" },
  "on": {
    "press": { "type": "add", "var": "tally.{input.name}", "by": 1 },
    "hold":  { "type": "set", "var": "tally.{input.name}", "value": 0 },
    "cw":    { "type": "add", "var": "tally.{input.name}", "by": 1 },
    "ccw":   { "type": "add", "var": "tally.{input.name}", "by": -1 }
  }
}
```

The daemon variable named by `name` arrives as `state.value` (`null` until something sets it). `name` may use only `{input.*}` placeholders (no `{state.*}`); an input that is a secret, or that renders empty (missing, optional without a default, `""`), is refused rather than collapsing several controls into one variable such as `count.`,
and the result must be `[a-z0-9_.-]{1,64}`; otherwise the control shows `!`. No process runs. See "Variables".

## Variables

Variables are values the daemon remembers for you: a counter, a mode, a "muted" flag that a key flips. They are global to
the daemon and keyed by name, so two keys reading `count.a` show the same number, and two `counter` keys with different
`name` inputs count separately.

- Read one with `{ "use": "var", "name": "<name>" }`; its `state.value` is the value.
- Change them with actions (each `var` may use only `{input.*}` placeholders (no `{state.*}`); an input that is a secret, or that renders empty (missing, optional without a default, `""`), is refused rather than collapsing several controls into one variable such as `count.`):
  - `{ "type": "set", "var": "mode", "value": "work" }`: the value is `true`, `false`, a number or text of at most 256 bytes.
  - `{ "type": "toggle", "var": "muted" }`: flips `true`/`false`; an unset one becomes `true`. (A `toggle` with `if`, `then`
    and `else` is the other toggle; a `var` next to them is ignored, with a warning in `gato check` and the editor, and
    `{ "type": "toggle" }` alone is an error.) A dial turn
    of N ticks flips it once.
  - `{ "type": "add", "var": "count", "by": 1 }`: adds to a number; an unset one starts from 0. A dial turn of N ticks adds
    N × `by`.
- In an action object a repeated key is not an error: the last one counts.
- A change redraws every key showing that variable at once (no polling). In a `sequence` a variable step applies when the
  sequence reaches it, after the waits before it.
- **Caps:** at most 256 variables and 64 KiB in all (the size of `vars.json`). A change past a cap, `toggle` on a
  non-bool, `add` on a non-number or a name that does not render to `[a-z0-9_.-]{1,64}` changes nothing; the deck's
  clients get an `error` event (code `var`) and the daemon log says why, once until the message changes.
- They survive restarts in `~/.local/state/gato/vars.json` (`$XDG_STATE_HOME`; folder 0700, file 0600, written within about a
  second of a change, at most once a second, and on SIGTERM/SIGINT before the daemon exits). There is no automatic clean-up: `gato ctl var list`, `get <name>`, `set <name> <json>` and
  `unset <name>` (or the socket `var` op) manage them.

## Background sources

A source normally runs only while a control using it is on the shown page. `"background": true` on the block's `state`
keeps it running, and its state current, while the block is on any page of a connected deck:

```json
"state": { "use": "program", "run": "./timer.sh", "mode": "stream", "per_control": true, "background": true }
```

Use it for a source whose script must notice something off-page (a timer that rings at zero with its own `notify-send`).
Actions never fire off-page. At most 8 background sources run per daemon: a source shared by several keys counts once, and
`var` and `gato` state are not sources. The first 8 in deck order (serial, page, kind, index) keep running; the rest run
only while shown, and the daemon logs one line saying which. Unplugging the deck or a reload that removes the block stops
background sources exactly like shown ones (a stream 5 s later). Blocks without `background` cost nothing extra.
With `per_control` each control is its own source, so every such key takes its own background slot (of the 8) and runs
its own stream off-page: eight timer keys fill the cap. `background` is a block setting: a hand-written `source` in a
version 2 `deck.json` that names it is an error (a version 1 file ignores it, with a warning).

## Actions beyond `command`

A `toggle` decides against `state`, so its block needs a `state` source; in a stateless block the condition reads an empty
state (every field missing), so `state.x` is false but `not state.x` is true.

```json
"on": {
  "press":  { "type": "toggle", "if": "state.muted", "then": { "type": "command", "run": "wpctl set-mute @DEFAULT_AUDIO_SOURCE@ 0" },
              "else": { "type": "command", "run": "wpctl set-mute @DEFAULT_AUDIO_SOURCE@ 1" } },
  "hold":   { "type": "sequence", "steps": [ { "type": "command", "run": "notify-send once" }, { "type": "wait", "ms": 300 }, { "type": "back" } ] },
  "double": { "type": "page", "to": "next" }
}
```

- `hold` fires after 500 ms down and replaces `press` for that gesture; `double` is a second press within 300 ms. A key with
  neither fires `press` immediately. Gestures work on keys only.
- Inputs per control: keys `press`, `release`, `hold`, `double`; dials `cw`, `ccw`, `press`, `release`; strip segments `tap`,
  `swipe-left`, `swipe-right`; pedals `press`, `release`. Every `on` name must fit one of the block's `controls` (a typo or
  `hold` on a dial-only block is an error); a control gets only the entries for its own kind.
- A strip segment runs its own `tap`/`swipe-*` when defined. Without them a tap presses the dial and a swipe changes page.
- `sequence` waits sum to at most 10 s, nest at most 2 deep, and the whole sequence is killed at 10 s.
- `http` sends one request, see below.
- `obs` sends one request to OBS, see below.
- `hotkey` with `window` sends the keys to a window of that class instead of the focused one, see below.
- `block` runs the block's own script as `<script> act <input> [ticks]` with the inputs in `GATO_INPUT_*` and the control in
  `GATO_CONTROL` (below). Set `"act": "./x.sh"`
  in `block.json`, or let the `program` state's relative `run` double as the script. `{ "type": "block" }` passes the input that
  fired (`press`, `cw`, ...); `{ "type": "block", "input": "mute" }` passes that name.

### A hotkey sent to a window

`{ "type": "hotkey", "keys": "CTRL SHIFT, M", "window": "discord" }` sends the keys to a window of class `discord`
while another app keeps the focus (mute in Discord, Meet or Zoom from any workspace). Leave `window` out and the keys go
to the focused window as before.

- `window` is a window class as `hyprctl clients` shows it: letters, digits, `.`, `_` and `-`, not starting with `.` or
  `-`, no `..`, at most 128 characters. In a block it may use `{input.*}` values only (`"window": "{input.app}"`), and
  the rendered class is checked the same way. In `deck.json` it must be written out (`hotkey 'window' in deck.json must
  be written out`) and needs version 2. Any problem with a `window` written in `deck.json` (not text, version 1, a
  placeholder, a bad class) makes that control an error (`!`, and `gato check` names it), never the whole file, and never
  sends to the focused window instead. A `hotkey` has only `type`, `keys` and `window`; any other key is ignored
  (as in 0.3.0, so old decks keep loading), and `gato check` and the editor warn about it: `hotkey: unknown key 'windw'
  (ignored — did you mean 'window'?)`, in `deck.json` and in blocks alike.
- Right before sending, the daemon reads `hyprctl -j clients` (2 s, 1 MiB) and picks the window whose class matches
  exactly, ignoring case; with several, the one focused most recently. No such window means the app is not running:
  nothing is sent (never to the focused window instead), the log says `hotkey to window '<class>' not sent: not
  running`, and the key shows its error face for 1.5 s.
- The keys go down, stay down 50 ms and come back up (`hl.dsp.send_key_state` with that window's address), which keeps
  modifiers from sticking, as Omarchy's bindings do. A dial turn of N ticks looks the window up once and sends the
  keys N times. At most one send per control is in flight; a press meanwhile is dropped.
- A key name Hyprland doesn't know, or a window that closes mid-send, is not reported: `hyprctl eval` exits 0 either
  way, so the key shows no error face. Only a missing window (before sending) or `hyprctl` failing to run is.
- Some apps ignore keys while they are not focused (some Chromium and Electron pages, games). Google Meet in Firefox
  is confirmed working with the Meet tab active in that window; Discord, Zoom and Teams are apps to test, not proven
  ones: check each app by hand before you rely on it.
- A control has one request slot per press, shared by window hotkeys, `http` and `obs`. Every such step of one action
  (a `sequence` may mix them, say a scene switch, start streaming and a hotkey to the chat app) shares it and runs in
  step order; only the last one reports, and the key shows its error face when any of them failed. A press while the
  last press's requests are still in flight is dropped with one log line. A sequence stopped at its 10 s cap frees the
  slot at once, and the error face shows if a request step was skipped.

### The http action

```json
"on": {
  "press": { "type": "http", "method": "POST", "url": "http://{input.host}:8123/api/services/light/toggle",
             "headers": { "Authorization": "Bearer {input.token}" }, "body": { "entity_id": "{input.entity}" } }
}
```

- `method` is `POST` or `PUT`. `url`, header values and the strings inside `body` are templates of `{input.…}` values (no
  `{state.…}`); write `{{` for a literal brace. `body` is JSON (sent as `application/json`) or a string (sent as
  `text/plain; charset=utf-8`), at most 64 KiB; a `Content-Type` header overrides the type. It is sent exactly as written
  (a leading `@` is just a character). Without `body` the request has no body and no `Content-Type`. Headers may not set
  `Host`, `Content-Length` or `Transfer-Encoding`.
- Secrets go in headers only: a header value may be `"secret:<name>"` or use a secret input (`Bearer {input.token}`); both
  are looked up right before the request and reach curl on stdin, never its command line, the environment or a log. A
  `url` or `body` that uses an input holding a secret makes the control an error.
- The host follows the `http` source rules: it must be in the block's `hosts` (literal, or input-bound on your network),
  `https`, or plain `http` to a host on your network, with `.local` names looked up and pinned.
- 5 s, no redirects (a 3xx is just a status), the response read up to 64 KiB and thrown away: only the status counts. One
  request per press (a dial turn of several ticks still sends one), and at most one in flight per control: a press while
  the last request is still waiting sends nothing (one log line). A status outside 200-299, a timeout or a refused host
  shows the key's error face for 1.5 s and logs one line with the host and the status or reason (never the path, query,
  headers or body). A config reload clears any error face and frees the slot (a request
  still in flight then ends without showing one). Inside a `sequence` it runs in step order and shares the press's request
  slot with the sequence's other `http`, `obs` and window `hotkey` steps, all of which are sent (see "A hotkey sent to a window").
- In `deck.json` (a key's `action`, a dial's `cw`, an `on` entry) the `url` must be written out in full, without
  placeholders, and it is checked at load like a request (scheme, host, port, plain `http` only to your network; the
  editor says the same): since you typed it, it may name any `https` host, or a host on your network over plain `http`;
  it is not held to a block's `hosts`. Inline actions need `"version": 2`.

### The obs action

```json
"on": {
  "press": { "type": "obs", "request": "SetCurrentProgramScene", "data": { "sceneName": "{input.scene}" } },
  "hold":  { "type": "obs", "request": "ToggleInputMute", "data": { "inputName": "Mic/Aux" } }
}
```

- `request` is one of these, with the `data` each needs (no other request, no other field):

  | request | data |
  |---|---|
  | `SetCurrentProgramScene` | `sceneName` (text) |
  | `ToggleStream`, `StartStream`, `StopStream` | none |
  | `ToggleRecord`, `StartRecord`, `StopRecord` | none |
  | `ToggleInputMute` | `inputName` (text) |
  | `SetStudioModeEnabled` | `studioModeEnabled` (`true`, `false`, or a template that comes out as `true` or `false`) |

- `data` text is a template of `{input.…}` values (no `{state.…}`, no secret inputs), non-empty and at most 256 bytes, as
  written and once filled in.
- It goes to the OBS the control's own `obs` state connects to (same host, port and password), through that state's open
  connection. A control without an `obs` state (for example a plain key in `deck.json`) sends to `127.0.0.1:4455` without
  a password; for anything else, use a block with an `obs` state. If that connection is down, the press asks it to try
  again right away (at most once every 5 s) and waits for it; with no connection to share at all, the action opens its
  own, sends the request and closes it. Either way, 10 s in all.
- At most one request in flight per control (like `http`). OBS refusing the request (an unknown scene, say), a timeout or
  an unreachable OBS shows the key's error face for 1.5 s and logs one line with the request, the host and OBS's reason,
  never the password. Inside a `sequence` it runs in step order and shares the press's request slot, like `http`.
  Inline actions need `"version": 2`.

### `GATO_CONTROL`: which control a script runs for

`GATO_CONTROL` is `<serial>:<page-index>:<kind>:<index>`, for example `AL12K1A00042:0:key:3`: the deck serial (only
`A-Z a-z 0-9 . _ -`, anything else becomes `_`, so it is safe in a file name), the page
(from 0, in `deck.json` order), `key`, `dial`, `strip` or `pedal`, and the control index (from 0). Use it to keep per-key
files (a timer's end time in `$XDG_RUNTIME_DIR/gato-timer-$GATO_CONTROL`). It is stable while the deck layout is unchanged:
moving a block to another key, reordering pages or another deck renames it, so prefer an explicit `id` input when the value
must survive layout edits.

- Act scripts (`{ "type": "block" }`) always get it.
- `program` sources are shared: every control with the same block and the same inputs uses one running source, so by default
  a source has no single control and gets no `GATO_CONTROL`. A block that needs one source per control sets
  `"per_control": true` on its `program` state: each control then runs its own copy of the source with its `GATO_CONTROL`,
  while blocks without the flag keep sharing. Use it only when the source really differs per key (a timer); a monitor that
  reads the same thing for every key should stay shared. `per_control` is a block setting: a hand-written `source` in
  a version 2 `deck.json` that names it is an error; a version 1 file ignores it (as 0.3.0 did) and `gato check` and the
  editor warn about it. The editor drops it when it saves the file as version 2.

Auto page switching is on the page, not the block: `"pages": [ { "name": "Browser", "apps": ["firefox"], "keys": {...} } ]`.

## Safety rules for a block author

- **Secrets are environment-only.** An input of `"secret:<name>"` is looked up with `secret-tool lookup gato <name>`. It reaches
  your script only as `GATO_INPUT_<NAME>` (upper case, `-` becomes `_`), an `http` header (source or action), or the
  `obs` password the daemon answers OBS's challenge with. In `run`, `args`, `url` and every
  template it renders empty. Never put a secret in `deck.json`, `with`, a script argument or a log line.
- **No shell for values.** A `command.run` that uses `{input.x}` or `{state.x}` never reaches a shell: it is split into
  words (spaces separate them, `'…'` is literal, `"…"` allows only `\"` and `\\`, `\` escapes one character) and run
  directly, each value raw inside its word, so `notify-send 'Now: {input.zone}' {input.x}` passes exactly two arguments
  whatever the values hold. Such a command cannot use pipes, redirects, `;`, `&&`, variables, globs or `~` (validation
  says "commands that use {…} values run without a shell"), a `$` or backtick inside double quotes, or a value as the
  program (`{input.tool} --x`). Need a pipe? Put it in the block's `act` script and fire it with `{ "type": "block" }` (cwd =
  the block folder, inputs in `GATO_INPUT_*`), or call a script on `PATH` with the values as arguments. A `command`
  runs with the daemon's cwd, so `./x.sh` there does not name a file in the block folder. A command without placeholders is an `sh -c` line as before (write `{{` for a
  literal brace). Strings that always run in a shell (a `program` with `shell: true`, an inline `source.run`) cannot use
  placeholders at all; neither can a `program`'s `run` (values go in `args`).
- **Values from outside are still arguments.** Anything from `http`, `mpris`, `file` or a program (including `{state.x}`
  fed by them) can hold `-n` or `--exec=…`, and the program will read it as an option. Never make such a value the first
  word after a program that takes options, and never hand one to an interpreter (`sh -c`, `env`, `xargs`, `find -exec`,
  `ssh`), which runs it. Put it after a fixed prefix (`xdg-open https://github.com/{input.repo}/actions`) or after `--`
  (`notify-send -- {state.title}`), where the program supports it.
- **Scope.** `file` stays inside `$HOME` or `$XDG_RUNTIME_DIR` and out of the private folders and other blocks. `http` (source and
  action) needs the host in `hosts` and `https`, or plain `http` to a host on your network; an input-bound host must be on
  your network. `obs` reaches only a host on your network (`127.0.0.1` by default) and sends only the listed requests. Scripts run with cwd = the block folder, `PATH` = the daemon's plus `~/.local/bin`.
- **Caps** (an error, never truncation): poll output 64 KiB, stream line 16 KiB, `file` 64 KiB, `http` body 256 KiB, `http` action body 64 KiB and
  response 64 KiB (read, then discarded), cover art
  and `url:` icons 2 MiB and 1024 × 1024 px (`https` from a public host only), `block.json` 256 KiB, `deck.json` 4 MiB, deck and page names
  64 characters, variables 256 and 64 KiB in all (a value at most 256 bytes), background sources 8, OBS messages 1 MiB,
  64 OBS requests waiting per connection, `obs` action text 256 bytes. The socket takes lines of at most 64 KiB, 16 clients, and 16 unhandled lines per client.
  **Deadlines:** poll min(`every`, 20) s, `command`/`gato`/`hotkey`/`block` 10 s, `sequence` 10 s, `http` 5 s (plus at
  most 2 s to look up a `.local` name), OBS connect and identify 10 s, `obs` request 10 s, the window lookup of a
  `hotkey` with `window` 2 s (1 MiB of `hyprctl -j clients` output).
- A bad block disables only its own controls (the `!` face, plus a `block-error` event on the socket). It never takes the
  deck down.
- Sources run only while a control using them is on the current page of a connected deck (any page with
  `background: true`, at most 8); identical `(block, inputs)` share one.

## Using and installing blocks with `gato`

Agents place blocks with the `gato` command, never by editing deck.json (`skills/gato/SKILL.md`): `gato search`,
`gato info`, `gato add`, `gato set <control> <block> --with k=v`, `gato check`, `gato render`. `gato set` REPLACES the
whole control. A block from a git repository (`gato add owner/repo#item --json`) is shown to the person first: the
command exits 3 with a `confirm` object (files and hashes, `hosts`, paths, `requires`, secrets, every command, script
text), and `--yes` is passed only after they agree. Registry blocks in this repository need no confirmation. The rules
above apply to anything an agent passes in: values from outside never go in option positions or to an interpreter, and
`gato ctl press` runs the real action.

Registry note, `timer`: one clock per key. Its source is `per_control` and `background`, so with the `id` input left empty
the state lives in `$XDG_RUNTIME_DIR/gato-timer-$GATO_CONTROL`; keys given the same `id` share
`$XDG_RUNTIME_DIR/gato-timer-<id>` instead (a manual `id` wins, and survives layout edits that rename `GATO_CONTROL`).
It keeps running while the key is on any page of a connected deck and notifies once (`notify-send`) when it reaches
zero. Each timer key (each `GATO_CONTROL`, or each distinct `id`) uses one of the 8 background slots and one
stream of its own while off-page; past the cap it runs only while shown, and then shows `Done` (urgent) when you come
back. A timer more than about 10 seconds overdue never notifies. Two keys on one `id` run two streams; a claim file
made with noclobber (`gato-timer-<id>.end-<end>`, removed right after and by the next press) lets only one of them flip to done and notify.
Without a runtime directory the key shows `No dir`. `sound` keeps its pid file in the same directory.

Registry notes, OBS (`obs-scene`, `obs-record`, `obs-stream`, `obs-mute`): every one takes `host` (default `127.0.0.1`),
`port` (default `4455`) and `password` (empty, or `secret:<name>`; see "obs"). Each has three faces: on (accent for the
program scene, urgent while recording, live or muted), off (background) and no OBS (muted, with a "No OBS" caption).
`obs-scene` takes `scene` and switches to it on press (caption `Live`, or `Preview` for the studio-mode preview);
`obs-record` and `obs-stream` toggle; `obs-mute` takes `input` (an audio input's name), follows its mute through the
`obs` state's `input` param and sends `ToggleInputMute`. Keys with the same host, port and password share one connection.

Registry note, `home-assistant`: `host` (a host on your network, see "Hosts on your network"), `port` (8123), `token` (a
`secret:<name>` holding a long-lived access token; it goes only in the `Authorization: Bearer` header of the state
request and the press), `entity` (`light.desk`) and an optional `label` (else the entity's friendly name). Its state is
an `http` source, `GET /api/states/<entity>` every 30 s, and it reads again right after a press, so a toggle shows within
about a second (a change made elsewhere shows within 30 s). A press is `POST /api/services/homeassistant/toggle` with
`{"entity_id": "<entity>"}`, which toggles lights, switches, fans and anything else Home Assistant can toggle. Accent
while `on` (or `open`, `playing`), urgent when `unavailable`.

Registry note, `webhook`: `POST http://<host>:<port>/<path>` with the body `{"source":"gato","event":"press"}` to a host on
your network (n8n, Home Assistant, Node-RED). `secret` is optional: a `secret:<name>` whose value is sent as the whole
`Authorization` header value (store `Bearer …` if the service wants that); empty sends no such header (curl drops a header
with no value). The error face shows on a status outside 2xx. An input can only pick a host on your
network, so a public webhook needs its own block with the host written out in `hosts` and the URL.

Registry notes, variables: `counter` keeps `counter.<name>` (default name `count`; counters with the same name share one
count): press adds 1, hold sets 0, a dial turn adds or takes away one per tick (a dial press adds 1). `toggle-var` flips the
variable named by `name` (accent and `On` while true, muted and `Off` otherwise; `on_text`/`off_text` change the words).
Both survive restarts and can be read or set with `gato ctl var`.

Registry note, `meeting-mute`: a `hotkey` with `window` (see "A hotkey sent to a window"), nothing else. Inputs `class` (default `discord`), `keys` (default `CTRL SHIFT, M`) and `label`. Presets, each to check by
hand first (`hyprctl clients` shows the class; apps change their shortcuts and classes):

| App | `keys` | `class` |
|---|---|---|
| Discord | `CTRL SHIFT, M` | `discord` (check by hand) |
| Google Meet | `CTRL, D` | your browser's class (`firefox` confirmed); the keys go to its window focused most recently, whose active tab must be Meet |
| Zoom | `ALT, A` | Zoom's main window class (check by hand) |
| Microsoft Teams | `CTRL SHIFT, M` | the Teams app's or your browser's class (check by hand) |

Registry note, `world-clock`: a `clock` with `tz` (an IANA name, required), an optional `label` (else the zone's last part,
`Buenos_Aires`) and `format`.

Registry note, scripts: the `registry/` scripts are POSIX sh plus coreutils and util-linux (`timeout`, `readlink -e`,
`cksum`, fractional `sleep`), and `requires` lists only programs outside that base set (`notify-send`, `xdg-open`,
`pw-play`, `wpctl`, `playerctl`, `gh`, and Omarchy's own commands). `launch` runs the program you configure with the
arguments you give: `deck.json` is the trust boundary, and its character limits only stop shell injection through Omarchy's
launcher. `sound` plays detached until the file ends, and hold stops it. `timer` and `sound` keep state under
`$XDG_RUNTIME_DIR` (mode 0600, replaced rather than followed through a symlink); that protects against stray files, not
against another process running as you, which can do anything these keys can.

## Test a block without a deck

`gato-deck --fake <MODEL>` runs the daemon against an in-process fake deck and writes each key's image to a folder. Models
are listed by `gato-deck --help` (`Mk2`, `Plus`, `Xl`, `Pedal`, ...). Use a scratch config home so nothing real is touched:

```sh
work=$(mktemp -d -p "$XDG_RUNTIME_DIR")
mkdir -p "$work/cfg/omarchy/gato/blocks"
cp -r disk-free "$work/cfg/omarchy/gato/blocks/"        # your block folder
cat > "$work/deck.json" <<'JSON'
{ "version": 2, "decks": { "FAKE0001": { "pages": [ { "keys": { "0": { "use": "disk-free", "with": { "path": "/" } } } } ] } } }
JSON
XDG_CONFIG_HOME="$work/cfg" gato-deck --fake Mk2 --config "$work/deck.json" \
  --socket "$work/s.sock" --fake-dir "$work/out" &
sleep 3; ls "$work/out/FAKE0001"                         # key-00.png ... one PNG per key
```

Open `key-00.png` to see the result. A broken block draws the `!` face on its key, and the socket says why:

```sh
python3 - "$work/s.sock" <<'PY'
import socket, sys
s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); s.settimeout(2)
s.sendall(b'{"op":"hello","client":"test","version":1}\n')
print(s.recv(65536).decode())     # look for {"ev":"block-error", ... "message": "..."}
PY
```

Edit `block.json` or the script while it runs: the daemon reloads blocks on change. Stop it with `kill %1`. Set `RUST_LOG=debug` to
see source starts and failures. Also run the repo's checks: `cd deck && cargo test`, `bash tests/run-all.sh`.
