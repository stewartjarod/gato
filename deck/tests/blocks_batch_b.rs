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
use std::sync::OnceLock;

fn block_dir(block: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../registry")
        .join(block)
}

/// A folder with a recording `notify-send` stub, first on PATH so no test can raise a real
/// notification. It appends its arguments, one per line, to `$GATO_REC` when that is set. Built once
/// per test binary: the tests run on threads, and a shared temp name raced on a fresh checkout.
fn stub_bin() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("batch-b-stubs");
        std::fs::create_dir_all(&d).unwrap();
        let tmp = d.join(format!("n{}", std::process::id()));
        std::fs::write(
            &tmp,
            "#!/bin/sh\n[ -n \"$GATO_REC\" ] && printf '%s\\n' \"$@\" >> \"$GATO_REC\"\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&tmp, d.join("notify-send")).unwrap();
        d
    })
    .clone()
}

fn command(block: &str, file: &str, run: &Path, args: &[&str], inputs: &[(&str, &str)]) -> Command {
    let mut c = Command::new("/bin/sh");
    c.arg(block_dir(block).join(file))
        .args(args)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", stub_bin().display()))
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
        assert!(text == "N/A" || text.starts_with(&n.to_string()), "{v}");
        assert!(v["hot"].is_boolean(), "{v}");
        assert_eq!(v.as_object().unwrap().len(), 4);
    }
    assert!(go("ram")["text"].as_str().unwrap().ends_with('%'));
}

/// Whole seconds of /proc/uptime, the clock the timer's end times are on.
fn uptime() -> u64 {
    let s = std::fs::read_to_string("/proc/uptime").unwrap();
    s.split(|c: char| c == '.' || c == ' ')
        .next()
        .unwrap()
        .parse()
        .unwrap()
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
        ("Done".into(), "done".into())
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
}

#[test]
fn timer_minutes_and_state_numbers_never_hit_octal_or_overflow() {
    let t = fresh_tmp("tz");
    for (m, want) in [
        ("08", "08:00"),
        ("0099", "99:00"),
        ("012", "12:00"),
        ("007", "07:00"),
        ("99999999999999999999", "99:00"),
        ("000", "25:00"),
        ("5", "05:00"),
    ] {
        assert_eq!(first_line(&t, "m", m)["text"], want, "{m:?}");
    }
    let f = state_file(&t, "s");
    // Zero-padded or enormous numbers in the state file: never an error, never a huge string.
    for (line, want) in [
        ("paused 08", ("00:08", "paused")),
        ("paused 0000000125", ("02:05", "paused")),
        ("paused 99999999999999999999", ("05:00", "idle")),
        ("paused 99999", ("05:00", "paused")),
        ("running 99999999999999999999", ("05:00", "idle")),
        ("running 0000000001", ("Done", "done")),
    ] {
        std::fs::write(&f, format!("{line}\n")).unwrap();
        let (text, status) = text_status(&first_line(&t, "s", "5"));
        assert_eq!((text.as_str(), status.as_str()), want, "{line}");
    }
    // Far-future end (valid digits) is clamped to the full length.
    std::fs::write(&f, "running 9999999999\n").unwrap();
    assert_eq!(
        text_status(&first_line(&t, "s", "5")),
        ("05:00".into(), "running".into())
    );
    std::fs::write(&f, "running 08\n").unwrap();
    assert_eq!(text_status(&first_line(&t, "s", "5")).1, "done");
}

#[test]
fn timer_without_a_runtime_dir_shows_an_error_and_presses_do_nothing() {
    let t = fresh_tmp("tr");
    for dir in [None, Some(t.join("missing"))] {
        let mk = |args: &[&str]| {
            let mut c = Command::new("/bin/sh");
            c.arg(block_dir("timer").join("timer.sh"))
                .args(args)
                .env_clear()
                .env("PATH", format!("{}:/usr/bin:/bin", stub_bin().display()));
            if let Some(d) = &dir {
                c.env("XDG_RUNTIME_DIR", d);
            }
            c
        };
        assert!(mk(&["act", "press"]).status().unwrap().success());
        let mut child = mk(&[]).stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            text_status(&json_line(&line)),
            ("No dir".into(), "error".into())
        );
    }
    assert!(!t.join("missing").exists());
}

