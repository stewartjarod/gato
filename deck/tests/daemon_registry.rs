//! Registry blocks run by the daemon on a fake deck, with their real `block.json` files: the OBS
//! blocks reach a fake obs-websocket server on 127.0.0.1 with no password set, and the
//! home-assistant block polls and toggles through real curl against a server on 127.0.0.1 (which
//! counts as the LAN), its port filled in from an input. Never real OBS, DNS or the keyring.

mod common;

use common::fake_obs::{Fake, Mode};
use common::*;
use elgato_streamdeck::info::Kind;
use gato_deck::block::BlockStore;
use gato_deck::config::KeyCfg;
use gato_deck::render::{self, Palette, Renderer};
use gato_deck::resolve;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

fn deck(keys: Value) -> String {
    json!({"version": 2, "decks": {SERIAL: {"pages": [{"keys": keys}]}}}).to_string()
}

/// Copy registry blocks into `dir/blocks`.
fn blocks(dir: &Path, names: &[&str]) -> PathBuf {
    let to = dir.join("blocks");
    for n in names {
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../registry")
            .join(n);
        std::fs::create_dir_all(to.join(n)).unwrap();
        for f in std::fs::read_dir(&from).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), to.join(n).join(f.file_name())).unwrap();
        }
    }
    to
}

fn key_png(out: &Path, key: u8) -> Option<image::RgbImage> {
    image::open(out.join(format!("key-{key:02}.png")))
        .ok()
        .map(|i| i.to_rgb8())
}

/// What the daemon draws for block key `block` with `with` and `state`.
fn face(blocks: &Path, block: &str, with: Value, state: Value) -> image::RgbImage {
    let store = BlockStore::load(blocks);
    let cfg = KeyCfg {
        use_block: Some(block.into()),
        with: with
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        ..KeyCfg::default()
    };
    let rc = resolve::resolve_key(&cfg, &store);
    let pal = Palette::default().for_keys();
    let visual = render::control_visual(&rc, None, Some(&state), &BTreeMap::new(), &pal, false);
    Renderer::new().key_frames(72, &visual).swap_remove(0).0
}

fn press(c: &mut Client, key: u8) {
    c.send(&json!({"op": "press", "serial": SERIAL, "control": "key", "index": key}).to_string());
}

#[test]
fn obs_registry_blocks_connect_without_a_password_and_follow_obs() {
    let dir = temp_dir("reg-obs");
    let fake = Fake::start(Mode::Normal, None);
    let blocks = blocks(&dir, &["obs-record", "obs-mute", "obs-scene"]);
    let port = fake.port;
    // No password input at all: OBS without a password.
    let config = deck(json!({
        "0": {"use": "obs-record", "with": {"port": port}},
        "1": {"use": "obs-mute", "with": {"port": port, "input": "Mic"}},
        "2": {"use": "obs-scene", "with": {"port": port, "scene": "Intro"}}
    }));
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Original, Some(&config), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    // The fake records and has Mic muted, and Intro is its program scene.
    let want = [
        (
            0,
            face(
                &blocks,
                "obs-record",
                json!({"port": port}),
                json!({"connected": true, "recording": true}),
            ),
        ),
        (
            1,
            face(
                &blocks,
                "obs-mute",
                json!({"port": port, "input": "Mic"}),
                json!({"connected": true, "muted": true}),
            ),
        ),
        (
            2,
            face(
                &blocks,
                "obs-scene",
                json!({"port": port, "scene": "Intro"}),
                json!({"connected": true, "scene": "Intro"}),
            ),
        ),
    ];
    for (key, img) in &want {
        wait_until("the live OBS face", || {
            key_png(&out, *key).as_ref() == Some(img)
        });
    }
    assert_eq!(fake.accepts().len(), 1, "one connection for the three keys");
    assert!(
        fake.requests()
            .contains(&("GetInputMute".to_string(), json!({"inputName": "Mic"}))),
        "obs-mute reads its input's mute"
    );
    assert!(c.none_matching(Duration::from_millis(300), is_event("block-error")));

    press(&mut c, 0);
    press(&mut c, 1);
    wait_until("the toggles", || {
        let r = fake.requests();
        r.iter().any(|(k, _)| k == "ToggleRecord")
            && r.contains(&("ToggleInputMute".to_string(), json!({"inputName": "Mic"})))
    });
    handle.stop();
}

/// Answer every request with `body` (JSON, 200); each request's bytes go to the receiver.
fn ha_server(body: &'static str) -> (u16, Receiver<String>) {
    ha_server_posting(body, "200 OK")
}

/// [`ha_server`], answering a POST with `post_status` (and no body).
fn ha_server_posting(body: &'static str, post_status: &'static str) -> (u16, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let tx = tx.clone();
            std::thread::spawn(move || {
                s.set_read_timeout(Some(Duration::from_millis(300)))
                    .unwrap();
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n]);
                }
                let req = String::from_utf8_lossy(&got).into_owned();
                let head = if req.starts_with("POST") {
                    format!(
                        "HTTP/1.1 {post_status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let _ = tx.send(req);
                let _ = s.write_all(head.as_bytes());
            });
        }
    });
    (port, rx)
}

