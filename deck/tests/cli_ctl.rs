//! `gato ctl` against a fake daemon socket that records the ops it gets, and `gato secret`
//! against a stub `secret-tool` on a temp PATH. Never the real daemon or keyring.

mod common;

use common::{fresh_tmp, gato_command, run_gato, start_daemon, SERIAL};
use elgato_streamdeck::info::Kind;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

struct Tmp(common::TestDir);

impl Tmp {
    fn new() -> Tmp {
        Tmp(fresh_tmp("c"))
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

type Ops = Arc<Mutex<Vec<String>>>;

/// A daemon that records every line except `hello` and `palette`, answers `devices` with one
/// Mk2, and answers `palette`. `refuse_press` makes it reply to `press` with a bad-request.
fn fake_daemon(socket: &Path, refuse_press: Option<&'static str>) -> Ops {
    let listener = common::bind_socket(socket);
    let ops: Ops = Arc::default();
    let seen = ops.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { return };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut w = conn.try_clone().unwrap();
                let _ = writeln!(
                    w,
                    r#"{{"ev":"hello","version":1,"daemon":"0.3.0","caps":["v2"]}}"#
                );
                for line in BufReader::new(conn).lines() {
                    let Ok(line) = line else { return };
                    let op: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                    match op["op"].as_str() {
                        Some("hello") => {}
                        Some("palette") => {
                            let _ = writeln!(w, "{}", json!({"ev": "palette", "palette": {}}));
                        }
                        Some("devices") => {
                            let _ = writeln!(
                                w,
                                "{}",
                                json!({"ev": "devices", "devices": [{"serial": "S1", "kind": "Mk2",
                                    "name": "Desk", "page": 1, "keys": 15}]})
                            );
                        }
                        Some("press") if refuse_press.is_some() => {
                            seen.lock().unwrap().push(line);
                            let _ = writeln!(
                                w,
                                "{}",
                                json!({"ev": "error", "code": "bad-request",
                                    "message": refuse_press, "serial": "S1"})
                            );
                        }
                        _ => seen.lock().unwrap().push(line),
                    }
                }
            });
        }
    });
    ops
}

fn gato(home: &Path, args: &[&str]) -> (i32, String, String) {
    let socket = home.join("run/gato/deck.sock");
    let mut cmd = gato_command(home, "/usr/bin:/bin");
    cmd.arg("--socket").arg(&socket).args(args);
    run_gato(&mut cmd)
}

