//! `gato doctor`: every check against stubs. systemctl, curl, avahi-browse, gato-webcam, pkexec
//! and sudo are recorder stubs on a temp PATH (nothing else is on it), the daemon is a fake on a
//! short socket path, HOME is a temp folder and the udev rule and plugin folder are temp paths
//! (the GATO_TEST=1 hooks GATO_TEST_UDEV_RULE and GATO_PLUGIN_DIR). Nothing real runs.

mod common;

use common::{bind_socket, fresh_tmp, gato_command, run_gato, TestDir};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

const RULE: &str =
    "# Gato rule\nSUBSYSTEM==\"hidraw\", ATTRS{idVendor}==\"0fd9\", TAG+=\"uaccess\"\n";

struct Env {
    home: TestDir,
    bin: PathBuf,
    plugin: PathBuf,
    udev: PathBuf,
    log: PathBuf,
    state: PathBuf,
}

impl Env {
    fn socket(&self) -> PathBuf {
        self.home.join("run/gato/deck.sock")
    }

    fn lights_json(&self, v: Value) {
        let dir = self.home.join(".config/omarchy/gato");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("lights.json"), v.to_string()).unwrap();
    }

    fn camera_json(&self, text: &str) {
        let dir = self.home.join(".config/omarchy/gato");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("camera.json"), text).unwrap();
    }

    /// The shell's switch: `deck.enabled` in `$HOME/.local/state/gato/state.json`.
    fn deck_enabled(&self, on: bool) {
        let dir = self.home.join(".local/state/gato");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("state.json"),
            json!({"deck.enabled": on}).to_string(),
        )
        .unwrap();
    }

    fn deck_dir(&self) -> PathBuf {
        let d = self.home.join("config/omarchy/gato");
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn doctor(&self, args: &[&str]) -> (i32, String, String) {
        run_gato(
            gato_command(&self.home, self.bin.to_str().unwrap())
                .env("GATO_PLUGIN_DIR", &self.plugin)
                .env("GATO_TEST_UDEV_RULE", &self.udev)
                .arg("doctor")
                .args(args),
        )
    }

    fn doctor_json(&self, args: &[&str]) -> (i32, Value) {
        let mut a = vec!["--json"];
        a.extend_from_slice(args);
        let (code, out, err) = self.doctor(&a);
        let v: Value = serde_json::from_str(out.trim())
            .unwrap_or_else(|e| panic!("stdout is not one JSON document ({e}): {out}{err}"));
        (code, v)
    }
}

fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

/// A recorder stub: logs `name args` to the log, then runs `body` (shell builtins only: PATH has
/// nothing but the stubs).
fn stub(env: &Env, name: &str, body: &str) {
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"{name} $*\" >> '{}'\nS='{}'\n{body}\n",
        env.log.display(),
        env.state.display()
    );
    write_exec(&env.bin.join(name), &script);
}

const SYSTEMCTL: &str = r#"case "$*" in
  "--user is-active gato-deck")
    if [ -e "$S/active" ] || [ -e "$S/restarted" ]; then echo active; exit 0; fi
    echo inactive; exit 3 ;;
  "--user is-enabled gato-deck")
    if [ -e "$S/enabled" ]; then echo enabled; exit 0; fi
    echo disabled; exit 1 ;;
  "--user restart gato-deck") : > "$S/restarted"; exit 0 ;;
esac
exit 1"#;

/// A healthy machine: the unit is active, the rule matches, a camera is listed, no lights.json,
/// no deck.json. No daemon yet (see [`daemon`]).
fn healthy() -> Env {
    let home = fresh_tmp("dr");
    let bin = home.join("bin");
    let plugin = home.join("plugin");
    let state = home.join("state");
    for d in [&bin, &plugin.join("bin"), &plugin.join("packaging"), &state] {
        std::fs::create_dir_all(d).unwrap();
    }
    let udev = home.join("70-omagato.rules");
    std::fs::write(&udev, RULE).unwrap();
    std::fs::write(plugin.join("packaging/70-omagato.rules"), RULE).unwrap();
    let env = Env {
        log: home.join("calls.log"),
        home,
        bin,
        plugin,
        udev,
        state,
    };
    std::fs::write(env.state.join("active"), "").unwrap();
    stub(&env, "systemctl", SYSTEMCTL);
    stub(&env, "curl", "exit 7");
    stub(&env, "avahi-browse", "exit 0");
    stub(&env, "pkexec", "exit 1");
    stub(&env, "sudo", "exit 1");
    write_exec(
        &env.plugin.join("setup.sh"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"setup.sh $*\" >> '{}'\n",
            env.log.display()
        ),
    );
    webcam(
        &env,
        r#"[{"device":"/dev/video0","id":"cam1","name":"Elgato Facecam","usb":"","users":[]}]"#,
    );
    env
}

fn webcam(env: &Env, output: &str) {
    write_exec(
        &env.plugin.join("bin/gato-webcam"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"gato-webcam $*\" >> '{}'\n[ \"$1\" = list ] || exit 2\nprintf '%s\\n' '{}'\n",
            env.log.display(),
            output.replace('\'', "'\\''")
        ),
    );
}

/// A fake daemon on the env's socket: sends `hello` (caps v2 or not), `devices` and the
/// per-deck `errors` on connect, and answers hello/devices/palette.
fn daemon(env: &Env, v2: bool, devices: Value, errors: Vec<Value>) {
    daemon_gated(env, v2, devices, errors, None)
}

