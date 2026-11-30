//! Lock detection.
//!
//! On this Omarchy the screen lock is the shell's own `ext-session-lock` (`omarchy-shell lock lock`).
//! It does not go through logind (`loginctl lock-session` never fires) and hypridle is not
//! configured, so a logind `Lock` signal would never arrive. Hyprland reports an active session
//! lock as a `LOCK` blocker in `solitaryBlockedBy`, which is exactly what
//! `omarchy-hyprland-session-locked` checks. The daemon polls that every 2 s and also treats a
//! running `hyprlock` (if the user ever uses it) as locked.

use crate::actions::{run_bounded, ACTION_TIMEOUT};
use crate::daemon::Ev;
use serde_json::Value;
use std::process::Command;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

/// How often the lock state is checked.
pub const LOCK_POLL: Duration = Duration::from_secs(2);

/// True when Hyprland holds a session lock, or a `hyprlock` process runs.
pub fn is_locked() -> bool {
    hyprland_session_locked() || hyprlock_running()
}

fn hyprland_session_locked() -> bool {
    // A PATH lookup on purpose, like `actions::hotkey_command`: Hyprland's install path varies.
    let mut cmd = Command::new("hyprctl");
    cmd.args(["-j", "monitors"]);
    let Ok(out) = run_bounded(&mut cmd, ACTION_TIMEOUT.min(Duration::from_secs(2)), true) else {
        return false;
    };
    if !out.success() {
        return false;
    }
    match serde_json::from_str::<Value>(&out.stdout) {
        Ok(Value::Array(monitors)) => monitors.iter().any(|m| {
            m.get("solitaryBlockedBy")
                .and_then(Value::as_array)
                .is_some_and(|blockers| blockers.iter().any(|b| b.as_str() == Some("LOCK")))
        }),
        _ => false,
    }
}

fn hyprlock_running() -> bool {
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return false;
    };
    procs
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit()))
        })
        .any(|e| {
            std::fs::read_to_string(e.path().join("comm"))
                .map(|c| c.trim() == "hyprlock")
                .unwrap_or(false)
        })
}

/// Poll the lock state on a thread and send `Ev::Locked` whenever it changes (and once at start).
pub fn spawn(events: Sender<Ev>) {
    thread::spawn(move || {
        let mut last: Option<bool> = None;
        loop {
            let now = is_locked();
            if last != Some(now) {
                last = Some(now);
                if events.send(Ev::Locked(now)).is_err() {
                    return;
                }
            }
            thread::sleep(LOCK_POLL);
        }
    });
}