fn recorded(ops: &Ops) -> Vec<Value> {
    ops.lock()
        .unwrap()
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn each_ctl_subcommand_sends_its_op() {
    let home = Tmp::new();
    let ops = fake_daemon(&home.join("run/gato/deck.sock"), None);
    for args in [
        &["ctl", "page", "2", "--deck", "S1"][..],
        &["ctl", "page", "next", "--deck", "S1"],
        &["ctl", "page", "prev", "--deck", "S1"],
        &["ctl", "brightness", "40"],
        &["ctl", "brightness", "40", "--deck", "S1"],
        &["ctl", "reload"],
        &["ctl", "state", "lights.on", "true"],
        &["ctl", "state", "lights.name", "\"desk\""],
        &["ctl", "press", "5", "--deck", "S1", "--model", "Mk2"],
        &["ctl", "press", "key:1,0", "--deck", "S1", "--model", "Mk2"],
    ] {
        let (code, out, err) = gato(&home, args);
        assert_eq!(code, 0, "{args:?}: {out} {err}");
    }
    assert_eq!(
        recorded(&ops),
        vec![
            json!({"op": "page", "serial": "S1", "page": 2}),
            json!({"op": "page", "serial": "S1", "page": "next"}),
            json!({"op": "page", "serial": "S1", "page": "prev"}),
            json!({"op": "brightness", "serial": null, "pct": 40}),
            json!({"op": "brightness", "serial": "S1", "pct": 40}),
            json!({"op": "reload"}),
            json!({"op": "state", "key": "lights.on", "value": true}),
            json!({"op": "state", "key": "lights.name", "value": "desk"}),
            json!({"op": "press", "serial": "S1", "control": "key", "index": 5}),
            json!({"op": "press", "serial": "S1", "control": "key", "index": 5}),
        ]
    );
}

#[test]
fn page_without_a_deck_uses_the_only_deck_the_daemon_knows() {
    let home = Tmp::new();
    let ops = fake_daemon(&home.join("run/gato/deck.sock"), None);
    let (code, _, err) = gato(&home, &["ctl", "page", "1"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        recorded(&ops),
        vec![json!({"op": "page", "serial": "S1", "page": 1})]
    );
}

#[test]
fn devices_prints_the_list_and_json_is_raw() {
    let home = Tmp::new();
    fake_daemon(&home.join("run/gato/deck.sock"), None);
    let (code, out, _) = gato(&home, &["ctl", "devices"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("S1") && out.contains("Mk2") && out.contains("Desk"),
        "{out}"
    );
    let (code, out, _) = gato(&home, &["--json", "ctl", "devices"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["devices"][0]["serial"], "S1");
}

#[test]
fn bad_arguments_are_usage_errors_and_send_nothing() {
    let home = Tmp::new();
    let ops = fake_daemon(&home.join("run/gato/deck.sock"), None);
    for args in [
        &["ctl"][..],
        &["ctl", "bogus"],
        &["ctl", "brightness", "101"],
        &["ctl", "brightness", "x"],
        &["ctl", "page", "-1", "--deck", "S1"],
        &["ctl", "page", "sideways", "--deck", "S1"],
        &["ctl", "state", "k", "not json"],
        &["ctl", "state", "k"],
        &["ctl", "press", "99", "--deck", "S1", "--model", "Mk2"],
        &["ctl", "press", "dial:0", "--deck", "S1", "--model", "Mk2"],
    ] {
        let (code, _, err) = gato(&home, args);
        assert_eq!(code, 2, "{args:?}: {err}");
    }
    assert!(recorded(&ops).is_empty());
}

#[test]
fn without_a_daemon_ctl_exits_3() {
    let home = Tmp::new();
    let (code, _, err) = gato(&home, &["ctl", "reload"]);
    assert_eq!(code, 3);
    assert!(err.contains("gato-deck is not running"), "{err}");
    let (code, out, _) = gato(&home, &["--json", "ctl", "devices"]);
    assert_eq!(code, 3);
    assert!(out.contains("not running"), "{out}");
}

#[test]
fn a_refused_press_is_reported_with_the_daemons_reason() {
    let home = Tmp::new();
    fake_daemon(
        &home.join("run/gato/deck.sock"),
        Some("that deck is not connected"),
    );
    let (code, _, err) = gato(
        &home,
        &["ctl", "press", "1", "--deck", "S1", "--model", "Mk2"],
    );
    assert_eq!(code, 4, "{err}");
    assert!(err.contains("not connected"), "{err}");
}

#[test]
fn press_reaches_a_real_daemon_and_runs_the_action() {
    let dir = Tmp::new();
    let marker = dir.join("marker");
    let script = dir.join("mark.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho hit > {}\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let text = json!({"version": 2, "decks": {SERIAL: {"name": "Desk", "pages": [{"name": "Home",
        "keys": {"3": {"label": "Go", "action": {"type": "command", "run": script.display().to_string()}}}}]}}})
    .to_string();
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, Some(&text));
    let mut watcher = common::Client::connect(&socket);
    watcher.expect("deck", common::deck_connected);
    let mut cmd = gato_command(&dir, "/usr/bin:/bin");
    cmd.arg("--socket")
        .arg(&socket)
        .arg("--config")
        .arg(dir.join("cfg/deck.json"))
        .args(["ctl", "press", "key:3"]);
    let (code, out, err) = run_gato(&mut cmd);
    assert_eq!(code, 0, "{out} {err}");
    common::wait_until("the marker", || marker.exists());
    // A key the deck lacks comes back as the daemon's error.
    let mut cmd = gato_command(&dir, "/usr/bin:/bin");
    cmd.arg("--socket")
        .arg(&socket)
        .arg("--config")
        .arg(dir.join("cfg/deck.json"))
        .args(["ctl", "press", "key:3", "--deck", "NOPE", "--model", "Mk2"]);
    let (code, _, err) = run_gato(&mut cmd);
    assert_eq!(code, 4, "{err}");
    handle.stop();
}