/// [`daemon`] that hangs up on every connection until `gate` exists (a socket left behind by a
/// daemon that is gone, until the restart stub brings it back).
fn daemon_gated(env: &Env, v2: bool, devices: Value, errors: Vec<Value>, gate: Option<PathBuf>) {
    let listener = bind_socket(&env.socket());
    let mut hello = json!({"ev": "hello", "version": 1, "daemon": "9.9.9"});
    if v2 {
        hello["caps"] = json!(["v2"]);
    }
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { return };
            if gate.as_ref().is_some_and(|g| !g.exists()) {
                continue;
            }
            let hello = hello.clone();
            let devices = json!({"ev": "devices", "devices": devices.clone()});
            let errors = errors.clone();
            std::thread::spawn(move || {
                let mut w = conn.try_clone().unwrap();
                let _ = writeln!(w, "{hello}");
                let _ = writeln!(w, "{devices}");
                for e in &errors {
                    let _ = writeln!(w, "{e}");
                }
                for line in BufReader::new(conn).lines() {
                    let Ok(line) = line else { return };
                    let op: Value = serde_json::from_str(&line).unwrap_or_default();
                    let reply = match op["op"].as_str() {
                        Some("hello") => hello.clone(),
                        Some("devices") => devices.clone(),
                        Some("palette") => json!({"ev": "palette", "palette": {}}),
                        _ => continue,
                    };
                    let _ = writeln!(w, "{reply}");
                }
            });
        }
    });
}

fn one_deck() -> Value {
    json!([{"serial": "AL1", "kind": "Mk2", "connected": true}])
}

fn healthy_with_daemon() -> Env {
    let env = healthy();
    daemon(&env, true, one_deck(), vec![]);
    env
}

fn check<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no check {id}: {v}"))
}

fn no_privileged_runs(env: &Env) {
    let log = env.log();
    for bad in ["pkexec", "sudo", "setup.sh"] {
        assert!(!log.lines().any(|l| l.starts_with(bad)), "{bad} ran: {log}");
    }
}

// ---------------------------------------------------------------- shape, order, exit codes

#[test]
fn a_healthy_machine_is_all_ok_in_order_and_exits_0() {
    let env = healthy_with_daemon();
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["ok"], true);
    let ids: Vec<&str> = v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "daemon",
            "deck-permissions",
            "udev",
            "deck",
            "requires",
            "lights",
            "camera"
        ]
    );
    for c in v["checks"].as_array().unwrap() {
        assert_eq!(c["status"], "ok", "{c}");
        assert!(c["summary"].as_str().is_some_and(|s| !s.is_empty()), "{c}");
        assert!(c["fix"].is_null(), "{c}");
        let keys: Vec<&String> = c.as_object().unwrap().keys().collect();
        assert_eq!(keys.len(), 4, "{c}");
    }
    assert!(check(&v, "camera")["summary"]
        .as_str()
        .unwrap()
        .contains("Elgato Facecam"));
    no_privileged_runs(&env);
}

#[test]
fn human_output_has_one_line_per_check_with_a_status_word() {
    let env = healthy_with_daemon();
    let (code, out, _) = env.doctor(&[]);
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines.len() >= 7, "{out}");
    for (line, id) in lines.iter().zip([
        "daemon",
        "deck-permissions",
        "udev",
        "deck",
        "requires",
        "lights",
        "camera",
    ]) {
        assert!(line.starts_with("ok "), "{line}");
        assert!(line.contains(id), "{line}");
    }
}

#[test]
fn unknown_options_and_positionals_are_usage_errors() {
    let env = healthy_with_daemon();
    let (code, _, err) = env.doctor(&["--frobnicate"]);
    assert_eq!(code, 2, "{err}");
    let (code, _, _) = env.doctor(&["extra"]);
    assert_eq!(code, 2);
}

// ---------------------------------------------------------------- daemon

#[test]
fn daemon_down_is_a_fail_with_the_safe_restart_suggested_and_exit_1_one_document() {
    let env = healthy();
    env.deck_enabled(true);
    std::fs::remove_file(env.state.join("active")).unwrap();
    let (code, out, _) = env.doctor(&["--json"]);
    assert_eq!(code, 1, "{out}");
    // Exactly one JSON document on stdout: no error object after it.
    let mut stream = serde_json::Deserializer::from_str(&out).into_iter::<Value>();
    let v = stream.next().unwrap().unwrap();
    assert!(stream.next().is_none(), "more than one document: {out}");
    assert_eq!(v["ok"], false);
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "fail", "{d}");
    assert_eq!(d["fix"]["command"], "systemctl --user restart gato-deck");
    assert_eq!(d["fix"]["safe"], true);
    assert_eq!(d["fix"]["applied"], false);
    assert!(!env.log().contains("restart"), "restart ran without --fix");
    // The deck can't be checked without the daemon: a warning, not a false ok.
    assert_eq!(check(&v, "deck-permissions")["status"], "warn");
}

