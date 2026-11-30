//! The lights, lights-dial, camera-switch and prompter registry blocks are pure `block.json`: every action
//! they fire must be a method the shell's IPC handler really declares, every state key one the shell
//! pushes, and every enum value must reach its own method.

use gato_deck::block::parse_block;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn load(name: &str) -> Value {
    let dir = root().join("registry").join(name);
    let text = std::fs::read_to_string(dir.join("block.json")).unwrap();
    parse_block(&text, &dir).unwrap_or_else(|e| panic!("{name}: {e}"));
    serde_json::from_str(&text).unwrap()
}

/// Method names declared in the `IpcHandler` of Service.qml.
fn ipc_methods() -> Vec<String> {
    let src = std::fs::read_to_string(root().join("Service.qml")).unwrap();
    src.lines()
        .filter_map(|l| l.trim().strip_prefix("function "))
        .filter_map(|l| l.split('(').next())
        .map(str::to_string)
        .collect()
}

/// Native state keys the shell pushes (DeckModel.js `nativeStateFrom`).
fn native_keys() -> Vec<String> {
    let src = std::fs::read_to_string(root().join("DeckModel.js")).unwrap();
    src.lines()
        .filter_map(|l| {
            let l = l.trim();
            let rest = l
                .strip_prefix("bool(\"")
                .or_else(|| l.strip_prefix("num(\""))
                .or_else(|| l.strip_prefix("str(\""))?;
            rest.split('"').next().map(str::to_string)
        })
        .collect()
}

/// The gato method an action reaches when `input.action == value` (toggles read only that comparison).
fn method(action: &Value, input: &str, value: &str) -> String {
    match action["type"].as_str().unwrap() {
        "gato" => action["method"].as_str().unwrap().to_string(),
        "toggle" => {
            let cond = action["if"].as_str().unwrap();
            let branch = if cond == format!("input.{input} == '{value}'") {
                "then"
            } else {
                "else"
            };
            method(&action[branch], input, value)
        }
        other => panic!("unexpected action type {other}"),
    }
}

