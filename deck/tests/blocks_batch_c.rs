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