#[test]
fn home_assistant_polls_its_entity_and_a_press_toggles_it() {
    let dir = temp_dir("reg-ha");
    let (port, got) = ha_server(
        r#"{"entity_id":"light.desk","state":"on","attributes":{"friendly_name":"Desk"}}"#,
    );
    let blocks = blocks(&dir, &["home-assistant"]);
    // A plain token here (tests never touch the keyring); a real one is `secret:<name>`.
    let with = json!({"host": "127.0.0.1", "port": port, "token": "abc", "entity": "light.desk"});
    let config = deck(json!({"0": {"use": "home-assistant", "with": with}}));
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Original, Some(&config), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    let poll = got
        .recv_timeout(Duration::from_secs(8))
        .expect("state polled");
    assert!(
        poll.starts_with("GET /api/states/light.desk HTTP/1.1\r\n"),
        "{poll}"
    );
    assert!(poll.contains("\r\nAuthorization: Bearer abc\r\n"), "{poll}");
    let on = face(
        &blocks,
        "home-assistant",
        with.clone(),
        json!({"entity_id": "light.desk", "state": "on", "attributes": {"friendly_name": "Desk"}}),
    );
    wait_until("the on face", || key_png(&out, 0).as_ref() == Some(&on));

    press(&mut c, 0);
    let req = loop {
        let r = got
            .recv_timeout(Duration::from_secs(8))
            .expect("toggle sent");
        if r.starts_with("POST") {
            break r;
        }
    };
    assert!(
        req.starts_with("POST /api/services/homeassistant/toggle HTTP/1.1\r\n"),
        "{req}"
    );
    assert!(req.contains("\r\nAuthorization: Bearer abc\r\n"), "{req}");
    assert!(
        req.ends_with("\r\n\r\n{\"entity_id\":\"light.desk\"}"),
        "{req}"
    );
    // The state is read again right after the press.
    let again = got.recv_timeout(Duration::from_secs(5)).expect("re-polled");
    assert!(again.starts_with("GET /api/states/light.desk "), "{again}");
    handle.stop();
}

/// Every log line the daemon writes in this test binary.
static LOG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

struct Recorder;

impl log::Log for Recorder {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        LOG.lock()
            .unwrap()
            .push(format!("{} {}", r.target(), r.args()));
    }
    fn flush(&self) {}
}

#[test]
fn home_assistant_takes_its_token_from_the_keyring_into_the_header_only() {
    let _ = log::set_logger(&Recorder);
    log::set_max_level(log::LevelFilter::Trace);
    let dir = temp_dir("reg-ha-secret");
    // A fake secret-tool first on the daemon's PATH; the real keyring is never asked.
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let tool = bin.join("secret-tool");
    std::fs::write(
        &tool,
        "#!/bin/sh\n[ \"$1 $2 $3\" = \"lookup gato ha\" ] && printf 'zq7-tok\\n'\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    use_path(format!("{}:/usr/bin:/bin", bin.display()).into());
    let (port, got) = ha_server_posting(
        r#"{"entity_id":"light.desk","state":"off","attributes":{"friendly_name":"Desk"}}"#,
        "401 Unauthorized",
    );
    let blocks = blocks(&dir, &["home-assistant"]);
    let with =
        json!({"host": "127.0.0.1", "port": port, "token": "secret:ha", "entity": "light.desk"});
    let config = deck(json!({"0": {"use": "home-assistant", "with": with}}));
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Original, Some(&config), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    let poll = got
        .recv_timeout(Duration::from_secs(8))
        .expect("state polled");
    assert!(
        poll.contains("\r\nAuthorization: Bearer zq7-tok\r\n"),
        "{poll}"
    );
    wait_until("keys drawn", || key_png(&out, 0).is_some());
    press(&mut c, 0);
    let req = loop {
        let r = got
            .recv_timeout(Duration::from_secs(8))
            .expect("toggle sent");
        if r.starts_with("POST") {
            break r;
        }
    };
    assert!(
        req.contains("\r\nAuthorization: Bearer zq7-tok\r\n"),
        "{req}"
    );
    assert!(
        !req.split("\r\n\r\n").nth(1).unwrap_or("").contains("zq7"),
        "{req}"
    );
    // The refusal is logged (host and status), and no log line carries the token.
    wait_until("the 401 logged", || {
        LOG.lock().unwrap().iter().any(|l| l.contains("status 401"))
    });
    handle.stop();
    let log = LOG.lock().unwrap();
    assert!(log.iter().all(|l| !l.contains("zq7")), "{log:?}");
}

#[test]
fn webhook_posts_without_an_authorization_header_when_its_secret_is_empty() {
    let dir = temp_dir("reg-hook");
    let (port, got) = ha_server("{}");
    let blocks = blocks(&dir, &["webhook"]);
    let config = deck(json!({
        "0": {"use": "webhook", "with": {"host": "127.0.0.1", "port": port, "path": "webhook/deck"}}
    }));
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Original, Some(&config), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    wait_until("keys drawn", || key_png(&out, 0).is_some());
    press(&mut c, 0);
    let req = got.recv_timeout(Duration::from_secs(8)).expect("posted");
    assert!(req.starts_with("POST /webhook/deck HTTP/1.1\r\n"), "{req}");
    assert!(
        !req.to_ascii_lowercase().contains("\r\nauthorization:"),
        "an empty secret sends no Authorization header: {req}"
    );
    assert!(
        req.ends_with("\r\n\r\n{\"source\":\"gato\",\"event\":\"press\"}"),
        "{req}"
    );
    handle.stop();
}
