//! `gato set`, `gato unset` and `gato page`: edits of deck.json, against temp folders and a fake
//! daemon socket served from the test thread. Never the real daemon, socket or config.

mod common;

use common::{fresh_tmp, gato_command, run_gato};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A sandbox home under the test temp base, removed when the test ends so the symlinks and
/// sockets these tests make are never left behind.
struct Tmp(common::TestDir);

impl Tmp {
    fn new() -> Tmp {
        Tmp(fresh_tmp("e"))
    }
}

impl std::ops::Deref for Tmp {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures")
}

/// The default deck.json for a sandbox `home` (`$XDG_CONFIG_HOME/omarchy/gato/deck.json`).
fn deck_path(home: &Path) -> PathBuf {
    home.join("config/omarchy/gato/deck.json")
}

fn blocks_dir(home: &Path) -> PathBuf {
    home.join("config/omarchy/gato/blocks")
}

fn socket_path(home: &Path) -> PathBuf {
    home.join("run/gato/deck.sock")
}

fn gato(home: &Path, args: &[&str]) -> (i32, String, String) {
    run_gato(gato_command(home, "").args(args))
}

/// The editor's format: `JSON.stringify(data, null, 2)` plus a newline.
fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap() + "\n"
}

fn write_deck(home: &Path, v: &Value) -> String {
    let p = deck_path(home);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let text = pretty(v);
    std::fs::write(&p, &text).unwrap();
    text
}

fn read_deck(home: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(deck_path(home)).unwrap()).unwrap()
}

fn install_block(home: &Path, name: &str) {
    let to = blocks_dir(home).join(name);
    std::fs::create_dir_all(&to).unwrap();
    for f in std::fs::read_dir(fixtures().join("blocks").join(name)).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
    }
}

fn write_block(home: &Path, name: &str, body: &str) {
    let dir = blocks_dir(home).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("block.json"), body).unwrap();
}

/// The editor-shaped v1 fixture with a `handBack` key, as the editor would write it.
fn user_like() -> Value {
    let text = std::fs::read_to_string(fixtures().join("deck-v1/user-like.json")).unwrap();
    let mut v: Value = serde_json::from_str(&text).unwrap();
    v["handBack"] = json!("streamdeck --no-ui");
    v
}

/// A small v1 deck: one Mk2 deck `S1` with two pages.
fn small_v1() -> Value {
    json!({
        "version": 1,
        "decks": {
            "S1": {
                "name": "Desk",
                "model": "Mk2",
                "pages": [
                    {"name": "Home", "keys": {
                        "0": {"label": "Next", "action": {"type": "page", "to": 2}},
                        "1": {"label": "One", "action": {"type": "command", "run": "echo one"}},
                        "5": {"label": "Five", "action": {"type": "command", "run": "echo five"}},
                        "9": {"label": "Nine"}
                    }, "dials": {}, "strip": {}, "pedals": {}},
                    {"name": "Work", "keys": {
                        "0": {"label": "Back", "action": {"type": "page", "to": 0}}
                    }, "dials": {}, "strip": {}, "pedals": {}},
                    {"name": "Media", "keys": {
                        "0": {"label": "Home", "action": {"type": "page", "to": 0}},
                        "1": {"label": "Prev", "action": {"type": "page", "to": 1}}
                    }, "dials": {}, "strip": {}, "pedals": {}}
                ]
            }
        }
    })
}

/// Every node of `before` outside `changed` (JSON pointers) serialises the same in `after`, and
/// object keys keep their order.
fn same_elsewhere(before: &Value, after: &Value, changed: &[&str]) {
    fn walk(a: &Value, b: &Value, at: &str, changed: &[&str]) {
        if changed.contains(&at) {
            return;
        }
        let ancestor = changed.iter().any(|c| c.starts_with(&format!("{at}/")));
        if !ancestor {
            assert_eq!(pretty(a), pretty(b), "{at} changed");
            return;
        }
        match (a, b) {
            (Value::Object(x), Value::Object(y)) => {
                let kx: Vec<&String> = x
                    .keys()
                    .filter(|k| !changed.contains(&format!("{at}/{k}").as_str()))
                    .collect();
                let ky: Vec<&String> = y
                    .keys()
                    .filter(|k| !changed.contains(&format!("{at}/{k}").as_str()))
                    .collect();
                assert_eq!(kx, ky, "key order under {at}");
                for k in kx {
                    walk(&x[k], &y[k], &format!("{at}/{k}"), changed);
                }
            }
            (Value::Array(x), Value::Array(y)) => {
                assert_eq!(x.len(), y.len(), "{at} length");
                for (i, (p, q)) in x.iter().zip(y).enumerate() {
                    walk(p, q, &format!("{at}/{i}"), changed);
                }
            }
            _ => panic!("{at}: shape changed"),
        }
    }
    walk(before, after, "", changed);
}

