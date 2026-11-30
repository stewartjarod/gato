//! Daemon variables and background sources on a fake deck: the socket `var` op, `set` /
//! `toggle` / `add` actions redrawing `var` controls, persistence across restarts, caps under a
//! storm, and `background: true` sources running off-page and stopping on reload and unplug.

mod common;

use common::*;
use elgato_streamdeck::info::Kind;
use gato_deck::block::BlockStore;
use gato_deck::config;
use gato_deck::render::{self, KeyVisual, Palette, Renderer};
use gato_deck::resolve::resolve_key;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures")
}

fn copy_block(blocks: &Path, name: &str) {
    let src = fixtures().join("blocks").join(name);
    let dst = blocks.join(name);
    std::fs::create_dir_all(&dst).unwrap();
    for entry in std::fs::read_dir(&src).unwrap().flatten() {
        std::fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
    }
}

fn deck(pages: Vec<Value>) -> String {
    let pages: Vec<Value> = pages.into_iter().map(|k| json!({ "keys": k })).collect();
    json!({"version": 2, "decks": {SERIAL: {"pages": pages}}}).to_string()
}

fn vars_file(dir: &Path) -> PathBuf {
    dir.join("state").join("gato").join("vars.json")
}

/// Ask for one variable over a fresh connection.
fn get(socket: &Path, name: &str) -> Value {
    let mut c = Client::connect(socket);
    c.send(&json!({"op": "var", "action": "get", "name": name}).to_string());
    c.expect("var answer", is_event("var"))
}

fn is_error(v: &Value) -> bool {
    v["ev"] == "error"
}

fn key_png(out: &Path, key: u8) -> Option<image::RgbImage> {
    image::open(out.join(format!("key-{key:02}.png")))
        .ok()
        .map(|i| i.to_rgb8())
}

/// What a `counter-var` key draws with `value` as its variable.
fn counter_visual(text: &str, blocks: &Path, key: &str, value: Value) -> KeyVisual {
    let file = config::parse(text).unwrap();
    let rc = resolve_key(
        &file.decks[SERIAL].pages[0].keys[key],
        &BlockStore::load(blocks),
    );
    render::control_visual(
        &rc,
        None,
        Some(&json!({ "value": value })),
        &BTreeMap::new(),
        &Palette::default().for_keys(),
        false,
    )
}

fn shows(out: &Path, key: u8, visual: &KeyVisual) -> bool {
    key_png(out, key).is_some_and(|img| img == Renderer::new().key_frames(72, visual)[0].0)
}

#[test]
fn the_var_op_reads_and_changes_variables_and_refuses_bad_ones() {
    let dir = temp_dir("vars-op");
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, None);
    let mut c = Client::connect(&socket);
    c.expect("hello", is_event("hello"));

    let mut op = |v: Value| c.send(&v.to_string());
    op(json!({"op": "var", "action": "set", "name": "mode", "value": "work"}));
    op(json!({"op": "var", "action": "set", "name": "n", "value": 2}));
    op(json!({"op": "var", "action": "get", "name": "mode"}));
    let got = c.expect("get", is_event("var"));
    assert_eq!(
        got,
        json!({"ev": "var", "name": "mode", "value": "work", "exists": true})
    );
    c.send(&json!({"op": "var", "action": "list"}).to_string());
    let list = c.expect("list", is_event("vars"));
    assert_eq!(list["vars"], json!({"mode": "work", "n": 2}));

    for (bad, why) in [
        (
            json!({"op": "var", "action": "set", "name": "Bad", "value": 1}),
            "var name 'Bad' must match [a-z0-9_.-]{1,64}",
        ),
        (
            json!({"op": "var", "action": "set", "name": "a", "value": {"x": 1}}),
            "var value must be true, false, a number or text",
        ),
        (
            json!({"op": "var", "action": "set", "name": "a", "value": "x".repeat(300)}),
            "var value is longer than 256 bytes",
        ),
        (
            json!({"op": "var", "action": "set", "name": "a"}),
            "missing 'value'",
        ),
        (
            json!({"op": "var", "action": "drop", "name": "a"}),
            "'action' must be get, set, unset or list",
        ),
        (
            json!({"op": "var", "action": "get", "name": "../x"}),
            "var name '../x' must match [a-z0-9_.-]{1,64}",
        ),
    ] {
        c.send(&bad.to_string());
        let e = c.expect("refusal", is_error);
        assert_eq!(e["code"], "bad-request", "{bad}");
        assert_eq!(e["message"], why, "{bad}");
    }

    c.send(&json!({"op": "var", "action": "unset", "name": "mode"}).to_string());
    c.send(&json!({"op": "var", "action": "get", "name": "mode"}).to_string());
    let got = c.expect("get after unset", is_event("var"));
    assert_eq!(got["exists"], false);
    assert_eq!(got["value"], Value::Null);
    c.send(&json!({"op": "var", "action": "list"}).to_string());
    assert_eq!(c.expect("list", is_event("vars"))["vars"], json!({"n": 2}));

    handle.stop();
}

