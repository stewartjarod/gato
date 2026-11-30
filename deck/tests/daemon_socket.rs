//! End-to-end tests: a real daemon thread, a real Unix socket, and the fake deck.
//! No hardware is needed.

mod common;

use common::*;
use elgato_streamdeck::info::Kind;
use gato_deck::device::RawInput;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

#[test]
fn protocol_round_trip_over_a_socket() {
    let dir = temp_dir("protocol");
    let (handle, socket, out, _inputs) = start_daemon(&dir, Kind::Mk2, None);

    let mut c1 = Client::connect(&socket);
    let hello = c1.expect("hello", is_event("hello"));
    assert_eq!(hello["version"], 1);
    assert!(hello["daemon"].is_string());
    assert_eq!(hello["caps"], json!(["v2"]));

    let devices = c1.expect("the fake deck", deck_connected);
    let deck = devices["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["serial"] == SERIAL)
        .unwrap()
        .clone();
    assert_eq!(
        (
            deck["kind"].as_str(),
            deck["keys"].as_u64(),
            deck["cols"].as_u64(),
            deck["rows"].as_u64()
        ),
        (Some("Mk2"), Some(15), Some(5), Some(3))
    );
    assert_eq!(deck["dials"], 0);
    assert!(deck["strip"].is_null());

    c1.send(&json!({"op": "page", "serial": SERIAL, "page": 0}).to_string());
    let page = c1.expect("page event", is_event("page"));
    assert_eq!(
        (page["serial"].as_str(), page["page"].as_u64()),
        (Some(SERIAL), Some(0))
    );

    // State and theme do not reply, but a theme change redraws every key.
    c1.send(&json!({"op": "state", "key": "lights.on", "value": true}).to_string());
    c1.send(&json!({"op": "theme", "palette": {"accent": "#112233"}}).to_string());
    assert!(
        c1.none_matching(Duration::from_millis(300), is_event("error")),
        "state and theme must not error"
    );
    wait_until("key images", || out.join("key-00.png").exists());

    // The palette op answers the requester with the keys palette (accent kept from the theme).
    c1.send(r#"{"op":"palette"}"#);
    let pal = c1.expect("palette", is_event("palette"));
    assert_eq!(pal["palette"]["accent"], "#112233");
    assert_eq!(pal["palette"].as_object().unwrap().len(), 5);

    c1.send(r#"{"op":"frobnicate"}"#);
    let err = c1.expect("unknown-op error", is_event("error"));
    assert_eq!(err["code"], "unknown-op");

    c1.send("this is not json");
    let err = c1.expect("bad-request error", is_event("error"));
    assert_eq!(err["code"], "bad-request");

    c1.send(r##"{"op":"theme","palette":{"accent":"#zzzzzz"}}"##);
    assert_eq!(
        c1.expect("theme error", is_event("error"))["code"],
        "bad-request"
    );

    // The connection survived all of that.
    c1.send(r#"{"op":"devices"}"#);
    c1.expect("devices after errors", is_event("devices"));

    // A second client sees broadcasts from the first.
    let mut c2 = Client::connect(&socket);
    c2.expect("hello 2", is_event("hello"));
    c2.send(&json!({"op": "page", "serial": SERIAL, "page": 0}).to_string());
    c2.expect("page on client 2", is_event("page"));
    c1.expect("page broadcast to client 1", is_event("page"));

    let sock_mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    let dir_mode = std::fs::metadata(socket.parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!((sock_mode, dir_mode), (0o600, 0o700));

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn presses_run_actions_and_config_reloads_on_change() {
    let dir = temp_dir("actions");
    let marker1 = dir.join("marker1");
    let marker2 = dir.join("marker2");
    let cfg = |target: &std::path::Path| {
        json!({
            "version": 1,
            "decks": { SERIAL: { "name": "Desk", "pages": [ { "keys": {
                "0": { "label": "Run", "action": { "type": "command", "run": format!("touch {}", target.display()) } }
            } } ] } }
        })
        .to_string()
    };
    let config_path = dir.join("cfg").join("deck.json");
    let (handle, socket, _out, inputs) = start_daemon(&dir, Kind::Mk2, Some(&cfg(&marker1)));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    inputs
        .send(RawInput::Button {
            index: 0,
            down: true,
        })
        .unwrap();
    let input = c.expect("input event", is_event("input"));
    assert_eq!(
        (
            input["control"].as_str(),
            input["index"].as_u64(),
            input["action"].as_str()
        ),
        (Some("key"), Some(0), Some("down"))
    );
    wait_until("command action to run", || marker1.exists());

    // Editing deck.json takes effect without a restart.
    std::fs::write(&config_path, cfg(&marker2)).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    inputs
        .send(RawInput::Button {
            index: 0,
            down: true,
        })
        .unwrap();
    wait_until("reloaded command action", || marker2.exists());

    // An invalid file is reported and the last good config keeps working.
    std::fs::write(&config_path, "{ not json").unwrap();
    let err = c.expect("config error", is_event("error"));
    assert_eq!(err["code"], "config");
    // Earlier `devices` events (one is sent at connect, before the fake deck attached) may still
    // be queued; ask until a reply lists the deck.
    let mut deck_listed = false;
    for _ in 0..10 {
        c.send(r#"{"op":"devices"}"#);
        let ev = c.expect("devices after bad config", is_event("devices"));
        if ev["devices"].as_array().is_some_and(|d| !d.is_empty()) {
            deck_listed = true;
            break;
        }
    }
    assert!(
        deck_listed,
        "the deck stays attached after an invalid config"
    );

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn live_source_failure_draws_the_alarm_state() {
    let dir = temp_dir("alarm");
    let cfg = json!({
        "version": 1,
        "decks": { SERIAL: { "pages": [ { "keys": {
            "0": { "label": "CI", "source": { "run": "exit 3", "every": 1 } }
        } } ] } }
    })
    .to_string();
    let (handle, socket, out, _inputs) = start_daemon(&dir, Kind::Mk2, Some(&cfg));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);
    let urgent = gato_deck::render::Palette::default().urgent.0;
    wait_until("alarm key image", || {
        image::open(out.join("key-00.png"))
            .map(|img| img.to_rgb8().get_pixel(1, 1).0 == urgent)
            .unwrap_or(false)
    });
    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sleep_wake_and_swallowed_wake_press() {
    let dir = temp_dir("sleep");
    let marker = dir.join("pressed");
    let cfg = json!({
        "version": 1,
        "decks": { SERIAL: { "pages": [ { "keys": {
            "1": { "action": { "type": "command", "run": format!("touch {}", marker.display()) } }
        } } ] } }
    })
    .to_string();
    let (handle, socket, _out, inputs) = start_daemon(&dir, Kind::Mk2, Some(&cfg));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);

    c.send(r#"{"op":"sleep"}"#);
    let asleep = c.expect("sleeping devices", |v| {
        v["ev"] == "devices" && v["devices"][0]["sleeping"] == true
    });
    assert_eq!(asleep["devices"][0]["sleeping"], true);

    // The first press wakes the deck and is swallowed: no action.
    inputs
        .send(RawInput::Button {
            index: 1,
            down: true,
        })
        .unwrap();
    c.expect("awake devices", |v| {
        v["ev"] == "devices" && v["devices"][0]["sleeping"] == false
    });
    c.expect("input while waking", is_event("input"));
    std::thread::sleep(Duration::from_millis(400));
    assert!(!marker.exists(), "the waking press must not run its action");

    // A later press runs the action.
    inputs
        .send(RawInput::Button {
            index: 1,
            down: true,
        })
        .unwrap();
    wait_until("action after wake", || marker.exists());
    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn live_sources_keep_running_on_their_interval() {
    let dir = temp_dir("live-repeat");
    let log = dir.join("runs");
    let config = json!({
        "version": 1,
        "decks": { SERIAL: { "pages": [ { "keys": {
            "0": { "label": "Tick", "source": {
                "run": format!("echo x >> {}; echo '{{\"text\":\"ok\"}}'", log.display()),
                "every": 1
            } }
        } } ] } }
    })
    .to_string();
    let (handle, _socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, Some(&config));
    // One run per second: a source that only ever ran once (or ran in a loop) fails this.
    wait_until("the live source to run three times", || {
        std::fs::read_to_string(&log).is_ok_and(|s| s.lines().count() >= 3)
    });
    let runs = std::fs::read_to_string(&log).unwrap().lines().count();
    assert!(
        runs <= 10,
        "ran {runs} times in a few seconds: interval not respected"
    );
    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_key_press_refreshes_its_live_source_at_once() {
    // A toggle checks every 60 s here; pressing it must not wait that long to show the new state.
    let dir = temp_dir("live-press");
    let log = dir.join("runs");
    let config = json!({
        "version": 1,
        "decks": { SERIAL: { "pages": [ { "keys": {
            "0": {
                "label": "Mic",
                "action": { "type": "command", "run": "true" },
                "source": {
                    "run": format!("echo x >> {}; echo '{{\"text\":\"ON\"}}'", log.display()),
                    "every": 60
                }
            }
        } } ] } }
    })
    .to_string();
    let (handle, socket, _out, inputs) = start_daemon(&dir, Kind::Mk2, Some(&config));
    let mut c = Client::connect(&socket);
    c.expect("deck", deck_connected);
    let runs = || {
        std::fs::read_to_string(&log)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };
    wait_until("the first scheduled run", || runs() >= 1);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(runs(), 1);
    inputs
        .send(RawInput::Button {
            index: 0,
            down: true,
        })
        .unwrap();
    // Once when the action ends, once more a second later.
    wait_until("a run right after the press", || runs() >= 2);
    wait_until("the follow-up run", || runs() >= 3);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(runs(), 3, "no further runs before the 60 s interval");
    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A raw connection with a read timeout, for clients that misbehave.
fn raw(socket: &std::path::Path) -> std::os::unix::net::UnixStream {
    let s = std::os::unix::net::UnixStream::connect(socket).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
    s
}

/// Read until the daemon closes the connection (end of file or reset). False when it is still
/// open after `secs`. Returns how many bytes came first.
fn closed_within(s: &mut std::os::unix::net::UnixStream, secs: u64) -> (bool, usize) {
    use std::io::Read;
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    let mut total = 0;
    let mut buf = vec![0u8; 64 * 1024];
    while std::time::Instant::now() < deadline {
        match s.read(&mut buf) {
            Ok(0) => return (true, total),
            Ok(n) => total += n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return (false, total),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return (false, total),
            Err(_) => return (true, total),
        }
    }
    (false, total)
}

#[test]
fn a_client_sending_an_endless_line_is_dropped() {
    use std::io::Write;
    let dir = temp_dir("endless");
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, None);
    let mut c = Client::connect(&socket);
    c.expect("hello", is_event("hello"));

    let mut bad = raw(&socket);
    let chunk = vec![b'a'; 16 * 1024];
    // 4 MiB with no newline; the daemon stops reading after 64 KiB, so writes start failing.
    for _ in 0..256 {
        if bad.write_all(&chunk).is_err() {
            break;
        }
    }
    let (closed, _) = closed_within(&mut bad, 5);
    assert!(closed, "a line over 64 KiB must close the connection");

    // The daemon carries on for everyone else.
    c.send(r#"{"op":"devices"}"#);
    c.expect("devices after the endless line", is_event("devices"));
    let mut c2 = Client::connect(&socket);
    c2.expect("a new client", is_event("hello"));
    handle.stop();
}

/// `net.core.wmem_default`: what the kernel buffers for one unix socket writer by default.
fn wmem_default() -> usize {
    std::fs::read_to_string("/proc/sys/net/core/wmem_default")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(212_992)
}

/// Drain `c`'s `input` events until none comes for `quiet`; returns how many.
fn count_inputs(c: &mut Client, quiet: Duration) -> usize {
    let mut n = 0;
    while !c.none_matching(quiet, is_event("input")) {
        n += 1;
    }
    n
}

#[test]
fn a_client_that_never_reads_is_dropped_and_others_are_served() {
    use gato_deck::server::OUT_BUDGET;
    let dir = temp_dir("slow");
    let (handle, socket, _out, inputs) = start_daemon(&dir, Kind::Mk2, None);
    let mut good = Client::connect(&socket);
    good.expect("deck", deck_connected);
    let mut slow = raw(&socket);

    // Every press is two `input` events (over 60 bytes each) to every client. Send more bytes
    // than the client's budget plus twice what the kernel buffers for it, so the budget is what
    // cuts it off, whatever the machine's socket buffer.
    let presses = (OUT_BUDGET + 2 * wmem_default()) / 120 + 1000;
    for _ in 0..presses {
        for down in [true, false] {
            inputs.send(RawInput::Button { index: 14, down }).unwrap();
        }
    }
    let seen = count_inputs(&mut good, Duration::from_millis(1000));
    assert!(
        seen >= 2 * presses,
        "only {seen} of {} input events reached the reading client",
        2 * presses
    );
    good.send(r#"{"op":"devices"}"#);
    good.expect("devices while a client is stuck", is_event("devices"));

    let (closed, got) = closed_within(&mut slow, 10);
    assert!(
        closed,
        "a client that stopped reading must be dropped (read {got} bytes)"
    );
    assert!(
        got <= OUT_BUDGET + 2 * wmem_default(),
        "{got} bytes reached the stuck client: more than its budget"
    );
    good.send(r#"{"op":"palette"}"#);
    good.expect("palette after the drop", is_event("palette"));
    handle.stop();
}

#[test]
fn a_slow_reader_does_not_slow_down_the_others() {
    let dir = temp_dir("trickle");
    let (handle, socket, _out, inputs) = start_daemon(&dir, Kind::Mk2, None);
    let mut good = Client::connect(&socket);
    good.expect("deck", deck_connected);
    // Reads one line every 50 ms: always reading, never keeping up.
    let trickle = raw(&socket);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            use std::io::BufRead;
            let mut r = std::io::BufReader::with_capacity(128, trickle);
            let mut line = String::new();
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                line.clear();
                if matches!(r.read_line(&mut line), Ok(0) | Err(_)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };
    let started = std::time::Instant::now();
    // More than the kernel buffers for the trickling client (here ~12000 events fit), but
    // less than its byte budget, so it is never dropped and must never be waited for.
    for _ in 0..20000 {
        for down in [true, false] {
            inputs.send(RawInput::Button { index: 14, down }).unwrap();
        }
    }
    let seen = count_inputs(&mut good, Duration::from_millis(1000));
    let took = started.elapsed();
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(seen, 40000);
    assert!(
        took < Duration::from_secs(8),
        "40000 events took {took:?}: the slow reader held up the event loop"
    );
    handle.stop();
    let _ = reader.join();
}

#[test]
fn native_state_is_bounded_in_keys_and_bytes() {
    let dir = temp_dir("states");
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, None);
    let mut c = Client::connect(&socket);
    c.expect("hello", is_event("hello"));
    for i in 0..256 {
        c.send(&json!({"op": "state", "key": format!("k{i}"), "value": i}).to_string());
    }
    // Updating a key that exists is always fine.
    c.send(&json!({"op": "state", "key": "k0", "value": "again"}).to_string());
    assert!(c.none_matching(Duration::from_millis(500), is_event("error")));
    c.send(&json!({"op": "state", "key": "one-too-many", "value": 1}).to_string());
    let e = c.expect("too many keys", is_event("error"));
    assert_eq!(e["code"], "bad-request");

    // The values together are capped too: 60 KB values under the existing keys.
    let big = "x".repeat(60_000);
    let mut refused = None;
    for i in 0..64 {
        c.send(&json!({"op": "state", "key": format!("k{i}"), "value": big}).to_string());
        c.send(r#"{"op":"palette"}"#);
        let ev = c.expect("an answer", |v| v["ev"] == "palette" || v["ev"] == "error");
        if ev["ev"] == "error" {
            assert_eq!(ev["code"], "bad-request");
            refused = Some(i);
            c.expect("palette", is_event("palette"));
            break;
        }
    }
    let refused = refused.expect("the state budget was never reached");
    assert!((10..40).contains(&refused), "refused at value {refused}");
    // Making a value smaller is allowed again.
    c.send(&json!({"op": "state", "key": "k0", "value": 0}).to_string());
    c.send(r#"{"op":"palette"}"#);
    let ev = c.expect("an answer", |v| v["ev"] == "palette" || v["ev"] == "error");
    assert_eq!(ev["ev"], "palette");
    handle.stop();
}

#[test]
fn at_most_sixteen_clients_are_served() {
    let dir = temp_dir("many");
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, None);
    let mut clients: Vec<Client> = (0..16)
        .map(|i| {
            let mut c = Client::connect(&socket);
            c.expect(&format!("hello {i}"), is_event("hello"));
            c
        })
        .collect();

    let mut extra = raw(&socket);
    let mut line = String::new();
    {
        use std::io::BufRead;
        std::io::BufReader::new(&extra)
            .read_line(&mut line)
            .unwrap();
    }
    let ev: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ev["ev"], "error");
    assert_eq!(ev["code"], "busy");
    assert_eq!(ev["message"], "too many clients");
    let (closed, _) = closed_within(&mut extra, 3);
    assert!(closed, "the 17th client is closed after the busy line");

    // A client leaving frees its slot.
    clients.pop().unwrap().close();
    wait_until("a slot to free up", || {
        use std::io::{BufRead, BufReader};
        let s = raw(&socket);
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).is_ok_and(|n| n > 0) && line.contains("hello")
    });
    clients[0].send(r#"{"op":"devices"}"#);
    clients[0].expect("devices", is_event("devices"));
    handle.stop();
}

/// A deck.json with 20 pages of 15 keys, each using a block that is not installed: 300
/// `block-error` lines, more than one client queue holds.
fn many_errors_config() -> String {
    let page = |p: usize| {
        let keys: serde_json::Map<String, serde_json::Value> = (0..15)
            .map(|k| (k.to_string(), json!({"use": "not-installed"})))
            .collect();
        json!({"name": format!("P{p}"), "keys": keys})
    };
    let pages: Vec<_> = (0..20).map(page).collect();
    json!({"version": 2, "decks": {SERIAL: {"pages": pages}}}).to_string()
}

fn count_block_errors(c: &mut Client) -> usize {
    let mut n = 0;
    while !c.none_matching(Duration::from_millis(500), is_event("block-error")) {
        n += 1;
    }
    n
}

#[test]
fn a_burst_bigger_than_the_queue_does_not_drop_a_reading_client() {
    // At connect: the replay of every block error.
    let dir = temp_dir("burst");
    let config = many_errors_config();
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, Some(&config));
    let mut first = Client::connect(&socket);
    first.expect("hello", is_event("hello"));
    assert_eq!(count_block_errors(&mut first), 300);
    let mut c = Client::connect(&socket);
    c.expect("hello", is_event("hello"));
    assert_eq!(count_block_errors(&mut c), 300, "the connect replay");
    c.send(r#"{"op":"devices"}"#);
    c.expect("devices after the replay", is_event("devices"));

    // On reload: a config that breaks 300 controls at once is broadcast to a connected client.
    let config_path = dir.join("cfg").join("deck.json");
    std::fs::write(&config_path, v2_ok()).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    std::fs::write(
        &config_path,
        many_errors_config().replace("not-installed", "gone"),
    )
    .unwrap();
    assert_eq!(count_block_errors(&mut c), 300, "the reload broadcast");
    c.send(r#"{"op":"devices"}"#);
    c.expect("devices after the reload", is_event("devices"));
    handle.stop();
}

fn v2_ok() -> String {
    json!({"version": 2, "decks": {SERIAL: {"pages": [{"keys": {"0": {"label": "ok"}}}]}}})
        .to_string()
}