/// A fake daemon on `socket`: answers `hello`, `devices` and `palette` with the given events.
fn fake_daemon(socket: &Path, hello: Value, devices: Value) {
    let listener = common::bind_socket(socket);
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { return };
            let hello = hello.clone();
            let devices = devices.clone();
            std::thread::spawn(move || {
                let mut w = conn.try_clone().unwrap();
                let _ = writeln!(w, "{hello}");
                for line in BufReader::new(conn).lines() {
                    let Ok(line) = line else { return };
                    let op: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                    let reply = match op["op"].as_str() {
                        Some("hello") => hello.clone(),
                        Some("devices") => json!({"ev": "devices", "devices": devices}),
                        Some("palette") => json!({"ev": "palette", "palette": {
                            "background": "#000000", "foreground": "#ffffff", "accent": "#ff0000",
                            "muted": "#808080", "urgent": "#00ff00"}}),
                        _ => json!({"ev": "error", "code": "bad-request", "message": "?"}),
                    };
                    if writeln!(w, "{reply}").is_err() {
                        return;
                    }
                }
            });
        }
    });
}

fn hello_v2() -> Value {
    json!({"ev": "hello", "version": 1, "daemon": "0.2.1", "caps": ["v2"]})
}

fn hello_v1() -> Value {
    json!({"ev": "hello", "version": 1, "daemon": "0.2.1"})
}

fn fake_mk2() -> Value {
    json!([{"serial": "FAKE0001", "kind": "Mk2", "connected": true, "name": null}])
}

#[test]
fn set_places_block_and_keeps_rest() {
    let home = Tmp::new();
    install_block(&home, "github-ci");
    let mut before = user_like();
    // A free index below existing ones, so the new key must land in numeric order.
    before["decks"]["FAKE0001"]["pages"][2]["keys"]
        .as_object_mut()
        .unwrap()
        .shift_remove("3");
    let original = write_deck(&home, &before);

    let (code, out, err) = gato(
        &home,
        &[
            "set",
            "5",
            "github-ci",
            "--with",
            "repo=a/b",
            "--model",
            "Mk2",
        ],
    );
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("upgrading deck.json to version 2"),
        "{out}{err}"
    );
    let after = read_deck(&home);
    assert_eq!(after["version"], 2);
    assert_eq!(
        after["decks"]["FAKE0001"]["pages"][0]["keys"]["5"],
        json!({"use": "github-ci", "with": {"repo": "a/b"}})
    );
    assert_eq!(after["handBack"], "streamdeck --no-ui");
    same_elsewhere(
        &before,
        &after,
        &["/version", "/decks/FAKE0001/pages/0/keys/5"],
    );
    // The backup is the file as it was.
    let bak = deck_path(&home).with_file_name("deck.json.bak-gato");
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), original);
    let mode = std::fs::metadata(deck_path(&home))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    let (code, out, err) = gato(
        &home,
        &[
            "set", "3", "--page", "Controls", "--label", "Hi", "--run", "echo hi", "--model", "Mk2",
        ],
    );
    assert_eq!(code, 0, "{out}{err}");
    let text = std::fs::read_to_string(deck_path(&home)).unwrap();
    let after: Value = serde_json::from_str(&text).unwrap();
    let keys: Vec<&String> = after["decks"]["FAKE0001"]["pages"][2]["keys"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    let want: Vec<String> = (0..15).map(|i| i.to_string()).collect();
    assert_eq!(keys, want.iter().collect::<Vec<_>>(), "numeric key order");
    assert_eq!(
        after["decks"]["FAKE0001"]["pages"][2]["keys"]["3"],
        json!({"label": "Hi", "action": {"type": "command", "run": "echo hi"}})
    );
    // Written in the editor's format, so an editor load+save changes nothing.
    assert_eq!(text, pretty(&after));

    // tests/deck.test.js runs DeckModel.validateDocument on this exact output.
    let fixture = fixtures().join("deck-v2/gato-set-output.json");
    if std::env::var_os("GATO_UPDATE_FIXTURES").is_some() {
        std::fs::write(&fixture, &text).unwrap();
    }
    assert_eq!(
        std::fs::read_to_string(&fixture).unwrap(),
        text,
        "the checked-in fixture is this test's output (GATO_UPDATE_FIXTURES=1 to refresh)"
    );
}

