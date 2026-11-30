//! The daemon on a fake deck with a temp config and blocks folder: every control goes through
//! resolve, render and the source hub. Images are compared with what the renderer draws for the
//! same visual, so a v1 key must come out exactly as the v1 renderer draws it.

mod common;

use common::*;
use elgato_streamdeck::info::Kind;
use gato_deck::actions::parse_report;
use gato_deck::block::BlockStore;
use gato_deck::config;
use gato_deck::device::RawInput;
use gato_deck::render::{self, KeyVisual, LiveOutcome, Palette, Renderer};
use gato_deck::resolve::resolve_key;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const KEY_PX: u32 = 72;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures")
}

fn palette() -> Palette {
    Palette::default().for_keys()
}

/// True when the fake deck's image for `key` is exactly what `visual` draws.
fn key_shows(out: &Path, key: u8, visual: &KeyVisual, renderer: &Renderer) -> bool {
    let Ok(img) = image::open(out.join(format!("key-{key:02}.png"))) else {
        return false;
    };
    img.to_rgb8() == renderer.key_frames(KEY_PX, visual)[0].0
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn press(inputs: &std::sync::mpsc::Sender<RawInput>, index: u8) {
    inputs.send(RawInput::Button { index, down: true }).unwrap();
    inputs
        .send(RawInput::Button { index, down: false })
        .unwrap();
}

/// Copy a fixture block into `blocks`, applying `edit` to its block.json.
fn copy_block(blocks: &Path, name: &str, edit: impl FnOnce(&mut Value)) {
    let src = fixtures().join("blocks").join(name);
    let dst = blocks.join(name);
    std::fs::create_dir_all(&dst).unwrap();
    for entry in std::fs::read_dir(&src).unwrap().flatten() {
        std::fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
    }
    let path = dst.join("block.json");
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    edit(&mut v);
    std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

fn v2_deck(keys: Value) -> String {
    json!({"version": 2, "decks": {SERIAL: {"name": "Desk", "pages": [{"name": "Home", "keys": keys}]}}})
        .to_string()
}

#[test]
fn v1_deck_runs_unchanged_on_fake_device() {
    let dir = temp_dir("fake-v1");
    let marker = dir.join("pressed");
    let stub = dir.join("stub-source");
    write_script(&stub, r#"printf '{"value":"%s","text":"stub"}' "$1""#);

    // The user-like deck, with every action writing to a marker and every source stubbed.
    let text = std::fs::read_to_string(fixtures().join("deck-v1/user-like.json")).unwrap();
    let mut doc: Value = serde_json::from_str(&text).unwrap();
    let deck = doc["decks"]["FAKE0001"].take();
    doc["decks"] = json!({ SERIAL: deck });
    for (pi, page) in doc["decks"][SERIAL]["pages"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        for (k, key) in page["keys"].as_object_mut().unwrap().iter_mut() {
            if !key["action"].is_null() {
                key["action"] = json!({"type": "command",
                    "run": format!("echo p{pi}k{k} >> {}", marker.display())});
            }
            if !key["source"].is_null() {
                key["source"]["run"] = json!(format!("{} v{k}", stub.display()));
            }
        }
    }
    let text = doc.to_string();
    let file = config::parse(&text).unwrap();
    let page0 = &file.decks[SERIAL].pages[0];

    let (handle, socket, out, inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let renderer = Renderer::new();
    let states = BTreeMap::new();
    let expected: Vec<KeyVisual> = (0..15u8)
        .map(|i| {
            let k = page0.keys.get(&i.to_string());
            let live = k
                .and_then(|k| k.source.as_ref())
                .map(|_| parse_report(&format!(r#"{{"value":"v{i}","text":"stub"}}"#)));
            render::key_visual(k, &states, live.as_ref(), &palette(), false)
        })
        .collect();
    wait_until("every key drawn as the v1 renderer draws it", || {
        (0..15u8).all(|i| key_shows(&out, i, &expected[usize::from(i)], &renderer))
    });

    press(&inputs, 3);
    wait_until("the press ran", || !lines(&marker).is_empty());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        lines(&marker),
        vec!["p0k3".to_string()],
        "one press, one run"
    );

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn block_key_shows_state_and_runs_on_press() {
    let dir = temp_dir("fake-block");
    let blocks = dir.join("blocks");
    let marker = dir.join("pressed");
    let note = dir.join("note.sh");
    write_script(
        &note,
        &format!(r#"printf 'ci %s\n' "$1" >> {}"#, marker.display()),
    );
    copy_block(&blocks, "github-ci", |v| {
        v["on"]["press"] = json!({"type": "command",
            "run": format!("{} {{input.repo}}", note.display())});
    });
    let text = v2_deck(json!({"0": {"use": "github-ci", "with": {"repo": "acme/widgets"}}}));
    let (handle, socket, out, inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let file = config::parse(&text).unwrap();
    let rc = resolve_key(
        &file.decks[SERIAL].pages[0].keys["0"],
        &BlockStore::load(&blocks),
    );
    let state = json!({"status": "success", "text": "passing"});
    let live = parse_report(&state.to_string());
    let want = render::control_visual(
        &rc,
        Some(&live),
        Some(&state),
        &BTreeMap::new(),
        &palette(),
        false,
    );
    assert_eq!(want.center.as_deref(), Some("passing"));
    let renderer = Renderer::new();
    wait_until("the block key shows its state", || {
        key_shows(&out, 0, &want, &renderer)
    });

    press(&inputs, 0);
    wait_until("the press ran", || !lines(&marker).is_empty());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(lines(&marker), vec!["ci acme/widgets".to_string()]);
    assert!(c.none_matching(Duration::from_millis(200), is_event("block-error")));

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn broken_block_disables_only_its_key() {
    let dir = temp_dir("fake-broken");
    let blocks = dir.join("blocks");
    copy_block(&blocks, "bad-input", |_| {});
    copy_block(&blocks, "github-ci", |_| {});
    let text = v2_deck(json!({
        "0": {"use": "bad-input"},
        "1": {"use": "github-ci", "with": {"repo": "acme/widgets"}},
        "2": {"label": "Plain", "icon": "glyph:x"},
        "3": {"use": "bad-input", "label": "Mine"}
    }));
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let file = config::parse(&text).unwrap();
    let keys = &file.decks[SERIAL].pages[0].keys;
    let pal = palette();
    let renderer = Renderer::new();
    let alarm0 = render::alarm_visual(Some("bad-input".into()), &pal, false);
    let alarm3 = render::alarm_visual(Some("Mine".into()), &pal, false);
    let plain = render::key_visual(Some(&keys["2"]), &BTreeMap::new(), None, &pal, false);
    wait_until("broken keys alarm, good keys draw", || {
        key_shows(&out, 0, &alarm0, &renderer)
            && key_shows(&out, 3, &alarm3, &renderer)
            && key_shows(&out, 2, &plain, &renderer)
    });
    let state = json!({"status": "success", "text": "passing"});
    let rc = resolve_key(&keys["1"], &BlockStore::load(&blocks));
    let good = render::control_visual(
        &rc,
        Some(&parse_report(&state.to_string())),
        Some(&state),
        &BTreeMap::new(),
        &pal,
        false,
    );
    wait_until("the good block key draws", || {
        key_shows(&out, 1, &good, &renderer)
    });

    let mut errors = vec![
        c.expect("block-error", is_event("block-error")),
        c.expect("block-error", is_event("block-error")),
    ];
    errors.sort_by_key(|e| e["index"].as_u64());
    for (e, index) in errors.iter().zip([0, 3]) {
        assert_eq!(e["serial"], SERIAL);
        assert_eq!(e["control"], "key");
        assert_eq!(e["index"], index);
        assert_eq!(e["block"], "bad-input");
        assert!(e["message"].as_str().unwrap().contains("bad-input"), "{e}");
    }
    assert!(
        c.none_matching(Duration::from_millis(500), is_event("block-error")),
        "one block-error per control"
    );

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn editing_block_json_redraws_without_restart() {
    let dir = temp_dir("fake-edit");
    let blocks = dir.join("blocks");
    std::fs::create_dir_all(blocks.join("tile")).unwrap();
    let block = |title: &str| {
        json!({"schema": 1, "name": "tile", "description": "A fixed tile.", "controls": ["key"],
               "render": {"title": title, "value": "1"}})
        .to_string()
    };
    std::fs::write(blocks.join("tile/block.json"), block("One")).unwrap();
    let text = v2_deck(json!({"0": {"use": "tile"}}));
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let file = config::parse(&text).unwrap();
    let key = &file.decks[SERIAL].pages[0].keys["0"];
    let draw = |blocks: &Path| {
        let rc = resolve_key(key, &BlockStore::load(blocks));
        render::control_visual(&rc, None, None, &BTreeMap::new(), &palette(), false)
    };
    let renderer = Renderer::new();
    let one = draw(&blocks);
    assert_eq!(one.title.as_deref(), Some("One"));
    wait_until("first title", || key_shows(&out, 0, &one, &renderer));

    std::fs::write(blocks.join("tile/block.json"), block("Two")).unwrap();
    let two = draw(&blocks);
    assert_eq!(two.title.as_deref(), Some("Two"));
    wait_until("the edited title", || key_shows(&out, 0, &two, &renderer));

    // A block that breaks while in use turns its key into the alarm face.
    std::fs::write(blocks.join("tile/block.json"), "{ not json").unwrap();
    let alarm = render::alarm_visual(Some("tile".into()), &palette(), false);
    wait_until("the alarm face", || key_shows(&out, 0, &alarm, &renderer));
    c.expect("block-error", is_event("block-error"));

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v2_inline_strings_unescape_braces() {
    let dir = temp_dir("fake-v2-inline");
    let marker = dir.join("pressed");
    let text = v2_deck(json!({"0": {
        "label": "Inline",
        "action": {"type": "command", "run": format!("echo {{{{x}} >> {}", marker.display())},
        "source": {"run": "printf '{{\"value\":\"hi\"}'", "every": 30}
    }}));
    let (handle, socket, out, inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let file = config::parse(&text).unwrap();
    let key = &file.decks[SERIAL].pages[0].keys["0"];
    let live = parse_report(r#"{"value":"hi"}"#);
    assert!(matches!(live, LiveOutcome::Ok(_)));
    let want = render::key_visual(Some(key), &BTreeMap::new(), Some(&live), &palette(), false);
    let renderer = Renderer::new();
    wait_until("the source ran with {{ as {", || {
        key_shows(&out, 0, &want, &renderer)
    });

    press(&inputs, 0);
    wait_until("the press ran", || !lines(&marker).is_empty());
    assert_eq!(lines(&marker), vec!["{x}".to_string()]);

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stopping_the_daemon_kills_stream_sources() {
    let dir = temp_dir("fake-stop");
    let blocks = dir.join("blocks");
    let pidfile = dir.join("stream.pid");
    std::fs::create_dir_all(blocks.join("ticker")).unwrap();
    write_script(
        &blocks.join("ticker/run.sh"),
        &format!(
            "echo $$ > {}\nwhile :; do echo '{{\"text\":\"t\"}}'; sleep 1; done",
            pidfile.display()
        ),
    );
    std::fs::write(
        blocks.join("ticker/block.json"),
        json!({"schema": 1, "name": "ticker", "description": "A stream.", "controls": ["key"],
               "state": {"use": "program", "run": "./run.sh", "mode": "stream"},
               "render": {"value": "{state.text}"}})
        .to_string(),
    )
    .unwrap();
    let text = v2_deck(json!({"0": {"use": "ticker"}}));
    let (handle, socket, _out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let mut pid = 0;
    wait_until("the stream started", || {
        pid = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .unwrap_or(0);
        pid > 0
    });
    let alive = |pid: i32| unsafe { libc::kill(pid, 0) == 0 };
    assert!(alive(pid));
    handle.stop();
    wait_until("the stream child is gone", || !alive(pid));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stream_results_during_the_stop_grace_survive_a_page_flip() {
    let dir = temp_dir("fake-grace");
    let blocks = dir.join("blocks");
    let trigger = dir.join("trigger");
    std::fs::create_dir_all(blocks.join("watch")).unwrap();
    write_script(
        &blocks.join("watch/run.sh"),
        &format!(
            "echo '{{\"text\":\"a\"}}'\nwhile [ ! -e {t} ]; do sleep 0.05; done\n\
             echo '{{\"text\":\"b\"}}'\nwhile :; do sleep 1; done",
            t = trigger.display()
        ),
    );
    std::fs::write(
        blocks.join("watch/block.json"),
        json!({"schema": 1, "name": "watch", "description": "Prints on change.", "controls": ["key"],
               "state": {"use": "program", "run": "./run.sh", "mode": "stream"},
               "render": {"value": "{state.text}"}})
        .to_string(),
    )
    .unwrap();
    let text = json!({"version": 2, "decks": {SERIAL: {"pages": [
        {"keys": {"0": {"use": "watch"}}},
        {"keys": {"0": {"label": "Other"}}}
    ]}}})
    .to_string();
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let file = config::parse(&text).unwrap();
    let key = &file.decks[SERIAL].pages[0].keys["0"];
    let rc = resolve_key(key, &BlockStore::load(&blocks));
    let showing = |t: &str| {
        let state = json!({ "text": t });
        render::control_visual(
            &rc,
            Some(&parse_report(&state.to_string())),
            Some(&state),
            &BTreeMap::new(),
            &palette(),
            false,
        )
    };
    let renderer = Renderer::new();
    wait_until("first report", || {
        key_shows(&out, 0, &showing("a"), &renderer)
    });

    // Away from the page, the stream keeps running for its grace period and reports "b".
    c.send(&json!({"op": "page", "serial": SERIAL, "page": 1}).to_string());
    c.expect("page 1", is_event("page"));
    std::thread::sleep(Duration::from_millis(200));
    std::fs::write(&trigger, "").unwrap();
    std::thread::sleep(Duration::from_millis(400));
    c.send(&json!({"op": "page", "serial": SERIAL, "page": 0}).to_string());
    c.expect("page 0", is_event("page"));
    wait_until("the report from the grace period", || {
        key_shows(&out, 0, &showing("b"), &renderer)
    });

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn block_strip_draws_progress_from_its_state() {
    let dir = temp_dir("fake-strip");
    let blocks = dir.join("blocks");
    std::fs::create_dir_all(blocks.join("bar")).unwrap();
    write_script(&blocks.join("bar/p.sh"), r#"printf '{"p":50}'"#);
    std::fs::write(
        blocks.join("bar/block.json"),
        json!({"schema": 1, "name": "bar", "description": "A level.", "controls": ["strip"],
               "state": {"use": "program", "run": "./p.sh", "every": 30},
               "render": {"title": "Vol", "value": "{state.p}", "progress": "{state.p}"}})
        .to_string(),
    )
    .unwrap();
    let text = json!({"version": 2, "decks": {SERIAL: {"pages": [
        {"strip": {"0": {"use": "bar"}}}
    ]}}})
    .to_string();
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Plus, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let strip = gato_deck::model::Layout::of(Kind::Plus).strip.unwrap();
    let mut segments = vec![render::SegmentVisual::default(); usize::from(strip.segments)];
    segments[0] = render::SegmentVisual {
        label: Some("Vol".into()),
        value: Some("50".into()),
        progress: Some(50.0),
    };
    let want = Renderer::new().strip(strip.w, strip.h, &segments, &palette());
    wait_until("the strip shows the block's progress", || {
        image::open(out.join("lcd.png")).is_ok_and(|img| img.to_rgb8() == want)
    });

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn strip_tap_and_swipes_run_the_strip_on_else_fall_back() {
    let dir = temp_dir("fake-strip-on");
    let marker = dir.join("fired");
    let echo =
        |w: &str| json!({"type": "command", "run": format!("echo {w} >> {}", marker.display())});
    let text = json!({"version": 2, "decks": {SERIAL: {"pages": [
        {"strip": {"0": {"label": "S", "on": {"tap": echo("tap"), "swipe-left": echo("left"),
                                               "swipe-right": echo("right")}},
                   "1": {"label": "Plain"}},
         "dials": {"1": {"press": echo("dial1")}}},
        {"keys": {}}
    ]}}})
    .to_string();
    let (handle, socket, _out, inputs) = start_daemon(&dir, Kind::Plus, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);
    let strip = gato_deck::model::Layout::of(Kind::Plus).strip.unwrap();
    let seg = |i: u32| (strip.w / u32::from(strip.segments) * i + 10) as u16;

    // Segment 0 has its own tap and swipes: they run, the page stays.
    inputs.send(RawInput::StripTap { x: seg(0) }).unwrap();
    wait_until("the strip tap ran", || lines(&marker).len() == 1);
    inputs
        .send(RawInput::StripSwipe {
            from: seg(0) + 50,
            to: seg(0),
        })
        .unwrap();
    wait_until("the swipe left ran", || lines(&marker).len() == 2);
    inputs
        .send(RawInput::StripSwipe {
            from: seg(0),
            to: seg(0) + 50,
        })
        .unwrap();
    wait_until("the swipe right ran", || lines(&marker).len() == 3);
    assert_eq!(lines(&marker), ["tap", "left", "right"]);
    assert!(c.none_matching(Duration::from_millis(300), is_event("page")));

    // Segment 1 has none: a tap presses its dial, a swipe changes the page (v1 behavior).
    inputs.send(RawInput::StripTap { x: seg(1) }).unwrap();
    wait_until("the dial press ran", || lines(&marker).len() == 4);
    assert_eq!(lines(&marker)[3], "dial1");
    inputs
        .send(RawInput::StripSwipe {
            from: seg(1) + 50,
            to: seg(1),
        })
        .unwrap();
    c.expect("next page", is_page(1));

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sources_keep_running_while_a_deck_sleeps() {
    let dir = temp_dir("fake-sleep");
    let runs = dir.join("runs");
    let stub = dir.join("count");
    write_script(
        &stub,
        &format!("echo run >> {}\nprintf '{{}}'", runs.display()),
    );
    let text = json!({"version": 1, "decks": {SERIAL: {"pages": [{"keys": {
        "0": {"label": "Tick", "source": {"run": stub.display().to_string(), "every": 1}}
    }}]}}})
    .to_string();
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);
    wait_until("first run", || !lines(&runs).is_empty());

    c.send(r#"{"op":"sleep"}"#);
    c.expect("asleep", |v| {
        v["ev"] == "devices"
            && v["devices"]
                .as_array()
                .is_some_and(|d| d.iter().any(|x| x["sleeping"] == true))
    });
    let before = lines(&runs).len();
    wait_until("the source runs on while the deck sleeps", || {
        lines(&runs).len() >= before + 2
    });

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn flipping_back_within_every_does_not_rerun_a_poll() {
    let dir = temp_dir("fake-flip");
    let runs = dir.join("runs");
    let stub = dir.join("count");
    write_script(
        &stub,
        &format!("echo run >> {}\nprintf '{{}}'", runs.display()),
    );
    let text = json!({"version": 1, "decks": {SERIAL: {"pages": [
        {"keys": {"0": {"label": "Tick", "source": {"run": stub.display().to_string(), "every": 30}}}},
        {"keys": {"0": {"label": "Other"}}}
    ]}}})
    .to_string();
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);
    wait_until("first run", || lines(&runs).len() == 1);

    for page in [1, 0, 1, 0] {
        c.send(&json!({"op": "page", "serial": SERIAL, "page": page}).to_string());
        c.expect("page", is_event("page"));
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        lines(&runs).len(),
        1,
        "a flip back within `every` runs nothing"
    );

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_recreated_blocks_folder_is_watched_again() {
    let dir = temp_dir("fake-rewatch");
    let blocks = dir.join("blocks");
    let block = |title: &str| {
        json!({"schema": 1, "name": "tile", "description": "A fixed tile.", "controls": ["key"],
               "render": {"title": title, "value": "1"}})
        .to_string()
    };
    std::fs::create_dir_all(blocks.join("tile")).unwrap();
    std::fs::write(blocks.join("tile/block.json"), block("One")).unwrap();
    let text = v2_deck(json!({"0": {"use": "tile"}}));
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let file = config::parse(&text).unwrap();
    let key = &file.decks[SERIAL].pages[0].keys["0"];
    let renderer = Renderer::new();
    let draw = |blocks: &Path| {
        let rc = resolve_key(key, &BlockStore::load(blocks));
        render::control_visual(&rc, None, None, &BTreeMap::new(), &palette(), false)
    };
    wait_until("first title", || {
        key_shows(&out, 0, &draw(&blocks), &renderer)
    });

    std::fs::remove_dir_all(&blocks).unwrap();
    let alarm = render::alarm_visual(Some("tile".into()), &palette(), false);
    wait_until("the missing block's alarm", || {
        key_shows(&out, 0, &alarm, &renderer)
    });

    std::fs::create_dir_all(blocks.join("tile")).unwrap();
    std::fs::write(blocks.join("tile/block.json"), block("Two")).unwrap();
    let two = draw(&blocks);
    wait_until("the recreated block", || {
        key_shows(&out, 0, &two, &renderer)
    });
    // And the new folder is watched, not just polled once: an edit lands within the debounce.
    std::fs::write(blocks.join("tile/block.json"), block("Three")).unwrap();
    let three = draw(&blocks);
    let start = std::time::Instant::now();
    wait_until("the edit after recreation", || {
        key_shows(&out, 0, &three, &renderer)
    });
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "watched, not polled"
    );

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------------ gestures and actions

fn is_page(n: u64) -> impl Fn(&Value) -> bool {
    move |v: &Value| v["ev"] == "page" && v["page"] == n
}

/// Write a block folder `name` with `block` as its block.json (name and schema filled in).
fn write_block(blocks: &Path, name: &str, mut block: Value) -> PathBuf {
    let dir = blocks.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    block["schema"] = json!(1);
    block["name"] = json!(name);
    if block.get("description").is_none() {
        block["description"] = json!("A test block.");
    }
    std::fs::write(dir.join("block.json"), block.to_string()).unwrap();
    dir
}

#[test]
fn hold_key_fires_hold_not_press() {
    let dir = temp_dir("fake-hold");
    let marker = dir.join("fired");
    let echo =
        |w: &str| json!({"type": "command", "run": format!("echo {w} >> {}", marker.display())});
    let text =
        v2_deck(json!({"0": {"label": "H", "on": {"press": echo("press"), "hold": echo("hold")}}}));
    let (handle, socket, _out, inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    inputs
        .send(RawInput::Button {
            index: 0,
            down: true,
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(700));
    inputs
        .send(RawInput::Button {
            index: 0,
            down: false,
        })
        .unwrap();
    wait_until("the hold ran", || !lines(&marker).is_empty());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(lines(&marker), vec!["hold".to_string()]);

    press(&inputs, 0);
    wait_until("the short press ran", || lines(&marker).len() == 2);
    assert_eq!(lines(&marker)[1], "press");

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sleeping_mid_gesture_fires_at_most_one_action() {
    let dir = temp_dir("fake-hold-sleep");
    let marker = dir.join("fired");
    let echo =
        |w: &str| json!({"type": "command", "run": format!("echo {w} >> {}", marker.display())});
    let key = json!({"label": "H", "on": {"press": echo("press"), "hold": echo("hold")}});
    let text = v2_deck(json!({"0": key, "1": key}));
    let (handle, socket, _out, inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);
    let sleeping = |want: bool| {
        move |v: &Value| {
            v["ev"] == "devices"
                && v["devices"]
                    .as_array()
                    .is_some_and(|d| d.iter().any(|x| x["sleeping"] == want))
        }
    };
    let button = |index: u8, down: bool| inputs.send(RawInput::Button { index, down }).unwrap();

    // Held across the threshold, released while the deck sleeps: the hold, and nothing else.
    button(0, true);
    wait_until("the hold ran", || !lines(&marker).is_empty());
    c.send(r#"{"op":"sleep"}"#);
    c.expect("asleep", sleeping(true));
    button(0, false);
    c.expect("the release wakes the deck", sleeping(false));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(lines(&marker), vec!["hold".to_string()]);

    // Asleep before the threshold: the pending gesture is dropped, nothing fires after waking.
    button(1, true);
    std::thread::sleep(Duration::from_millis(100));
    c.send(r#"{"op":"sleep"}"#);
    c.expect("asleep again", sleeping(true));
    button(1, false);
    c.expect("awake again", sleeping(false));
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(lines(&marker), vec!["hold".to_string()]);

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn toggle_picks_branch_from_state() {
    let dir = temp_dir("fake-toggle");
    let blocks = dir.join("blocks");
    let marker = dir.join("fired");
    // A file source may only read inside $HOME or $XDG_RUNTIME_DIR: keep the state file there.
    let state_dir = home_tmp("tg");
    let state = state_dir.join("state.json");
    let echo =
        |w: &str| json!({"type": "command", "run": format!("echo {w} >> {}", marker.display())});
    write_block(
        &blocks,
        "flag",
        json!({"controls": ["key"],
               "state": {"use": "file", "path": state.display().to_string()},
               "render": {"title": "Flag", "value": "{state.mode}"},
               "on": {"press": {"type": "toggle", "if": "state.on", "then": echo("was-on"), "else": echo("was-off")}}}),
    );
    std::fs::write(&state, r#"{"on": true, "mode": "one"}"#).unwrap();
    let text = v2_deck(json!({"0": {"use": "flag"}}));
    let (handle, socket, out, inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let file = config::parse(&text).unwrap();
    let rc = resolve_key(
        &file.decks[SERIAL].pages[0].keys["0"],
        &BlockStore::load(&blocks),
    );
    let showing = |s: Value| {
        render::control_visual(
            &rc,
            Some(&parse_report(&s.to_string())),
            Some(&s),
            &BTreeMap::new(),
            &palette(),
            false,
        )
    };
    let renderer = Renderer::new();
    wait_until("the state is read", || {
        key_shows(
            &out,
            0,
            &showing(json!({"on": true, "mode": "one"})),
            &renderer,
        )
    });
    press(&inputs, 0);
    wait_until("the then branch ran", || !lines(&marker).is_empty());
    assert_eq!(lines(&marker), vec!["was-on".to_string()]);

    std::fs::write(&state, r#"{"on": false, "mode": "two"}"#).unwrap();
    wait_until("the new state is read", || {
        key_shows(
            &out,
            0,
            &showing(json!({"on": false, "mode": "two"})),
            &renderer,
        )
    });
    press(&inputs, 0);
    wait_until("the else branch ran", || lines(&marker).len() == 2);
    assert_eq!(lines(&marker)[1], "was-off");

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&state_dir);
}

#[test]
fn sequence_runs_in_order_and_stops_at_10s() {
    assert_eq!(
        gato_deck::actions::SEQUENCE_TIMEOUT,
        Duration::from_secs(10)
    );
    let dir = temp_dir("fake-sequence");
    let marker = dir.join("fired");
    let echo =
        |w: &str| json!({"type": "command", "run": format!("echo {w} >> {}", marker.display())});
    let text = json!({"version": 2, "decks": {SERIAL: {"pages": [
        {"keys": {"0": {"label": "Seq", "action": {"type": "sequence", "steps": [
            echo("a"),
            {"type": "wait", "ms": 300},
            {"type": "command", "run": format!("sleep 0.2; echo b >> {}", marker.display())},
            {"type": "page", "to": 1},
            echo("c")
        ]}}}},
        {"keys": {"0": {"label": "Other"}}}
    ]}}})
    .to_string();
    let (handle, socket, _out, inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    let started = std::time::Instant::now();
    press(&inputs, 0);
    c.expect("the page step", is_page(1));
    assert!(
        started.elapsed() >= Duration::from_millis(500),
        "the page step waits for the wait and the slow step"
    );
    // The worker goes on to the next step while the page step is applied.
    assert_eq!(lines(&marker)[..2], ["a".to_string(), "b".to_string()]);
    wait_until("the last step ran", || lines(&marker).len() == 3);
    assert_eq!(lines(&marker)[2], "c");

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn back_returns_to_previous_page() {
    let dir = temp_dir("fake-back");
    let text = json!({"version": 2, "decks": {SERIAL: {"pages": [
        {"keys": {"0": {"action": {"type": "page", "to": 2}}, "1": {"action": {"type": "back"}}}},
        {"keys": {}},
        {"keys": {"0": {"action": {"type": "back"}}}}
    ]}}})
    .to_string();
    let (handle, socket, _out, inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    press(&inputs, 1);
    assert!(
        c.none_matching(Duration::from_millis(400), is_event("page")),
        "back with no previous page does nothing"
    );
    press(&inputs, 0);
    c.expect("page 2", is_page(2));
    press(&inputs, 0);
    c.expect("back to page 0", is_page(0));
    press(&inputs, 1);
    c.expect("back to page 2", is_page(2));

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn block_action_gets_input_and_env() {
    let dir = temp_dir("fake-act");
    let blocks = dir.join("blocks");
    let marker = dir.join("fired");
    let bdir = write_block(
        &blocks,
        "acty",
        json!({"controls": ["key", "dial"],
               "act": "./act.sh",
               "inputs": {"repo": {"type": "string", "required": true}},
               "render": {"title": "Act"},
               "on": {"press": {"type": "block"}, "hold": {"type": "block", "input": "custom"},
                      "cw": {"type": "block"}}}),
    );
    write_script(
        &bdir.join("act.sh"),
        &format!(
            r#"echo "$#|$0|$1|$2|$3|$GATO_INPUT_REPO|$(pwd)|$GATO_CONTROL" >> {}"#,
            marker.display()
        ),
    );
    let text = json!({"version": 2, "decks": {SERIAL: {"pages": [{
        "keys": {"0": {"use": "acty", "with": {"repo": "acme/x"}}},
        "dials": {"0": {"use": "acty", "with": {"repo": "acme/d"}}}
    }]}}})
    .to_string();
    let (handle, socket, _out, inputs) =
        start_daemon_with_blocks(&dir, Kind::Plus, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);
    assert!(c.none_matching(Duration::from_millis(200), is_event("block-error")));

    let cwd = std::fs::canonicalize(&bdir).unwrap();
    let script = bdir.join("act.sh");
    press(&inputs, 0);
    wait_until("the press ran the act script", || {
        !lines(&marker).is_empty()
    });
    assert_eq!(
        lines(&marker)[0],
        format!(
            "2|{}|act|press||acme/x|{}|{SERIAL}:0:key:0",
            script.display(),
            cwd.display()
        )
    );

    inputs
        .send(RawInput::Button {
            index: 0,
            down: true,
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(700));
    inputs
        .send(RawInput::Button {
            index: 0,
            down: false,
        })
        .unwrap();
    wait_until("the hold ran the act script", || lines(&marker).len() == 2);
    assert_eq!(
        lines(&marker)[1],
        format!(
            "2|{}|act|custom||acme/x|{}|{SERIAL}:0:key:0",
            script.display(),
            cwd.display()
        )
    );

    inputs.send(RawInput::Twist { index: 0, delta: 3 }).unwrap();
    wait_until("the turn ran the act script once", || {
        lines(&marker).len() == 3
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        lines(&marker).len(),
        3,
        "ticks are an argument, not repeats"
    );
    assert_eq!(
        lines(&marker)[2],
        format!(
            "3|{}|act|cw|3|acme/d|{}|{SERIAL}:0:dial:0",
            script.display(),
            cwd.display()
        )
    );

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn block_action_without_a_script_is_a_config_error() {
    let dir = temp_dir("fake-act-missing");
    let blocks = dir.join("blocks");
    write_block(
        &blocks,
        "noscript",
        json!({"controls": ["key"], "render": {"title": "N"}, "on": {"press": {"type": "block"}}}),
    );
    let text = v2_deck(
        json!({"0": {"use": "noscript"}, "1": {"label": "I", "action": {"type": "block"}}}),
    );
    let (handle, socket, _out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);
    let mut errors = [
        c.expect("block-error", is_event("block-error")),
        c.expect("block-error", is_event("block-error")),
    ];
    errors.sort_by_key(|e| e["index"].as_u64());
    assert_eq!(errors[0]["block"], "noscript");
    assert!(
        errors[0]["message"].as_str().unwrap().contains("act"),
        "{}",
        errors[0]
    );
    assert_eq!(errors[1]["index"], 1);

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hostile_with_value_reaches_command_as_one_argument() {
    let dir = temp_dir("fake-hostile");
    let blocks = dir.join("blocks");
    let args = dir.join("args.sh");
    let seen = dir.join("seen");
    write_script(
        &args,
        &format!(
            r#"printf '%s\n%s\n%s\n' "$#" "$1" "$2" >> {}"#,
            seen.display()
        ),
    );
    let pwned: Vec<PathBuf> = (1..=3).map(|i| dir.join(format!("PWNED{i}"))).collect();
    let hostile = format!(
        "'; touch {}; '$(touch {})`touch {}`",
        pwned[0].display(),
        pwned[1].display(),
        pwned[2].display()
    );
    write_block(
        &blocks,
        "echoer",
        json!({"controls": ["key"],
               "inputs": {"x": {"type": "string", "required": true}},
               "render": {"title": "E"},
               "on": {"press": {"type": "command", "run": format!("{} 'v: {{input.x}}' {{input.x}}", args.display())}}}),
    );
    // The same command as a toggle branch and as a sequence step (deck.json `on` overrides).
    let run = json!({"type": "command", "run": format!("{} 'v: {{input.x}}' {{input.x}}", args.display())});
    let toggle =
        json!({"type": "toggle", "if": "not state.missing", "then": run, "else": {"type": "back"}});
    let sequence = json!({"type": "sequence", "steps": [run]});
    let text = v2_deck(json!({
        "0": {"use": "echoer", "with": {"x": hostile}},
        "1": {"use": "echoer", "with": {"x": hostile}, "on": {"press": toggle}},
        "2": {"use": "echoer", "with": {"x": hostile}, "on": {"press": sequence}}
    }));
    let (handle, socket, _out, inputs) =
        start_daemon_with_blocks(&dir, Kind::Mk2, Some(&text), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    // No shell: a quoted word with a value inside stays one argument, and so does a bare value
    // with spaces and shell syntax in it.
    for (key, what) in [(0u8, "the command"), (1, "the toggle"), (2, "the sequence")] {
        let want = 3 * (key as usize + 1);
        press(&inputs, key);
        wait_until(&format!("{what} ran"), || lines(&seen).len() >= want);
        assert_eq!(
            lines(&seen)[want - 3..],
            ["2".to_string(), format!("v: {hostile}"), hostile.clone()],
            "{what}"
        );
    }
    std::thread::sleep(Duration::from_millis(200));
    for p in &pwned {
        assert!(!p.exists(), "{} was created", p.display());
    }

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn press_op_runs_the_keys_real_action_and_refuses_what_does_not_exist() {
    let dir = temp_dir("fake-press-op");
    let marker = dir.join("pressed");
    let note = dir.join("note.sh");
    write_script(&note, &format!(r#"printf 'hit\n' >> {}"#, marker.display()));
    let text = v2_deck(json!({"2": {"label": "Go",
        "action": {"type": "command", "run": note.display().to_string()}}}));
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    c.send(&json!({"op": "press", "serial": SERIAL, "control": "key", "index": 2}).to_string());
    wait_until("the press ran", || !lines(&marker).is_empty());
    // The hardware path also tells clients: a down and an up input event.
    let down = c.expect("input down", is_event("input"));
    assert_eq!(
        (down["control"].as_str(), down["index"].as_u64()),
        (Some("key"), Some(2))
    );
    assert_eq!(down["action"], "down");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(lines(&marker), vec!["hit".to_string()], "one tap, one run");

    // Unknown deck, key the model lacks, control the model lacks: error events, nothing runs.
    for op in [
        json!({"op": "press", "serial": "NOPE", "control": "key", "index": 2}),
        json!({"op": "press", "serial": SERIAL, "control": "key", "index": 15}),
        json!({"op": "press", "serial": SERIAL, "control": "dial", "index": 0}),
        json!({"op": "press", "serial": SERIAL, "control": "strip", "index": 0}),
    ] {
        c.send(&op.to_string());
        let err = c.expect("error", is_event("error"));
        assert_eq!(err["code"], "bad-request", "{op}");
    }
    c.send(r#"{"op":"press","serial":"S","control":"knob","index":0}"#);
    assert_eq!(c.expect("error", is_event("error"))["code"], "bad-request");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(lines(&marker).len(), 1);

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn press_on_a_locked_or_sleeping_deck_is_an_error_not_a_swallow() {
    let dir = temp_dir("fake-press-asleep");
    let marker = dir.join("pressed");
    let note = dir.join("note.sh");
    write_script(&note, &format!(r#"printf 'hit\n' >> {}"#, marker.display()));
    let text = v2_deck(json!({"2": {"label": "Go",
        "action": {"type": "command", "run": note.display().to_string()}}}));
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);
    let press = json!({"op": "press", "serial": SERIAL, "control": "key", "index": 2}).to_string();

    c.send(r#"{"op":"sleep"}"#);
    c.send(&press);
    let err = c.expect("asleep error", is_event("error"));
    assert_eq!(err["code"], "bad-request");
    assert!(err["message"].as_str().unwrap().contains("asleep"), "{err}");

    c.send(r#"{"op":"wake"}"#);
    handle.set_locked(true);
    wait_until("locked", || {
        c.send(&press);
        !c.none_matching(Duration::from_millis(100), |v| {
            v["ev"] == "error" && v["message"].as_str().is_some_and(|m| m.contains("locked"))
        })
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(lines(&marker).is_empty(), "nothing ran");

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
