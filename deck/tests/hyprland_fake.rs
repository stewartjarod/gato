//! The Hyprland event reader against a fake socket2 (a `UnixListener` in a temp folder; the real
//! socket is never touched): focus changes reach the daemon and switch fake deck pages, and the
//! same reader feeds `hyprland` sources.

mod common;

use common::*;
use elgato_streamdeck::info::Kind;
use gato_deck::daemon::Ev;
use gato_deck::render::LiveOutcome;
use gato_deck::sources::hyprland::{Config, Monitor, SocketAt};
use gato_deck::sources::{SourceHub, SourceSpec};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

/// A short folder under the test temp base (socket paths are limited to 108 bytes).
fn sock_dir(tag: &str) -> TestDir {
    fresh_tmp(&format!("h{tag}"))
}

/// Wait for the reader to connect to the fake socket.
fn accept(listener: &UnixListener) -> UnixStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + WAIT;
    loop {
        match listener.accept() {
            Ok((s, _)) => return s,
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Err(e) => panic!("the reader never connected: {e}"),
        }
    }
}

/// Reader config for the fake socket. `bin`: a folder with a fake `hyprctl`; `None`: no
/// `hyprctl` at all (the real one is never run).
fn cfg(sock: &Path, bin: Option<&Path>) -> Config {
    Config {
        socket: SocketAt::Fixed(sock.to_path_buf()),
        path: bin.map_or_else(Default::default, |b| b.as_os_str().to_os_string()),
    }
}

