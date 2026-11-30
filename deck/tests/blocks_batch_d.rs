//! The OBS, Home Assistant, webhook, counter, toggle-var, meeting-mute and world-clock registry
//! blocks, and the timer's background source: each one installs with `gato add`, passes `gato
//! check` and `gato info`, and draws at 72 px with `gato render`, with a different face for each
//! state that matters. All against temp folders and `GATO_REGISTRY`; nothing reaches OBS, a network,
//! the keyring or the desktop.

mod common;

use common::{fresh_tmp, gato_command, run_gato};
use gato_deck::block::{parse_block, BlockDef};
use gato_deck::template::{eval_slot, Scope};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const NEW_BLOCKS: &[&str] = &[
    "obs-scene",
    "obs-record",
    "obs-stream",
    "obs-mute",
    "home-assistant",
    "webhook",
    "counter",
    "toggle-var",
    "meeting-mute",
    "world-clock",
];

fn registry_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../registry")
}

fn gato(home: &Path, args: &[&str]) -> (i32, String, String) {
    run_gato(
        gato_command(home, "")
            .env("GATO_REGISTRY", registry_dir())
            .args(args),
    )
}

fn json_of(out: &str) -> Value {
    serde_json::from_str(out).unwrap_or_else(|e| panic!("not JSON ({e}): {out}"))
}