#[test]
fn fix_restarts_the_daemon_and_marks_it_fixed_and_runs_nothing_privileged() {
    let env = healthy();
    env.deck_enabled(true);
    std::fs::remove_file(env.state.join("active")).unwrap();
    daemon_gated(
        &env,
        true,
        one_deck(),
        vec![],
        Some(env.state.join("restarted")),
    );
    let (code, v) = env.doctor_json(&["--fix"]);
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "fixed", "{v}");
    assert_eq!(d["fix"]["applied"], true);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["ok"], true);
    let log = env.log();
    assert_eq!(
        log.lines()
            .filter(|l| l.starts_with("systemctl") && l.contains("restart"))
            .collect::<Vec<_>>(),
        ["systemctl --user restart gato-deck"],
        "{log}"
    );
    no_privileged_runs(&env);
}

#[test]
fn a_daemon_started_by_hand_while_the_unit_is_inactive_warns_without_a_restart() {
    // Restarting the unit would only fail on the socket the hand-started daemon holds.
    let env = healthy();
    std::fs::remove_file(env.state.join("active")).unwrap();
    daemon(&env, true, one_deck(), vec![]);
    let (code, v) = env.doctor_json(&["--fix"]);
    assert_eq!(code, 1);
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "warn", "{d}");
    assert!(d["fix"].is_null(), "{d}");
    assert!(!env.log().contains("restart"), "{}", env.log());
}

#[test]
fn a_restart_that_does_not_help_stays_a_fail_with_the_fix_marked_applied() {
    let env = healthy();
    env.deck_enabled(true);
    std::fs::remove_file(env.state.join("active")).unwrap();
    let (code, v) = env.doctor_json(&["--fix"]);
    assert_eq!(code, 1);
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "fail", "{d}");
    assert_eq!(d["fix"]["applied"], true);
    assert!(
        d["summary"].as_str().unwrap().starts_with("restarted, but"),
        "{d}"
    );
}

#[test]
fn a_stale_daemon_that_a_restart_does_not_update_suggests_reinstalling_never_runs_it() {
    let env = healthy();
    daemon(&env, false, one_deck(), vec![]);
    let (code, v) = env.doctor_json(&["--fix"]);
    assert_eq!(code, 1);
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "warn", "{d}");
    let cmd = d["fix"]["command"].as_str().unwrap();
    assert!(cmd.ends_with("./setup.sh --only daemon"), "{cmd}");
    assert!(cmd.contains(env.plugin.to_str().unwrap()), "{cmd}");
    assert_eq!(d["fix"]["safe"], false);
    assert_eq!(d["fix"]["applied"], false);
    let log = env.log();
    assert_eq!(
        log.lines().filter(|l| l.contains("restart")).count(),
        1,
        "{log}"
    );
    no_privileged_runs(&env);
}

#[test]
fn a_restart_for_a_unit_that_is_not_installed_is_not_applied_and_suggests_setup() {
    let env = healthy();
    env.deck_enabled(true);
    std::fs::remove_file(env.state.join("active")).unwrap();
    stub(
        &env,
        "systemctl",
        r#"case "$*" in
  "--user is-active gato-deck") echo inactive; exit 3 ;;
  "--user restart gato-deck") echo "Failed to restart gato-deck.service: Unit gato-deck.service not found." >&2; exit 5 ;;
esac
exit 1"#,
    );
    let (code, v) = env.doctor_json(&["--fix"]);
    assert_eq!(code, 1);
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "fail", "{d}");
    let s = d["summary"].as_str().unwrap();
    assert!(
        s.contains("could not restart the gato-deck service") && s.contains("not found"),
        "{s}"
    );
    assert_eq!(d["fix"]["applied"], false, "{d}");
    assert_eq!(d["fix"]["safe"], false, "{d}");
    assert!(
        d["fix"]["command"]
            .as_str()
            .unwrap()
            .ends_with("./setup.sh --only unit"),
        "{d}"
    );
    no_privileged_runs(&env);
}

#[test]
fn a_restart_that_fails_is_not_applied_and_its_message_is_cleaned() {
    let env = healthy();
    std::fs::remove_file(env.state.join("active")).unwrap();
    stub(
        &env,
        "systemctl",
        "case \"$*\" in\n  \"--user is-active gato-deck\") echo failed; exit 3 ;;\n  \"--user restart gato-deck\") printf 'Job failed\\033[2J\\n' >&2; exit 1 ;;\nesac\nexit 1",
    );
    let (code, out, _) = env.doctor(&["--fix", "--json"]);
    assert_eq!(code, 1);
    assert!(!out.contains('\u{1b}'), "{out}");
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    let d = check(&v, "daemon");
    assert_eq!(d["fix"]["applied"], false, "{d}");
    assert_eq!(d["fix"]["command"], "systemctl --user restart gato-deck");
    let s = d["summary"].as_str().unwrap();
    assert!(
        s.contains("could not restart") && s.contains("Job failed\\u{1b}[2J"),
        "{s}"
    );
}

#[test]
fn without_systemctl_nothing_is_restarted_and_setup_is_suggested() {
    let env = healthy();
    env.deck_enabled(true);
    std::fs::remove_file(env.bin.join("systemctl")).unwrap();
    for args in [&[][..], &["--fix"][..]] {
        let (code, v) = env.doctor_json(args);
        assert_eq!(code, 1);
        let d = check(&v, "daemon");
        assert_eq!(d["status"], "fail", "{d}");
        assert_eq!(d["fix"]["safe"], false, "{d}");
        assert_eq!(d["fix"]["applied"], false, "{d}");
        assert!(
            d["fix"]["command"]
                .as_str()
                .unwrap()
                .ends_with("./setup.sh --only daemon"),
            "{d}"
        );
    }
    no_privileged_runs(&env);
}

