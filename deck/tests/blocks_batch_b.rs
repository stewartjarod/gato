//! The system-stats, timer and weather registry blocks: scripts run with a temp
//! `XDG_RUNTIME_DIR`, and the weather block's URL and render slots checked against fixture JSON.
//! Nothing touches the network.

mod common;

use common::fresh_tmp;
use gato_deck::block::{check_inputs, parse_block, BlockDef};
use gato_deck::scope::check_url;
use gato_deck::sources::http::at_path;
use gato_deck::template::{eval_slot, render_str, Scope};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn block_dir(block: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../registry")
        .join(block)
}

fn command(block: &str, file: &str, run: &Path, args: &[&str], inputs: &[(&str, &str)]) -> Command {
    let mut c = Command::new("/bin/sh");
    c.arg(block_dir(block).join(file))
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("XDG_RUNTIME_DIR", run);
    for (k, v) in inputs {
        c.env(format!("GATO_INPUT_{k}"), v);
    }
    c
}

fn out(mut c: Command) -> String {
    let o = c.output().unwrap();
    assert!(o.status.success(), "{o:?}");
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn json_line(s: &str) -> Value {
    serde_json::from_str(s.trim()).unwrap_or_else(|e| panic!("not JSON ({e}): {s:?}"))
}

#[test]
fn system_stats_prints_one_bounded_metric_for_every_input() {
    let t = fresh_tmp("ss");
    let go = |show: &str| {
        json_line(&out(command(
            "system-stats",
            "stats.sh",
            &t,
            &[],
            &[("SHOW", show)],
        )))
    };
    for (show, label) in [
        ("cpu", "CPU"),
        ("ram", "RAM"),
        ("temp", "Temp"),
        ("", "CPU"),
        ("$(id)", "CPU"),
        ("a\nb", "CPU"),
        ("-n", "CPU"),
    ] {
        let v = go(show);
        assert_eq!(v["label"], label, "{show:?}");
        let n = v["value"].as_i64().unwrap();
        assert!((0..=150).contains(&n), "{v}");
        let text = v["text"].as_str().unwrap();
        assert!(text == "n/a" || text.starts_with(&n.to_string()), "{v}");
        assert!(v["hot"].is_boolean(), "{v}");
        assert_eq!(v.as_object().unwrap().len(), 4);
    }
    assert!(go("ram")["text"].as_str().unwrap().ends_with('%'));
}

fn state_file(run: &Path, id: &str) -> PathBuf {
    run.join(format!("gato-timer-{id}"))
}

fn press(run: &Path, id: &str, input: &str, minutes: &str) {
    let mut c = command(
        "timer",
        "timer.sh",
        run,
        &["act", input],
        &[("ID", id), ("MINUTES", minutes)],
    );
    assert!(c.status().unwrap().success());
}

/// The first line the stream prints.
fn first_line(run: &Path, id: &str, minutes: &str) -> Value {
    let mut child = command(
        "timer",
        "timer.sh",
        run,
        &[],
        &[("ID", id), ("MINUTES", minutes)],
    )
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let _ = child.kill();
    let _ = child.wait();
    json_line(&line)
}

fn text_status(v: &Value) -> (String, String) {
    (
        v["text"].as_str().unwrap().to_string(),
        v["status"].as_str().unwrap().to_string(),
    )
}

#[test]
fn timer_starts_pauses_resumes_resets_and_finishes() {
    let t = fresh_tmp("tm");
    let f = state_file(&t, "default");
    assert_eq!(
        text_status(&first_line(&t, "default", "25")),
        ("25:00".into(), "idle".into())
    );
    assert!(!f.exists(), "reading never creates state");
    press(&t, "default", "press", "25");
    let mode = std::fs::metadata(&f).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let (text, status) = text_status(&first_line(&t, "default", "25"));
    assert_eq!(status, "running");
    assert!(text == "25:00" || text == "24:59", "{text}");
    press(&t, "default", "press", "25");
    let (text, status) = text_status(&first_line(&t, "default", "25"));
    assert_eq!(status, "paused");
    assert!(text == "25:00" || text == "24:59", "{text}");
    assert!(std::fs::read_to_string(&f).unwrap().starts_with("paused "));
    press(&t, "default", "press", "25");
    assert_eq!(text_status(&first_line(&t, "default", "25")).1, "running");
    press(&t, "default", "reset", "25");
    assert_eq!(
        text_status(&first_line(&t, "default", "25")),
        ("25:00".into(), "idle".into())
    );
    // An expired timer shows done (and stays done) until a press clears it into a new run.
    std::fs::write(&f, "running 1\n").unwrap();
    assert_eq!(
        text_status(&first_line(&t, "default", "25")),
        ("done".into(), "done".into())
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "done\n");
    assert_eq!(text_status(&first_line(&t, "default", "25")).1, "done");
    press(&t, "default", "press", "25");
    assert_eq!(text_status(&first_line(&t, "default", "25")).1, "running");
    std::fs::write(&f, "paused 125\n").unwrap();
    assert_eq!(
        text_status(&first_line(&t, "default", "25")),
        ("02:05".into(), "paused".into())
    );
    assert!(
        std::fs::read_dir(&t).unwrap().count() == 1,
        "no temp files left"
    );
}

#[test]
fn timer_keeps_ids_apart_and_survives_hostile_inputs() {
    let t = fresh_tmp("tn");
    press(&t, "a", "press", "5");
    assert_eq!(text_status(&first_line(&t, "b", "5")).1, "idle");
    assert_eq!(text_status(&first_line(&t, "a", "5")).1, "running");
    // Minutes: whole numbers 1-99, anything else falls back to 25 (or 99).
    for (m, want) in [
        ("1", "01:00"),
        ("90", "90:00"),
        ("1.9", "01:00"),
        ("0", "25:00"),
        ("-5", "25:00"),
        ("abc", "25:00"),
        ("", "25:00"),
        ("1e9", "25:00"),
        ("100000", "99:00"),
    ] {
        assert_eq!(first_line(&t, "fresh", m)["text"], want, "{m:?}");
    }
    // A hostile id never leaves the runtime dir or names another file.
    for id in ["../x", "a/b", "A", "x y", "$(id)", &"a".repeat(40)] {
        press(&t, id, "press", "5");
        assert!(state_file(&t, "default").exists(), "{id:?}");
        std::fs::remove_file(state_file(&t, "default")).unwrap();
    }
    for e in std::fs::read_dir(&t).unwrap() {
        let n = e.unwrap().file_name().into_string().unwrap();
        assert!(n.starts_with("gato-timer-"), "{n}");
    }
    // Junk or a symlink in the state file reads as idle, and a press replaces the link, not its target.
    let f = state_file(&t, "junk");
    for junk in ["running abc", "paused", "zzz", "running 1 2 3\nmore", ""] {
        std::fs::write(&f, junk).unwrap();
        let s = text_status(&first_line(&t, "junk", "5"));
        assert!(
            s == ("05:00".into(), "idle".into()) || s.1 == "done",
            "{junk:?} {s:?}"
        );
    }
    let target = t.join("target");
    std::fs::write(&target, "running 999999999").unwrap();
    std::fs::remove_file(&f).unwrap();
    std::os::unix::fs::symlink(&target, &f).unwrap();
    assert_eq!(text_status(&first_line(&t, "junk", "5")).1, "idle");
    press(&t, "junk", "press", "5");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "running 999999999"
    );
    assert!(!std::fs::symlink_metadata(&f)
        .unwrap()
        .file_type()
        .is_symlink());
    // No runtime dir: still prints a face, and a press does nothing.
    let o = Command::new("/bin/sh")
        .arg(block_dir("timer").join("timer.sh"))
        .args(["act", "press"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .status()
        .unwrap();
    assert!(o.success());
}

fn weather() -> BlockDef {
    let dir = block_dir("weather");
    parse_block(
        &std::fs::read_to_string(dir.join("block.json")).unwrap(),
        &dir,
    )
    .unwrap()
}

fn slot_text(def: &BlockDef, slot: &str, state: &Value) -> String {
    let inputs = BTreeMap::new();
    let v = eval_slot(
        &def.render[slot],
        &Scope {
            state,
            input: &inputs,
        },
    )
    .unwrap();
    v.as_str().unwrap().to_string()
}

#[test]
fn weather_url_takes_only_numbers_and_one_of_two_units() {
    let def = weather();
    assert_eq!(def.hosts, ["api.open-meteo.com"]);
    let st = def.state.as_ref().unwrap();
    assert_eq!(st.behavior, "http");
    assert_eq!(st.params["path"], "current");
    assert!(st.params["every"].as_u64().unwrap() >= 600);
    let url = |lat: Value, lon: Value, units: &str| {
        let inputs = BTreeMap::from([
            ("latitude".to_string(), lat),
            ("longitude".to_string(), lon),
            ("units".to_string(), json!(units)),
        ]);
        let s = Value::Null;
        render_str(
            st.params["url"].as_str().unwrap(),
            &Scope {
                state: &s,
                input: &inputs,
            },
        )
    };
    let u = url(json!(51.5), json!(-0.12), "fahrenheit");
    assert_eq!(
        u,
        "https://api.open-meteo.com/v1/forecast?latitude=51.5&longitude=-0.12&current=temperature_2m,weather_code&temperature_unit=fahrenheit"
    );
    let c = check_url(&u, &def.hosts).unwrap();
    assert_eq!(
        (c.scheme.as_str(), c.host.as_str()),
        ("https", "api.open-meteo.com")
    );
    // Whole numbers and tiny ones print without exponents, so the query stays plain digits.
    assert!(url(json!(40), json!(-7e-7), "celsius").contains("latitude=40&longitude=-0.0000007&"));
    // Inputs are typed: a string is refused for latitude and a made-up unit for units.
    let with = |lat: Value, units: &str| {
        BTreeMap::from([
            ("latitude".to_string(), lat),
            ("longitude".to_string(), json!(1)),
            ("units".to_string(), json!(units)),
        ])
    };
    assert!(check_inputs(&def, &with(json!(51.5), "celsius")).is_ok());
    assert!(check_inputs(&def, &with(json!("1;x"), "celsius")).is_err());
    assert!(check_inputs(&def, &with(json!(1), "kelvin&x=1")).is_err());
    assert!(
        check_inputs(&def, &BTreeMap::new()).is_err(),
        "the location is required"
    );
}

#[test]
fn weather_maps_the_wmo_codes_to_fixed_words() {
    let def = weather();
    // A trimmed Open-Meteo reply: the http source's dot path picks the `current` object.
    let reply = json!({"latitude": 51.5, "current_units": {"temperature_2m": "°C"},
        "current": {"time": "2026-11-30T12:00", "interval": 900, "temperature_2m": 12.4, "weather_code": 61}});
    let state = at_path(&reply, "current").unwrap().clone();
    assert_eq!(slot_text(&def, "value", &state), "12°");
    assert_eq!(slot_text(&def, "caption", &state), "Rain");
    let words = [
        (0, "Clear"),
        (1, "Partly"),
        (2, "Partly"),
        (3, "Cloudy"),
        (45, "Fog"),
        (48, "Fog"),
        (51, "Drizzle"),
        (55, "Drizzle"),
        (56, "Drizzle"),
        (57, "Drizzle"),
        (61, "Rain"),
        (65, "Rain"),
        (66, "Rain"),
        (67, "Rain"),
        (71, "Snow"),
        (75, "Snow"),
        (77, "Snow"),
        (80, "Showers"),
        (82, "Showers"),
        (85, "Snow"),
        (86, "Snow"),
        (95, "Storm"),
        (96, "Storm"),
        (99, "Storm"),
        // Codes the table does not know, and a missing code, get the neutral word.
        (4, "Weather"),
        (44, "Weather"),
        (58, "Weather"),
        (100, "Weather"),
        (-1, "Weather"),
    ];
    for (code, want) in words {
        let s = json!({"temperature_2m": 1.0, "weather_code": code});
        assert_eq!(slot_text(&def, "caption", &s), want, "code {code}");
    }
    assert_eq!(slot_text(&def, "caption", &json!({})), "Weather");
    // The caption is only ever one of the fixed words, whatever the API says.
    let hostile = json!({"temperature_2m": "<b>x</b>", "weather_code": "Rain\nSnow"});
    let c = slot_text(&def, "caption", &hostile);
    assert_eq!(c, "Weather");
    for (t, want) in [(-12.4, "-12°"), (0.4, "0°"), (99.5, "100°"), (-0.4, "0°")] {
        let s = json!({"temperature_2m": t, "weather_code": 0});
        assert_eq!(
            slot_text(&def, "value", &s).replace("-0°", "0°"),
            want,
            "{t}"
        );
    }
}