#[test]
fn a_daemon_with_no_free_client_slot_is_reported_busy() {
    let dir = Tmp::new();
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, None);
    let clients: Vec<common::Client> = (0..16)
        .map(|_| {
            let mut c = common::Client::connect(&socket);
            c.expect("hello", common::is_event("hello"));
            c
        })
        .collect();
    for args in [&["ctl", "devices"][..], &["ctl", "reload"][..]] {
        let mut cmd = gato_command(&dir, "");
        cmd.arg("--socket").arg(&socket).args(args);
        let (code, _, err) = run_gato(&mut cmd);
        assert_eq!(code, 3, "{args:?}: {err}");
        assert!(
            err.contains("gato-deck is busy (too many clients)"),
            "{args:?}: {err}"
        );
    }
    drop(clients);
    handle.stop();
}

// ----- gato secret -------------------------------------------------------------------------

/// A stub `secret-tool` that records argv and stdin under its own folder and, for `search`,
/// prints a keyring listing (with secret lines).
fn stub_tool(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let tool = bin.join("secret-tool");
    std::fs::write(
        &tool,
        r#"#!/bin/sh
d="$(dirname "$0")"
printf '%s\n' "$@" > "$d/argv"
case "$1" in
store)
  cat > "$d/stdin"
  if [ -f "$d/fail_store" ]; then cat "$d/stdin" >&2; cat "$d/stdin"; exit 1; fi ;;
search)
  if [ -f "$d/fail_search" ]; then echo "locked" >&2; exit 1; fi
  printf '[/org/freedesktop/secrets/collection/login/1]\nlabel = Gato b\nsecret = hunter2-b\nattribute.app = gato\nattribute.gato = b\n\n'
  printf '[/org/freedesktop/secrets/collection/login/2]\nlabel = Gato a\nsecret = hunter2-a\nattribute.app = gato\nattribute.gato = a\n'
  ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn secret(home: &Path, bin: &Path, args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut cmd = gato_command(home, "/usr/bin:/bin");
    cmd.env("TMPDIR", home)
        .env("GATO_TEST_SECRET_TOOL_PATH", bin.as_os_str())
        .arg("secret")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    // A refusal can exit before it reads stdin: a broken pipe here is not a failure.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn secret_set_puts_the_value_only_on_stdin() {
    let home = Tmp::new();
    let bin = stub_tool(&home);
    let (code, out, err) = secret(&home, &bin, &["set", "gh-token"], "s3cr3t-value\n");
    assert_eq!(code, 0, "{out} {err}");
    let argv = std::fs::read_to_string(bin.join("argv")).unwrap();
    assert_eq!(
        argv.lines().collect::<Vec<_>>(),
        [
            "store",
            "--label",
            "Gato gh-token",
            "gato",
            "gh-token",
            "app",
            "gato"
        ]
    );
    assert!(!argv.contains("s3cr3t"));
    assert_eq!(
        std::fs::read_to_string(bin.join("stdin")).unwrap(),
        "s3cr3t-value"
    );
    assert!(!out.contains("s3cr3t") && !err.contains("s3cr3t"));
    assert!(out.contains("gh-token"));
    // Piped input is not a person at a keyboard: no prompt anywhere.
    assert!(
        !out.contains("Secret for") && !err.contains("Secret for"),
        "{out}{err}"
    );
}

#[test]
fn secret_set_on_a_terminal_prompts_on_stderr_and_hides_input() {
    use std::os::fd::{FromRawFd, OwnedFd};
    let home = Tmp::new();
    let bin = stub_tool(&home);
    let (mut master, mut slave) = (0, 0);
    let r = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(r, 0);
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    let mut cmd = gato_command(&home, "/usr/bin:/bin");
    cmd.env("TMPDIR", &*home)
        .env("GATO_TEST_SECRET_TOOL_PATH", bin.as_os_str())
        .args(["secret", "set", "tty-name"])
        .stdin(Stdio::from(slave))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    drop(cmd); // closes our copy of the slave
               // Type only once the prompt is up: that is when echo has been switched off.
    let mut errpipe = child.stderr.take().unwrap();
    let mut stderr = String::new();
    let mut byte = [0u8; 1];
    while !stderr.contains("Enter): ") {
        assert_eq!(
            std::io::Read::read(&mut errpipe, &mut byte).unwrap(),
            1,
            "{stderr}"
        );
        stderr.push(byte[0] as char);
    }
    let mut m = std::fs::File::from(master);
    m.write_all(b"tty-s3cret\n").unwrap();
    let out = child.wait_with_output().unwrap();
    std::io::Read::read_to_string(&mut errpipe, &mut stderr).unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert!(stderr.contains("Secret for tty-name"), "{stderr}");
    assert!(stderr.contains("input hidden"), "{stderr}");
    assert!(
        !stdout.contains("Secret for"),
        "the prompt is on stderr: {stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(bin.join("stdin")).unwrap(),
        "tty-s3cret"
    );
    // With echo off, the terminal never played the value back.
    unsafe {
        libc::fcntl(
            std::os::fd::AsRawFd::as_raw_fd(&m),
            libc::F_SETFL,
            libc::O_NONBLOCK,
        )
    };
    let mut echoed = Vec::new();
    let _ = std::io::Read::read_to_end(&mut m, &mut echoed);
    assert!(
        !String::from_utf8_lossy(&echoed).contains("tty-s3cret"),
        "{echoed:?}"
    );
}