#[test]
fn a_missing_setup_sh_says_to_reinstall_the_plugin() {
    let env = healthy_with_daemon();
    std::fs::remove_file(&env.udev).unwrap();
    std::fs::remove_file(env.plugin.join("setup.sh")).unwrap();
    let (_, v) = env.doctor_json(&[]);
    let u = check(&v, "udev");
    assert_eq!(u["status"], "warn");
    assert!(u["fix"].is_null(), "{u}");
    assert!(
        u["summary"]
            .as_str()
            .unwrap()
            .contains("reinstall the Gato plugin"),
        "{u}"
    );
}

#[test]
fn an_active_unit_whose_socket_never_answers_fails() {
    let env = healthy();
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "fail");
    assert!(d["summary"].as_str().unwrap().contains("not answer"), "{d}");
}

#[test]
fn a_daemon_without_caps_v2_is_a_stale_warning() {
    let env = healthy();
    daemon(&env, false, one_deck(), vec![]);
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "warn", "{d}");
    assert!(d["summary"].as_str().unwrap().contains("older"), "{d}");
    assert_eq!(d["fix"]["command"], "systemctl --user restart gato-deck");
}

// ---------------------------------------------------------------- deck support off

/// Deck support off: the unit is stopped and not enabled, no daemon answers, no udev rule.
fn deck_off() -> Env {
    let env = healthy();
    std::fs::remove_file(env.state.join("active")).unwrap();
    std::fs::remove_file(&env.udev).unwrap();
    env
}

fn assert_support_off(env: &Env) {
    for args in [&[][..], &["--fix"][..]] {
        let (code, v) = env.doctor_json(args);
        assert_eq!(code, 0, "{v}");
        assert_eq!(v["ok"], true);
        let d = check(&v, "daemon");
        assert_eq!(d["status"], "ok", "{d}");
        assert!(d["fix"].is_null(), "{d}");
        assert!(
            d["summary"]
                .as_str()
                .unwrap()
                .contains("Stream Deck support is off"),
            "{d}"
        );
        let p = check(&v, "deck-permissions");
        assert_eq!(p["status"], "ok", "{p}");
        let u = check(&v, "udev");
        assert_eq!(u["status"], "ok", "{u}");
        assert!(u["fix"].is_null(), "{u}");
        assert!(
            u["summary"]
                .as_str()
                .unwrap()
                .contains("needed only for a Stream Deck"),
            "{u}"
        );
    }
    let log = env.log();
    assert!(!log.contains("restart"), "{log}");
    assert!(!log.contains(" start"), "{log}");
    no_privileged_runs(env);
}

#[test]
fn deck_support_off_in_state_json_is_ok_and_fix_never_starts_the_daemon() {
    let env = deck_off();
    env.deck_enabled(false);
    assert_support_off(&env);
}

#[test]
fn no_state_json_and_a_disabled_unit_is_deck_support_off() {
    let env = deck_off();
    assert_support_off(&env);
}

#[test]
fn deck_support_off_also_without_systemctl() {
    let env = deck_off();
    std::fs::remove_file(env.bin.join("systemctl")).unwrap();
    assert_support_off(&env);
}

#[test]
fn a_state_json_that_is_not_a_regular_file_reads_as_off() {
    let env = deck_off();
    std::fs::create_dir_all(env.home.join(".local/state/gato/state.json")).unwrap();
    assert_support_off(&env);
}

#[test]
fn deck_support_on_in_state_json_with_the_daemon_down_fails() {
    let env = deck_off();
    env.deck_enabled(true);
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1, "{v}");
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "fail", "{d}");
    assert_eq!(d["fix"]["command"], "systemctl --user restart gato-deck");
    assert_eq!(check(&v, "udev")["status"], "warn");
}

#[test]
fn an_enabled_unit_with_the_daemon_down_fails_even_without_state_json() {
    let env = deck_off();
    std::fs::write(env.state.join("enabled"), "").unwrap();
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1, "{v}");
    assert_eq!(check(&v, "daemon")["status"], "fail");
    assert_eq!(check(&v, "udev")["status"], "warn");
}

#[test]
fn deck_enabled_false_wins_over_an_enabled_unit() {
    // Hand back after `setup.sh --enable-deck`: the unit stays enabled, the shell says off.
    let env = deck_off();
    env.deck_enabled(false);
    std::fs::write(env.state.join("enabled"), "").unwrap();
    assert_support_off(&env);
}

#[test]
fn deck_enabled_false_wins_over_a_failed_unit() {
    let env = deck_off();
    env.deck_enabled(false);
    stub(
        &env,
        "systemctl",
        "case \"$*\" in\n  \"--user is-active gato-deck\") echo failed; exit 3 ;;\n  \"--user is-enabled gato-deck\") echo enabled; exit 0 ;;\nesac\nexit 1",
    );
    assert_support_off(&env);
}

#[test]
fn an_enabled_inactive_unit_without_the_key_fails_with_the_restart_suggested() {
    let env = deck_off();
    std::fs::write(env.state.join("enabled"), "").unwrap();
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1, "{v}");
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "fail", "{d}");
    assert_eq!(d["fix"]["command"], "systemctl --user restart gato-deck");
    assert_eq!(d["fix"]["safe"], true);
    assert_eq!(d["fix"]["applied"], false);
}