#[test]
fn timer_notifies_once_with_safe_text_when_it_reaches_zero() {
    let t = fresh_tmp("tt");
    let rec = t.join("rec");
    let run = t.join("run");
    std::fs::create_dir(&run).unwrap();
    let go = |id: &str, label: &str| {
        // Ended a second ago: fresh enough to notify.
        std::fs::write(state_file(&run, id), format!("running {}\n", uptime() - 1)).unwrap();
        let mut child = command(
            "timer",
            "timer.sh",
            &run,
            &[],
            &[("ID", id), ("LABEL", label)],
        )
        .env("GATO_REC", &rec)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
        // Read three ticks: the flip to done, then two more while done.
        let mut r = BufReader::new(child.stdout.take().unwrap());
        for _ in 0..3 {
            let mut l = String::new();
            r.read_line(&mut l).unwrap();
            assert_eq!(json_line(&l)["status"], "done");
        }
        let _ = child.kill();
        let _ = child.wait();
        std::thread::sleep(std::time::Duration::from_millis(300));
    };
    go("n", "Focus");
    assert_eq!(
        std::fs::read_to_string(&rec).unwrap(),
        "-a\nGato\n--\nTimer\nFocus done\n"
    );
    std::fs::remove_file(&rec).unwrap();
    // A restart while already done does not notify again.
    let mut child = command(
        "timer",
        "timer.sh",
        &run,
        &[],
        &[("ID", "n"), ("LABEL", "Focus")],
    )
    .env("GATO_REC", &rec)
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut l = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut l)
        .unwrap();
    let _ = child.kill();
    let _ = child.wait();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!rec.exists());
    // Unsafe labels are replaced by the fixed word, never passed on.
    for (i, bad) in [
        "--hint=x",
        "a$(id)",
        "a\nb",
        "`x`",
        "x;y",
        "<b>",
        &"a".repeat(30),
    ]
    .iter()
    .enumerate()
    {
        go(&format!("u{i}"), bad);
    }
    let text = std::fs::read_to_string(&rec).unwrap();
    assert_eq!(text, "-a\nGato\n--\nTimer\nTimer done\n".repeat(7));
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

/// Read `n` stream lines (one per second), then stop the script and let a background notify finish.
fn ticks(run: &Path, id: &str, n: usize, rec: &Path) -> Vec<Value> {
    let mut child = command(
        "timer",
        "timer.sh",
        run,
        &[],
        &[("ID", id), ("LABEL", "Focus")],
    )
    .env("GATO_REC", rec)
    .stdout(Stdio::piped())
    .spawn()
    .unwrap();
    let mut r = BufReader::new(child.stdout.take().unwrap());
    let mut v = Vec::new();
    for _ in 0..n {
        let mut l = String::new();
        r.read_line(&mut l).unwrap();
        v.push(json_line(&l));
    }
    let _ = child.kill();
    let _ = child.wait();
    std::thread::sleep(std::time::Duration::from_millis(300));
    v
}

#[test]
fn timer_does_not_notify_for_a_stale_expiry() {
    let t = fresh_tmp("ts");
    let rec = t.join("rec");
    let run = t.join("run");
    std::fs::create_dir(&run).unwrap();
    // Ended long ago (a page change hid the key): shows Done, moves to done, says nothing.
    for end in [1, uptime().saturating_sub(60), uptime().saturating_sub(11)] {
        std::fs::write(state_file(&run, "s"), format!("running {end}\n")).unwrap();
        for v in ticks(&run, "s", 2, &rec) {
            assert_eq!(text_status(&v), ("Done".into(), "done".into()));
        }
        assert_eq!(
            std::fs::read_to_string(state_file(&run, "s")).unwrap(),
            "done\n"
        );
    }
    assert!(!rec.exists(), "a stale flip must not notify");
}

#[test]
fn timer_that_cannot_save_done_does_not_notify_on_every_tick() {
    // A folder nobody can write to: root ignores the mode, so a CI container skips this.
    // SAFETY: plain libc call.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let t = fresh_tmp("tw");
    let rec = t.join("rec");
    let run = t.join("run");
    std::fs::create_dir(&run).unwrap();
    std::fs::write(state_file(&run, "w"), format!("running {}\n", uptime() - 1)).unwrap();
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o500)).unwrap();
    let got = ticks(&run, "w", 3, &rec);
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
    for v in got {
        assert_eq!(text_status(&v), ("Done".into(), "done".into()));
    }
    assert!(!rec.exists(), "no notification while done cannot be saved");
    assert!(std::fs::read_to_string(state_file(&run, "w"))
        .unwrap()
        .starts_with("running "));
    assert_eq!(
        std::fs::read_dir(&run).unwrap().count(),
        1,
        "no temp file left"
    );
}

