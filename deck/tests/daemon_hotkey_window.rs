//! The `hotkey` action's `window` on a fake deck: a press looks the class up through a stub
//! `hyprctl` (a recorder on a folder only this daemon uses) and sends keys down, then up, to that
//! one window's address. No window of the class sends nothing and shows the error face; a
//! hostile class or key spec from a block input never reaches `hyprctl`. The real `hyprctl` is
//! never run and no key reaches a real window.

mod common;

use common::*;
use elgato_streamdeck::info::Kind;
use gato_deck::render::{self, Palette, Renderer};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const CLIENTS: &str = r#"[
  {"address": "0x55d1a0", "class": "firefox", "mapped": true, "focusHistoryID": 0},
  {"address": "0x55d2b0", "class": "discord", "mapped": true, "focusHistoryID": 5},
  {"address": "0x55d3c0", "class": "discord", "mapped": true, "focusHistoryID": 2}
]"#;

/// A recorder `hyprctl` in `<dir>/bin`: `-j clients` is logged to `<dir>/lookups` and prints
/// `<dir>/clients.json`; any other call is logged to `<dir>/calls`.
fn stub_hyprctl(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(dir.join("clients.json"), CLIENTS).unwrap();
    let tool = bin.join("hyprctl");
    std::fs::write(
        &tool,
        format!(
            "#!/bin/sh\nif [ \"$1 $2\" = \"-j clients\" ]; then\n  echo lookup >> '{0}/lookups'\n  exec cat '{0}/clients.json'\nfi\nprintf '%s\\n' \"$*\" >> '{0}/calls'\n",
            dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn eval(state: &str, keys: (&str, &str), address: &str) -> String {
    format!(
        "-q eval hl.dispatch(hl.dsp.send_key_state({{ mods = '{}', key = '{}', state = '{state}', window = 'address:{address}' }}))",
        keys.0, keys.1
    )
}

fn key_png(out: &Path, key: u8) -> Option<image::RgbImage> {
    image::open(out.join(format!("key-{key:02}.png")))
        .ok()
        .map(|i| i.to_rgb8())
}

/// Whether key `key` shows the error face with `title`.
fn shows_error(out: &Path, key: u8, title: &str) -> bool {
    let face = render::alarm_visual(Some(title.into()), &Palette::default().for_keys(), false);
    key_png(out, key).is_some_and(|img| img == Renderer::new().key_frames(72, &face)[0].0)
}

fn press(c: &mut Client, key: u8) {
    c.send(&json!({"op": "press", "serial": SERIAL, "control": "key", "index": key}).to_string());
}

/// A block whose press sends `{input.keys}` to the window of class `{input.app}`.
fn winkey_block(blocks: &Path) {
    let dir = blocks.join("winkey");
    std::fs::create_dir_all(&dir).unwrap();
    let block = json!({
        "schema": 1, "name": "winkey", "description": "d", "controls": ["key"],
        "inputs": {"app": {"type": "string", "required": true},
                   "keys": {"type": "string", "default": "CTRL SHIFT, M"}},
        "render": {"title": "winkey"},
        "on": {"press": {"type": "hotkey", "keys": "{input.keys}", "window": "{input.app}"}}
    });
    std::fs::write(dir.join("block.json"), block.to_string()).unwrap();
}

fn deck(keys: Value) -> String {
    json!({"version": 2, "decks": {SERIAL: {"pages": [{"keys": keys}]}}}).to_string()
}

#[test]
fn a_window_hotkey_goes_to_the_window_of_its_class_focused_most_recently_and_never_elsewhere() {
    let dir = temp_dir("winkey");
    let bin = stub_hyprctl(&dir);
    winkey_block(&dir.join("blocks"));
    let config = deck(json!({
        "0": {"label": "Mute", "action": {"type": "hotkey", "keys": "ctrl+shift, m", "window": "Discord"}},
        "1": {"label": "Zoom", "action": {"type": "hotkey", "keys": "ALT, A", "window": "zoom"}},
        "2": {"label": "Two", "action": {"type": "sequence", "steps": [
            {"type": "hotkey", "keys": "CTRL, C", "window": "discord"},
            {"type": "wait", "ms": 20},
            {"type": "hotkey", "keys": "CTRL, V", "window": "discord"}]}},
        "3": {"use": "winkey", "with": {"app": "discord'}) os.exit() --"}},
        "4": {"use": "winkey", "with": {"app": "discord", "keys": "CTRL, M'}) os.exit() --"}},
        "5": {"use": "winkey", "with": {"app": "firefox", "keys": "F5"}}
    }));
    use_hyprctl(&bin);
    let (handle, socket, out, _inputs) = start_daemon(&dir, Kind::Original, Some(&config));
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    wait_until("keys drawn", || key_png(&out, 5).is_some());
    let calls = dir.join("calls");
    let lookups = dir.join("lookups");

    // Matched case-insensitively; the discord window focused most recently gets it.
    press(&mut c, 0);
    let mute = ("CTRL SHIFT", "m");
    wait_until("down and up", || lines(&calls).len() >= 2);
    assert_eq!(
        lines(&calls),
        vec![eval("down", mute, "0x55d3c0"), eval("up", mute, "0x55d3c0")]
    );
    std::thread::sleep(Duration::from_millis(300));
    assert!(!shows_error(&out, 0, "Mute"), "sent: normal face");

    // No such window: looked up, nothing sent, the error face.
    std::fs::remove_file(&calls).unwrap();
    std::fs::remove_file(&lookups).unwrap();
    press(&mut c, 1);
    wait_until("the error face", || shows_error(&out, 1, "Zoom"));
    assert_eq!(lines(&lookups).len(), 1);
    assert!(lines(&calls).is_empty(), "never the focused window instead");

    // Two window hotkeys of one control in a sequence: both sent, in order.
    press(&mut c, 2);
    wait_until("both sent", || lines(&calls).len() >= 4);
    assert_eq!(
        lines(&calls),
        vec![
            eval("down", ("CTRL", "C"), "0x55d3c0"),
            eval("up", ("CTRL", "C"), "0x55d3c0"),
            eval("down", ("CTRL", "V"), "0x55d3c0"),
            eval("up", ("CTRL", "V"), "0x55d3c0"),
        ]
    );
    std::thread::sleep(Duration::from_millis(300));
    assert!(!shows_error(&out, 2, "Two"));

    // A hostile class or key spec from an input never reaches hyprctl, not even the lookup.
    std::fs::remove_file(&calls).unwrap();
    std::fs::remove_file(&lookups).unwrap();
    press(&mut c, 3);
    wait_until("the error face", || shows_error(&out, 3, "winkey"));
    press(&mut c, 4);
    wait_until("the error face", || shows_error(&out, 4, "winkey"));
    std::thread::sleep(Duration::from_millis(300));
    assert!(lines(&lookups).is_empty() && lines(&calls).is_empty());

    // A good block input goes through like a literal class.
    press(&mut c, 5);
    wait_until("down and up", || lines(&calls).len() >= 2);
    assert_eq!(
        lines(&calls),
        vec![
            eval("down", ("", "F5"), "0x55d1a0"),
            eval("up", ("", "F5"), "0x55d1a0")
        ]
    );
    handle.stop();
}