#[test]
fn a_failed_unit_counts_as_deck_support_on_when_the_key_is_missing() {
    let env = deck_off();
    stub(
        &env,
        "systemctl",
        "case \"$*\" in\n  \"--user is-active gato-deck\") echo failed; exit 3 ;;\nesac\nexit 1",
    );
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1, "{v}");
    let d = check(&v, "daemon");
    assert_eq!(d["status"], "fail", "{d}");
    assert!(d["summary"].as_str().unwrap().contains("failed"), "{d}");
}

// ---------------------------------------------------------------- deck permissions

#[test]
fn a_deck_without_permission_fails_and_suggests_the_udev_setup_never_runs_it() {
    let env = healthy();
    daemon(
        &env,
        true,
        json!([]),
        vec![json!({"ev": "error", "code": "permission", "serial": "AL9",
                    "message": "no permission to open this deck; install the udev rule"})],
    );
    let (code, v) = env.doctor_json(&["--fix"]);
    assert_eq!(code, 1);
    let p = check(&v, "deck-permissions");
    assert_eq!(p["status"], "fail", "{p}");
    assert!(p["summary"].as_str().unwrap().contains("AL9"), "{p}");
    let cmd = p["fix"]["command"].as_str().unwrap();
    assert!(cmd.ends_with("./setup.sh --only udev"), "{cmd}");
    assert!(cmd.contains(env.plugin.to_str().unwrap()), "{cmd}");
    assert_eq!(p["fix"]["safe"], false);
    assert_eq!(p["fix"]["applied"], false);
    no_privileged_runs(&env);
}

#[test]
fn a_deck_held_by_another_process_is_a_warning() {
    let env = healthy();
    daemon(
        &env,
        true,
        json!([]),
        vec![
            json!({"ev": "error", "code": "busy", "serial": "AL9", "message": "another process holds this deck"}),
        ],
    );
    let (_, v) = env.doctor_json(&[]);
    assert_eq!(check(&v, "deck-permissions")["status"], "warn");
}

// ---------------------------------------------------------------- udev

#[test]
fn a_missing_udev_rule_warns_with_the_setup_suggestion() {
    let env = healthy_with_daemon();
    std::fs::remove_file(&env.udev).unwrap();
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    let u = check(&v, "udev");
    assert_eq!(u["status"], "warn");
    assert!(u["fix"]["command"]
        .as_str()
        .unwrap()
        .ends_with("./setup.sh --only udev"));
    assert_eq!(u["fix"]["safe"], false);
}

#[test]
fn an_out_of_date_udev_rule_warns() {
    let env = healthy_with_daemon();
    std::fs::write(&env.udev, "# old rule\n").unwrap();
    let (code, v) = env.doctor_json(&["--fix"]);
    assert_eq!(code, 1);
    let u = check(&v, "udev");
    assert_eq!(u["status"], "warn");
    assert!(
        u["summary"].as_str().unwrap().contains("out of date"),
        "{u}"
    );
    assert_eq!(u["fix"]["applied"], false);
    no_privileged_runs(&env);
}

#[test]
fn the_plugin_dir_and_udev_overrides_need_gato_test() {
    let env = healthy_with_daemon();
    // Without GATO_TEST=1 the overrides are ignored: the camera helper is looked for under
    // $HOME/.config/omarchy/plugins/stewartjarod.gato (empty in the temp HOME), not the stub.
    // The udev result here would depend on /etc, so only the camera is asserted.
    let (_, out, _) = run_gato(
        gato_command(&env.home, env.bin.to_str().unwrap())
            .env_remove("GATO_TEST")
            .env("GATO_PLUGIN_DIR", &env.plugin)
            .env("GATO_TEST_UDEV_RULE", &env.udev)
            .args(["doctor", "--json"]),
    );
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    let c = check(&v, "camera");
    assert_eq!(c["status"], "warn", "{c}");
    assert!(!env.log().contains("gato-webcam"), "{}", env.log());
    // Every udev summary names the rule it read: the real path, never the temp one.
    let u = check(&v, "udev")["summary"].as_str().unwrap();
    assert!(u.contains("/etc/udev/rules.d/70-omagato.rules"), "{u}");
    assert!(!u.contains(env.udev.to_str().unwrap()), "{u}");
}

// ---------------------------------------------------------------- deck.json and blocks

#[test]
fn an_invalid_deck_json_fails() {
    let env = healthy_with_daemon();
    std::fs::write(env.deck_dir().join("deck.json"), "{not json").unwrap();
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    assert_eq!(check(&v, "deck")["status"], "fail");
}

#[test]
fn a_valid_deck_json_is_ok() {
    let env = healthy_with_daemon();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/deck-v2/valid.json"),
        env.deck_dir().join("deck.json"),
    )
    .unwrap();
    let (_, v) = env.doctor_json(&[]);
    let d = check(&v, "deck");
    assert!(d["status"] == "ok" || d["status"] == "warn", "{d}");
    assert_ne!(d["status"], "fail");
}

