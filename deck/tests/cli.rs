//! The `gato` command line: the daemon binary run as `gato`, against temp folders only.

mod common;

use common::{fresh_tmp, gato_command, run_gato};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures")
}

fn gato(home: &Path, args: &[&str]) -> (i32, String, String) {
    run_gato(gato_command(home, "").args(args))
}

fn json(out: &str) -> Value {
    serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("not JSON ({e}): {out}"))
}

/// A blocks folder with the fixture blocks that are valid (not `bad-input`).
fn good_blocks(home: &Path) -> PathBuf {
    let dst = home.join("blocks");
    for name in [
        "clock",
        "volume",
        "github-ci",
        "http-json",
        "mic-toggle",
        "now-playing",
    ] {
        let to = dst.join(name);
        std::fs::create_dir_all(&to).unwrap();
        for f in std::fs::read_dir(fixtures().join("blocks").join(name)).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
        }
    }
    dst
}

fn write_block(blocks: &Path, name: &str, body: &str) -> PathBuf {
    let dir = blocks.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("block.json"), body).unwrap();
    dir
}

#[test]
fn help_lists_every_command() {
    let home = fresh_tmp("c");
    let (code, out, _) = gato(&home, &["--help"]);
    assert_eq!(code, 0);
    for cmd in [
        "search", "info", "add", "remove", "show", "set", "unset", "page", "check", "render",
        "ctl", "secret", "registry",
    ] {
        assert!(
            out.lines().any(|l| l.trim_start().starts_with(cmd)),
            "help does not list {cmd}:\n{out}"
        );
    }
    assert_eq!(gato(&home, &["-h"]).0, 0);
}

#[test]
fn unknown_command_and_missing_command_are_usage_errors() {
    let home = fresh_tmp("c");
    let (code, out, err) = gato(&home, &["frob"]);
    assert_eq!(code, 2);
    assert!(err.contains("frob"), "{err}");
    assert!(out.is_empty());
    let (code, out, _) = gato(&home, &["frob", "--json"]);
    assert_eq!(code, 2);
    assert_eq!(json(&out)["error"]["code"], "usage");
    assert_eq!(gato(&home, &["show", "--nope"]).0, 2);
    assert_eq!(gato(&home, &[]).0, 2);
}