fn raw(name: &str) -> Value {
    let text = std::fs::read_to_string(registry_dir().join(name).join("block.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn def(name: &str) -> BlockDef {
    let dir = registry_dir().join(name);
    parse_block(
        &std::fs::read_to_string(dir.join("block.json")).unwrap(),
        &dir,
    )
    .unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The inputs each block needs to resolve (required ones, with harmless values).
fn with(name: &str) -> Vec<&'static str> {
    match name {
        "obs-scene" => vec!["scene=Camera"],
        "obs-mute" => vec!["input=Mic/Aux"],
        "home-assistant" => vec![
            "host=homeassistant.local",
            "token=secret:ha",
            "entity=light.desk",
        ],
        "webhook" => vec!["host=192.168.1.20", "path=webhook/deck"],
        "toggle-var" => vec!["name=focus"],
        "world-clock" => vec!["tz=Europe/Paris"],
        _ => vec![],
    }
}

/// `gato render` of a block with a state, as raw RGB pixels (72 x 72). The sandboxed `gato` has
/// no font, so only colours tell faces apart.
fn render(home: &Path, name: &str, state: Option<Value>) -> Vec<u8> {
    let out = home.join(format!("{name}.png"));
    let mut args = vec!["render", "--block", name];
    let withs = with(name);
    for w in &withs {
        args.extend(["--with", w]);
    }
    let state = state.map(|s| s.to_string());
    if let Some(s) = &state {
        args.extend(["--state", s]);
    }
    args.extend(["--out", out.to_str().unwrap()]);
    let (code, stdout, err) = gato(home, &args);
    assert_eq!(code, 0, "{name}: {stdout}{err}");
    let img = image::open(&out).unwrap().to_rgb8();
    assert_eq!(img.dimensions(), (72, 72), "{name}");
    img.into_raw()
}

fn all_differ(name: &str, faces: &[(&str, Vec<u8>)]) {
    for (i, (a, pa)) in faces.iter().enumerate() {
        for (b, pb) in &faces[i + 1..] {
            assert!(pa != pb, "{name}: the {a} and {b} faces look the same");
        }
    }
}

#[test]
fn every_new_block_installs_checks_and_describes_itself() {
    let home = fresh_tmp("bd");
    for name in NEW_BLOCKS.iter().chain(&["timer"]) {
        let (code, out, err) = gato(&home, &["add", name, "--json"]);
        assert_eq!(code, 0, "{name}: {out}{err}");
        let (code, out, err) = gato(&home, &["info", name, "--json"]);
        assert_eq!(code, 0, "{name}: {out}{err}");
        let v = json_of(&out);
        assert_eq!(v["installed"], true, "{name}");
        assert_eq!(v["source"], "registry", "{name}");
    }
    // Each one on a key of a deck, with its required inputs, and the whole deck checks.
    for (i, name) in NEW_BLOCKS.iter().chain(&["timer"]).enumerate() {
        let key = i.to_string();
        let mut args = vec!["set", &key, name, "--deck", "TEST0001", "--model", "Xl"];
        let withs = with(name);
        for w in &withs {
            args.extend(["--with", w]);
        }
        let (code, out, err) = gato(&home, &args);
        assert_eq!(code, 0, "{name}: {out}{err}");
    }
    let (code, out, err) = gato(&home, &["check"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("deck.json"), "{out}");
    for name in NEW_BLOCKS.iter().chain(&["timer"]) {
        assert!(out.contains(&format!("/{name}")), "{name} checked: {out}");
    }
    let shown = json_of(&gato(&home, &["show", "--json"]).1).to_string();
    for name in NEW_BLOCKS {
        assert!(shown.contains(name), "{name} on the deck: {shown}");
    }
    // Where each block can connect, as `gato info` tells the person before they add it.
    let info = |n: &str| json_of(&gato(&home, &["info", n, "--json"]).1);
    for n in ["home-assistant", "webhook"] {
        let described = info(n)["hosts_described"].to_string();
        assert!(
            described.contains("a host you choose on your network (input `host`)"),
            "{n}: {described}"
        );
    }
    let (_, text, _) = gato(&home, &["info", "obs-mute"]);
    assert!(text.contains("OBS websocket"), "{text}");
}

#[test]
fn obs_blocks_have_a_face_for_live_off_and_no_obs() {
    let home = fresh_tmp("bo");
    for name in ["obs-scene", "obs-record", "obs-stream", "obs-mute"] {
        assert_eq!(gato(&home, &["add", name]).0, 0, "{name}");
    }
    for (name, field) in [
        ("obs-record", "recording"),
        ("obs-stream", "streaming"),
        ("obs-mute", "muted"),
    ] {
        all_differ(
            name,
            &[
                (
                    "on",
                    render(&home, name, Some(json!({"connected": true, field: true}))),
                ),
                (
                    "off",
                    render(&home, name, Some(json!({"connected": true, field: false}))),
                ),
                (
                    "no OBS",
                    render(&home, name, Some(json!({"connected": false}))),
                ),
            ],
        );
    }
    all_differ(
        "obs-scene",
        &[
            (
                "program",
                render(
                    &home,
                    "obs-scene",
                    Some(json!({"connected": true, "scene": "Camera"})),
                ),
            ),
            (
                "other scene",
                render(
                    &home,
                    "obs-scene",
                    Some(json!({"connected": true, "scene": "Desk"})),
                ),
            ),
            (
                "no OBS",
                render(&home, "obs-scene", Some(json!({"connected": false}))),
            ),
        ],
    );
}

#[test]
fn the_other_new_blocks_draw_at_72_px_with_their_states() {
    let home = fresh_tmp("bn");
    for name in NEW_BLOCKS {
        assert_eq!(gato(&home, &["add", name]).0, 0, "{name}");
    }
    let ha = |s: &str| {
        render(
            &home,
            "home-assistant",
            Some(json!({"state": s, "attributes": {"friendly_name": "Desk"}})),
        )
    };
    all_differ(
        "home-assistant",
        &[
            ("on", ha("on")),
            ("off", ha("off")),
            ("unavailable", ha("unavailable")),
        ],
    );
    all_differ(
        "toggle-var",
        &[
            (
                "on",
                render(&home, "toggle-var", Some(json!({"value": true}))),
            ),
            (
                "off",
                render(&home, "toggle-var", Some(json!({"value": false}))),
            ),
        ],
    );
    render(&home, "counter", Some(json!({"value": 12})));
    render(&home, "counter", None);
    render(&home, "webhook", None);
    render(&home, "meeting-mute", None);
    render(
        &home,
        "world-clock",
        Some(json!({"time": "14:05", "date": "Mon 30 Nov"})),
    );
}

/// The text a render slot shows for `state` and `inputs` (text is not drawn without a font).
fn slot(name: &str, slot: &str, state: Value, inputs: Value) -> String {
    let d = def(name);
    let mut input: BTreeMap<String, Value> = d
        .inputs
        .iter()
        .filter_map(|(k, spec)| spec.default.clone().map(|v| (k.clone(), v)))
        .collect();
    for (k, v) in inputs.as_object().unwrap() {
        input.insert(k.clone(), v.clone());
    }
    match eval_slot(
        &d.render[slot],
        &Scope {
            state: &state,
            input: &input,
        },
    ) {
        Some(Value::String(s)) => s,
        v => panic!("{name} {slot}: {v:?}"),
    }
}

#[test]
fn captions_and_titles_say_what_the_colours_mean() {
    let none = json!({});
    for (name, field, on) in [
        ("obs-record", "recording", "REC"),
        ("obs-stream", "streaming", "LIVE"),
        ("obs-mute", "muted", "Muted"),
    ] {
        let cap = |s: Value| slot(name, "caption", s, json!({"input": "Mic/Aux"}));
        assert_eq!(cap(json!({"connected": true, field: true})), on);
        assert_eq!(cap(json!({"connected": false})), "No OBS");
    }
    let scene = |s: Value| slot("obs-scene", "caption", s, json!({"scene": "Camera"}));
    assert_eq!(scene(json!({"connected": true, "scene": "Camera"})), "Live");
    assert_eq!(
        scene(json!({"connected": true, "scene": "Desk", "preview": "Camera"})),
        "Preview"
    );
    assert_eq!(scene(json!({"connected": true, "scene": "Desk"})), "");
    // Titles fall back when the label is left empty.
    assert_eq!(
        slot(
            "world-clock",
            "title",
            none.clone(),
            json!({"tz": "America/Argentina/Buenos_Aires"})
        ),
        "Buenos_Aires"
    );
    assert_eq!(
        slot(
            "world-clock",
            "title",
            none.clone(),
            json!({"tz": "Europe/Paris", "label": "Paris"})
        ),
        "Paris"
    );
    let ha = json!({"state": "on", "attributes": {"friendly_name": "Desk lamp"}});
    assert_eq!(
        slot("home-assistant", "title", ha.clone(), json!({})),
        "Desk lamp"
    );
    assert_eq!(
        slot(
            "home-assistant",
            "title",
            ha.clone(),
            json!({"label": "Lamp"})
        ),
        "Lamp"
    );
    assert_eq!(slot("home-assistant", "value", ha, json!({})), "on");
    assert_eq!(
        slot(
            "toggle-var",
            "caption",
            json!({"value": true}),
            json!({"name": "focus"})
        ),
        "On"
    );
    assert_eq!(
        slot(
            "toggle-var",
            "caption",
            json!({"value": null}),
            json!({"name": "focus"})
        ),
        "Off"
    );
    assert_eq!(
        slot(
            "toggle-var",
            "title",
            none.clone(),
            json!({"name": "focus"})
        ),
        "focus"
    );
    assert_eq!(
        slot("counter", "value", json!({"value": null}), json!({})),
        "0"
    );
}

/// Every action an `on` table can fire, sequences and toggles opened up.
fn actions(on: &Value) -> Vec<Value> {
    fn walk(a: &Value, out: &mut Vec<Value>) {
        out.push(a.clone());
        for f in ["then", "else"] {
            if a.get(f).is_some() {
                walk(&a[f], out);
            }
        }
        for s in a["steps"].as_array().into_iter().flatten() {
            walk(s, out);
        }
    }
    let mut out = Vec::new();
    for a in on.as_object().unwrap().values() {
        walk(a, &mut out);
    }
    out
}

#[test]
fn actions_go_where_the_blocks_say() {
    let press = |n: &str| raw(n)["on"]["press"].clone();
    assert_eq!(
        press("obs-scene"),
        json!({"type": "obs", "request": "SetCurrentProgramScene", "data": {"sceneName": "{input.scene}"}})
    );
    assert_eq!(
        press("obs-record"),
        json!({"type": "obs", "request": "ToggleRecord"})
    );
    assert_eq!(
        press("obs-stream"),
        json!({"type": "obs", "request": "ToggleStream"})
    );
    assert_eq!(
        press("obs-mute"),
        json!({"type": "obs", "request": "ToggleInputMute", "data": {"inputName": "{input.input}"}})
    );
    // obs-mute follows the same input's mute live; every OBS block takes host, port and a
    // password that can only come from a secret input.
    assert_eq!(raw("obs-mute")["state"]["input"], "{input.input}");
    for n in ["obs-scene", "obs-record", "obs-stream", "obs-mute"] {
        let s = &raw(n)["state"];
        assert_eq!(s["use"], "obs", "{n}");
        assert_eq!(s["host"], "{input.host}", "{n}");
        assert_eq!(s["port"], "{input.port}", "{n}");
        assert_eq!(s["password"], "{input.password}", "{n}");
        assert_eq!(raw(n)["inputs"]["host"]["default"], "127.0.0.1", "{n}");
    }

    // Home Assistant: the token goes in the Authorization header only, never the url or body.
    let ha = raw("home-assistant");
    let p = &ha["on"]["press"];
    assert_eq!(p["type"], "http");
    assert_eq!(p["method"], "POST");
    assert_eq!(
        p["url"],
        "http://{input.host}:{input.port}/api/services/homeassistant/toggle"
    );
    assert_eq!(p["body"], json!({"entity_id": "{input.entity}"}));
    assert_eq!(p["headers"]["Authorization"], "Bearer {input.token}");
    assert_eq!(
        ha["state"]["headers"]["Authorization"],
        "Bearer {input.token}"
    );
    for text in [&p["url"], &p["body"], &ha["state"]["url"]] {
        assert!(!text.to_string().contains("input.token"), "{text}");
    }
    assert_eq!(ha["hosts"], json!(["{input.host}"]));

    let hook = raw("webhook");
    assert_eq!(hook["hosts"], json!(["{input.host}"]));
    assert_eq!(
        hook["on"]["press"]["headers"]["Authorization"],
        "{input.secret}"
    );
    assert!(hook["description"]
        .as_str()
        .unwrap()
        .contains("A public webhook needs its own block with the host written out"));

    // meeting-mute sends one hotkey to a window class and nothing else: no http or obs step to
    // share the control's one request slot with (ruling F8).
    let mm = raw("meeting-mute");
    assert_eq!(
        press("meeting-mute"),
        json!({"type": "hotkey", "keys": "{input.keys}", "window": "{input.class}"})
    );
    for a in actions(&mm["on"]) {
        assert!(a["type"] != "http" && a["type"] != "obs", "{a}");
    }
    assert_eq!(mm["inputs"]["class"]["default"], "discord");
    assert_eq!(mm["inputs"]["keys"]["default"], "CTRL SHIFT, M");

    let counter = raw("counter");
    assert_eq!(counter["state"]["name"], "counter.{input.name}");
    assert_eq!(counter["on"]["press"]["type"], "add");
    assert_eq!(
        counter["on"]["hold"],
        json!({"type": "set", "var": "counter.{input.name}", "value": 0})
    );
    assert_eq!(
        press("toggle-var"),
        json!({"type": "toggle", "var": "{input.name}"})
    );
    assert_eq!(raw("world-clock")["state"]["tz"], "{input.tz}");
}

#[test]
fn the_timer_runs_in_the_background_once_per_key() {
    let t = raw("timer");
    assert_eq!(t["state"]["per_control"], true);
    assert_eq!(t["state"]["background"], true);
    // No default id: an empty one keys the clock by GATO_CONTROL; a manual id still wins.
    assert!(t["inputs"]["id"].get("default").is_none());
    def("timer");
}