#[test]
fn a_block_needing_a_missing_program_warns_and_names_it() {
    let env = healthy_with_daemon();
    let dir = env.deck_dir().join("blocks/needs-prog");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("block.json"),
        r#"{"schema":1,"name":"needs-prog","description":"d","controls":["key"],"requires":["gato-test-no-such-program"],"render":{"title":"x"},"on":{}}"#,
    )
    .unwrap();
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    let r = check(&v, "requires");
    assert_eq!(r["status"], "warn", "{r}");
    let s = r["summary"].as_str().unwrap();
    assert!(
        s.contains("gato-test-no-such-program") && s.contains("needs-prog"),
        "{s}"
    );
    // On PATH, the warning goes away.
    write_exec(&env.bin.join("gato-test-no-such-program"), "#!/bin/sh\n");
    let (_, v) = env.doctor_json(&[]);
    assert_eq!(check(&v, "requires")["status"], "ok");
}

#[test]
fn a_broken_block_fails() {
    let env = healthy_with_daemon();
    let dir = env.deck_dir().join("blocks/broken");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("block.json"), "{").unwrap();
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    assert_eq!(check(&v, "requires")["status"], "fail");
}

// ---------------------------------------------------------------- lights

fn curl_answers(env: &Env, serial: &str) {
    stub(
        env,
        "curl",
        &format!(
            "printf '%s' '{{\"serialNumber\":\"{serial}\",\"productName\":\"Elgato Key Light\"}}'"
        ),
    );
}

fn avahi_sees(env: &Env, mac: &str, address: &str) {
    stub(
        env,
        "avahi-browse",
        &format!(
            "printf '%s\\n' '+;eth0;IPv4;Key Light;_elg._tcp;local' '=;eth0;IPv4;Key Light;_elg._tcp;local;kl.local;{address};9123;\"mf=Elgato\" \"id={mac}\"'"
        ),
    );
}

fn one_light(env: &Env, address: Option<&str>) {
    let mut k = json!({"id": "BW33K1A00001", "discoveryId": "3C:6A:9D:00:00:01", "label": "Desk"});
    if let Some(a) = address {
        k["address"] = json!(a);
        k["port"] = json!(9123);
    }
    env.lights_json(json!({"known": [k], "names": {}, "order": []}));
}

#[test]
fn a_light_answering_with_its_serial_is_ok_and_the_request_is_bounded() {
    let env = healthy_with_daemon();
    one_light(&env, Some("192.168.1.50"));
    curl_answers(&env, "BW33K1A00001");
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(check(&v, "lights")["status"], "ok");
    let log = env.log();
    let call = log.lines().find(|l| l.starts_with("curl")).unwrap();
    for a in [
        "--max-time 3",
        "--connect-timeout 2",
        "--max-filesize 65536",
        "--noproxy *",
        "--proto =http",
        "http://192.168.1.50:9123/elgato/accessory-info",
    ] {
        assert!(call.contains(a), "{call} lacks {a}");
    }
    assert!(
        !call.contains(" -L") && !call.contains("--location"),
        "{call}"
    );
    assert!(
        !log.contains("avahi-browse"),
        "browsed although the light answered"
    );
}

#[test]
fn a_wrong_serial_is_not_the_light_and_an_unseen_light_warns_not_reachable() {
    let env = healthy_with_daemon();
    one_light(&env, Some("192.168.1.50"));
    curl_answers(&env, "SOMEONE-ELSE");
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    let l = check(&v, "lights");
    assert_eq!(l["status"], "warn");
    assert!(
        l["summary"]
            .as_str()
            .unwrap()
            .contains("Desk not reachable"),
        "{l}"
    );
    assert!(env.log().contains("avahi-browse -rtp _elg._tcp"));
}

#[test]
fn a_light_seen_by_mdns_at_a_new_address_warns_with_no_fix_even_with_fix() {
    // The browse only diagnoses; Gato itself updates the address on its next poll.
    let env = healthy_with_daemon();
    one_light(&env, Some("192.168.1.50"));
    avahi_sees(&env, "3C:6A:9D:00:00:01", "192.168.1.77");
    for args in [&[][..], &["--fix"][..]] {
        let (code, v) = env.doctor_json(args);
        assert_eq!(code, 1, "{v}");
        let l = check(&v, "lights");
        assert_eq!(l["status"], "warn", "{l}");
        assert!(l["fix"].is_null(), "{l}");
        let s = l["summary"].as_str().unwrap();
        assert!(
            s.contains("192.168.1.77")
                && s.contains("next poll")
                && s.contains("check again in a minute"),
            "{s}"
        );
    }
    no_privileged_runs(&env);
}

#[test]
fn a_light_seen_at_its_own_address_that_did_not_answer_says_so() {
    let env = healthy_with_daemon();
    one_light(&env, Some("192.168.1.50"));
    avahi_sees(&env, "3C:6A:9D:00:00:01", "192.168.1.50");
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1, "{v}");
    let s = check(&v, "lights")["summary"].as_str().unwrap().to_string();
    assert!(
        s.contains("Desk seen on the network at its address but did not answer"),
        "{s}"
    );
    assert!(!s.contains("next poll"), "{s}");
}