#[test]
fn check_accepts_the_valid_deck_and_warns_about_blocks_that_are_not_installed() {
    let home = fresh_tmp("c");
    let blocks = home.join("none");
    let valid = fixtures().join("deck-v2/valid.json");
    let (code, out, err) = gato(
        &home,
        &[
            "check",
            "--config",
            valid.to_str().unwrap(),
            "--blocks",
            blocks.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("valid.json"), "{out}");
    assert!(
        out.contains("warn") && out.contains("no block named clock"),
        "{out}"
    );
    // --json, and the same deck named as the positional target.
    let (code, out, _) = gato(
        &home,
        &[
            "check",
            valid.to_str().unwrap(),
            "--blocks",
            blocks.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(code, 0);
    let v = json(&out);
    assert_eq!(v["ok"], true);
    assert_eq!(v["checked"][0]["kind"], "deck");
    assert!(!v["checked"][0]["warnings"].as_array().unwrap().is_empty());
}

#[test]
fn check_fails_when_a_control_does_not_fit_its_installed_block() {
    let home = fresh_tmp("c");
    let blocks = good_blocks(&home);
    let deck = |control: &str| {
        let p = home.join("deck.json");
        std::fs::write(
            &p,
            format!(r#"{{"version":2,"decks":{{"D":{{"pages":[{{"name":"P","keys":{{"0":{control}}}}}]}}}}}}"#),
        )
        .unwrap();
        p
    };
    let run = |control: &str| {
        let p = deck(control);
        let (code, out, _) = gato(
            &home,
            &[
                "check",
                p.to_str().unwrap(),
                "--blocks",
                blocks.to_str().unwrap(),
                "--json",
            ],
        );
        (code, json(&out))
    };
    // Fine: defaults apply.
    assert_eq!(run(r#"{"use":"clock"}"#).0, 0);
    // Unknown input, wrong type, required input missing, wrong control kind.
    for (control, needle) in [
        (
            r#"{"use":"clock","with":{"zone":"UTC"}}"#,
            "no input 'zone'",
        ),
        (r#"{"use":"clock","with":{"format":5}}"#, "input 'format'"),
        (r#"{"use":"http-json"}"#, "needs input"),
        (
            r#"{"use":"volume","with":{"target":"nope"}}"#,
            "input 'target'",
        ),
    ] {
        let (code, v) = run(control);
        assert_eq!(code, 1, "{control}: {v}");
        let msg = v["error"]["message"].as_str().unwrap();
        assert!(msg.contains(needle), "{control}: {msg}");
        assert!(msg.contains("key:0"), "{msg}");
    }
    // A key-only block on a dial.
    let p = home.join("dial.json");
    std::fs::write(
        &p,
        r#"{"version":2,"decks":{"D":{"pages":[{"name":"P","dials":{"0":{"use":"github-ci"}}}]}}}"#,
    )
    .unwrap();
    let (code, out, _) = gato(
        &home,
        &[
            "check",
            p.to_str().unwrap(),
            "--blocks",
            blocks.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(code, 1, "{out}");
    assert!(json(&out)["error"]["message"]
        .as_str()
        .unwrap()
        .contains("dial:0"));
}

#[test]
fn check_fails_on_a_bad_installed_block() {
    let home = fresh_tmp("c");
    let valid = fixtures().join("deck-v2/valid.json");
    // The fixture folder keeps `bad-input` on purpose.
    let (code, out, _) = gato(
        &home,
        &[
            "check",
            "--config",
            valid.to_str().unwrap(),
            "--blocks",
            fixtures().join("blocks").to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(code, 1);
    assert!(json(&out)["error"]["message"]
        .as_str()
        .unwrap()
        .contains("bad-input"));
}

#[test]
fn check_reports_every_invalid_fixture_with_its_expected_text() {
    let home = fresh_tmp("c");
    let dir = fixtures().join("deck-v2/invalid");
    let mut seen = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let expect = json(&std::fs::read_to_string(&path).unwrap())["_expect"]
            .as_str()
            .unwrap()
            .to_string();
        let (code, out, _) = gato(&home, &["check", path.to_str().unwrap(), "--json"]);
        assert_eq!(code, 1, "{}", path.display());
        let v = json(&out);
        let msg = v["error"]["message"].as_str().unwrap();
        assert!(
            msg.contains(&expect),
            "{}: '{msg}' lacks '{expect}'",
            path.display()
        );
        assert_eq!(v["error"]["code"], "invalid");
        assert_eq!(v["error"]["path"], path.to_str().unwrap());
        seen += 1;
    }
    assert!(seen > 10);
    // Human mode: message on stderr, nothing on stdout, same status.
    let one = dir.join("bad-block-name.json");
    let (code, out, err) = gato(&home, &["check", one.to_str().unwrap()]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("[a-z0-9-]+"), "{err}");
}

#[test]
fn check_on_a_block_folder_checks_that_block_only() {
    let home = fresh_tmp("c");
    let blocks = good_blocks(&home);
    // A broken sibling must not matter.
    write_block(&blocks, "broken", "{ not json");
    let clock = blocks.join("clock");
    let (code, out, _) = gato(&home, &["check", clock.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "{out}");
    let v = json(&out);
    assert_eq!(v["checked"].as_array().unwrap().len(), 1);
    assert_eq!(v["checked"][0]["kind"], "block");
    let (code, out, _) = gato(
        &home,
        &["check", blocks.join("broken").to_str().unwrap(), "--json"],
    );
    assert_eq!(code, 1);
    assert!(json(&out)["error"]["message"]
        .as_str()
        .unwrap()
        .contains("broken"));
    let (code, out, _) = gato(
        &home,
        &["check", home.join("nope").to_str().unwrap(), "--json"],
    );
    assert_eq!(code, 4);
    assert_eq!(json(&out)["error"]["code"], "not-found");
}

#[test]
fn check_without_arguments_checks_the_live_deck_and_every_block_and_warns_about_requires() {
    let home = fresh_tmp("c");
    let live = home.join("config/omarchy/gato");
    let blocks = live.join("blocks");
    std::fs::create_dir_all(&blocks).unwrap();
    std::fs::copy(
        fixtures().join("deck-v2/valid.json"),
        live.join("deck.json"),
    )
    .unwrap();
    write_block(
        &blocks,
        "needs-prog",
        r#"{"schema":1,"name":"needs-prog","description":"d","controls":["key"],"requires":["gato-test-no-such-program"],"render":{"title":"x"},"on":{}}"#,
    );
    let (code, out, err) = gato(&home, &["check", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let v = json(&out);
    let checked = v["checked"].as_array().unwrap();
    assert_eq!(checked.len(), 2, "{out}");
    let block = checked.iter().find(|c| c["kind"] == "block").unwrap();
    assert_eq!(block["ok"], true);
    assert!(block["warnings"][0]
        .as_str()
        .unwrap()
        .contains("gato-test-no-such-program"));
    // With the program on PATH (a stub in a temp dir) the warning goes away.
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("gato-test-no-such-program");
    std::fs::write(&stub, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let (code, out, _) =
        run_gato(gato_command(&home, bin.to_str().unwrap()).args(["check", "--json"]));
    assert_eq!(code, 0);
    let v = json(&out);
    let block = v["checked"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "block")
        .unwrap()
        .clone();
    assert_eq!(block["warnings"].as_array().unwrap().len(), 0);
    // Nothing installed at all: not found.
    let empty = fresh_tmp("c");
    assert_eq!(gato(&empty, &["check"]).0, 4);
}

#[test]
fn show_json_lists_decks_pages_and_controls() {
    let home = fresh_tmp("c");
    let blocks = good_blocks(&home);
    let valid = fixtures().join("deck-v2/valid.json");
    let (code, out, err) = gato(
        &home,
        &[
            "show",
            "--json",
            "--config",
            valid.to_str().unwrap(),
            "--blocks",
            blocks.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    let v = json(&out);
    let deck = &v["decks"][0];
    assert_eq!(deck["serial"], "FAKE0001");
    let page = &deck["pages"][0];
    assert_eq!(page["index"], 0);
    assert_eq!(page["name"], "P");
    assert_eq!(
        page["apps"],
        serde_json::json!(["firefox", "org.gnome.Nautilus"])
    );
    let controls = page["controls"].as_array().unwrap();
    let refs: Vec<&str> = controls
        .iter()
        .map(|c| c["ref"].as_str().unwrap())
        .collect();
    assert_eq!(
        refs,
        ["key:0", "key:1", "key:2", "key:3", "dial:0", "strip:0", "pedal:0"]
    );
    let k0 = &controls[0];
    assert_eq!(k0["block"], "clock");
    assert_eq!(k0["with"]["zone"], "UTC");
    assert_eq!(k0["on"]["press"]["type"], "block");
    let k1 = &controls[1];
    assert_eq!(k1["label"], "Mute");
    assert_eq!(k1["block"], Value::Null);
    assert_eq!(k1["action"]["type"], "toggle");
    // The pedal uses a block that is not installed: shown, with the reason.
    assert!(controls[6]["error"]
        .as_str()
        .unwrap()
        .contains("push-to-talk"));
}

#[test]
fn show_human_is_a_readable_listing_and_missing_deck_is_not_found() {
    let home = fresh_tmp("c");
    let blocks = good_blocks(&home);
    let valid = fixtures().join("deck-v2/valid.json");
    let (code, out, _) = gato(
        &home,
        &[
            "show",
            "--config",
            valid.to_str().unwrap(),
            "--blocks",
            blocks.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0);
    assert!(out.contains("deck FAKE0001"), "{out}");
    assert!(
        out.contains("page 0 \"P\"  apps: firefox, org.gnome.Nautilus"),
        "{out}"
    );
    assert!(
        out.contains("key:0") && out.contains("clock") && out.contains("zone=UTC"),
        "{out}"
    );
    assert!(out.contains("\"Mute\""), "{out}");
    let (code, out, _) = gato(&home, &["show", "--json"]);
    assert_eq!(code, 4);
    assert_eq!(json(&out)["error"]["code"], "not-found");
    let bad = fixtures().join("deck-v2/invalid/bad-block-name.json");
    assert_eq!(
        gato(&home, &["show", "--config", bad.to_str().unwrap()]).0,
        1
    );
}

#[test]
fn version_prints_the_crate_version() {
    let home = fresh_tmp("c");
    let (code, out, _) = gato(&home, &["--version"]);
    assert_eq!(code, 0);
    assert_eq!(out.trim(), format!("gato {}", env!("CARGO_PKG_VERSION")));
}

/// Values from deck.json and block names that hold newlines must not start a line of their own
/// in what the CLI prints (a forged `ok ...` line).
#[test]
fn check_does_not_let_deck_values_forge_extra_output_lines() {
    let home = fresh_tmp("c");
    let forged = "ok    /forged/line\u{1b}[31m";
    let deck = serde_json::json!({
        "version": 1,
        "decks": {
            "SER\nok    /forged/serial": {"pages": [{"keys": {
                "0": {"label": "a", "color": format!("red\n{forged}")},
                "1": {"use": "no\nok    /forged/block"}
            }}]}
        }
    });
    let path = home.join("deck.json");
    std::fs::write(&path, deck.to_string()).unwrap();
    let (code, out, err) = gato(&home, &["check", path.to_str().unwrap()]);
    assert_eq!(code, 1, "{out}{err}");
    for text in [&out, &err] {
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(
            !text
                .lines()
                .any(|l| l.trim_start().starts_with("ok") && l.contains("/forged")),
            "forged line in {text:?}"
        );
    }
    assert!(err.contains("colour"), "{err}");

    // The same through a block folder whose name has a newline and an unresolved control.
    let blocks = home.join("blocks");
    std::fs::create_dir_all(blocks.join("bad\nok    /forged/dir")).unwrap();
    std::fs::write(blocks.join("bad\nok    /forged/dir/block.json"), "{").unwrap();
    let (code, out, err) = gato(
        &home,
        &[
            "check",
            blocks.join("bad\nok    /forged/dir").to_str().unwrap(),
        ],
    );
    assert_eq!(code, 1);
    for text in [&out, &err] {
        assert!(
            !text
                .lines()
                .any(|l| l.trim_start().starts_with("ok") && l.contains("/forged")),
            "forged line in {text:?}"
        );
    }
}

/// Run `gato` with a deadline: a command that blocks is killed and fails the test.
fn gato_within(home: &Path, args: &[&str], secs: u64) -> (i32, String) {
    use std::process::Stdio;
    let mut child = gato_command(home, "")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut err = String::new();
            use std::io::Read;
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut err)
                .unwrap();
            return (status.code().unwrap_or(-1), err);
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("gato {args:?} blocked on a FIFO deck.json");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn readers_refuse_a_fifo_or_oversized_deck_json_without_blocking() {
    let home = fresh_tmp("c");
    let dir = home.join("config/omarchy/gato");
    std::fs::create_dir_all(&dir).unwrap();
    let deck = dir.join("deck.json");
    let c = std::ffi::CString::new(deck.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    // `check` skips a deck.json that is not a regular file before reading it.
    for args in [&["show"][..], &["set", "TEST0001", "0", "--label", "x"][..]] {
        let (code, err) = gato_within(&home, args, 5);
        assert_ne!(code, 0, "{args:?}");
        assert!(err.contains("not a regular file"), "{args:?}: {err}");
    }
    std::fs::remove_file(&deck).unwrap();
    std::fs::write(&deck, " ".repeat(4 * 1024 * 1024 + 1)).unwrap();
    for args in [&["show"][..], &["check"][..]] {
        let (code, err) = gato_within(&home, args, 5);
        assert_eq!(code, 1, "{args:?}");
        assert!(err.contains("larger than 4 MiB"), "{args:?}: {err}");
    }
}

/// A hotkey with a key 0.3.0 ignored still loads (exit 0), and `gato check` warns about each one, in
/// deck.json and in a block alike.
#[test]
fn check_warns_about_unknown_hotkey_keys_without_failing() {
    let home = fresh_tmp("c");
    let blocks = home.join("blocks");
    write_block(
        &blocks,
        "mute",
        r#"{"schema":1,"name":"mute","description":"d","controls":["key"],
            "on":{"press":{"type":"hotkey","keys":"CTRL SHIFT, M","windw":"discord"}}}"#,
    );
    let deck = home.join("deck.json");
    std::fs::write(
        &deck,
        r#"{"version":1,"decks":{"S":{"pages":[{"keys":{"3":{"label":"Term",
            "action":{"type":"hotkey","keys":"SUPER, Return","label":"x"}}}}]}}}"#,
    )
    .unwrap();
    let (code, out, err) = gato(
        &home,
        &[
            "check",
            "--config",
            deck.to_str().unwrap(),
            "--blocks",
            blocks.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(code, 0, "{out}{err}");
    let v = json(&out);
    assert_eq!(v["ok"], true, "{out}");
    let all = v["checked"].to_string();
    assert!(
        all.contains("/decks/S/pages/0/keys/3/action: hotkey: unknown key 'label' (ignored)"),
        "{all}"
    );
    assert!(
        all.contains(
            "block.json/on/press: hotkey: unknown key 'windw' (ignored — did you mean 'window'?)"
        ),
        "{all}"
    );
}

/// Keys 0.3.0 ignored never refuse the whole deck.json (ruling F11): a v1 inline source's
/// `per_control` is a warning (exit 0), and a hotkey whose `window` is not text makes that
/// control, and only it, an error in `gato check`.
#[test]
fn check_flags_a_bad_window_on_its_control_and_warns_about_v1_source_keys() {
    let home = fresh_tmp("c");
    let deck = home.join("deck.json");
    let blocks = home.join("blocks");
    std::fs::create_dir_all(&blocks).unwrap();
    let args = [
        "check",
        "--config",
        deck.to_str().unwrap(),
        "--blocks",
        blocks.to_str().unwrap(),
        "--json",
    ];
    let source = r#""0":{"label":"Date","source":{"run":"date","per_control":true}}"#;
    std::fs::write(
        &deck,
        format!(r#"{{"version":1,"decks":{{"S":{{"pages":[{{"keys":{{{source}}}}}]}}}}}}"#),
    )
    .unwrap();
    let (code, out, err) = gato(&home, &args);
    assert_eq!(code, 0, "{out}{err}");
    let all = json(&out)["checked"].to_string();
    assert!(
        all.contains(
            "/decks/S/pages/0/keys/0/source: live source: 'per_control' is ignored in version 1"
        ),
        "{all}"
    );

    let bad = r#""3":{"label":"Mute","action":{"type":"hotkey","keys":"F5","window":5}}"#;
    std::fs::write(
        &deck,
        format!(r#"{{"version":1,"decks":{{"S":{{"pages":[{{"keys":{{{source},{bad}}}}}]}}}}}}"#),
    )
    .unwrap();
    let (code, out, err) = gato(&home, &args);
    assert_ne!(code, 0, "{out}{err}");
    let msg = json(&out)["error"]["message"].to_string();
    assert_eq!(
        msg, "\"deck S page 0 key:3: action: hotkey 'window' must be text\"",
        "only the bad control: {out}"
    );
}