/// A fake `hyprctl` in `<dir>/bin` that prints `json` and records its arguments in `<dir>/args`.
fn fake_hyprctl(dir: &Path, json: &str) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let tool = bin.join("hyprctl");
    std::fs::write(
        &tool,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nprintf '%s' '{json}'\n",
            dir.join("args").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn three_pages(web_apps: Value, other_apps: Value) -> String {
    json!({"version": 2, "decks": {SERIAL: {"pages": [
        {"name": "Home", "keys": {"0": {"use": "wintitle"}}},
        {"name": "Web", "apps": web_apps, "keys": {}},
        {"name": "Other", "apps": other_apps, "keys": {}},
    ]}}})
    .to_string()
}

/// A block whose key shows the focused window's title (through the shared reader).
fn title_block(blocks: &Path) {
    let dir = blocks.join("wintitle");
    std::fs::create_dir_all(&dir).unwrap();
    let block = json!({
        "schema": 1,
        "name": "wintitle",
        "description": "The focused window's title.",
        "controls": ["key"],
        "inputs": {},
        "state": {"use": "hyprland", "event": "activewindow", "field": "title"},
        "render": {"title": "{state.title}"},
        "on": {}
    });
    std::fs::write(dir.join("block.json"), block.to_string()).unwrap();
}

fn send(stream: &mut UnixStream, line: &str) {
    stream.write_all(format!("{line}\n").as_bytes()).unwrap();
}

fn is_page(page: usize) -> impl Fn(&Value) -> bool {
    move |v: &Value| v["ev"] == "page" && v["serial"] == SERIAL && v["page"] == page
}

fn page_source(source: &'static str) -> impl Fn(&Value) -> bool {
    move |v: &Value| {
        v["ev"] == "devices"
            && v["devices"].as_array().is_some_and(|d| {
                d.iter()
                    .any(|x| x["serial"] == SERIAL && x["pageSource"] == source)
            })
    }
}

#[test]
fn socket2_events_reach_the_daemon() {
    let dir = temp_dir("hypr-daemon");
    let sdir = sock_dir("d");
    let sock = sdir.join("s2");
    let listener = common::bind_socket(&sock);
    let config = json!({"version": 2, "decks": {SERIAL: {"pages": [
        {"name": "Home", "keys": {}},
        {"name": "Web", "apps": ["firefox"], "keys": {}},
        {"name": "Other", "keys": {}},
    ]}}})
    .to_string();
    let (handle, socket, _out, _inputs) = start_daemon_full(
        &dir,
        Kind::Mk2,
        Some(&config),
        &dir.join("blocks"),
        Some(cfg(&sock, None)),
    );
    let mut client = Client::connect(&socket);
    client.expect("deck attached", deck_connected);
    let mut hypr = accept(&listener);

    send(&mut hypr, "activewindow>>firefox,Mozilla Firefox");
    client.expect("the firefox page", is_page(1));
    client.expect("pageSource app", page_source("app"));

    // A page picked by hand wins over title changes of the same window.
    client.send(&format!(r#"{{"op":"page","serial":"{SERIAL}","page":2}}"#));
    client.expect("the page picked by hand", is_page(2));
    client.expect("pageSource manual", page_source("manual"));
    send(&mut hypr, "activewindow>>firefox,Another tab, with a comma");
    assert!(
        client.none_matching(Duration::from_millis(400), |v| v["ev"] == "page"),
        "a title change is not a focus change"
    );

    // A burst that ends where it began is no focus change.
    send(&mut hypr, "activewindow>>slack,Slack");
    send(&mut hypr, "activewindow>>firefox,Mozilla Firefox");
    assert!(
        client.none_matching(Duration::from_millis(400), |v| v["ev"] == "page"),
        "an alt-tab there and back keeps the hand pick"
    );

    // An unlinked app keeps the hand pick; firefox moves again; the empty workspace returns.
    send(&mut hypr, "activewindow>>slack,Slack");
    assert!(client.none_matching(Duration::from_millis(400), |v| v["ev"] == "page"));
    send(&mut hypr, "activewindow>>firefox,Mozilla Firefox");
    client.expect("the firefox page again", is_page(1));
    send(&mut hypr, "activewindow>>,");
    client.expect("back to the hand pick", is_page(2));

    handle.stop();
    let _ = std::fs::remove_dir_all(&sdir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn one_reader_feeds_focus_and_hyprland_sources() {
    let sdir = sock_dir("s");
    let sock = sdir.join("s2");
    let listener = common::bind_socket(&sock);
    let (tx, rx) = channel();
    let mut hub = SourceHub::new(tx.clone());
    hub.set_hyprland(Monitor::start(cfg(&sock, None), tx));
    let spec = |params: Value| SourceSpec {
        behavior: "hyprland".into(),
        params: params.as_object().unwrap().clone(),
        dir: None,
        env: Vec::new(),
        hosts: Vec::new(),
        inputs: BTreeMap::new(),
    };
    let class = spec(json!({"event": "activewindow", "field": "class"}));
    let ws = spec(json!({"event": "workspacev2"}));
    let keys = [class.key(), ws.key()];
    hub.want(
        HashSet::from(keys.clone()),
        HashMap::from([(keys[0].clone(), class), (keys[1].clone(), ws)]),
    );
    let mut hypr = accept(&listener);
    send(&mut hypr, "activewindow>>firefox,Mozilla Firefox");
    send(&mut hypr, "activewindow>>firefox,Title change");
    send(&mut hypr, "workspacev2>>3,web, mail");
    send(&mut hypr, "openwindow>>a,1,b,c");

    let mut focus = Vec::new();
    let mut states: Vec<(usize, Value)> = Vec::new();
    let deadline = Instant::now() + WAIT;
    while states.len() < 2 && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Ev::Focus { class }) => focus.push(class),
            Ok(Ev::Source {
                key,
                outcome: LiveOutcome::Ok(r),
            }) => {
                let i = keys.iter().position(|k| *k == key).unwrap();
                states.push((i, r.data.unwrap()));
            }
            Ok(Ev::Source { outcome, .. }) => panic!("source failed: {outcome:?}"),
            _ => {}
        }
    }
    // Late events (none expected): a title change must not resend the class-only state.
    while let Ok(ev) = rx.recv_timeout(Duration::from_millis(300)) {
        match ev {
            Ev::Focus { class } => focus.push(class),
            Ev::Source {
                key,
                outcome: LiveOutcome::Ok(r),
            } => {
                let i = keys.iter().position(|k| *k == key).unwrap();
                states.push((i, r.data.unwrap()));
            }
            _ => {}
        }
    }
    assert_eq!(focus, vec!["firefox"], "one focus event per class change");
    assert_eq!(
        states,
        vec![
            (0, json!({"class": "firefox", "value": "firefox"})),
            (1, json!({"workspace": "web, mail"})),
        ]
    );
    drop(hub);
    let _ = std::fs::remove_dir_all(&sdir);
}

#[test]
fn hyprland_sources_fail_without_a_socket() {
    let (tx, rx) = channel();
    let mut hub = SourceHub::new(tx);
    let spec = SourceSpec {
        behavior: "hyprland".into(),
        params: json!({"event": "activewindow"})
            .as_object()
            .unwrap()
            .clone(),
        dir: None,
        env: Vec::new(),
        hosts: Vec::new(),
        inputs: BTreeMap::new(),
    };
    let key = spec.key();
    hub.want(HashSet::from([key.clone()]), HashMap::from([(key, spec)]));
    match rx.recv_timeout(WAIT) {
        Ok(Ev::Source {
            outcome: LiveOutcome::Failed(msg),
            ..
        }) => {
            assert!(msg.contains("Hyprland"), "{msg}")
        }
        _ => panic!("expected a failure"),
    }
}

#[test]
fn a_hand_pick_beats_a_focus_change_still_settling() {
    // A key that focuses a linked app and then pages: the focus is still settling when the
    // page op lands. The title key redraws from the same reader thread right after it sends the
    // focus, so once the key image changes the focus is already in the daemon's debounce.
    let dir = temp_dir("hypr-settle");
    let blocks = dir.join("blocks");
    title_block(&blocks);
    let sdir = sock_dir("p");
    let sock = sdir.join("s2");
    let listener = common::bind_socket(&sock);
    let (handle, socket, out, _inputs) = start_daemon_full(
        &dir,
        Kind::Mk2,
        Some(&three_pages(json!(["firefox"]), json!([]))),
        &blocks,
        Some(cfg(&sock, None)),
    );
    let mut client = Client::connect(&socket);
    client.expect("deck attached", deck_connected);
    let mut hypr = accept(&listener);
    send(&mut hypr, "activewindow>>slack,Slack one");
    let key = out.join("key-00.png");
    let image = || std::fs::read(&key).unwrap_or_default();
    wait_until("the title key", || !image().is_empty());
    // Let the slack focus settle (unlinked: stays on page 0).
    assert!(client.none_matching(Duration::from_millis(300), |v| v["ev"] == "page"));
    let before = image();
    send(&mut hypr, "activewindow>>firefox,Mozilla Firefox");
    let deadline = Instant::now() + WAIT;
    while image() == before {
        assert!(Instant::now() < deadline, "the title key never redrew");
        thread::sleep(Duration::from_millis(2));
    }
    client.send(&format!(r#"{{"op":"page","serial":"{SERIAL}","page":2}}"#));
    client.expect("the page picked by hand", is_page(2));
    assert!(
        client.none_matching(Duration::from_millis(400), |v| v["ev"] == "page"),
        "the older focus change does not undo the pick"
    );
    handle.stop();
    let _ = std::fs::remove_dir_all(&sdir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_focused_app_applies_at_startup() {
    let dir = temp_dir("hypr-start");
    let bin = fake_hyprctl(&dir, r#"{"class": "Firefox", "title": "Start, page"}"#);
    let sdir = sock_dir("t");
    let sock = sdir.join("s2");
    let listener = common::bind_socket(&sock);
    let (handle, socket, _out, _inputs) = start_daemon_full(
        &dir,
        Kind::Mk2,
        Some(&three_pages(json!(["firefox"]), json!([]))),
        &dir.join("blocks"),
        Some(cfg(&sock, Some(&bin))),
    );
    let mut client = Client::connect(&socket);
    let _hypr = accept(&listener);
    client.expect("the focused app's page, with no event sent", is_page(1));
    client.expect("pageSource app", page_source("app"));
    let args = std::fs::read_to_string(dir.join("args")).unwrap();
    let instance = sdir.file_name().unwrap().to_str().unwrap();
    assert_eq!(args.trim(), format!("-i {instance} -j activewindow"));
    handle.stop();
    let _ = std::fs::remove_dir_all(&sdir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_reload_applies_the_focus_to_the_new_apps() {
    let dir = temp_dir("hypr-reload");
    let bin = fake_hyprctl(&dir, r#"{"class": "slack", "title": "Slack"}"#);
    let sdir = sock_dir("r");
    let sock = sdir.join("s2");
    let listener = common::bind_socket(&sock);
    let (handle, socket, _out, _inputs) = start_daemon_full(
        &dir,
        Kind::Mk2,
        Some(&three_pages(json!(["firefox"]), json!([]))),
        &dir.join("blocks"),
        Some(cfg(&sock, Some(&bin))),
    );
    let mut client = Client::connect(&socket);
    client.expect("deck attached", deck_connected);
    let mut hypr = accept(&listener);
    // slack is focused but unlinked: page 0.
    assert!(client.none_matching(Duration::from_millis(300), |v| v["ev"] == "page"));
    let deck_json = dir.join("cfg").join("deck.json");
    let reload = |client: &mut Client, text: String| {
        std::fs::write(&deck_json, text).unwrap();
        client.send(r#"{"op":"reload"}"#);
    };
    reload(
        &mut client,
        three_pages(json!(["firefox"]), json!(["Slack"])),
    );
    client.expect("slack's new page", is_page(2));
    client.expect("pageSource app", page_source("app"));

    // A reload that drops the page resets to 0, and pageSource follows.
    let one_page =
        json!({"version": 2, "decks": {SERIAL: {"pages": [{"name": "Home", "keys": {}}]}}});
    reload(&mut client, one_page.to_string());
    client.expect("pageSource manual after the reset", |v| {
        page_source("manual")(v)
            && v["devices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["serial"] == SERIAL && d["page"] == 0)
    });

    // A hand pick for the focused app stays in force across a reload.
    reload(
        &mut client,
        three_pages(json!(["firefox"]), json!(["Slack"])),
    );
    client.expect("slack's page again", is_page(2));
    client.send(&format!(r#"{{"op":"page","serial":"{SERIAL}","page":1}}"#));
    client.expect("the page picked by hand", is_page(1));
    reload(&mut client, three_pages(json!([]), json!(["slack"])));
    assert!(
        client.none_matching(Duration::from_millis(400), |v| v["ev"] == "page"),
        "the hand pick stays"
    );
    // firefox is unlinked now: it leaves the deck on the hand pick.
    send(&mut hypr, "activewindow>>firefox,Mozilla Firefox");
    assert!(client.none_matching(Duration::from_millis(400), |v| v["ev"] == "page"));
    handle.stop();
    let _ = std::fs::remove_dir_all(&sdir);
    let _ = std::fs::remove_dir_all(&dir);
}