#[test]
fn lights_are_probed_in_parallel() {
    // 8 lights whose curl takes 1 s each: one after another that is 8 s.
    let env = healthy_with_daemon();
    let known: Vec<Value> = (0..8)
        .map(|i| json!({"id": "S1", "label": format!("L{i}"), "address": format!("10.0.0.{}", i + 1), "port": 9123}))
        .collect();
    env.lights_json(json!({"known": known}));
    stub(
        &env,
        "curl",
        "/bin/sleep 1\nprintf '%s' '{\"serialNumber\":\"S1\"}'",
    );
    let started = std::time::Instant::now();
    let (code, v) = env.doctor_json(&[]);
    let took = started.elapsed();
    assert_eq!(code, 0, "{v}");
    assert!(
        check(&v, "lights")["summary"]
            .as_str()
            .unwrap()
            .contains("8 Key Lights answer"),
        "{v}"
    );
    assert!(took < std::time::Duration::from_secs(5), "took {took:?}");
}

#[test]
fn an_unreachable_light_has_no_fix() {
    let env = healthy_with_daemon();
    one_light(&env, Some("192.168.1.50"));
    let (_, v) = env.doctor_json(&["--fix"]);
    let l = check(&v, "lights");
    assert_eq!(l["status"], "warn");
    assert!(l["fix"].is_null(), "{l}");
    assert!(
        l["summary"]
            .as_str()
            .unwrap()
            .contains("powered off or off the network?"),
        "{l}"
    );
}

#[test]
fn a_browse_that_cannot_run_or_fails_says_the_network_was_not_searched() {
    let env = healthy_with_daemon();
    one_light(&env, None);
    std::fs::remove_file(env.bin.join("avahi-browse")).unwrap();
    let (code, v) = env.doctor_json(&["--fix"]);
    assert_eq!(code, 1);
    let l = check(&v, "lights");
    assert_eq!(l["status"], "warn", "{l}");
    assert!(l["fix"].is_null(), "{l}");
    assert!(
        l["summary"]
            .as_str()
            .unwrap()
            .contains("network was not searched"),
        "{l}"
    );
    // avahi-browse runs but fails (daemon not running): no rows, non-zero exit.
    stub(&env, "avahi-browse", "exit 1");
    let (_, v) = env.doctor_json(&[]);
    let s = check(&v, "lights")["summary"].as_str().unwrap().to_string();
    assert!(s.contains("network was not searched"), "{s}");
    assert!(
        !s.contains("not reachable"),
        "a failed search is not a missing light: {s}"
    );
}

#[test]
fn an_invalid_lights_json_is_a_warning() {
    let env = healthy_with_daemon();
    let dir = env.home.join(".config/omarchy/gato");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lights.json"), "{nope").unwrap();
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    let l = check(&v, "lights");
    assert_eq!(l["status"], "warn");
    assert!(
        l["summary"].as_str().unwrap().contains("not valid JSON"),
        "{l}"
    );
}

#[test]
fn a_missing_curl_is_said_and_mdns_is_still_tried() {
    let env = healthy_with_daemon();
    one_light(&env, Some("192.168.1.50"));
    std::fs::remove_file(env.bin.join("curl")).unwrap();
    avahi_sees(&env, "3C:6A:9D:00:00:01", "192.168.1.50");
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    let l = check(&v, "lights");
    assert_eq!(l["status"], "warn");
    let s = l["summary"].as_str().unwrap();
    assert!(
        s.contains("curl could not be run") && s.contains("found on the network"),
        "{s}"
    );
}

#[test]
fn at_most_16_lights_are_probed_and_the_rest_are_not_checked() {
    let env = healthy_with_daemon();
    let known: Vec<Value> = (0..17)
        .map(|i| json!({"id": "S1", "discoveryId": format!("M{i}"), "label": format!("L{i}"), "address": format!("10.0.0.{}", i + 1), "port": 9123}))
        .collect();
    env.lights_json(json!({"known": known}));
    curl_answers(&env, "S1");
    let (_, v) = env.doctor_json(&[]);
    let log = env.log();
    assert_eq!(
        log.lines().filter(|l| l.starts_with("curl")).count(),
        16,
        "{log}"
    );
    let s = check(&v, "lights")["summary"].as_str().unwrap();
    assert!(s.contains("1 more not checked"), "{s}");
}

#[test]
fn a_light_with_no_address_relies_on_mdns_only() {
    let env = healthy_with_daemon();
    one_light(&env, None);
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    assert_eq!(check(&v, "lights")["status"], "warn");
    assert!(!env.log().contains("curl"), "{}", env.log());
    assert_eq!(
        env.log().matches("avahi-browse").count(),
        1,
        "one browse per run"
    );
}

#[test]
fn public_or_malformed_addresses_and_bad_ports_are_never_requested() {
    let env = healthy_with_daemon();
    let known: Vec<Value> = [
        ("8.8.8.8", json!(9123)),
        ("192.168.1.010", json!(9123)),
        ("192.168.1.5; rm -rf", json!(9123)),
        ("10.0.0.5", json!(70000)),
        ("10.0.0.6", json!("9123")),
        ("172.32.0.1", json!(9123)),
    ]
    .iter()
    .enumerate()
    .map(|(i, (a, p))| json!({"id": format!("S{i}"), "discoveryId": format!("M{i}"), "label": "L", "address": a, "port": p}))
    .collect();
    env.lights_json(json!({"known": known}));
    let (code, _) = env.doctor_json(&[]);
    assert_eq!(code, 1);
    let log = env.log();
    let curls: Vec<&str> = log.lines().filter(|l| l.starts_with("curl")).collect();
    // 192.168.1.010 is the private 192.168.1.10 (the JS check takes leading zeros); it is
    // requested in plain decimal so curl cannot read it as octal.
    assert_eq!(
        curls.len(),
        1,
        "only the one private address with a good port is requested: {log}"
    );
    assert!(
        curls[0].contains("http://192.168.1.10:9123/"),
        "{}",
        curls[0]
    );
}

#[test]
fn a_default_port_is_used_when_none_is_stored() {
    let env = healthy_with_daemon();
    env.lights_json(
        json!({"known": [{"id": "S1", "discoveryId": "M1", "label": "L", "address": "10.1.2.3"}]}),
    );
    curl_answers(&env, "S1");
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 0, "{v}");
    assert!(env
        .log()
        .contains("http://10.1.2.3:9123/elgato/accessory-info"));
}

