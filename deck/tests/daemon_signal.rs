//! The real `gato-deck` binary on a fake deck: SIGTERM or SIGINT (a service stop, Ctrl-C) writes
//! pending daemon variables, then the process ends by that signal as it always did.

mod common;

use common::*;
use serde_json::{json, Value};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn get(socket: &Path, name: &str) -> Value {
    let mut c = Client::connect(socket);
    c.send(&json!({"op": "var", "action": "get", "name": name}).to_string());
    c.expect("var answer", is_event("var"))["value"].clone()
}

#[test]
fn a_stop_signal_writes_pending_variables_then_ends_the_process_by_that_signal() {
    for sig in [libc::SIGTERM, libc::SIGINT] {
        let dir = fresh_tmp("sig");
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let socket = dir.join("run").join("gato").join("deck.sock");
        assert_socket_path(&socket);
        // No programs on PATH: nothing real (hyprctl, desktop tools) can run.
        let mut child = Command::new(env!("CARGO_BIN_EXE_gato-deck"))
            .env_clear()
            .env("PATH", &bin)
            .env("HOME", &*dir)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_RUNTIME_DIR", dir.join("run"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .args(["--fake", "Mk2", "--fake-dir"])
            .arg(dir.join("fake"))
            .arg("--socket")
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut c = Client::connect(&socket);
        // `get` uses another connection, which the daemon may serve before `c`'s line: wait.
        c.send(&json!({"op": "var", "action": "set", "name": "a", "value": 1}).to_string());
        wait_until("a = 1", || get(&socket, "a") == json!(1));
        // Within a second of the first write: this one is still pending.
        c.send(&json!({"op": "var", "action": "set", "name": "a", "value": 2}).to_string());
        wait_until("a = 2", || get(&socket, "a") == json!(2));
        assert_eq!(unsafe { libc::kill(child.id() as i32, sig) }, 0);
        let deadline = Instant::now() + WAIT;
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            assert!(Instant::now() < deadline, "the daemon did not stop");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status.signal(), Some(sig), "{status:?}");
        let saved = std::fs::read_to_string(dir.join("state/gato/vars.json")).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&saved).unwrap(),
            json!({"a": 2})
        );
    }
}

/// A daemon that is wedged after the first SIGTERM/SIGINT still dies on the second: the
/// handler is one-shot, so the signal's default action is back as soon as it ran.
#[test]
fn the_first_stop_signal_restores_the_default_action_for_the_next() {
    gato_deck::daemon::install_stop_signals();
    let action = |sig| unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(sig, std::ptr::null(), &mut old);
        old.sa_sigaction
    };
    for sig in [libc::SIGTERM, libc::SIGINT] {
        assert_ne!(action(sig), libc::SIG_DFL, "caught at first");
    }
    // Only this test raises, after installing the handler, which only stores the signal.
    assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
    assert_eq!(
        action(libc::SIGTERM),
        libc::SIG_DFL,
        "a second SIGTERM kills"
    );
    assert_ne!(
        action(libc::SIGINT),
        libc::SIG_DFL,
        "SIGINT still caught once"
    );
    // Put SIGTERM back to caught for the rest of this test process.
    gato_deck::daemon::install_stop_signals();
}
