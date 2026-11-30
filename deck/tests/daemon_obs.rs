//! The `obs` action on a fake deck: a press sends the request through the shared connection the
//! key's `obs` state holds (a fake obs-websocket server on 127.0.0.1), with its data rendered
//! from the control's inputs, and a request OBS refuses shows the key's error face for a moment.

mod common;

use common::fake_obs::{Fake, Mode};
use common::*;
use elgato_streamdeck::info::Kind;
use gato_deck::render::{self, Palette, Renderer};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

fn deck(keys: Value) -> String {
    json!({"version": 2, "decks": {SERIAL: {"pages": [{"keys": keys}]}}}).to_string()
}

fn key_png(out: &Path, key: u8) -> Option<image::RgbImage> {
    image::open(out.join(format!("key-{key:02}.png")))
        .ok()
        .map(|i| i.to_rgb8())
}

fn shows_error(out: &Path, key: u8, title: &str) -> bool {
    let face = render::alarm_visual(Some(title.into()), &Palette::default().for_keys(), false);
    key_png(out, key).is_some_and(|img| img == Renderer::new().key_frames(72, &face)[0].0)
}

fn press(c: &mut Client, key: u8) {
    c.send(&json!({"op": "press", "serial": SERIAL, "control": "key", "index": key}).to_string());
}

#[test]
fn a_press_sends_the_request_on_the_shared_connection_and_a_refusal_shows_the_error_face() {
    let dir = temp_dir("obs");
    let fake = Fake::start(Mode::Normal, None);
    let blocks = dir.join("blocks");
    let block = blocks.join("obs-test");
    std::fs::create_dir_all(&block).unwrap();
    std::fs::write(
        block.join("block.json"),
        json!({
            "schema": 1, "name": "obs-test", "description": "d", "controls": ["key"],
            "inputs": {"port": {"type": "string", "required": true},
                       "scene": {"type": "string", "required": true}},
            "state": {"use": "obs", "host": "127.0.0.1", "port": "{input.port}"},
            "render": {"title": "{state.scene}"},
            "on": {"press": {"type": "obs", "request": "SetCurrentProgramScene",
                             "data": {"sceneName": "{input.scene}"}}}
        })
        .to_string(),
    )
    .unwrap();
    let port = fake.port.to_string();
    let config = deck(json!({
        "0": {"use": "obs-test", "with": {"port": port, "scene": "Live"}},
        "1": {"use": "obs-test", "with": {"port": port, "scene": "Missing"}}
    }));
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Original, Some(&config), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    // Both keys' sources share one connection, which reads the initial state.
    wait_until("the initial reads", || {
        fake.requests()
            .iter()
            .any(|(k, _)| k == "GetStudioModeEnabled")
    });
    wait_until("keys drawn", || key_png(&out, 1).is_some());

    press(&mut c, 0);
    wait_until("the scene request", || {
        fake.requests().contains(&(
            "SetCurrentProgramScene".to_string(),
            json!({"sceneName": "Live"}),
        ))
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(!shows_error(&out, 0, "obs-test"), "accepted: normal face");

    press(&mut c, 1);
    wait_until("the error face", || shows_error(&out, 1, "obs-test"));
    assert_eq!(fake.accepts().len(), 1, "one connection for both keys");
    handle.stop();
}

/// One claim per planned action: a "go live" sequence sends every obs request in order.
#[test]
fn a_sequence_of_two_obs_requests_sends_both() {
    let dir = temp_dir("obs-seq");
    let fake = Fake::start(Mode::Normal, None);
    let blocks = dir.join("blocks");
    let block = blocks.join("go-live");
    std::fs::create_dir_all(&block).unwrap();
    std::fs::write(
        block.join("block.json"),
        json!({
            "schema": 1, "name": "go-live", "description": "d", "controls": ["key"],
            "inputs": {"port": {"type": "string", "required": true}},
            "state": {"use": "obs", "host": "127.0.0.1", "port": "{input.port}"},
            "render": {"title": "{state.scene}"},
            "on": {"press": {"type": "sequence", "steps": [
                {"type": "obs", "request": "SetCurrentProgramScene", "data": {"sceneName": "Live"}},
                {"type": "obs", "request": "StartStream"}
            ]}}
        })
        .to_string(),
    )
    .unwrap();
    let config = deck(json!({"0": {"use": "go-live", "with": {"port": fake.port.to_string()}}}));
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Original, Some(&config), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    wait_until("the initial reads", || {
        fake.requests()
            .iter()
            .any(|(k, _)| k == "GetStudioModeEnabled")
    });
    wait_until("keys drawn", || key_png(&out, 0).is_some());
    press(&mut c, 0);
    wait_until("both requests", || {
        let reqs = fake.requests();
        let scene = reqs
            .iter()
            .position(|(k, d)| k == "SetCurrentProgramScene" && *d == json!({"sceneName": "Live"}));
        let stream = reqs.iter().position(|(k, _)| k == "StartStream");
        matches!((scene, stream), (Some(a), Some(b)) if a < b)
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !shows_error(&out, 0, "go-live"),
        "both accepted: normal face"
    );
    handle.stop();
}