#[test]
fn a_lights_json_that_is_not_a_regular_file_or_too_big_is_a_warning() {
    let env = healthy_with_daemon();
    let dir = env.home.join(".config/omarchy/gato");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lights.json"), vec![b' '; 1024 * 1024 + 10]).unwrap();
    let (_, v) = env.doctor_json(&[]);
    assert_eq!(check(&v, "lights")["status"], "warn");
}

// ---------------------------------------------------------------- camera

#[test]
fn no_camera_connected_is_ok() {
    // A camera is optional: a deck- or lights-only machine is healthy.
    let env = healthy_with_daemon();
    webcam(&env, "[]");
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 0, "{v}");
    let c = check(&v, "camera");
    assert_eq!(c["status"], "ok", "{c}");
    assert!(
        c["summary"]
            .as_str()
            .unwrap()
            .contains("no camera connected"),
        "{c}"
    );
}

#[test]
fn a_camera_switched_off_in_gato_is_ok_with_no_fix() {
    let env = healthy_with_daemon();
    webcam(&env, "[]");
    env.camera_json(
        r#"{"Cam_1":{"name":"Cam","usb":"/devices/usb4/4-6","controls":{},"off":true}}"#,
    );
    let (code, v) = env.doctor_json(&[]);
    assert_eq!(code, 0, "{v}");
    let c = check(&v, "camera");
    assert_eq!(c["status"], "ok", "{c}");
    assert_eq!(
        c["summary"], "camera switched off in Gato (turn it on from the Camera tab)",
        "{c}"
    );
    assert!(c.get("fix").map_or(true, |f| f.is_null()), "{c}");
}

#[test]
fn camera_json_without_an_off_mark_or_unreadable_stays_no_camera_connected() {
    let env = healthy_with_daemon();
    webcam(&env, "[]");
    for text in [
        r#"{"Cam_1":{"name":"Cam","usb":"/devices/usb4/4-6","off":false}}"#,
        r#"{"Cam_1":{"name":"Cam","usb":"","off":true}}"#,
        "{nope",
    ] {
        env.camera_json(text);
        let (_, v) = env.doctor_json(&[]);
        let c = check(&v, "camera");
        assert_eq!(c["status"], "ok", "{c}");
        assert!(
            c["summary"]
                .as_str()
                .unwrap()
                .contains("no camera connected"),
            "{c}"
        );
    }
}

#[test]
fn a_switched_off_mark_is_ignored_while_a_camera_is_listed() {
    let env = healthy_with_daemon();
    env.camera_json(r#"{"Cam_1":{"name":"Cam","usb":"/devices/usb4/4-6","off":true}}"#);
    let (_, v) = env.doctor_json(&[]);
    assert!(check(&v, "camera")["summary"]
        .as_str()
        .unwrap()
        .contains("camera present"),);
}

#[test]
fn a_missing_or_failing_camera_helper_is_a_warning() {
    let env = healthy_with_daemon();
    std::fs::remove_file(env.plugin.join("bin/gato-webcam")).unwrap();
    let (_, v) = env.doctor_json(&[]);
    assert_eq!(check(&v, "camera")["status"], "warn");
    webcam(&env, "not json");
    let (_, v) = env.doctor_json(&[]);
    assert_eq!(check(&v, "camera")["status"], "warn");
}

// ---------------------------------------------------------------- hostile text

#[test]
fn hostile_labels_and_helper_output_are_cleaned_in_both_modes() {
    let env = healthy_with_daemon();
    env.lights_json(json!({"known": [{"id": "S1", "discoveryId": "M1",
        "label": "Desk\u{1b}]52;c;cHduZWQ=\u{7}\u{202e}evil", "address": "10.0.0.9", "port": 9123}]}));
    webcam(
        &env,
        "[{\"device\":\"/dev/video0\",\"id\":\"c\",\"name\":\"Cam\\u001b[2J\\u009b\",\"usb\":\"\",\"users\":[]}]",
    );
    let (_, out, err) = env.doctor(&[]);
    for bad in ['\u{1b}', '\u{7}', '\u{202e}', '\u{9b}'] {
        assert!(
            !out.contains(bad) && !err.contains(bad),
            "raw {bad:?} in {out}{err}"
        );
    }
    assert!(out.contains("\\u{1b}"), "{out}");
    let (_, v) = env.doctor_json(&[]);
    for c in v["checks"].as_array().unwrap() {
        let s = c["summary"].as_str().unwrap();
        assert!(
            !s.chars().any(|ch| ch.is_control() || ch == '\u{202e}'),
            "decoded summary has raw control text: {s:?}"
        );
    }
}
