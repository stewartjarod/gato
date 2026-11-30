//! Process tests for the source hub's `program` behavior: polls, streams, caps, backoff,
//! inputs in the environment, secrets kept off argv and logs, and stop killing children.

mod common;

use gato_deck::daemon::Ev;
use gato_deck::render::LiveOutcome;
use gato_deck::sources::{SourceHub, SourceKey, SourceSpec, POLL_RETAIN};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

// ------------------------------------------------------------------ helpers

/// Every log line any test produced, so the secret test can scan them.
static LOGS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LOGGER_INIT: Once = Once::new();

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        LOGS.lock().unwrap().push(format!("{}", record.args()));
    }
    fn flush(&self) {}
}

fn capture_logs() {
    LOGGER_INIT.call_once(|| {
        log::set_logger(&Capture).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
}

/// A fresh, unique temp dir for one test, removed when it ends.
fn temp_dir(tag: &str) -> common::TestDir {
    let dir = common::fresh_tmp(&format!("s{tag}-"));
    std::fs::create_dir(dir.join("bin")).unwrap();
    dir
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// PATH for the hub: the test's `bin` dir first, then the real PATH (for sh, printf, ...).
fn test_path(dir: &Path) -> std::ffi::OsString {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let mut p = bin.into_os_string();
    p.push(":");
    p.push(std::env::var_os("PATH").unwrap_or_default());
    p
}

fn program(dir: &Path, params: Value, inputs: &[(&str, Value)]) -> SourceSpec {
    let Value::Object(params) = params else {
        panic!("params must be an object")
    };
    SourceSpec {
        behavior: "program".into(),
        params,
        dir: Some(dir.to_path_buf()),
        env: Vec::new(),
        hosts: Vec::new(),
        inputs: inputs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
    }
}

/// Start one source on a fresh hub; returns the hub, its key and the event receiver.
fn start(dir: &Path, spec: SourceSpec) -> (SourceHub, SourceKey, Receiver<Ev>) {
    let (tx, rx) = channel();
    let mut hub = SourceHub::with_path(tx, test_path(dir));
    let key = spec.key();
    let wanted: HashSet<SourceKey> = [key.clone()].into();
    let specs: HashMap<SourceKey, SourceSpec> = [(key.clone(), spec)].into();
    hub.want(wanted, specs);
    hub.tick(Instant::now());
    (hub, key, rx)
}

/// Next `Ev::Source` within `wait`.
fn next_source(rx: &Receiver<Ev>, wait: Duration) -> Option<(SourceKey, LiveOutcome)> {
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        match rx.recv_timeout(left) {
            Ok(Ev::Source { key, outcome }) => return Some((key, outcome)),
            Ok(_) => continue,
            Err(_) => return None,
        }
    }
}

fn text_of(o: &LiveOutcome) -> Option<String> {
    match o {
        LiveOutcome::Ok(r) => r.text.clone(),
        LiveOutcome::Failed(_) => None,
    }
}

fn count_lines(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

fn pid_alive(pid: &str) -> bool {
    Path::new("/proc").join(pid).exists()
}

// ------------------------------------------------------------------ tests

#[test]
fn identical_sources_share_one_key() {
    let dir = Path::new("/blocks/github-ci");
    let a = program(
        dir,
        json!({"run": "./ci.sh", "args": ["{input.repo}"], "every": 120}),
        &[("repo", json!("acme/widgets"))],
    );
    let b = a.clone();
    assert_eq!(a.key(), b.key());

    let other_input = program(
        dir,
        json!({"run": "./ci.sh", "args": ["{input.repo}"], "every": 120}),
        &[("repo", json!("acme/other"))],
    );
    assert_ne!(a.key(), other_input.key());

    // Inputs reach the program through the environment too, so an input that no template
    // mentions still makes a different source.
    let env_only_a = program(
        dir,
        json!({"run": "./ci.sh"}),
        &[("tok", json!("secret:a"))],
    );
    let env_only_b = program(
        dir,
        json!({"run": "./ci.sh"}),
        &[("tok", json!("secret:b"))],
    );
    assert_ne!(env_only_a.key(), env_only_b.key());

    let other_dir = program(
        Path::new("/blocks/fork"),
        json!({"run": "./ci.sh", "args": ["{input.repo}"], "every": 120}),
        &[("repo", json!("acme/widgets"))],
    );
    assert_ne!(a.key(), other_dir.key());

    // Param order in the JSON does not matter.
    let mut p1 = Map::new();
    p1.insert("run".into(), json!("x"));
    p1.insert("every".into(), json!(5));
    let mut p2 = Map::new();
    p2.insert("every".into(), json!(5));
    p2.insert("run".into(), json!("x"));
    let s1 = SourceSpec {
        params: p1,
        ..program(dir, json!({}), &[])
    };
    let s2 = SourceSpec {
        params: p2,
        ..program(dir, json!({}), &[])
    };
    assert_eq!(s1.key(), s2.key());
    assert!(!a.key().as_str().is_empty());
}

#[test]
fn poll_output_over_cap_is_an_error() {
    let dir = temp_dir("cap");
    write_script(
        &dir.join("big.sh"),
        r#"printf '{"text":"'; head -c 70000 /dev/zero | tr '\0' x; printf '"}\n'"#,
    );
    let (_hub, _key, rx) = start(&dir, program(&dir, json!({"run": "./big.sh"}), &[]));
    let (_, outcome) = next_source(&rx, Duration::from_secs(10)).expect("an outcome");
    match outcome {
        LiveOutcome::Failed(msg) => assert!(msg.contains("64 KiB"), "{msg}"),
        other => panic!("expected an over-cap error, got {other:?}"),
    }
}

#[test]
fn poll_runs_and_refresh_runs_again_now() {
    let dir = temp_dir("poll");
    let count = dir.join("count");
    write_script(
        &dir.join("poll.sh"),
        &format!(
            r#"echo run >> '{}'; printf '{{"text":"%s"}}\n' "$(pwd)""#,
            count.display()
        ),
    );
    let (mut hub, key, rx) = start(&dir, program(&dir, json!({"run": "./poll.sh"}), &[]));
    let (k, outcome) = next_source(&rx, Duration::from_secs(10)).expect("first poll");
    assert_eq!(k, key);
    // cwd is the block folder.
    let cwd = std::fs::canonicalize(&dir).unwrap();
    assert_eq!(text_of(&outcome), Some(cwd.display().to_string()));
    hub.tick(Instant::now());
    assert_eq!(
        hub.last(&key),
        Some(&outcome),
        "last() reflects the drained result"
    );

    // every defaults to 60 s: another tick does not run it again.
    hub.tick(Instant::now());
    assert!(next_source(&rx, Duration::from_millis(500)).is_none());

    // refresh runs now and once more a second later.
    hub.refresh(&key);
    hub.tick(Instant::now());
    assert!(next_source(&rx, Duration::from_secs(10)).is_some());
    hub.tick(Instant::now() + Duration::from_millis(1100));
    assert!(next_source(&rx, Duration::from_secs(10)).is_some());
    assert_eq!(count_lines(&count), 3);
}

#[test]
fn v1_inline_sources_run_verbatim_in_a_shell() {
    let dir = temp_dir("v1");
    // Braces are not templates in a v1 source (Ruling R1), and there is no block dir.
    let spec = SourceSpec {
        behavior: "program".into(),
        params:
            json!({"run": r#"echo '{"text":"v1"}'"#, "every": 5, "mode": "poll", "shell": true})
                .as_object()
                .unwrap()
                .clone(),
        dir: None,
        env: Vec::new(),
        hosts: Vec::new(),
        inputs: BTreeMap::new(),
    };
    let (_hub, _key, rx) = start(&dir, spec);
    let (_, outcome) = next_source(&rx, Duration::from_secs(10)).expect("an outcome");
    assert_eq!(text_of(&outcome).as_deref(), Some("v1"));
}

#[test]
fn stream_lines_become_updates() {
    let dir = temp_dir("stream");
    write_script(
        &dir.join("s.sh"),
        r#"for i in 1 2 3; do printf '{"text":"%s"}\n' "$i"; sleep 0.2; done; sleep 30"#,
    );
    let (_hub, key, rx) = start(
        &dir,
        program(&dir, json!({"run": "./s.sh", "mode": "stream"}), &[]),
    );
    let mut got = Vec::new();
    for _ in 0..3 {
        let (k, outcome) = next_source(&rx, Duration::from_secs(5)).expect("a stream update");
        assert_eq!(k, key);
        got.push(text_of(&outcome).unwrap_or_default());
    }
    assert_eq!(got, vec!["1", "2", "3"]);
}

#[test]
fn stream_flood_line_is_an_error_and_restarts() {
    let dir = temp_dir("flood");
    let starts = dir.join("starts");
    write_script(
        &dir.join("flood.sh"),
        &format!(
            "echo start >> '{}'; head -c 20000 /dev/zero | tr '\\0' x; echo; sleep 30",
            starts.display()
        ),
    );
    let (_hub, _key, rx) = start(
        &dir,
        program(&dir, json!({"run": "./flood.sh", "mode": "stream"}), &[]),
    );
    let (_, outcome) = next_source(&rx, Duration::from_secs(5)).expect("an error");
    assert_eq!(outcome, LiveOutcome::Failed("line over 16 KiB".into()));
    // Restarted after the 1 s backoff.
    let deadline = Instant::now() + Duration::from_secs(5);
    while count_lines(&starts) < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(count_lines(&starts) >= 2, "the stream was restarted");
}

#[test]
fn stream_bursts_coalesce_to_the_last_line() {
    let dir = temp_dir("burst");
    write_script(
        &dir.join("burst.sh"),
        r#"i=1; while [ $i -le 500 ]; do echo "{\"text\":\"$i\"}"; i=$((i+1)); done; sleep 30"#,
    );
    let (_hub, _key, rx) = start(
        &dir,
        program(&dir, json!({"run": "./burst.sh", "mode": "stream"}), &[]),
    );
    let mut seen = Vec::new();
    while let Some((_, outcome)) = next_source(&rx, Duration::from_millis(1500)) {
        match outcome {
            LiveOutcome::Ok(r) => seen.push(r.text.unwrap_or_default()),
            LiveOutcome::Failed(msg) => panic!("a burst is not a failure: {msg}"),
        }
    }
    assert_eq!(seen.last().map(String::as_str), Some("500"), "{seen:?}");
    assert!(seen.len() <= 20, "{} events for one burst", seen.len());
}

#[test]
fn sustained_stream_flood_is_an_error_and_restarts() {
    let dir = temp_dir("lines");
    let starts = dir.join("starts");
    write_script(
        &dir.join("chatty.sh"),
        &format!(
            r#"echo start >> '{}'; while :; do echo '{{"text":"x"}}'; done"#,
            starts.display()
        ),
    );
    let started = Instant::now();
    let (_hub, _key, rx) = start(
        &dir,
        program(&dir, json!({"run": "./chatty.sh", "mode": "stream"}), &[]),
    );
    let mut updates = 0;
    let failure = loop {
        match next_source(&rx, Duration::from_secs(6)).expect("an error within 6 s") {
            (_, LiveOutcome::Ok(_)) => updates += 1,
            (_, LiveOutcome::Failed(msg)) => break msg,
        }
    };
    let took = started.elapsed();
    assert_eq!(failure, "stream over 1000 lines a second");
    assert!(took >= Duration::from_secs(2), "tripped after {took:?}");
    let bound = (took.as_secs_f64() * 20.0) as usize + 5;
    assert!(updates <= bound, "{updates} updates in {took:?}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while count_lines(&starts) < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        count_lines(&starts) >= 2,
        "the stream was restarted after a backoff"
    );
}

#[test]
fn a_flood_of_blank_lines_is_a_flood_too() {
    let dir = temp_dir("blank");
    write_script(&dir.join("blank.sh"), "while :; do echo; done");
    let (_hub, _key, rx) = start(
        &dir,
        program(&dir, json!({"run": "./blank.sh", "mode": "stream"}), &[]),
    );
    match next_source(&rx, Duration::from_secs(6)).expect("an error within 6 s") {
        (_, LiveOutcome::Failed(msg)) => assert_eq!(msg, "stream over 1000 lines a second"),
        (_, other) => panic!("blank lines are no update: {other:?}"),
    }
}

#[test]
fn unwanted_poll_runs_on_and_an_expired_one_is_killed() {
    let dir = temp_dir("pollkill");
    let pidfile = dir.join("pid");
    write_script(
        &dir.join("slow.sh"),
        &format!(r#"echo $$ > '{}'; sleep 30 & wait"#, pidfile.display()),
    );
    let (mut hub, _key, rx) = start(
        &dir,
        program(&dir, json!({"run": "./slow.sh", "every": 20}), &[]),
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while !pidfile.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(50));
    let pid = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .to_string();
    assert!(pid_alive(&pid));
    // No longer wanted: the run in flight is left to finish.
    hub.want(HashSet::new(), HashMap::new());
    hub.tick(Instant::now());
    std::thread::sleep(Duration::from_millis(200));
    assert!(pid_alive(&pid), "an unwanted poll's run is not cancelled");
    // Unwanted for longer than the retain period: the slot goes and its child is killed.
    hub.tick(Instant::now() + POLL_RETAIN + Duration::from_secs(1));
    let deadline = Instant::now() + Duration::from_secs(3);
    while pid_alive(&pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!pid_alive(&pid), "poll child {pid} outlived its source");
    assert!(
        next_source(&rx, Duration::from_millis(300)).is_none(),
        "a cancelled poll reports nothing"
    );
}

#[test]
fn unwanted_poll_keeps_its_schedule_and_result() {
    let dir = temp_dir("pollkeep");
    let runs = dir.join("runs");
    write_script(
        &dir.join("count.sh"),
        &format!(
            r#"echo run >> '{}'; printf '{{"text":"n"}}'"#,
            runs.display()
        ),
    );
    let spec = program(&dir, json!({"run": "./count.sh", "every": 20}), &[]);
    let (mut hub, key, rx) = start(&dir, spec.clone());
    next_source(&rx, Duration::from_secs(5)).expect("first run");
    hub.tick(Instant::now());
    assert!(hub.last(&key).is_some());

    // Away and back within `every`: no new run, and the result is still there.
    hub.want(HashSet::new(), HashMap::new());
    hub.tick(Instant::now());
    assert!(
        hub.last(&key).is_some(),
        "an unwanted poll keeps its result"
    );
    hub.want([key.clone()].into(), [(key.clone(), spec)].into());
    for _ in 0..10 {
        hub.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(
        count_lines(&runs),
        1,
        "wanting it again resumes its schedule"
    );
    assert!(hub.last(&key).is_some());
}

#[test]
fn relative_programs_stay_in_the_block_folder() {
    let dir = temp_dir("escape");
    let (_hub, _key, rx) = start(
        &dir,
        program(
            &dir,
            json!({"run": "./bin/{input.tool}"}),
            &[("tool", json!("../../x"))],
        ),
    );
    let (_, outcome) = next_source(&rx, Duration::from_secs(5)).expect("an outcome");
    // An input can never pick the program, so it cannot walk out of the folder either.
    match outcome {
        LiveOutcome::Failed(msg) => assert!(msg.contains("cannot choose the program"), "{msg}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn crash_loop_backs_off() {
    let dir = temp_dir("crash");
    let starts = dir.join("starts");
    write_script(
        &dir.join("crash.sh"),
        &format!("echo start >> '{}'; exit 1", starts.display()),
    );
    let (_hub, _key, _rx) = start(
        &dir,
        program(&dir, json!({"run": "./crash.sh", "mode": "stream"}), &[]),
    );
    std::thread::sleep(Duration::from_secs(5));
    let n = count_lines(&starts);
    assert!((2..=4).contains(&n), "{n} starts in 5 s");
}

#[test]
fn inputs_arrive_in_env_not_argv() {
    let dir = temp_dir("env");
    write_script(
        &dir.join("env.sh"),
        r#"printf '{"text":"%s","title":"%s"}\n' "$GATO_INPUT_REPO" "$*""#,
    );
    let (_hub, _key, rx) = start(
        &dir,
        program(
            &dir,
            json!({"run": "./env.sh", "args": ["fixed"]}),
            &[("repo", json!("acme/widgets"))],
        ),
    );
    let (_, outcome) = next_source(&rx, Duration::from_secs(10)).expect("an outcome");
    let LiveOutcome::Ok(r) = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(r.text.as_deref(), Some("acme/widgets"));
    assert_eq!(r.title.as_deref(), Some("fixed"));
}

#[test]
fn input_names_become_env_names() {
    let dir = temp_dir("envname");
    write_script(
        &dir.join("env.sh"),
        r#"printf '{"text":"%s"}\n' "$GATO_INPUT_MY_REPO""#,
    );
    let (_hub, _key, rx) = start(
        &dir,
        program(&dir, json!({"run": "./env.sh"}), &[("my-repo", json!(7))]),
    );
    let (_, outcome) = next_source(&rx, Duration::from_secs(10)).expect("an outcome");
    assert_eq!(text_of(&outcome).as_deref(), Some("7"));
}

#[test]
fn secret_values_never_reach_argv_or_logs() {
    capture_logs();
    let dir = temp_dir("secret");
    let name = format!("tok-{}", std::process::id());
    write_script(
        &dir.join("bin/secret-tool"),
        &format!(r#"[ "$1 $2 $3" = "lookup gato {name}" ] && printf 's3cr3t\n'"#),
    );
    let cmdline = dir.join("cmdline");
    write_script(
        &dir.join("show.sh"),
        &format!(
            r#"tr '\0' ' ' < /proc/$$/cmdline > '{}'; printf '{{"text":"%s","title":"%s"}}\n' "$GATO_INPUT_TOKEN" "$*""#,
            cmdline.display()
        ),
    );
    let (_hub, _key, rx) = start(
        &dir,
        program(
            &dir,
            json!({"run": "./show.sh", "args": ["a", "{input.token}", "b"]}),
            &[("token", json!(format!("secret:{name}")))],
        ),
    );
    let (_, outcome) = next_source(&rx, Duration::from_secs(10)).expect("an outcome");
    let LiveOutcome::Ok(r) = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(
        r.text.as_deref(),
        Some("s3cr3t"),
        "the env carries the value"
    );
    assert_eq!(r.title.as_deref(), Some("a  b"), "the arg renders empty");
    let argv = std::fs::read_to_string(&cmdline).unwrap();
    assert!(argv.contains("show.sh"), "{argv}");
    assert!(!argv.contains("s3cr3t"), "secret on argv: {argv}");
    assert!(!argv.contains("secret:"), "placeholder on argv: {argv}");

    let logs = LOGS.lock().unwrap();
    assert!(logs.iter().all(|l| !l.contains("s3cr3t")), "{logs:?}");
    assert!(
        logs.iter()
            .any(|l| l.contains("token") && l.contains("secret")),
        "a warning names the input: {logs:?}"
    );
}

#[test]
fn shell_runs_never_see_secrets_either() {
    let dir = temp_dir("secretsh");
    let name = format!("sh-{}", std::process::id());
    write_script(&dir.join("bin/secret-tool"), "printf 'hunter2'");
    let (_hub, _key, rx) = start(
        &dir,
        program(
            &dir,
            json!({"run": r#"printf '{{"text":"%s","title":"%s"}' "$GATO_INPUT_PW" "$*""#, "shell": true}),
            &[("pw", json!(format!("secret:{name}")))],
        ),
    );
    let (_, outcome) = next_source(&rx, Duration::from_secs(10)).expect("an outcome");
    let LiveOutcome::Ok(r) = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(r.text.as_deref(), Some("hunter2"));
    assert_eq!(r.title.as_deref(), Some(""));
}

#[test]
fn stopped_stream_child_is_killed_after_grace() {
    let dir = temp_dir("stop");
    let pidfile = dir.join("pid");
    write_script(
        &dir.join("long.sh"),
        &format!(
            r#"echo $$ > '{}'; printf '{{"text":"up"}}\n'; sleep 30 & wait"#,
            pidfile.display()
        ),
    );
    let (mut hub, _key, rx) = start(
        &dir,
        program(&dir, json!({"run": "./long.sh", "mode": "stream"}), &[]),
    );
    next_source(&rx, Duration::from_secs(5)).expect("started");
    let pid = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .to_string();
    assert!(pid_alive(&pid));

    let t0 = Instant::now();
    hub.want(HashSet::new(), HashMap::new());
    hub.tick(t0 + Duration::from_secs(1));
    std::thread::sleep(Duration::from_millis(200));
    assert!(pid_alive(&pid), "still within the 5 s grace");

    hub.tick(t0 + Duration::from_secs(6));
    let deadline = Instant::now() + Duration::from_secs(3);
    while pid_alive(&pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!pid_alive(&pid), "child {pid} was not reaped");
}

#[test]
fn dropping_the_hub_kills_streams() {
    let dir = temp_dir("drop");
    let pidfile = dir.join("pid");
    write_script(
        &dir.join("long.sh"),
        &format!(
            r#"echo $$ > '{}'; printf '{{"text":"up"}}\n'; sleep 30 & wait"#,
            pidfile.display()
        ),
    );
    let (hub, _key, rx) = start(
        &dir,
        program(&dir, json!({"run": "./long.sh", "mode": "stream"}), &[]),
    );
    next_source(&rx, Duration::from_secs(5)).expect("started");
    let pid = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .to_string();
    drop(hub);
    let deadline = Instant::now() + Duration::from_secs(3);
    while pid_alive(&pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!pid_alive(&pid), "child {pid} outlived the hub");
}

#[test]
fn a_per_control_source_sees_its_gato_control() {
    let dir = temp_dir("per-control");
    write_script(
        &dir.join("p.sh"),
        r#"printf '{"text":"%s"}' "$GATO_CONTROL""#,
    );
    let mut spec = program(
        &dir,
        json!({"run": "./p.sh", "every": 60, "per_control": true}),
        &[],
    );
    let shared = spec.clone();
    spec.env = vec![("GATO_CONTROL".into(), "S1:2:key:7".into())];
    assert_ne!(
        spec.key(),
        shared.key(),
        "the control id is part of the key"
    );
    let (_hub, _key, rx) = start(&dir, spec);
    let (_, out) = next_source(&rx, Duration::from_secs(5)).expect("a report");
    assert_eq!(text_of(&out).as_deref(), Some("S1:2:key:7"));
}
