//! The `obs` behavior and action against a fake obs-websocket v5 server on 127.0.0.1 (built
//! with tungstenite, the same crate the daemon uses). No real OBS, no network: the keyring is a
//! stub `secret-tool` on a temp PATH, `.local` names go through a table resolver.

mod common;

use common::fake_obs::{Fake, Mode, CHALLENGE, SALT};
use gato_deck::daemon::Ev;
use gato_deck::lan::Resolver;
use gato_deck::obs::{self, codec, Pool, Target};
use gato_deck::render::LiveOutcome;
use gato_deck::sources::{SourceHub, SourceKey, SourceSpec};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

// ------------------------------------------------------------------ logs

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

fn logs_about(port: u16) -> Vec<String> {
    let tag = format!(":{port}");
    LOGS.lock()
        .unwrap()
        .iter()
        .filter(|l| l.contains(&tag))
        .cloned()
        .collect()
}

// ------------------------------------------------------------------ the hub side

fn temp_dir() -> common::TestDir {
    let dir = common::fresh_tmp("obs-");
    std::fs::create_dir(dir.join("bin")).unwrap();
    dir
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A stub `secret-tool` that answers `lookup gato <name>` with `value` and records its argv.
fn stub_keyring(dir: &Path, name: &str, value: &str) {
    write_script(
        &dir.join("bin/secret-tool"),
        &format!(
            r#"printf '%s\n' "$*" >> '{}'
[ "$1 $2 $3" = "lookup gato {name}" ] && printf '%s\n' '{value}'"#,
            dir.join("argv").display()
        ),
    );
}

fn test_path(dir: &Path) -> std::ffi::OsString {
    let mut p = dir.join("bin").into_os_string();
    p.push(":/usr/bin:/bin");
    p
}

fn obs_spec(params: Value, inputs: Value) -> SourceSpec {
    SourceSpec {
        behavior: "obs".into(),
        params: params.as_object().unwrap().clone(),
        dir: None,
        env: Vec::new(),
        hosts: Vec::new(),
        inputs: inputs
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    }
}

fn start(dir: &Path, spec: SourceSpec, resolver: Option<Resolver>) -> (SourceHub, Receiver<Ev>) {
    let (tx, rx) = channel();
    let mut hub = SourceHub::with_path(tx, test_path(dir));
    if let Some(r) = resolver {
        hub.set_resolver(r);
    }
    let key = spec.key();
    let wanted: HashSet<SourceKey> = [key.clone()].into();
    let specs: HashMap<SourceKey, SourceSpec> = [(key, spec)].into();
    hub.want(wanted, specs);
    (hub, rx)
}

/// The next state (or failure) reported within `wait` that satisfies `cond`.
fn wait_state(rx: &Receiver<Ev>, wait: Duration, cond: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + wait;
    let mut last = None;
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| panic!("no matching state; last: {last:?}"));
        match rx.recv_timeout(left) {
            Ok(Ev::Source { outcome, .. }) => {
                let v = match &outcome {
                    LiveOutcome::Ok(r) => r.data.clone().unwrap_or(Value::Null),
                    LiveOutcome::Failed(e) => json!({"failed": e}),
                };
                if cond(&v) {
                    return v;
                }
                last = Some(v);
            }
            Ok(_) => {}
            Err(_) => panic!("no matching state; last: {last:?}"),
        }
    }
}

