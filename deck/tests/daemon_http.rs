//! The `http` action on a fake deck: a press sends one request (real curl against a server on
//! 127.0.0.1, which counts as the LAN), a status outside 2xx shows the key's error face for a
//! moment, an input-bound `.local` host is looked up through a stub resolver and pinned, and a
//! name that resolves to a public address is never contacted.

mod common;

use common::*;
use elgato_streamdeck::info::Kind;
use gato_deck::lan::Resolver;
use gato_deck::render::{self, Palette, Renderer};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

fn deck(keys: Value) -> String {
    json!({"version": 2, "decks": {SERIAL: {"pages": [{"keys": keys}]}}}).to_string()
}

/// Answer every connection with `status`; each request's bytes go to the returned receiver.
fn answer(status: &'static str) -> (u16, Receiver<String>) {
    answer_after(status, Duration::ZERO)
}

/// [`answer`], waiting `delay` before each answer.
fn answer_after(status: &'static str, delay: Duration) -> (u16, Receiver<String>) {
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
                let _ = tx.send(String::from_utf8_lossy(&got).into_owned());
                std::thread::sleep(delay);
                let head =
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = s.write_all(head.as_bytes());
            });
        }
    });
    (port, rx)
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

#[test]
fn an_inline_http_key_sends_one_request_and_a_failure_shows_the_error_face() {
    let dir = temp_dir("http-inline");
    let (ok_port, ok_got) = answer("204 No Content");
    let (bad_port, bad_got) = answer("500 Internal Server Error");
    let config = deck(json!({
        "0": {"label": "Lamp", "action": {"type": "http", "method": "POST",
              "url": format!("http://127.0.0.1:{ok_port}/api/services/light/toggle"),
              "headers": {"X-Test": "yes"}, "body": {"entity_id": "light.desk"}}},
        "1": {"label": "Broken", "action": {"type": "http", "method": "PUT",
              "url": format!("http://127.0.0.1:{bad_port}/x"), "body": "on"}}
    }));
    let (handle, socket, out, _inputs) = start_daemon(&dir, Kind::Original, Some(&config));
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    wait_until("keys drawn", || key_png(&out, 1).is_some());
    let before = key_png(&out, 1).unwrap();

    press(&mut c, 0);
    let req = ok_got
        .recv_timeout(Duration::from_secs(8))
        .expect("request sent");
    assert!(
        req.starts_with("POST /api/services/light/toggle HTTP/1.1\r\n"),
        "{req}"
    );
    assert!(req.contains("\r\nX-Test: yes\r\n"), "{req}");
    assert!(
        req.contains("\r\nContent-Type: application/json\r\n"),
        "{req}"
    );
    assert!(
        req.ends_with("\r\n\r\n{\"entity_id\":\"light.desk\"}"),
        "{req}"
    );
    assert!(
        ok_got.recv_timeout(Duration::from_millis(500)).is_err(),
        "one request per press"
    );
    std::thread::sleep(Duration::from_millis(300));
    assert!(!shows_error(&out, 0, "Lamp"), "a 2xx keeps the normal face");

    press(&mut c, 1);
    let req = bad_got
        .recv_timeout(Duration::from_secs(8))
        .expect("request sent");
    assert!(req.starts_with("PUT /x HTTP/1.1\r\n"), "{req}");
    wait_until("the error face", || shows_error(&out, 1, "Broken"));
    wait_until("the face back to normal", || {
        key_png(&out, 1).is_some_and(|img| img == before)
    });
    handle.stop();
}

#[test]
fn a_block_http_action_pins_an_input_bound_local_host_and_refuses_rebinding() {
    let dir = temp_dir("http-block");
    let (port, got) = answer("200 OK");
    let blocks = dir.join("blocks");
    let block = blocks.join("lan-hook");
    std::fs::create_dir_all(&block).unwrap();
    std::fs::write(
        block.join("block.json"),
        json!({
            "schema": 1, "name": "lan-hook", "description": "d", "controls": ["key"],
            "inputs": {"host": {"type": "string", "required": true},
                       "entity": {"type": "string", "default": "light.desk"}},
            "hosts": ["{input.host}"],
            "render": {"title": "{input.host}"},
            "on": {"press": {"type": "http", "method": "POST",
                             "url": format!("http://{{input.host}}:{port}/api/{{input.entity}}"),
                             "body": {"entity_id": "{input.entity}"}}}
        })
        .to_string(),
    )
    .unwrap();
    let config = deck(json!({
        "0": {"use": "lan-hook", "with": {"host": "ha.local"}},
        "1": {"use": "lan-hook", "with": {"host": "evil.local"}},
        "2": {"use": "lan-hook", "with": {"host": "example.com"}}
    }));
    use_resolver(Resolver::table(
        [
            ("ha.local".to_string(), vec!["127.0.0.1".parse().unwrap()]),
            // Loopback first: without the check, the pin would reach the test server.
            (
                "evil.local".to_string(),
                vec![
                    "127.0.0.1".parse().unwrap(),
                    "93.184.216.34".parse().unwrap(),
                ],
            ),
        ]
        .into(),
    ));
    let (handle, socket, out, _inputs) =
        start_daemon_with_blocks(&dir, Kind::Original, Some(&config), &blocks);
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    // A public host in an input-bound entry makes the control an error.
    let err = c.expect("block-error for key 2", |v| {
        v["ev"] == "block-error" && v["index"] == 2
    });
    let msg = err["message"].as_str().unwrap();
    assert!(
        msg.contains("host input 'host'") && msg.contains("on your network"),
        "{msg}"
    );

    press(&mut c, 0);
    let req = got
        .recv_timeout(Duration::from_secs(8))
        .expect("pinned request");
    assert!(
        req.starts_with("POST /api/light.desk HTTP/1.1\r\n"),
        "{req}"
    );
    assert!(
        req.contains(&format!("\r\nHost: ha.local:{port}\r\n")),
        "{req}"
    );

    press(&mut c, 1);
    wait_until("the error face", || shows_error(&out, 1, "lan-hook"));
    assert!(
        got.recv_timeout(Duration::from_millis(500)).is_err(),
        "a name resolving to a public address is never contacted"
    );
    handle.stop();
}