#[test]
fn set_inline_stays_v1() {
    let home = Tmp::new();
    let before = small_v1();
    write_deck(&home, &before);
    let (code, out, err) = gato(&home, &["set", "2", "--label", "Hi", "--run", "echo hi"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(!out.contains("upgrading"), "{out}");
    let after = read_deck(&home);
    assert_eq!(after["version"], 1);
    assert_eq!(
        after["decks"]["S1"]["pages"][0]["keys"]["2"],
        json!({"label": "Hi", "action": {"type": "command", "run": "echo hi"}})
    );
    let keys: Vec<&String> = after["decks"]["S1"]["pages"][0]["keys"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(keys, ["0", "1", "2", "5", "9"]);
    same_elsewhere(&before, &after, &["/decks/S1/pages/0/keys/2"]);
    // The summary and the diff name the control.
    assert!(out.contains("key:2"), "{out}");
    assert!(out.lines().any(|l| l.starts_with('+')), "{out}");
}

#[test]
fn dry_run_writes_nothing() {
    let home = Tmp::new();
    install_block(&home, "clock");
    let text = write_deck(&home, &small_v1());
    let (code, out, err) = gato(&home, &["set", "5", "clock", "--dry-run"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("upgrading deck.json to version 2"), "{out}");
    assert!(
        out.contains("\"use\":\"clock\""),
        "the diff shows the new key: {out}"
    );
    assert_eq!(std::fs::read_to_string(deck_path(&home)).unwrap(), text);
    assert!(!deck_path(&home)
        .with_file_name("deck.json.bak-gato")
        .exists());
}

#[test]
fn unset_clears() {
    let home = Tmp::new();
    let before = small_v1();
    write_deck(&home, &before);
    let (code, out, err) = gato(&home, &["unset", "key:1"]);
    assert_eq!(code, 0, "{out}{err}");
    let after = read_deck(&home);
    let keys: Vec<&String> = after["decks"]["S1"]["pages"][0]["keys"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(keys, ["0", "5", "9"], "the other keys keep their order");
    same_elsewhere(&before, &after, &["/decks/S1/pages/0/keys/1"]);
    // Clearing an empty control is not an error and writes nothing.
    let text = std::fs::read_to_string(deck_path(&home)).unwrap();
    let (code, out, _) = gato(&home, &["unset", "1"]);
    assert_eq!(code, 0);
    assert!(out.contains("nothing to change"), "{out}");
    assert_eq!(std::fs::read_to_string(deck_path(&home)).unwrap(), text);
}

#[test]
fn page_edits_round_trip() {
    let home = Tmp::new();
    write_deck(&home, &small_v1());

    let (code, out, err) = gato(&home, &["page", "add", "Games"]);
    assert_eq!(code, 0, "{out}{err}");
    let d = read_deck(&home);
    assert_eq!(d["version"], 1);
    assert_eq!(
        d["decks"]["S1"]["pages"][3],
        json!({"name": "Games", "keys": {}, "dials": {}, "strip": {}, "pedals": {}})
    );
    assert_eq!(
        gato(&home, &["page", "add", "Games"]).0,
        3,
        "duplicate name"
    );

    let (code, out, err) = gato(&home, &["page", "rename", "Games", "Play"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(read_deck(&home)["decks"]["S1"]["pages"][3]["name"], "Play");

    let (code, out, err) = gato(&home, &["page", "apps", "3", "Steam", " steam", "Lutris"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("upgrading deck.json to version 2"), "{out}");
    let d = read_deck(&home);
    assert_eq!(d["version"], 2);
    assert_eq!(
        d["decks"]["S1"]["pages"][3]["apps"],
        json!(["steam", "lutris"])
    );

    let (code, out, err) = gato(&home, &["page", "apps", "Play"]);
    assert_eq!(code, 0, "{out}{err}");
    let d = read_deck(&home);
    assert!(
        d["decks"]["S1"]["pages"][3].get("apps").is_none(),
        "cleared"
    );
    assert_eq!(d["version"], 2, "never downgraded");

    // Removing page 1 moves page actions like the editor's deletePage: to 1 stays 1 (now the next
    // page), to 2 -> 1.
    let (code, out, err) = gato(&home, &["page", "remove", "Work"]);
    assert_eq!(code, 0, "{out}{err}");
    let d = read_deck(&home);
    let pages = d["decks"]["S1"]["pages"].as_array().unwrap();
    let names: Vec<&str> = pages.iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Home", "Media", "Play"]);
    assert_eq!(pages[0]["keys"]["0"]["action"]["to"], 1);
    assert_eq!(pages[1]["keys"]["0"]["action"]["to"], 0);
    assert_eq!(pages[1]["keys"]["1"]["action"]["to"], 1);

    assert_eq!(gato(&home, &["page", "remove", "Nope"]).0, 4);
    for p in ["Play", "Media"] {
        assert_eq!(gato(&home, &["page", "remove", p]).0, 0);
    }
    let (code, _, err) = gato(&home, &["page", "remove", "Home"]);
    assert_eq!(code, 3, "the last page stays: {err}");
}

#[test]
fn symlinked_deck_json_stays_a_link() {
    let home = Tmp::new();
    let real = home.join("dotfiles/deck.json");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, pretty(&small_v1())).unwrap();
    let link = deck_path(&home);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let (code, out, err) = gato(&home, &["set", "3", "--label", "L", "--run", "true"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(std::fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
    let target: Value = serde_json::from_str(&std::fs::read_to_string(&real).unwrap()).unwrap();
    assert_eq!(target["decks"]["S1"]["pages"][0]["keys"]["3"]["label"], "L");
    assert!(
        link.with_file_name("deck.json.lock").exists(),
        "the lock sits next to the configured path"
    );
}

#[test]
fn invalid_before_is_refused() {
    let home = Tmp::new();
    let mut bad = small_v1();
    bad["decks"]["S1"]["brightness"] = json!(500);
    let text = write_deck(&home, &bad);
    let (code, out, err) = gato(&home, &["set", "3", "--label", "L", "--run", "true"]);
    assert_eq!(code, 1, "{out}{err}");
    assert!(err.contains("brightness"), "{err}");
    assert_eq!(std::fs::read_to_string(deck_path(&home)).unwrap(), text);

    std::fs::write(deck_path(&home), "{ not json").unwrap();
    let (code, _, _) = gato(&home, &["unset", "1", "--model", "Mk2"]);
    assert_eq!(code, 1);
    assert_eq!(
        std::fs::read_to_string(deck_path(&home)).unwrap(),
        "{ not json"
    );
}

#[test]
fn refs_outside_the_layout_are_refused_naming_it() {
    let home = Tmp::new();
    let text = write_deck(&home, &small_v1());
    for r in ["key:15", "15", "dial:0", "key:3,0"] {
        let (code, _, err) = gato(&home, &["set", r, "--label", "x", "--run", "true"]);
        assert_eq!(code, 2, "{r}: {err}");
        assert!(err.contains("Mk2"), "{r}: names the layout: {err}");
    }
    assert_eq!(std::fs::read_to_string(deck_path(&home)).unwrap(), text);
}

#[test]
fn with_inputs_mirror_check_inputs() {
    let home = Tmp::new();
    for b in ["github-ci", "volume", "http-json", "clock"] {
        install_block(&home, b);
    }
    write_block(
        &home,
        "flag",
        r#"{"schema":1,"name":"flag","description":"d","controls":["key"],
            "inputs":{"on":{"type":"bool","default":false}},"render":{"title":"x"}}"#,
    );
    let mut deck = small_v1();
    deck["version"] = json!(2);
    let text = write_deck(&home, &deck);
    let refused = |args: &[&str], msg: &str| {
        let (code, out, err) = gato(&home, args);
        assert_eq!(code, 1, "{args:?}: {out}{err}");
        assert!(err.contains(msg), "{args:?}: wanted {msg:?} in {err}");
        assert_eq!(std::fs::read_to_string(deck_path(&home)).unwrap(), text);
    };
    refused(
        &[
            "set",
            "5",
            "github-ci",
            "--with",
            "repo=a/b",
            "--with",
            "nope=1",
        ],
        "block 'github-ci' has no input 'nope'",
    );
    refused(
        &["set", "5", "github-ci"],
        "block 'github-ci' needs input 'repo'",
    );
    refused(
        &["set", "5", "volume", "--with", "step=lots"],
        "block 'volume' input 'step': expected a number, got \"lots\"",
    );
    refused(
        &["set", "5", "volume", "--with", "target=both"],
        "block 'volume' input 'target': expected one of sink, source, got \"both\"",
    );
    refused(
        &["set", "5", "flag", "--with", "on=maybe"],
        "block 'flag' input 'on': expected true or false, got \"maybe\"",
    );
    assert_eq!(
        gato(&home, &["set", "5", "github-ci", "--with", "repo"]).0,
        2,
        "k=v"
    );

    let ok = |args: &[&str]| {
        let (code, out, err) = gato(&home, args);
        assert_eq!(code, 0, "{args:?}: {out}{err}");
        read_deck(&home)["decks"]["S1"]["pages"][0]["keys"]["5"].clone()
    };
    assert_eq!(
        ok(&[
            "set",
            "5",
            "volume",
            "--with",
            "step=10",
            "--with",
            "target=source"
        ])["with"],
        json!({"step": 10, "target": "source"})
    );
    assert_eq!(
        ok(&["set", "5", "volume", "--with", "step=2.5"])["with"],
        json!({"step": 2.5})
    );
    assert_eq!(
        ok(&["set", "5", "flag", "--with", "on=true"])["with"],
        json!({"on": true})
    );
    assert_eq!(
        ok(&["set", "5", "http-json", "--with", "token=secret:x"])["with"],
        json!({"token": "secret:x"})
    );
    // A string input keeps digits as text; no `with` when none is given.
    assert_eq!(
        ok(&["set", "5", "github-ci", "--with", "repo=123"])["with"],
        json!({"repo": "123"})
    );
    assert_eq!(ok(&["set", "5", "clock"]), json!({"use": "clock"}));
    let node = ok(&[
        "set",
        "5",
        "clock",
        "--label",
        "Time",
        "--on",
        r#"hold={"type":"back"}"#,
    ]);
    assert_eq!(
        node,
        json!({"use": "clock", "label": "Time", "on": {"hold": {"type": "back"}}})
    );
    let (code, _, err) = gato(
        &home,
        &["set", "5", "clock", "--on", "cw={\"type\":\"back\"}"],
    );
    assert_eq!(code, 1, "cw is not a key input: {err}");
    assert_eq!(
        gato(&home, &["set", "5", "clock", "--on", "hold=nope"]).0,
        2
    );
}

#[test]
fn block_not_installed_or_for_another_control_is_refused() {
    let home = Tmp::new();
    install_block(&home, "github-ci");
    let mut deck = small_v1();
    deck["decks"]["P1"] = json!({"model": "Plus", "pages": [{"name": "Home"}]});
    let text = write_deck(&home, &deck);
    let (code, _, err) = gato(&home, &["set", "5", "nope", "--deck", "S1"]);
    assert_eq!(code, 4, "{err}");
    assert!(err.contains("gato add nope"), "{err}");
    let (code, _, err) = gato(
        &home,
        &[
            "set",
            "dial:0",
            "github-ci",
            "--with",
            "repo=a/b",
            "--deck",
            "P1",
        ],
    );
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("dial"), "{err}");
    let (code, _, err) = gato(&home, &["set", "5", "--label", "x", "--run", "true"]);
    assert_eq!(code, 2, "several decks need --deck: {err}");
    assert_eq!(std::fs::read_to_string(deck_path(&home)).unwrap(), text);
}

#[test]
fn upgrade_escapes_v1_braces_like_the_editor() {
    let home = Tmp::new();
    install_block(&home, "clock");
    let mut deck = small_v1();
    deck["decks"]["S1"]["pages"][0]["keys"]["1"] = json!({
        "label": "Awk",
        "action": {"type": "command", "run": "awk '{print $1}'"},
        "source": {"run": "echo {x}", "every": 5}
    });
    deck["decks"]["S1"]["pages"][0]["keys"]["9"] =
        json!({"action": {"type": "hotkey", "keys": "SUPER, M"}});
    write_deck(&home, &deck);
    let (code, out, err) = gato(&home, &["set", "5", "clock"]);
    assert_eq!(code, 0, "{out}{err}");
    let d = read_deck(&home);
    let k = &d["decks"]["S1"]["pages"][0]["keys"];
    assert_eq!(k["1"]["action"]["run"], "awk '{{print $1}'");
    assert_eq!(k["1"]["source"]["run"], "echo {{x}");
    assert_eq!(k["9"]["action"]["keys"], "SUPER, M");
    // And the result is a valid v2 deck by the daemon's own check.
    let (code, out, err) = gato(&home, &["check", deck_path(&home).to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
}

#[test]
fn no_deck_json_uses_the_daemon_or_needs_deck_and_model() {
    let home = Tmp::new();
    let (code, _, err) = gato(&home, &["set", "0", "--label", "Hi", "--run", "true"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("--model"), "{err}");
    assert!(!deck_path(&home).exists());

    let (code, out, err) = gato(
        &home,
        &[
            "set", "0", "--label", "Hi", "--run", "true", "--deck", "S9", "--model", "mk2",
        ],
    );
    assert_eq!(code, 0, "{out}{err}");
    let d = read_deck(&home);
    assert_eq!(d["version"], 1);
    assert_eq!(d["decks"]["S9"]["model"], "Mk2", "normalised kind name");
    assert_eq!(d["decks"]["S9"]["pages"][0]["keys"]["0"]["label"], "Hi");

    let home = Tmp::new();
    fake_daemon(&socket_path(&home), hello_v2(), fake_mk2());
    let (code, out, err) = gato(&home, &["set", "14", "--label", "Hi", "--run", "true"]);
    assert_eq!(code, 0, "{out}{err}");
    let d = read_deck(&home);
    assert_eq!(d["decks"]["FAKE0001"]["model"], "Mk2");
    assert_eq!(
        d["decks"]["FAKE0001"]["pages"][0]["keys"]["14"]["label"],
        "Hi"
    );
    let (code, _, err) = gato(&home, &["set", "15", "--label", "Hi", "--run", "true"]);
    assert_eq!(code, 2, "{err}");
}

#[test]
fn refuses_v2_for_v1_daemon() {
    let home = Tmp::new();
    install_block(&home, "clock");
    let text = write_deck(&home, &small_v1());
    fake_daemon(&socket_path(&home), hello_v1(), fake_mk2());
    let (code, out, err) = gato(&home, &["set", "5", "clock"]);
    assert_eq!(code, 3, "{out}{err}");
    assert!(err.contains("--force"), "{err}");
    assert_eq!(std::fs::read_to_string(deck_path(&home)).unwrap(), text);
    // A v1 edit is fine for that daemon.
    let (code, out, err) = gato(&home, &["set", "3", "--label", "x", "--run", "true"]);
    assert_eq!(code, 0, "{out}{err}");
    let (code, out, err) = gato(&home, &["set", "5", "clock", "--force"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(read_deck(&home)["version"], 2);
}

#[test]
fn no_daemon_writes_v2_and_warns() {
    let home = Tmp::new();
    install_block(&home, "clock");
    write_deck(&home, &small_v1());
    let (code, out, err) = gato(&home, &["set", "5", "clock"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.contains("daemon"), "warns: {err}");
}

fn hold_lock(home: &Path) -> std::fs::File {
    use std::os::fd::AsRawFd;
    let p = deck_path(home).with_file_name("deck.json.lock");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(p)
        .unwrap();
    assert_eq!(unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) }, 0);
    f
}

#[test]
fn lock_serialises_writers() {
    let home = Tmp::new();
    write_deck(&home, &small_v1());
    let lock = hold_lock(&home);
    let mut child = gato_command(&home, "")
        .args(["set", "3", "--label", "L", "--run", "true"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(800));
    assert!(
        child.try_wait().unwrap().is_none(),
        "gato waits for the lock"
    );
    assert!(read_deck(&home)["decks"]["S1"]["pages"][0]["keys"]
        .get("3")
        .is_none());
    // The shell's writer saves while it holds the lock; gato must read only after it gets it.
    let mut shell = small_v1();
    shell["decks"]["S1"]["pages"][0]["keys"]["9"]["label"] = json!("from the editor");
    write_deck(&home, &shell);
    drop(lock);
    let status = child.wait().unwrap();
    assert!(status.success());
    let keys = &read_deck(&home)["decks"]["S1"]["pages"][0]["keys"];
    assert_eq!(keys["3"]["label"], "L");
    assert_eq!(
        keys["9"]["label"], "from the editor",
        "neither write is lost"
    );
}

#[test]
fn lock_held_too_long_is_a_conflict() {
    let home = Tmp::new();
    let text = write_deck(&home, &small_v1());
    let _lock = hold_lock(&home);
    let started = Instant::now();
    let (code, _, err) = gato(&home, &["set", "3", "--label", "L", "--run", "true"]);
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("deck.json is locked"), "{err}");
    assert!(started.elapsed() >= Duration::from_secs(5));
    assert!(started.elapsed() < Duration::from_secs(9));
    assert_eq!(std::fs::read_to_string(deck_path(&home)).unwrap(), text);
}

#[test]
fn json_mode_prints_one_document() {
    let home = Tmp::new();
    install_block(&home, "clock");
    write_deck(&home, &small_v1());
    let (code, out, err) = gato(&home, &["--json", "set", "5", "clock"]);
    assert_eq!(code, 0, "{out}{err}");
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["upgraded"], true);
    assert_eq!(v["written"], true);
    assert!(
        v["changes"].as_array().is_some_and(|c| !c.is_empty()),
        "{v}"
    );
    let (code, out, _) = gato(&home, &["--json", "set", "5", "nope"]);
    assert_eq!(code, 4);
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["error"]["code"], "not-found");
}

/// Nothing a deck.json or a command line carries can drive the terminal from human output.
fn assert_inert(text: &str) {
    for c in text.chars() {
        let bad = (c.is_control() && c != '\n' && c != '\t')
            || c == '\u{202e}'
            || ('\u{80}'..='\u{9f}').contains(&c);
        assert!(!bad, "raw U+{:04X} in {text:?}", c as u32);
    }
}

#[test]
fn human_show_and_set_output_escape_untrusted_text() {
    let home = Tmp::new();
    let evil = "\u{1b}]0;PWN\u{7}x\u{202e}y\u{9b}z";
    let mut deck = small_v1();
    deck["decks"]["S1"]["name"] = json!(evil);
    deck["decks"]["S1"]["pages"][0]["name"] = json!(evil);
    deck["decks"]["S1"]["pages"][0]["keys"]["1"]["label"] = json!(evil);
    deck["decks"]["S1"]["pages"][0]["keys"]["1"]["action"]["run"] = json!(evil);
    write_deck(&home, &deck);
    let (code, out, err) = gato(&home, &["show"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_inert(&out);
    assert!(out.contains("\\u{1b}]0;PWN"), "{out}");
    assert!(out.contains("\\u{202e}"), "{out}");
    let (code, out, err) = gato(&home, &["set", "2", "--label", evil, "--run", evil]);
    assert_eq!(code, 0, "{out}{err}");
    assert_inert(&out);
    assert_inert(&err);
    assert!(out.contains("\\u202e"), "diff shows the escape: {out}");
    // The edit itself stored the text unchanged.
    let after = read_deck(&home);
    assert_eq!(after["decks"]["S1"]["pages"][0]["keys"]["2"]["label"], evil);
}

#[test]
fn edit_errors_do_not_forge_lines_from_serials_or_page_names() {
    let home = Tmp::new();
    write_deck(
        &home,
        &json!({"version": 1, "decks": {
            "S\nok    /forged/serial": {"pages": [{"name": "P\nok    /forged/page", "keys": {}}]},
            "T\nok    /forged/other": {"pages": []}
        }}),
    );
    for args in [
        vec!["set", "0", "--label", "x"],
        vec![
            "set",
            "0",
            "--page",
            "nope",
            "--deck",
            "S\nok    /forged/serial",
        ],
        vec![
            "page",
            "remove",
            "nope",
            "--deck",
            "S\nok    /forged/serial",
        ],
        vec!["page", "add", "X", "--deck", "Z\nok    /forged/new"],
    ] {
        let (code, out, err) = gato(&home, &args);
        assert_ne!(code, 0, "{args:?}: {out}{err}");
        for text in [&out, &err] {
            assert!(
                !text
                    .lines()
                    .any(|l| l.starts_with("ok") && l.contains("/forged")),
                "{args:?}: forged line in {text:?}"
            );
        }
    }
}
