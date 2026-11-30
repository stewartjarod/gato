# Test fixtures

Captured or hand-written inputs for the `node --test` suites. Scrub before committing: no home paths, no
e-mail addresses, no serial numbers or hostnames (`tests/privacy.sh` checks paths, e-mails and token-like
strings). Replace a real device serial with `<Vendor>_<Model>_TESTSERIAL`-style placeholders.

One line per fixture: what it is, where it came from, and the scrub applied.

- `camera/facecam-list-ctrls-menus.txt`: `v4l2-ctl --device <node> --list-ctrls-menus` of an Elgato Facecam, captured
  as-is. No serial or path in it. Includes a driver `error 32` line (stdout) that the parser must skip.
- `camera/webcam.json`: camera-tuning's `~/.config/omarchy/webcam.json` schema. Serial replaced with
  `Elgato_Elgato_Facecam_TESTSERIAL`, the USB path and the second camera are invented.
- `camera/cameras.json`: `gato-webcam list` output shape. Serial replaced, USB path invented, window title invented.
- `camera/lsusb-usb2.txt`, `camera/lsusb-usb3.txt`: synthetic `lsusb` lines for the USB 2 marker check.
tests/fixtures/prompter/monitors-all-screen-off.json: live 'hyprctl -j monitors all' shape of a Screen-off Prompter; serials, descriptions and make/model of the other displays replaced with fakes
tests/fixtures/prompter/monitors-all-screen-on.json: the same list with the Prompter enabled, fake serials
tests/fixtures/prompter/state-legacy.json: a made-up Prompter plugin state.json (fake fingerprint, serials and home path) for the import test
tests/fixtures/prompter/camera-holders.txt: camera-poll output with a malformed line; pids are made up
- `deck/streamdeck_ui.sample.json`: hand-written in the streamdeck-ui config shape (fake serial `FAKE0001`, generic
  commands, no captured data).
- `deck/spec-example.deck.json`: the SPEC deck.json example as valid JSON.
- `menu/omarchy-menu.before.jsonc`: a scrubbed omarchy-menu.jsonc with old `trigger.elgato*` rows for the menu-entry test.
- `blocks/`: hand-written block folders for the deck kernel's block store tests (`github-ci` with a stub
  `ci.sh`, `volume`, and `bad-input` which must fail to parse). No captured data.
- `pw-dump/initial.json`: one `pw-dump --no-colors` capture cut down to the core, the default sink and source nodes, one
  extra source and the `default` metadata object. Every node name, description, serial and network address replaced with
  generic ALSA-style names; props reduced to the node fields, params to `Props` (the sink's real 0.027 channel volume kept,
  so it reads 30%). The extra source is invented (muted, 50%).
- `pw-dump/mute-change.json`: hand-derived monitor update, not captured: the default source re-sent with `mute: true`, and
  the extra source removed (`info: null`).
- `mpris/{paused,playing}.jsonl`: the shape of `busctl --user --json=short get-property <player> /org/mpris/MediaPlayer2
  org.mpris.MediaPlayer2.Player PlaybackStatus Metadata Position`, with made-up tracks, artists and art URL.
- `blocks/{clock,mic-toggle,now-playing,http-json}`: hand-written native-behavior blocks (no captured data).
- `deck-v2/argv-cases.json`: hand-written verdict table for templated `command.run` lines (argv mode), shared by the daemon
  (`deck/src/actions.rs`, `deck/src/config.rs`) and the editor (`tests/deck.test.js`). The probe rows are the shell-quoting
  bypasses found in review; no captured data.
- `deck-v2/gato-set-output.json`: written by `deck/tests/cli_edit.rs` (`set_places_block_and_keeps_rest`): `deck-v1/user-like.json`
  plus a `handBack`, after `gato set 5 github-ci --with repo=a/b` and an inline `gato set 3 --page Controls`. No captured data;
  refresh with `GATO_UPDATE_FIXTURES=1`.
- `deck-v2/page-remove-remap.json`: hand-written page-removal table (pages, the index removed, expected pages), shared by
  `gato page remove` (`deck/src/cli/edit.rs`) and the editor's `deletePage` (`tests/deck.test.js`). No captured data.