#[test]
fn a_press_while_its_request_is_pending_sends_nothing() {
    let dir = temp_dir("http-busy");
    let (port, got) = answer_after("204 No Content", Duration::from_millis(1500));
    let config = deck(json!({
        "0": {"label": "Slow", "action": {"type": "http", "method": "POST",
              "url": format!("http://127.0.0.1:{port}/slow")}}
    }));
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Original, Some(&config));
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    for _ in 0..4 {
        press(&mut c, 0);
    }
    got.recv_timeout(Duration::from_secs(8))
        .expect("first request");
    assert!(
        got.recv_timeout(Duration::from_millis(1800)).is_err(),
        "presses during the first request are dropped"
    );
    // Once it has answered, a press sends again.
    press(&mut c, 0);
    got.recv_timeout(Duration::from_secs(8))
        .expect("next request");
    handle.stop();
}

/// One claim per planned action: every http step of a sequence is sent, only the last reports,
/// and an earlier step that failed still shows the key's error face. The claim is free again
/// afterwards.
#[test]
fn a_sequence_of_two_http_steps_sends_both_and_an_earlier_failure_shows_the_error_face() {
    let dir = temp_dir("http-seq");
    let (ok_port, ok_got) = answer("204 No Content");
    let (bad_port, bad_got) = answer("500 Internal Server Error");
    let post = |port: u16, path: &str| json!({"type": "http", "method": "POST", "url": format!("http://127.0.0.1:{port}{path}")});
    let config = deck(json!({
        "0": {"label": "Both", "action": {"type": "sequence",
              "steps": [post(ok_port, "/first"), post(ok_port, "/second")]}},
        "1": {"label": "Half", "action": {"type": "sequence",
              "steps": [post(bad_port, "/broken"), post(ok_port, "/after")]}}
    }));
    let (handle, socket, out, _inputs) = start_daemon(&dir, Kind::Original, Some(&config));
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    wait_until("keys drawn", || key_png(&out, 1).is_some());

    press(&mut c, 0);
    let first = ok_got.recv_timeout(Duration::from_secs(8)).expect("first");
    let second = ok_got.recv_timeout(Duration::from_secs(8)).expect("second");
    assert!(first.starts_with("POST /first HTTP/1.1\r\n"), "{first}");
    assert!(second.starts_with("POST /second HTTP/1.1\r\n"), "{second}");
    std::thread::sleep(Duration::from_millis(300));
    assert!(!shows_error(&out, 0, "Both"), "both 2xx: normal face");
    // The claim was released: the key sends again.
    press(&mut c, 0);
    ok_got.recv_timeout(Duration::from_secs(8)).expect("again");
    ok_got
        .recv_timeout(Duration::from_secs(8))
        .expect("again, second");

    press(&mut c, 1);
    bad_got
        .recv_timeout(Duration::from_secs(8))
        .expect("broken");
    let after = ok_got.recv_timeout(Duration::from_secs(8)).expect("after");
    assert!(after.starts_with("POST /after HTTP/1.1\r\n"), "{after}");
    wait_until("the error face", || shows_error(&out, 1, "Half"));
    handle.stop();
}

/// A config reload frees every claim (a press right after it sends), and a request that ends
/// after the reload does not bring back an error face: its control holds no claim any more.
#[test]
fn a_reload_frees_the_claim_and_a_late_failure_shows_no_error_face() {
    let dir = temp_dir("http-reload");
    let (port, got) = answer_after("500 Internal Server Error", Duration::from_millis(1500));
    let cfg = |label: &str| {
        deck(json!({
            "0": {"label": label, "action": {"type": "http", "method": "POST",
                  "url": format!("http://127.0.0.1:{port}/slow")}}
        }))
    };
    let config_path = dir.join("cfg").join("deck.json");
    let (handle, socket, out, _inputs) = start_daemon(&dir, Kind::Original, Some(&cfg("Slow")));
    let mut c = Client::connect(&socket);
    c.expect("deck connected", deck_connected);
    wait_until("keys drawn", || key_png(&out, 0).is_some());

    press(&mut c, 0);
    got.recv_timeout(Duration::from_secs(8))
        .expect("first request");
    std::fs::write(&config_path, cfg("Reloaded")).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    // The first request is still waiting on its answer, yet the reloaded key sends at once.
    press(&mut c, 0);
    got.recv_timeout(Duration::from_millis(800))
        .expect("a press right after the reload sends");
    // The first request's 500 lands after the reload: it holds no claim, so no error face.
    // (The second one's own failure is still shown when it ends.)
    // The first one is answered about 1.5 s after it arrived, the second about 0.9 s later.
    std::thread::sleep(Duration::from_millis(800));
    assert!(
        !shows_error(&out, 0, "Reloaded"),
        "no stale error face from the request sent before the reload"
    );
    wait_until("the second request's error face", || {
        shows_error(&out, 0, "Reloaded")
    });
    handle.stop();
}