/// ECHO flag of the terminal behind a pty master (Linux reports the slave's settings).
fn pty_echo(master: &std::os::fd::OwnedFd) -> bool {
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::tcgetattr(std::os::fd::AsRawFd::as_raw_fd(master), &mut t) },
        0
    );
    t.c_lflag & libc::ECHO != 0
}

#[test]
fn secret_set_restores_echo_when_a_signal_ends_or_stops_it() {
    use std::os::fd::{FromRawFd, OwnedFd};
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGTSTP] {
        let home = Tmp::new();
        let bin = stub_tool(&home);
        let (mut master, mut slave) = (0, 0);
        let r = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(r, 0);
        let (master, slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let mut cmd = gato_command(&home, "/usr/bin:/bin");
        cmd.env("TMPDIR", &*home)
            .env("GATO_TEST_SECRET_TOOL_PATH", bin.as_os_str())
            .args(["secret", "set", "sig-name"])
            .stdin(Stdio::from(slave))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Its own process group, whose parent (this test) is in another group of the same
        // session. Otherwise, when the test runs in an orphaned group (a CI container step has no
        // parent shell), the kernel discards the re-raised SIGTSTP and the child never stops.
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let mut child = cmd.spawn().unwrap();
        drop(cmd);
        let mut errpipe = child.stderr.take().unwrap();
        let mut stderr = String::new();
        let mut byte = [0u8; 1];
        while !stderr.contains("Enter): ") {
            assert_eq!(
                std::io::Read::read(&mut errpipe, &mut byte).unwrap(),
                1,
                "{stderr}"
            );
            stderr.push(byte[0] as char);
        }
        assert!(!pty_echo(&master), "echo is off while waiting (sig {sig})");
        unsafe { libc::kill(child.id() as i32, sig) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !pty_echo(&master) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let echo_back = pty_echo(&master);
        // A stopped process never exits by itself; make sure nothing is left behind.
        let _ = child.kill();
        let _ = child.wait();
        assert!(echo_back, "echo still off after signal {sig}");
    }
}

#[test]
fn secret_set_refuses_bad_names_and_empty_input() {
    let home = Tmp::new();
    let bin = stub_tool(&home);
    for (args, stdin) in [
        (&["set", ""][..], "v"),
        (&["set", "-x"], "v"),
        (&["set", "a\nb"], "v"),
        (&["set"], "v"),
        (&["set", "a", "b"], "v"),
        (&["set", "ok"], ""),
        (&["set", "ok"], "\n"),
    ] {
        let (code, _, err) = secret(&home, &bin, args, stdin);
        assert_eq!(code, 2, "{args:?}: {err}");
    }
    assert!(!bin.join("argv").exists(), "the tool never ran");
}

#[test]
fn secret_list_prints_names_never_values() {
    let home = Tmp::new();
    let bin = stub_tool(&home);
    let (code, out, err) = secret(&home, &bin, &["list"], "");
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "a\nb\n");
    assert!(!out.contains("hunter2") && !err.contains("hunter2"));
    let argv = std::fs::read_to_string(bin.join("argv")).unwrap();
    assert_eq!(
        argv.lines().collect::<Vec<_>>(),
        ["search", "--all", "app", "gato"]
    );
    let (code, out, _) = secret(&home, &bin, &["--json", "list"], "");
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!({"secrets": ["a", "b"]})
    );
    assert!(!out.contains("hunter2"));
}