/// One timer `act press` with an optional `id` input and `GATO_CONTROL`.
fn press_as(run: &Path, id: Option<&str>, control: Option<&str>) {
    let inputs: Vec<(&str, &str)> = id.map(|i| ("ID", i)).into_iter().collect();
    let mut c = command("timer", "timer.sh", run, &["act", "press"], &inputs);
    if let Some(ctl) = control {
        c.env("GATO_CONTROL", ctl);
    }
    assert!(c.status().unwrap().success());
}

#[test]
fn timer_keys_its_clock_by_control_unless_an_id_is_given() {
    let t = fresh_tmp("tc");
    // No id: one clock per control.
    press_as(&t, None, Some("AL12K1A00042:0:key:3"));
    assert!(t.join("gato-timer-AL12K1A00042:0:key:3").exists());
    press_as(&t, Some(""), Some("AL12K1A00042:1:key:3"));
    assert!(t.join("gato-timer-AL12K1A00042:1:key:3").exists());
    // A manual id wins over the control.
    press_as(&t, Some("tea"), Some("AL12K1A00042:0:key:4"));
    assert!(t.join("gato-timer-tea").exists());
    assert!(!t.join("gato-timer-AL12K1A00042:0:key:4").exists());
    // A bad id falls back to the control; a control that is not file-name safe to "default".
    press_as(&t, Some("../x"), Some("S:0:key:5"));
    assert!(t.join("gato-timer-S:0:key:5").exists());
    for ctl in ["../x", "a/b", ".hidden", "x y", "$(id)", &"A".repeat(101)] {
        press_as(&t, None, Some(ctl));
        assert!(t.join("gato-timer-default").exists(), "{ctl:?}");
        std::fs::remove_file(t.join("gato-timer-default")).unwrap();
    }
    press_as(&t, None, None);
    assert!(t.join("gato-timer-default").exists());
    for e in std::fs::read_dir(&t).unwrap() {
        let n = e.unwrap().file_name().into_string().unwrap();
        assert!(n.starts_with("gato-timer-") && !n.contains('/'), "{n}");
    }
}

#[test]
fn of_two_streams_on_one_id_only_the_claim_holder_flips_and_notifies() {
    let t = fresh_tmp("tk");
    let rec = t.join("rec");
    let run = t.join("run");
    std::fs::create_dir(&run).unwrap();
    let end = uptime() - 1;
    std::fs::write(state_file(&run, "k"), format!("running {end}\n")).unwrap();
    // Another stream holds the claim for this run: this one shows Done and leaves the rest to it.
    let claim = run.join(format!("gato-timer-k.end-{end}"));
    std::fs::write(&claim, "").unwrap();
    for v in ticks(&run, "k", 2, &rec) {
        assert_eq!(text_status(&v), ("Done".into(), "done".into()));
    }
    assert!(!rec.exists(), "only the claim holder notifies");
    assert!(std::fs::read_to_string(state_file(&run, "k"))
        .unwrap()
        .starts_with("running "));
    // Once the claim is gone it flips, notifies once and removes its own claim.
    std::fs::remove_file(&claim).unwrap();
    ticks(&run, "k", 2, &rec);
    assert_eq!(
        std::fs::read_to_string(&rec).unwrap(),
        "-a\nGato\n--\nTimer\nFocus done\n"
    );
    assert_eq!(
        std::fs::read_to_string(state_file(&run, "k")).unwrap(),
        "done\n"
    );
    assert!(!claim.exists());
}

#[test]
fn a_press_clears_stale_claim_files() {
    let t = fresh_tmp("tl");
    // A claim a killed stream left behind, for a run long gone.
    let stale = t.join("gato-timer-k.end-12345");
    std::fs::write(&stale, "").unwrap();
    let other = t.join("gato-timer-kk.end-12345");
    std::fs::write(&other, "").unwrap();
    press(&t, "k", "press", "5");
    assert!(!stale.exists(), "a new state clears old claims");
    assert!(other.exists(), "another id's claim is left alone");
    press(&t, "k", "reset", "5");
    assert!(state_file(&t, "k").exists());
}