#[test]
fn key_actions_change_variables_and_redraw_only_their_controls() {
    let dir = temp_dir("vars-keys");
    let blocks = dir.join("blocks");
    copy_block(&blocks, "counter-var");
    let text = deck(vec![json!({
        "0": {"use": "counter-var"},
        "1": {"use": "counter-var", "with": {"name": "b"}}
    })]);
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let visual = |key: &str, v: Value| counter_visual(&text, &blocks, key, v);
    wait_until("both keys drawn with no value", || {
        shows(&out, 0, &visual("0", Value::Null)) && shows(&out, 1, &visual("1", Value::Null))
    });

    // `press` (add 1) fires once the double-press window has passed.
    c.send(&json!({"op": "press", "serial": SERIAL, "control": "key", "index": 0}).to_string());
    wait_until("the press added 1", || {
        get(&socket, "count.count")["value"] == 1
    });
    wait_until("key 0 shows 1", || shows(&out, 0, &visual("0", json!(1))));

    // A change from the socket redraws the key at once (no polling); key 1 is untouched.
    let before = key_png(&out, 1);
    c.send(&json!({"op": "var", "action": "set", "name": "count.count", "value": 41}).to_string());
    wait_until("key 0 shows 41", || shows(&out, 0, &visual("0", json!(41))));
    assert_eq!(key_png(&out, 1), before);
    assert!(get(&socket, "count.b")["exists"] == false);

    // A double press runs the sequence: toggle, wait, add 10 (applied in step order).
    for _ in 0..2 {
        c.send(&json!({"op": "press", "serial": SERIAL, "control": "key", "index": 1}).to_string());
    }
    wait_until("the sequence ran", || {
        get(&socket, "count.b")["value"] == 10
    });
    assert_eq!(get(&socket, "flag.b")["value"], true);
    wait_until("key 1 shows 10", || shows(&out, 1, &visual("1", json!(10))));
    assert!(c.none_matching(Duration::from_millis(100), is_error));

    handle.stop();
}

#[test]
fn variables_persist_privately_and_a_broken_file_is_kept_aside() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("vars-persist");
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, None);
    let mut c = Client::connect(&socket);
    c.send(&json!({"op": "var", "action": "set", "name": "kept", "value": true}).to_string());
    c.send(&json!({"op": "var", "action": "set", "name": "word", "value": "hi"}).to_string());
    wait_until("set", || get(&socket, "word")["value"] == "hi");
    handle.stop();

    let path = vars_file(&dir);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved, json!({"kept": true, "word": "hi"}));

    // A restart reads them back.
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, None);
    assert_eq!(get(&socket, "kept")["value"], true);
    handle.stop();

    // A broken file: the daemon starts empty and keeps it as vars.json.bad.
    std::fs::write(&path, "{\"kept\": [oops").unwrap();
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, None);
    assert_eq!(get(&socket, "kept")["exists"], false);
    handle.stop();
    let bad = path.with_file_name("vars.json.bad");
    assert_eq!(std::fs::read_to_string(bad).unwrap(), "{\"kept\": [oops");
    assert!(!path.exists(), "nothing changed, so nothing was written");
}