#[test]
fn the_secret_tool_hook_is_refused_without_gato_test() {
    let home = Tmp::new();
    let bin = stub_tool(&home);
    for value in [None, Some("0"), Some("yes")] {
        let mut cmd = gato_command(&home, "/usr/bin:/bin");
        cmd.env_remove("GATO_TEST");
        if let Some(v) = value {
            cmd.env("GATO_TEST", v);
        }
        cmd.env("TMPDIR", &*home)
            .env("GATO_TEST_SECRET_TOOL_PATH", bin.as_os_str())
            .args(["secret", "list"]);
        let (code, out, err) = run_gato(&mut cmd);
        assert_eq!(code, 2, "{value:?}: {out}{err}");
        assert!(err.contains("GATO_TEST=1"), "{err}");
        assert!(out.is_empty(), "{out}");
        assert!(!bin.join("argv").exists(), "the stub never ran");
    }
}

#[test]
fn without_secret_tool_secret_commands_refuse() {
    let home = Tmp::new();
    let mut cmd = gato_command(&home, "/usr/bin:/bin");
    cmd.env("TMPDIR", &*home)
        .env("GATO_TEST_SECRET_TOOL_PATH", home.join("empty"))
        .args(["secret", "list"]);
    let (code, _, err) = run_gato(&mut cmd);
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("secret-tool"));
}

#[test]
fn ctl_refuses_edit_only_options_instead_of_pressing_the_wrong_page() {
    let home = Tmp::new();
    let ops = fake_daemon(&home.join("run/gato/deck.sock"), None);
    for extra in ["--page=2", "--dry-run", "--force"] {
        let (code, _, err) = gato(
            &home,
            &["ctl", "press", "3", "--deck", "S1", "--model", "Mk2", extra],
        );
        assert_eq!(code, 2, "{extra}: {err}");
        assert!(err.contains(extra.split('=').next().unwrap()), "{err}");
    }
    let (code, _, _) = gato(&home, &["ctl", "reload", "--page", "2"]);
    assert_eq!(code, 2);
    assert!(recorded(&ops).is_empty());
}

#[test]
fn a_locked_or_asleep_deck_makes_press_exit_3() {
    for why in ["deck is locked", "deck is asleep"] {
        let home = Tmp::new();
        fake_daemon(&home.join("run/gato/deck.sock"), Some(why));
        let (code, _, err) = gato(
            &home,
            &["ctl", "press", "1", "--deck", "S1", "--model", "Mk2"],
        );
        assert_eq!(code, 3, "{why}: {err}");
        assert!(err.contains(why), "{err}");
    }
}

#[test]
fn secret_list_with_a_failing_tool_is_not_a_silent_empty_list() {
    let home = Tmp::new();
    let bin = stub_tool(&home);
    std::fs::write(bin.join("fail_search"), "").unwrap();
    let (code, out, err) = secret(&home, &bin, &["list"], "");
    assert_eq!(code, 3, "{out} {err}");
    assert!(
        err.contains("no secrets found") && err.contains("locked"),
        "{err}"
    );
    assert!(out.is_empty());
}

#[test]
fn a_failed_store_never_shows_the_secret() {
    let home = Tmp::new();
    let bin = stub_tool(&home);
    std::fs::write(bin.join("fail_store"), "").unwrap();
    let (code, out, err) = secret(&home, &bin, &["--json", "set", "gh"], "s3cr3t-value\n");
    assert_eq!(code, 1, "{out} {err}");
    assert!(
        !out.contains("s3cr3t") && !err.contains("s3cr3t"),
        "{out} {err}"
    );
    let (code, out, err) = secret(&home, &bin, &["set", "gh"], "s3cr3t-value\n");
    assert_eq!(code, 1);
    assert!(
        !out.contains("s3cr3t") && !err.contains("s3cr3t"),
        "{out} {err}"
    );
}

#[test]
fn a_hook_outside_the_temp_dir_is_refused_and_nothing_runs() {
    let home = Tmp::new();
    let bin = stub_tool(&home);
    let elsewhere = home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    for args in [&["set", "gh"][..], &["list"]] {
        let mut cmd = gato_command(&home, "/usr/bin:/bin");
        // The stub is at the hook path, but TMPDIR is somewhere else: the hook is rejected.
        cmd.env("TMPDIR", &elsewhere)
            .env("GATO_TEST_SECRET_TOOL_PATH", bin.as_os_str())
            .arg("secret")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        // The hook is refused before stdin is read: a broken pipe here is expected.
        let _ = child.stdin.take().unwrap().write_all(b"value\n");
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains("must point inside the temp dir"), "{err}");
        assert!(!bin.join("argv").exists(), "the stub must not have run");
    }
}

