//! `gato render`: PNGs of controls drawn offline, against temp folders and a fake daemon socket.
//! Never the real daemon, socket or config, and never a block's script.

mod common;

use common::{fresh_tmp, gato_command, run_gato};
use gato_deck::block::BlockStore;
use gato_deck::config::KeyCfg;
use gato_deck::render::{self, Palette, Renderer};
use gato_deck::resolve;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

struct Tmp(common::TestDir);

impl Tmp {
    fn new() -> Tmp {
        Tmp(fresh_tmp("r"))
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

fn blocks_dir(home: &Path) -> PathBuf {
    home.join("config/omarchy/gato/blocks")
}

fn deck_path(home: &Path) -> PathBuf {
    home.join("config/omarchy/gato/deck.json")
}

fn install_block(home: &Path, name: &str) {
    let to = blocks_dir(home).join(name);
    std::fs::create_dir_all(&to).unwrap();
    for f in std::fs::read_dir(fixtures().join("blocks").join(name)).unwrap() {
        let f = f.unwrap();
        std::fs::copy(f.path(), to.join(f.file_name())).unwrap();
    }
}

fn gato(home: &Path, args: &[&str]) -> (i32, String, String) {
    run_gato(gato_command(home, "").args(args))
}

fn png(path: &Path) -> image::RgbImage {
    image::open(path).unwrap().to_rgb8()
}

/// What the test expects `gato render` to draw for a block key. The sandboxed `gato` has no
/// `PATH`, so it finds no font (fontconfig is how the renderer looks); text is skipped on both
/// sides, and colours and icons still prove which state and palette were used.
fn expected_key(
    home: &Path,
    block: &str,
    px: u32,
    with: &[(&str, Value)],
    state: Option<&Value>,
    pal: &Palette,
) -> image::RgbImage {
    let store = BlockStore::load(&blocks_dir(home));
    let cfg = KeyCfg {
        use_block: Some(block.into()),
        with: with
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        ..KeyCfg::default()
    };
    let rc = resolve::resolve_key(&cfg, &store);
    let visual = render::control_visual(&rc, None, state, &BTreeMap::new(), pal, false);
    Renderer::without_font()
        .key_frames(px, &visual)
        .swap_remove(0)
        .0
}

fn fake_palette_daemon(socket: &Path) {
    let listener = common::bind_socket(socket);
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { return };
            std::thread::spawn(move || {
                let mut w = conn.try_clone().unwrap();
                let _ = writeln!(w, r#"{{"ev":"hello","version":1,"daemon":"0.3.0"}}"#);
                for line in BufReader::new(conn).lines() {
                    let Ok(line) = line else { return };
                    let op: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                    if op["op"] == "palette" {
                        let _ = writeln!(
                            w,
                            "{}",
                            json!({"ev": "palette", "palette": {
                                "background": "#000000", "foreground": "#ffffff",
                                "accent": "#ff0000", "muted": "#808080", "urgent": "#00ff00"}})
                        );
                    }
                }
            });
        }
    });
}