#[test]
fn a_set_storm_from_the_socket_and_keys_stays_within_the_caps() {
    let dir = temp_dir("vars-storm");
    let blocks = dir.join("blocks");
    copy_block(&blocks, "counter-var");
    let text = deck(vec![
        json!({"0": {"use": "counter-var", "with": {"name": "new"}}}),
    ]);
    let (handle, socket, _out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    // 1000 distinct names with 200-byte values: the first 256 are stored (about 53 KiB, under
    // 64 KiB), the other 744 refused one by one.
    for i in 0..1000 {
        c.send(
            &json!({"op": "var", "action": "set", "name": format!("v{i}"), "value": "x".repeat(200)})
                .to_string(),
        );
    }
    for _ in 0..744 {
        let e = c.expect("a refusal", is_error);
        assert_eq!(e["code"], "bad-request");
        assert_eq!(e["message"], "var: at most 256 variables");
    }
    c.send(&json!({"op": "var", "action": "list"}).to_string());
    let list = c.expect("list", is_event("vars"));
    let vars = list["vars"].as_object().unwrap();
    assert_eq!(vars.len(), 256);
    assert!(vars.contains_key("v0") && vars.contains_key("v255") && !vars.contains_key("v256"));
    assert!(list.to_string().len() < 64 * 1024);
    // A 64 KiB storm: growing values past the byte cap is refused too.
    for i in 0..256 {
        c.send(
            &json!({"op": "var", "action": "set", "name": format!("v{i}"), "value": "y".repeat(256)})
                .to_string(),
        );
    }
    c.send(&json!({"op": "var", "action": "list"}).to_string());
    let e = c.expect("a byte-cap refusal", is_error);
    assert_eq!(e["message"], "var: over 64 KiB in all");
    let list = c.expect("list", is_event("vars"));
    let held = list["vars"].clone();
    assert!(
        held.to_string().len() <= 64 * 1024,
        "{}",
        held.to_string().len()
    );

    // Keys that would add a new variable past the cap: refused, one `error` event (code `var`,
    // no serial, so the deck's own status is untouched) however many presses.
    for _ in 0..3 {
        c.send(&json!({"op": "press", "serial": SERIAL, "control": "key", "index": 0}).to_string());
    }
    let e = c.expect("a refused key change", |v| {
        v["ev"] == "error" && v["code"] == "var"
    });
    assert_eq!(e["message"], "var: at most 256 variables");
    assert!(e.get("serial").is_none(), "{e}");
    assert!(c.none_matching(Duration::from_millis(1500), |v| v["code"] == "var"));
    assert_eq!(get(&socket, "count.new")["exists"], false);
    handle.stop();

    // The file holds what the daemon held, within the caps.
    let text = std::fs::read_to_string(vars_file(&dir)).unwrap();
    assert!(text.len() <= 64 * 1024, "{}", text.len());
    let saved: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(saved, held);
}

/// Lines `tick.sh` has written so far.
fn ticks(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

/// Wait until `path` stops growing for `quiet`; panics after `within`.
fn goes_quiet(path: &Path, quiet: Duration, within: Duration) {
    let deadline = Instant::now() + within;
    let mut last = (ticks(path), Instant::now());
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        let n = ticks(path);
        if n != last.0 {
            last = (n, Instant::now());
        } else if last.1.elapsed() >= quiet {
            return;
        }
    }
    panic!("{} kept growing", path.display());
}

fn grows(path: &Path) -> bool {
    let before = ticks(path);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        if ticks(path) > before {
            return true;
        }
    }
    false
}

#[test]
fn background_sources_run_off_page_and_stop_on_reload_and_unplug() {
    let dir = temp_dir("vars-bg");
    let blocks = dir.join("blocks");
    copy_block(&blocks, "bg-ticker");
    let log = dir.join("bg.log");
    let config = |with_ticker: bool| {
        let page1 = if with_ticker {
            json!({"0": {"use": "bg-ticker", "with": {"out": log.to_str().unwrap()}}})
        } else {
            json!({"0": {"label": "none"}})
        };
        deck(vec![json!({"0": {"label": "home"}}), page1])
    };
    let (handle, socket, _out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&config(true)), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    // Page 0 is shown; the ticker on page 1 runs anyway.
    wait_until("the background source runs", || ticks(&log) > 3);

    // Unplug: it stops (within the stream stop grace); plug back in: it runs again.
    set_plugged(false);
    goes_quiet(&log, Duration::from_secs(1), Duration::from_secs(12));
    set_plugged(true);
    assert!(
        grows(&log) || grows(&log),
        "runs again once the deck is back"
    );

    // A reload that removes the block stops it too.
    std::fs::write(dir.join("cfg").join("deck.json"), config(false)).unwrap();
    c.send(&json!({"op": "reload"}).to_string());
    goes_quiet(&log, Duration::from_secs(1), Duration::from_secs(12));

    handle.stop();
}

#[test]
fn without_background_an_off_page_source_never_runs() {
    let dir = temp_dir("vars-nobg");
    let blocks = dir.join("blocks");
    copy_block(&blocks, "bg-ticker");
    let path = blocks.join("bg-ticker").join("block.json");
    let mut def: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    def["state"].as_object_mut().unwrap().remove("background");
    std::fs::write(&path, def.to_string()).unwrap();
    let log = dir.join("bg.log");
    let text = deck(vec![
        json!({"0": {"label": "home"}}),
        json!({"0": {"use": "bg-ticker", "with": {"out": log.to_str().unwrap()}}}),
    ]);
    let (handle, socket, _out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        ticks(&log),
        0,
        "an off-page source without background stays stopped"
    );
    // Shown, it runs.
    c.send(&json!({"op": "page", "serial": SERIAL, "page": 1}).to_string());
    wait_until("the shown source runs", || ticks(&log) > 0);
    handle.stop();
}