fn enum_values(b: &Value, input: &str) -> Vec<String> {
    b["inputs"][input]["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn every_action_and_state_key_exists_in_the_shell() {
    let methods = ipc_methods();
    let keys = native_keys();
    assert!(methods.contains(&"lightsToggle".to_string()) && keys.len() >= 10);
    for name in ["lights", "lights-dial", "camera-switch", "prompter"] {
        let b = load(name);
        assert!(
            b.get("requires").is_none() && b.get("act").is_none(),
            "{name}"
        );
        assert_eq!(b["state"]["use"], "gato", "{name}");
        let key = b["state"]["key"].as_str().unwrap();
        if key.starts_with('{') {
            for v in enum_values(&b, "show") {
                assert!(keys.contains(&v), "{name}: {v}");
            }
        } else {
            assert!(keys.contains(&key.to_string()), "{name}: {key}");
        }
        // Every method named anywhere in the block.
        let text = serde_json::to_string(&b["on"]).unwrap();
        let mut n = 0;
        for part in text.split("\"method\":\"").skip(1) {
            let m = part.split('"').next().unwrap();
            assert!(methods.contains(&m.to_string()), "{name}: {m}");
            n += 1;
        }
        assert!(n > 0, "{name}");
    }
}

#[test]
fn lights_and_prompter_enums_reach_distinct_methods() {
    let l = load("lights");
    let want = [
        ("toggle", "lightsToggle"),
        ("on", "lightsOn"),
        ("off", "lightsOff"),
        ("brighter", "lightsBrighter"),
        ("dimmer", "lightsDimmer"),
        ("warmer", "lightsWarmer"),
        ("cooler", "lightsCooler"),
    ];
    assert_eq!(enum_values(&l, "action").len(), want.len());
    assert_eq!(l["inputs"]["action"]["default"], "toggle");
    for (v, m) in want {
        assert_eq!(method(&l["on"]["press"], "action", v), m, "{v}");
    }
    let p = load("prompter");
    let want = [
        ("teleprompter", "prompterTeleprompter"),
        ("play-pause", "prompterPlayPause"),
        ("faster", "prompterFaster"),
        ("slower", "prompterSlower"),
        ("stop", "prompterStop"),
        ("mirror", "prompterMirror"),
        ("flip", "prompterFlip"),
        ("next-chapter", "prompterNextChapter"),
        ("previous-chapter", "prompterPrevChapter"),
    ];
    assert_eq!(enum_values(&p, "action").len(), want.len());
    assert_eq!(p["inputs"]["action"]["default"], "play-pause");
    for (v, m) in want {
        assert_eq!(method(&p["on"]["press"], "action", v), m, "{v}");
    }
    assert_eq!(p["on"]["cw"]["method"], "prompterFaster");
    assert_eq!(p["on"]["ccw"]["method"], "prompterSlower");
}

#[test]
fn dial_and_camera_blocks_wire_their_inputs() {
    let d = load("lights-dial");
    assert_eq!(d["controls"], serde_json::json!(["dial"]));
    assert_eq!(d["state"]["key"], "lights.brightness");
    assert_eq!(d["render"]["progress"], "{state.value}");
    assert_eq!(d["on"]["cw"]["method"], "lightsBrighter");
    assert_eq!(d["on"]["ccw"]["method"], "lightsDimmer");
    assert_eq!(d["on"]["press"]["method"], "lightsToggle");
    let c = load("camera-switch");
    assert_eq!(c["on"]["press"]["method"], "cameraToggle");
    assert_eq!(c["inputs"]["show"]["default"], "camera.off");
    assert_eq!(
        c["inputs"]["show"]["values"],
        serde_json::json!(["camera.off", "camera.inUse"])
    );
    assert!(c["description"].as_str().unwrap().contains("password"));
}

// ---- absent state: before the shell pushes a key (or offline, `gato render` without --state) the block
// draws neutral ("–", muted), never a reading it does not have ("On", "Idle", "%").

fn face(
    name: &str,
    kind: &str,
    with: &[(&str, &str)],
    state: Value,
) -> gato_deck::render::LiveReport {
    use gato_deck::block::BlockStore;
    use gato_deck::config::{DialCfg, KeyCfg};
    use gato_deck::resolve::{resolve_dial, resolve_key};
    let store = BlockStore::load(&root().join("registry"));
    let with: std::collections::BTreeMap<String, Value> = with
        .iter()
        .map(|(k, v)| (k.to_string(), Value::from(*v)))
        .collect();
    let rc = match kind {
        "key" => resolve_key(
            &KeyCfg {
                use_block: Some(name.into()),
                with,
                ..Default::default()
            },
            &store,
        ),
        _ => resolve_dial(
            &DialCfg {
                use_block: Some(name.into()),
                with,
                ..Default::default()
            },
            &store,
        ),
    }
    .unwrap_or_else(|e| panic!("{name}: {e}"));
    gato_deck::face::report_from(&rc, &state)
}

#[test]
fn camera_switch_is_neutral_until_the_camera_state_arrives() {
    use serde_json::json;
    for show in ["camera.off", "camera.inUse"] {
        let r = face("camera-switch", "key", &[("show", show)], json!({}));
        assert_eq!(r.value.as_deref(), Some("–"), "{show}");
        assert_eq!(r.color.as_deref(), Some("muted"), "{show}");
        let r = face(
            "camera-switch",
            "key",
            &[("show", show)],
            json!({"value": null}),
        );
        assert_eq!(r.value.as_deref(), Some("–"), "{show} null");
    }
    let off = |v: Value| {
        face(
            "camera-switch",
            "key",
            &[("show", "camera.off")],
            json!({ "value": v }),
        )
    };
    assert_eq!(off(json!(false)).value.as_deref(), Some("On"));
    assert_eq!(off(json!(false)).color.as_deref(), Some("accent"));
    assert_eq!(off(json!(true)).value.as_deref(), Some("Off"));
    assert_eq!(off(json!(true)).color.as_deref(), Some("muted"));
    let busy = |v: Value| {
        face(
            "camera-switch",
            "key",
            &[("show", "camera.inUse")],
            json!({ "value": v }),
        )
    };
    assert_eq!(busy(json!(false)).value.as_deref(), Some("Idle"));
    assert_eq!(busy(json!(true)).value.as_deref(), Some("In use"));
    assert_eq!(busy(json!(true)).color.as_deref(), Some("urgent"));
}

#[test]
fn lights_dial_is_neutral_until_the_brightness_arrives() {
    use serde_json::json;
    let r = face("lights-dial", "dial", &[], json!({}));
    assert_eq!(r.value.as_deref(), Some("–"));
    assert_eq!(r.color.as_deref(), Some("muted"));
    assert_eq!(r.progress, None);
    let r = face("lights-dial", "dial", &[], json!({"value": 0}));
    assert_eq!(r.value.as_deref(), Some("0%"));
    assert_eq!(r.color.as_deref(), Some("accent"));
    let r = face("lights-dial", "dial", &[], json!({"value": 42.4}));
    assert_eq!(r.value.as_deref(), Some("42%"));
    assert_eq!(r.progress, Some(42.4));
}

#[test]
fn lights_toggle_key_is_neutral_until_the_light_state_arrives() {
    use serde_json::json;
    // Only the toggle key shows state (lit or unlit glyph); an absent state must not read as "off".
    let r = face("lights", "key", &[("action", "toggle")], json!({}));
    assert_eq!(r.value.as_deref(), Some("–"));
    assert_eq!(r.color.as_deref(), Some("muted"));
    // A fixed action keeps its action glyph with no state: state only colours it.
    for (action, glyph) in [
        ("on", "glyph:󰛨"),
        ("off", "glyph:󰛩"),
        ("brighter", "glyph:󰃠"),
        ("dimmer", "glyph:󰃞"),
        ("warmer", "glyph:󰖙"),
        ("cooler", "glyph:󰜗"),
    ] {
        let r = face("lights", "key", &[("action", action)], json!({}));
        assert_eq!(r.value, None, "{action}");
        assert_eq!(r.icon.as_deref(), Some(glyph), "{action}");
        assert_eq!(r.color.as_deref(), Some("muted"), "{action}");
    }
    // A known state shows no value line: the icon and the colour carry it.
    for action in [
        "toggle", "on", "off", "brighter", "dimmer", "warmer", "cooler",
    ] {
        for v in [json!(true), json!(false)] {
            let r = face(
                "lights",
                "key",
                &[("action", action)],
                json!({ "value": v.clone() }),
            );
            assert_eq!(r.value, None, "{action} {v}");
        }
    }
    let r = face(
        "lights",
        "key",
        &[("action", "toggle")],
        json!({"value": true}),
    );
    assert_eq!(r.color.as_deref(), Some("accent"));
    assert_eq!(r.icon.as_deref(), Some("glyph:󰛨"));
    let r = face(
        "lights",
        "key",
        &[("action", "toggle")],
        json!({"value": false}),
    );
    assert_eq!(r.color.as_deref(), Some("muted"));
    assert_eq!(r.icon.as_deref(), Some("glyph:󰛩"));
}