#[test]
fn secret_set_leaves_an_ignored_signal_ignored() {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let home = Tmp::new();
    let bin = stub_tool(&home);
    let (mut master, mut slave) = (0, 0);
    let r = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(r, 0);
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    let mut cmd = gato_command(&home, "/usr/bin:/bin");
    cmd.env("TMPDIR", &*home)
        .env("GATO_TEST_SECRET_TOOL_PATH", bin.as_os_str())
        .args(["secret", "set", "nohup-name"])
        .stdin(Stdio::from(slave))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Like `nohup`: SIGHUP is ignored when gato starts.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        })
    };
    let mut child = cmd.spawn().unwrap();
    drop(cmd);
    let mut errpipe = child.stderr.take().unwrap();
    let mut stderr = String::new();
    let mut byte = [0u8; 1];
    while !stderr.contains("Enter): ") {
        assert_eq!(std::io::Read::read(&mut errpipe, &mut byte).unwrap(), 1);
        stderr.push(byte[0] as char);
    }
    unsafe { libc::kill(child.id() as i32, libc::SIGHUP) };
    std::thread::sleep(std::time::Duration::from_millis(300));
    let alive = child.try_wait().unwrap().is_none();
    let echo_still_off = !pty_echo(&master);
    let _ = child.kill();
    let _ = child.wait();
    assert!(alive, "an ignored SIGHUP must not end the process");
    assert!(
        echo_still_off,
        "an ignored SIGHUP must not touch the terminal"
    );
}

#[test]
fn ctl_var_reads_and_changes_daemon_variables() {
    let dir = Tmp::new();
    let (handle, socket, _out, _inputs) = start_daemon(&dir, Kind::Mk2, None);
    let mut watcher = common::Client::connect(&socket);
    watcher.expect("deck", common::deck_connected);
    let var = |args: &[&str]| {
        let mut cmd = gato_command(&dir, "/usr/bin:/bin");
        cmd.arg("--socket")
            .arg(&socket)
            .arg("ctl")
            .arg("var")
            .args(args);
        run_gato(&mut cmd)
    };
    let (code, out, err) = var(&["list"]);
    assert_eq!((code, out.as_str()), (0, "no variables\n"), "{err}");
    let (code, out, err) = var(&["set", "mode", "\"work\""]);
    assert_eq!((code, out.as_str()), (0, "set var mode\n"), "{err}");
    assert_eq!(var(&["set", "count.a", "3"]).0, 0);
    let (code, out, _) = var(&["get", "mode"]);
    assert_eq!((code, out.as_str()), (0, "\"work\"\n"));
    let (code, out, _) = var(&["list"]);
    assert_eq!((code, out.as_str()), (0, "count.a = 3\nmode = \"work\"\n"));
    let (code, out, _) = var(&["list", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!({"vars": {"count.a": 3, "mode": "work"}})
    );
    let (code, out, _) = var(&["get", "count.a", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!({"name": "count.a", "value": 3})
    );
    // Refusals: the daemon's reason, nothing stored.
    let (code, _, err) = var(&["set", "Bad", "1"]);
    assert_eq!(code, 1, "{err}");
    assert!(
        err.contains("var name 'Bad' must match [a-z0-9_.-]{1,64}"),
        "{err}"
    );
    let (code, _, err) = var(&["set", "a", "[1]"]);
    assert_eq!(code, 1, "{err}");
    assert!(
        err.contains("var value must be true, false, a number or text"),
        "{err}"
    );
    let (code, _, err) = var(&["set", "a", "not-json"]);
    assert_eq!(code, 2, "{err}");
    let (code, _, err) = var(&["get", "Bad"]);
    assert_eq!(code, 1, "{err}");
    // Unset, then the variable is gone (exit 4 for a missing one).
    let (code, out, _) = var(&["unset", "mode"]);
    assert_eq!((code, out.as_str()), (0, "unset var mode\n"));
    let (code, _, err) = var(&["get", "mode"]);
    assert_eq!(code, 4, "{err}");
    assert!(err.contains("no variable named mode"), "{err}");
    for bad in [&["get"][..], &["set", "a"], &["frob"], &[]] {
        assert_eq!(var(bad).0, 2, "{bad:?}");
    }
    handle.stop();
    // Without a daemon: exit 3.
    let (code, _, err) = var(&["list"]);
    assert_eq!(code, 3, "{err}");
}