#[test]
fn block_key_with_state_matches_the_renderer() {
    let home = Tmp::new();
    install_block(&home, "github-ci");
    let out = home.join("k.png");
    let state = json!({"status": "failure", "text": "FAIL"});
    let (code, stdout, err) = gato(
        &home,
        &[
            "render",
            "--block",
            "github-ci",
            "--with",
            "repo=a/b",
            "--state",
            &state.to_string(),
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{stdout}{err}");
    assert!(stdout.contains("palette: default"), "{stdout}");
    let img = png(&out);
    assert_eq!(img.dimensions(), (72, 72));
    let pal = Palette::default().for_keys();
    let with = [("repo", json!("a/b"))];
    let want = expected_key(&home, "github-ci", 72, &with, Some(&state), &pal);
    assert!(img.as_raw() == want.as_raw(), "pixels differ");
    // The state changed the drawing (a failure is the urgent colour).
    let blank = expected_key(&home, "github-ci", 72, &with, None, &pal);
    assert!(img.as_raw() != blank.as_raw());
}

#[test]
fn without_state_draws_the_daemons_pre_state_face() {
    let home = Tmp::new();
    install_block(&home, "clock");
    let out = home.join("k.png");
    let (code, stdout, err) = gato(
        &home,
        &["render", "--block", "clock", "--out", out.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{stdout}{err}");
    let want = expected_key(
        &home,
        "clock",
        72,
        &[],
        None,
        &Palette::default().for_keys(),
    );
    assert!(png(&out).as_raw() == want.as_raw(), "pixels differ");
}

#[test]
fn state_can_come_from_a_file() {
    let home = Tmp::new();
    install_block(&home, "clock");
    let state = json!({"time": "07:15"});
    let file = home.join("s.json");
    std::fs::write(&file, state.to_string()).unwrap();
    let out = home.join("k.png");
    let at = format!("@{}", file.display());
    let (code, stdout, err) = gato(
        &home,
        &[
            "render",
            "--block",
            "clock",
            "--state",
            &at,
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{stdout}{err}");
    let want = expected_key(
        &home,
        "clock",
        72,
        &[],
        Some(&state),
        &Palette::default().for_keys(),
    );
    assert!(png(&out).as_raw() == want.as_raw(), "pixels differ");
    let (code, _, err) = gato(
        &home,
        &[
            "render",
            "--block",
            "clock",
            "--state",
            "[1]",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 2, "{err}");
}

#[test]
fn colours_follow_the_daemon_palette() {
    let home = Tmp::new();
    install_block(&home, "clock");
    fake_palette_daemon(&home.join("run/gato/deck.sock"));
    let out = home.join("k.png");
    let state = json!({"time": "12:00"});
    let (code, stdout, err) = gato(
        &home,
        &[
            "--json",
            "render",
            "--block",
            "clock",
            "--state",
            &state.to_string(),
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{stdout}{err}");
    let doc: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["palette"], "daemon");
    assert_eq!(doc["width"], 72);
    assert_eq!(doc["height"], 72);
    assert_eq!(doc["out"], out.to_str().unwrap());
    let pal = Palette {
        background: render::Rgb([0, 0, 0]),
        foreground: render::Rgb([255, 255, 255]),
        accent: render::Rgb([255, 0, 0]),
        muted: render::Rgb([0x80, 0x80, 0x80]),
        urgent: render::Rgb([0, 255, 0]),
    };
    let want = expected_key(&home, "clock", 72, &[], Some(&state), &pal);
    assert!(png(&out).as_raw() == want.as_raw(), "pixels differ");
}

#[test]
fn rendering_never_runs_a_block_script() {
    let home = Tmp::new();
    install_block(&home, "github-ci");
    let canary = home.join("canary");
    let script = blocks_dir(&home).join("github-ci/ci.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch '{}'\necho '{{}}'\n", canary.display()),
    )
    .unwrap();
    let out = home.join("k.png");
    let (code, stdout, err) = gato(
        &home,
        &[
            "render",
            "--block",
            "github-ci",
            "--with",
            "repo=a/b",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{stdout}{err}");
    assert!(out.exists());
    assert!(!canary.exists(), "ci.sh ran");
}

#[test]
fn renders_a_key_from_deck_json_at_the_models_size() {
    let home = Tmp::new();
    install_block(&home, "clock");
    let deck = json!({"version": 2, "decks": {"S1": {"model": "Plus", "pages": [
        {"name": "Home", "keys": {"2": {"use": "clock", "with": {"format": "%H"}}},
         "dials": {}, "strip": {"1": {"use": "clock"}}, "pedals": {}}]}}});
    std::fs::create_dir_all(deck_path(&home).parent().unwrap()).unwrap();
    std::fs::write(deck_path(&home), deck.to_string()).unwrap();
    let out = home.join("k.png");
    let state = json!({"time": "09"});
    let (code, stdout, err) = gato(
        &home,
        &[
            "render",
            "2",
            "--state",
            &state.to_string(),
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{stdout}{err}");
    let px = gato_deck::model::Layout::of(elgato_streamdeck::info::Kind::Plus).key_px;
    let want = expected_key(
        &home,
        "clock",
        px,
        &[("format", json!("%H"))],
        Some(&state),
        &Palette::default().for_keys(),
    );
    assert_eq!(png(&out).dimensions(), want.dimensions());
    assert!(png(&out).as_raw() == want.as_raw(), "pixels differ");

    // A strip segment draws at one segment's size.
    let seg = home.join("s.png");
    let (code, stdout, err) = gato(
        &home,
        &[
            "render",
            "strip:1",
            "--state",
            &state.to_string(),
            "--out",
            seg.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{stdout}{err}");
    assert_eq!(png(&seg).dimensions(), (200, 100));

    // Nothing on that key, and pedals have no display.
    let (code, _, err) = gato(&home, &["render", "7", "--out", out.to_str().unwrap()]);
    assert_eq!(code, 4, "{err}");
    let (code, _, err) = gato(
        &home,
        &["render", "pedal:0", "--out", out.to_str().unwrap()],
    );
    assert_eq!(code, 2, "{err}");
}

#[test]
fn pedals_and_usage_errors() {
    let home = Tmp::new();
    install_block(&home, "clock");
    let out = home.join("k.png");
    let o = out.to_str().unwrap();
    let (code, _, err) = gato(
        &home,
        &[
            "render",
            "--block",
            "clock",
            "--control",
            "pedal",
            "--out",
            o,
        ],
    );
    assert_eq!(code, 1);
    assert!(err.contains("pedals have no display"), "{err}");
    let (code, _, _) = gato(&home, &["render", "--block", "clock"]);
    assert_eq!(code, 2);
    let (code, _, _) = gato(&home, &["render", "--block", "nope", "--out", o]);
    assert_eq!(code, 4);
    let (code, _, err) = gato(
        &home,
        &[
            "render", "--block", "clock", "--with", "bogus=1", "--out", o,
        ],
    );
    assert_eq!(code, 1, "{err}");
    assert!(!out.exists());
}

/// A newline in a deck serial (here from the command line, as deck.json holds it too) must not
/// start a line of its own in the error.
#[test]
fn render_errors_do_not_forge_lines_from_serials_or_colours() {
    let home = Tmp::new();
    let deck = json!({"version": 1, "decks": {"S1": {"pages": [{"keys": {
        "0": {"label": "a", "color": "red\nok    /forged/colour"}
    }}]}}});
    std::fs::create_dir_all(deck_path(&home).parent().unwrap()).unwrap();
    std::fs::write(deck_path(&home), deck.to_string()).unwrap();
    let out = home.join("k.png");
    for args in [
        vec!["render", "key:0", "--out", out.to_str().unwrap()],
        vec![
            "render",
            "key:0",
            "--deck",
            "S\nok    /forged/serial",
            "--out",
            out.to_str().unwrap(),
        ],
    ] {
        let (code, stdout, err) = gato(&home, &args);
        assert_ne!(code, 0, "{stdout}{err}");
        for text in [&stdout, &err] {
            assert!(
                !text
                    .lines()
                    .any(|l| l.starts_with("ok") && l.contains("/forged")),
                "forged line in {text:?}"
            );
        }
    }
}