fn wait_until(what: &str, wait: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + wait;
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn local_params(port: u16) -> Value {
    json!({"host": "127.0.0.1", "port": port.to_string(), "password": "{input.password}"})
}

// ------------------------------------------------------------------ tests

const PASSWORD: &str = "correct-horse-battery"; // privacy-ok: a test password for the fake OBS

#[test]
fn auth_initial_state_and_events_with_the_password_kept_private() {
    capture_logs();
    let dir = temp_dir();
    stub_keyring(&dir, "obs-test", PASSWORD);
    let fake = Fake::start(Mode::Normal, Some(PASSWORD));
    let (hub, rx) = start(
        &dir,
        obs_spec(
            local_params(fake.port),
            json!({"password": "secret:obs-test"}),
        ),
        None,
    );
    // Down until identified and read, then the initial values.
    let first = wait_state(&rx, Duration::from_secs(5), |_| true);
    assert_eq!(first["connected"], false);
    let st = wait_state(&rx, Duration::from_secs(10), |v| v["connected"] == true);
    assert_eq!(
        st,
        json!({"connected": true, "scene": "Intro", "streaming": false, "recording": true,
               "studio": true, "preview": "Next"})
    );
    // The auth string, not the password, went over the wire.
    let frames = fake.frames();
    let identify = frames.iter().find(|f| f["op"] == 1).unwrap();
    assert_eq!(
        identify["d"]["authentication"],
        codec::auth_string(PASSWORD, SALT, CHALLENGE)
    );
    assert_eq!(identify["d"]["eventSubscriptions"], 1092);
    let reads: Vec<String> = fake.requests().into_iter().map(|(k, _)| k).collect();
    for r in [
        "GetCurrentProgramScene",
        "GetStreamStatus",
        "GetRecordStatus",
        "GetStudioModeEnabled",
        "GetCurrentPreviewScene",
    ] {
        assert!(reads.contains(&r.to_string()), "{r} in {reads:?}");
    }

    // Events keep it current.
    fake.push("CurrentProgramSceneChanged", json!({"sceneName": "Live"}));
    wait_state(&rx, Duration::from_secs(5), |v| v["scene"] == "Live");
    fake.push(
        "StreamStateChanged",
        json!({"outputActive": true, "outputState": "OBS_WEBSOCKET_OUTPUT_STARTED"}),
    );
    wait_state(&rx, Duration::from_secs(5), |v| v["streaming"] == true);
    fake.push("RecordStateChanged", json!({"outputActive": false}));
    wait_state(&rx, Duration::from_secs(5), |v| v["recording"] == false);
    fake.push(
        "StudioModeStateChanged",
        json!({"studioModeEnabled": false}),
    );
    let st = wait_state(&rx, Duration::from_secs(5), |v| v["studio"] == false);
    assert_eq!(st["preview"], "");

    // The password is nowhere but the keyring's answer: not in a frame, a log line or argv.
    assert!(fake
        .frames
        .lock()
        .unwrap()
        .iter()
        .all(|f| !f.contains(PASSWORD)));
    assert!(LOGS.lock().unwrap().iter().all(|l| !l.contains(PASSWORD)));
    let argv = std::fs::read_to_string(dir.join("argv")).unwrap();
    assert_eq!(argv.trim(), "lookup gato obs-test");

    // The last user leaving closes the connection.
    drop(hub);
    wait_until("the connection closed", Duration::from_secs(5), || {
        fake.open() == 0
    });
}

#[test]
fn a_wrong_password_is_refused_and_retried_with_backoff() {
    capture_logs();
    let dir = temp_dir();
    stub_keyring(&dir, "obs-wrong", "not-the-password");
    let fake = Fake::start(Mode::Normal, Some(PASSWORD));
    let (_hub, rx) = start(
        &dir,
        obs_spec(
            local_params(fake.port),
            json!({"password": "secret:obs-wrong"}),
        ),
        None,
    );
    wait_until("three attempts", Duration::from_secs(10), || {
        fake.accepts().len() >= 3
    });
    let at = fake.accepts();
    let (gap1, gap2) = (at[1] - at[0], at[2] - at[1]);
    assert!(
        gap1 >= Duration::from_millis(900) && gap1 < Duration::from_millis(2500),
        "{gap1:?}"
    );
    assert!(
        gap2 >= Duration::from_millis(1900) && gap2 < Duration::from_millis(3500),
        "{gap2:?}"
    );
    // Never connected.
    while let Ok(ev) = rx.try_recv() {
        if let Ev::Source {
            outcome: LiveOutcome::Ok(r),
            ..
        } = ev
        {
            assert_eq!(r.data.unwrap()["connected"], false);
        }
    }
    let logs = logs_about(fake.port);
    assert!(
        logs.iter().any(|l| l.contains("OBS refused the password")),
        "{logs:?}"
    );
    assert_eq!(
        logs.iter().filter(|l| l.contains("refused")).count(),
        1,
        "one log line per reason: {logs:?}"
    );
    assert!(LOGS
        .lock()
        .unwrap()
        .iter()
        .all(|l| !l.contains("not-the-password")));
}

#[test]
fn a_password_obs_needs_but_the_block_lacks_is_explained() {
    capture_logs();
    let dir = temp_dir();
    let fake = Fake::start(Mode::Normal, Some(PASSWORD));
    let (_hub, _rx) = start(
        &dir,
        obs_spec(json!({"port": fake.port.to_string()}), json!({})),
        None,
    );
    wait_until("the log line", Duration::from_secs(5), || {
        logs_about(fake.port)
            .iter()
            .any(|l| l.contains("OBS asks for a password"))
    });
}

#[test]
fn actions_use_the_source_connection_with_the_right_payload() {
    let dir = temp_dir();
    stub_keyring(&dir, "obs-act", PASSWORD);
    let fake = Fake::start(Mode::Normal, Some(PASSWORD));
    let (hub, rx) = start(
        &dir,
        obs_spec(
            local_params(fake.port),
            json!({"password": "secret:obs-act"}),
        ),
        None,
    );
    wait_state(&rx, Duration::from_secs(10), |v| v["connected"] == true);
    let pool = hub.obs();
    assert_eq!(pool.len(), 1);
    let target = Target {
        host: "127.0.0.1".into(),
        port: fake.port,
        password: Some("obs-act".into()),
    };
    let data = |v: Value| -> Map<String, Value> { v.as_object().unwrap().clone() };
    let deadline = Instant::now() + Duration::from_secs(10);
    obs::send_action(
        &pool,
        &target,
        Some(PASSWORD),
        &Resolver::system(),
        "ToggleInputMute",
        &data(json!({"inputName": "Mic/Aux"})),
        deadline,
    )
    .unwrap();
    obs::send_action(
        &pool,
        &target,
        Some(PASSWORD),
        &Resolver::system(),
        "ToggleRecord",
        &Map::new(),
        deadline,
    )
    .unwrap();
    let e = obs::send_action(
        &pool,
        &target,
        Some(PASSWORD),
        &Resolver::system(),
        "SetCurrentProgramScene",
        &data(json!({"sceneName": "Missing"})),
        deadline,
    )
    .unwrap_err();
    assert_eq!(
        e,
        "OBS refused the request (code 600): No source was found by the name of `Missing`."
    );
    assert_eq!(fake.accepts().len(), 1, "one shared connection");
    let reqs = fake.requests();
    assert!(reqs.contains(&("ToggleInputMute".into(), json!({"inputName": "Mic/Aux"}))));
    assert!(reqs.contains(&("ToggleRecord".into(), Value::Null)));
    assert!(reqs.contains(&(
        "SetCurrentProgramScene".into(),
        json!({"sceneName": "Missing"})
    )));
}

#[test]
fn a_burst_of_studio_mode_events_reads_the_preview_a_bounded_number_of_times() {
    let dir = temp_dir();
    let fake = Fake::start(Mode::Normal, None);
    let (_hub, rx) = start(
        &dir,
        obs_spec(json!({"port": fake.port.to_string()}), json!({})),
        None,
    );
    wait_state(&rx, Duration::from_secs(10), |v| v["connected"] == true);
    let reads = || {
        fake.requests()
            .iter()
            .filter(|(k, _)| k == "GetCurrentPreviewScene")
            .count()
    };
    let before = reads();
    for _ in 0..200 {
        fake.push("StudioModeStateChanged", json!({"studioModeEnabled": true}));
    }
    fake.push("CurrentProgramSceneChanged", json!({"sceneName": "After"}));
    wait_state(&rx, Duration::from_secs(5), |v| v["scene"] == "After");
    std::thread::sleep(Duration::from_millis(300));
    let sent = reads() - before;
    assert!(
        (1..=obs::MAX_OUTSTANDING).contains(&sent),
        "one preview read at a time, never past the cap: {sent}"
    );
}

/// A flood of OBS events is coalesced: subscribers get the newest state at most every
/// `FORWARD_EVERY` (50 ms), so ~20 Source events (and redraws) a second, and the last state
/// always arrives.
#[test]
fn a_flood_of_scene_changes_reaches_subscribers_coalesced() {
    let dir = temp_dir();
    let fake = Fake::start(Mode::Normal, None);
    let (_hub, rx) = start(
        &dir,
        obs_spec(json!({"port": fake.port.to_string()}), json!({})),
        None,
    );
    wait_state(&rx, Duration::from_secs(10), |v| v["connected"] == true);
    while rx.try_recv().is_ok() {}
    // About 400 scene changes a second for 1.5 s (under the 1000/s flood guard).
    let started = Instant::now();
    let mut n = 0;
    while started.elapsed() < Duration::from_millis(1500) {
        for _ in 0..4 {
            fake.push(
                "CurrentProgramSceneChanged",
                json!({"sceneName": format!("S{n}")}),
            );
            n += 1;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    fake.push("CurrentProgramSceneChanged", json!({"sceneName": "Last"}));
    let mut events = 0;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .expect("the last scene never arrived");
        match rx.recv_timeout(left) {
            Ok(Ev::Source { outcome, .. }) => {
                events += 1;
                if let LiveOutcome::Ok(r) = &outcome {
                    if r.data.as_ref().is_some_and(|d| d["scene"] == "Last") {
                        break;
                    }
                }
            }
            Ok(_) => {}
            Err(_) => panic!("the last scene never arrived"),
        }
    }
    let secs = started.elapsed().as_secs_f64();
    assert!(n > 400, "the fake sent a flood: {n}");
    assert!(
        (events as f64) <= secs * 20.0 + 5.0,
        "{events} Source events in {secs:.2} s for {n} scene changes: not coalesced"
    );
    // Nothing more trails in after the last state.
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !matches!(rx.try_recv(), Ok(Ev::Source { .. })),
        "no stale state after the newest"
    );
}

#[test]
fn a_request_outside_the_allowlist_never_reaches_obs() {
    let fake = Fake::start(Mode::Normal, None);
    let e = obs::send_action(
        &Pool::default(),
        &Target {
            host: "127.0.0.1".into(),
            port: fake.port,
            password: None,
        },
        None,
        &Resolver::system(),
        "Shutdown",
        &Map::new(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap_err();
    assert_eq!(e, "obs request 'Shutdown' is not allowed");
    std::thread::sleep(Duration::from_millis(200));
    assert!(fake.accepts().is_empty(), "no connection was opened");
}

#[test]
fn a_press_while_down_retries_at_once_instead_of_waiting_out_the_backoff() {
    let dir = temp_dir();
    let port = Fake::free_port();
    let (hub, rx) = start(
        &dir,
        obs_spec(json!({"port": port.to_string()}), json!({})),
        None,
    );
    // Let the backoff grow: attempts at 0, 1, 3 and 7 s, the next one not before 15 s.
    std::thread::sleep(Duration::from_secs(8));
    let fake = Fake::start_on(port, Mode::Normal, None);
    let pressed = Instant::now();
    obs::send_action(
        &hub.obs(),
        &Target {
            host: "127.0.0.1".into(),
            port,
            password: None,
        },
        None,
        &Resolver::system(),
        "ToggleRecord",
        &Map::new(),
        Instant::now() + Duration::from_secs(10),
    )
    .unwrap();
    assert!(
        pressed.elapsed() < Duration::from_secs(4),
        "{:?}",
        pressed.elapsed()
    );
    assert_eq!(
        fake.accepts().len(),
        1,
        "the shared connection, not a second one"
    );
    assert!(fake
        .requests()
        .contains(&("ToggleRecord".into(), Value::Null)));
    wait_state(&rx, Duration::from_secs(5), |v| v["connected"] == true);
}

#[test]
fn an_input_param_follows_that_inputs_mute() {
    let dir = temp_dir();
    let fake = Fake::start(Mode::Normal, None);
    let port = fake.port.to_string();
    let (_hub, rx) = start(
        &dir,
        obs_spec(
            json!({"port": port, "input": "{input.mic}"}),
            json!({"mic": "Mic"}),
        ),
        None,
    );
    let st = wait_state(&rx, Duration::from_secs(10), |v| v["muted"] == true);
    assert_eq!(st["connected"], true);
    let subscribed = fake
        .frames()
        .iter()
        .any(|f| (f["op"] == 1 || f["op"] == 3) && f["d"]["eventSubscriptions"] == 1100);
    assert!(subscribed, "Inputs events are on: {:?}", fake.frames());
    assert!(fake
        .requests()
        .contains(&("GetInputMute".into(), json!({"inputName": "Mic"}))));
    fake.push(
        "InputMuteStateChanged",
        json!({"inputName": "Mic", "inputMuted": false}),
    );
    wait_state(&rx, Duration::from_secs(5), |v| v["muted"] == false);
    // Another input's event changes nothing; a source without `input` has no `muted`.
    let (_hub2, rx2) = start(&dir, obs_spec(json!({"port": port}), json!({})), None);
    let plain = wait_state(&rx2, Duration::from_secs(10), |v| v["connected"] == true);
    assert!(plain.get("muted").is_none(), "{plain}");
    // An input OBS does not have reads as not muted.
    let (_hub3, rx3) = start(
        &dir,
        obs_spec(json!({"port": port, "input": "Nope"}), json!({})),
        None,
    );
    let none = wait_state(&rx3, Duration::from_secs(10), |v| v["connected"] == true);
    assert_eq!(none["muted"], false);
}

#[test]
fn an_action_without_a_source_opens_and_closes_its_own_connection() {
    let fake = Fake::start(Mode::Normal, None);
    let pool = Pool::default();
    let target = Target {
        host: "localhost".into(),
        port: fake.port,
        password: None,
    };
    obs::send_action(
        &pool,
        &target,
        None,
        &Resolver::system(),
        "SetStudioModeEnabled",
        &json!({"studioModeEnabled": true})
            .as_object()
            .unwrap()
            .clone(),
        Instant::now() + Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(
        fake.requests(),
        [(
            "SetStudioModeEnabled".to_string(),
            json!({"studioModeEnabled": true})
        )]
    );
    wait_until("the connection closed", Duration::from_secs(5), || {
        fake.open() == 0
    });
    assert!(pool.is_empty());
}

#[test]
fn a_server_that_never_says_hello_is_dropped_and_retried() {
    capture_logs();
    let fake = Fake::start(Mode::Silent, None);
    // An action's own connection gives up at its deadline.
    let started = Instant::now();
    let e = obs::send_action(
        &Pool::default(),
        &Target {
            host: "127.0.0.1".into(),
            port: fake.port,
            password: None,
        },
        None,
        &Resolver::system(),
        "ToggleStream",
        &Map::new(),
        Instant::now() + Duration::from_millis(800),
    )
    .unwrap_err();
    assert!(e.contains("did not say hello"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(3));

    // A source's connection gives up after the handshake deadline and backs off.
    let dir = temp_dir();
    let (_hub, rx) = start(
        &dir,
        obs_spec(json!({"port": fake.port.to_string()}), json!({})),
        None,
    );
    let first = wait_state(&rx, Duration::from_secs(5), |_| true);
    assert_eq!(first["connected"], false);
    wait_until("a retry", Duration::from_secs(16), || {
        fake.accepts().len() >= 3
    });
    let at = fake.accepts();
    let gap = at[2] - at[1];
    assert!(
        gap >= Duration::from_secs(10) && gap < Duration::from_secs(13),
        "handshake deadline plus 1 s: {gap:?}"
    );
    assert!(logs_about(fake.port)
        .iter()
        .any(|l| l.contains("did not say hello")));
}

#[test]
fn a_message_that_trickles_in_cannot_outlast_the_request_deadline() {
    capture_logs();
    let fake = Fake::start(Mode::Drip, None);
    let started = Instant::now();
    let e = obs::send_action(
        &Pool::default(),
        &Target {
            host: "127.0.0.1".into(),
            port: fake.port,
            password: None,
        },
        None,
        &Resolver::system(),
        "ToggleStream",
        &Map::new(),
        Instant::now() + Duration::from_millis(800),
    )
    .unwrap_err();
    assert!(e.contains("did not say hello"), "{e}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the deadline held: {:?}",
        started.elapsed()
    );
}

#[test]
fn a_server_that_stops_answering_requests_is_dropped_and_retried() {
    capture_logs();
    let dir = temp_dir();
    let fake = Fake::start(Mode::Mute, None);
    let (_hub, _rx) = start(
        &dir,
        obs_spec(json!({"port": fake.port.to_string()}), json!({})),
        None,
    );
    wait_until("a retry", Duration::from_secs(15), || {
        fake.accepts().len() >= 2
    });
    let at = fake.accepts();
    let gap = at[1] - at[0];
    assert!(
        gap >= Duration::from_secs(10) && gap < Duration::from_secs(13),
        "request deadline plus 1 s: {gap:?}"
    );
    assert!(logs_about(fake.port)
        .iter()
        .any(|l| l.contains("stopped answering requests")));
}

#[test]
fn a_huge_frame_drops_the_connection_and_it_backs_off() {
    capture_logs();
    let dir = temp_dir();
    let fake = Fake::start(Mode::Huge, None);
    let (_hub, _rx) = start(
        &dir,
        obs_spec(json!({"port": fake.port.to_string()}), json!({})),
        None,
    );
    wait_until("two attempts", Duration::from_secs(8), || {
        fake.accepts().len() >= 2
    });
    let at = fake.accepts();
    assert!(at[1] - at[0] >= Duration::from_millis(900));
    let logs = logs_about(fake.port);
    assert!(logs.iter().any(|l| l.contains("over 1 MiB")), "{logs:?}");
}

#[test]
fn a_flooding_server_is_dropped() {
    capture_logs();
    let dir = temp_dir();
    let fake = Fake::start(Mode::Flood, None);
    let (_hub, _rx) = start(
        &dir,
        obs_spec(json!({"port": fake.port.to_string()}), json!({})),
        None,
    );
    wait_until("the flood log line", Duration::from_secs(10), || {
        logs_about(fake.port)
            .iter()
            .any(|l| l.contains("too many messages"))
    });
}

#[test]
fn local_names_are_pinned_and_public_answers_never_contacted() {
    capture_logs();
    let dir = temp_dir();
    let fake = Fake::start(Mode::Normal, None);
    let resolver = Resolver::table(
        [
            ("obs.local".to_string(), vec!["127.0.0.1".parse().unwrap()]),
            (
                "evil.local".to_string(),
                vec!["93.184.216.34".parse().unwrap()],
            ),
        ]
        .into_iter()
        .collect(),
    );
    let (_hub, rx) = start(
        &dir,
        obs_spec(
            json!({"host": "{input.host}", "port": fake.port.to_string()}),
            json!({"host": "obs.local"}),
        ),
        Some(resolver.clone()),
    );
    wait_state(&rx, Duration::from_secs(10), |v| v["connected"] == true);

    let (_hub2, rx2) = start(
        &dir,
        obs_spec(
            json!({"host": "{input.host}", "port": fake.port.to_string()}),
            json!({"host": "evil.local"}),
        ),
        Some(resolver.clone()),
    );
    wait_until("the refusal", Duration::from_secs(5), || {
        logs_about(fake.port)
            .iter()
            .any(|l| l.contains("evil.local") && l.contains("outside your network"))
    });
    let st = wait_state(&rx2, Duration::from_secs(1), |_| true);
    assert_eq!(st["connected"], false);
    assert_eq!(fake.accepts().len(), 1, "only obs.local reached the server");
    let e = obs::send_action(
        &Pool::default(),
        &Target {
            host: "evil.local".into(),
            port: fake.port,
            password: None,
        },
        None,
        &resolver,
        "ToggleStream",
        &Map::new(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap_err();
    assert!(e.contains("outside your network"), "{e}");
}

#[test]
fn a_plain_text_password_input_is_refused() {
    let dir = temp_dir();
    let (_hub, rx) = start(
        &dir,
        obs_spec(
            json!({"password": "{input.password}"}),
            json!({"password": "hunter2"}),
        ),
        None,
    );
    let st = wait_state(&rx, Duration::from_secs(5), |_| true);
    let e = st["failed"].as_str().unwrap();
    assert!(e.contains("keyring") && !e.contains("hunter2"), "{e}");
    let _ = BTreeMap::<String, Value>::new();
}
