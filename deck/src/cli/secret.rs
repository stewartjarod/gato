//! `gato secret`: keep secrets for blocks (`secret:<name>` inputs) in the desktop keyring.
//! The value only ever travels on `secret-tool`'s stdin; it is never printed or put in argv.

use super::args::Args;
use super::out::{clean, CliError};
use super::{emit_json, Ctx};
use crate::actions::run_bounded_input;
use crate::secrets::Secrets;
use serde_json::json;
use std::collections::BTreeSet;
use std::io::Read;
use std::process::Command;
use std::time::Duration;

/// Test hook: a `PATH` value in which `secret-tool` is looked up instead of `/usr/bin` and the
/// real `PATH`. Tests set it to a folder holding a stub, so no test reaches the real keyring.
/// Honoured only with `GATO_TEST=1` ([`super::test_mode`]); without it, a set hook is an error.
pub const TEST_TOOL_PATH_ENV: &str = "GATO_TEST_SECRET_TOOL_PATH";

/// The same limit the daemon puts on a looked-up value.
const MAX_VALUE: usize = 4 * 1024;
const STORE_TIMEOUT: Duration = Duration::from_secs(60);
const LIST_CAP: usize = 1024 * 1024;

pub fn run(ctx: &Ctx, mut args: Args) -> Result<(), CliError> {
    let Some(sub) = args.next_positional() else {
        return Err(CliError::usage("usage: gato secret set <name> | list"));
    };
    let rest = args.finish()?;
    match (sub.as_str(), rest.as_slice()) {
        ("set", [name]) => set(ctx, name),
        ("set", _) => Err(CliError::usage(
            "gato secret set takes one <name>; the value is read from stdin",
        )),
        ("list", []) => list(ctx),
        ("list", _) => Err(CliError::usage("gato secret list takes no arguments")),
        (other, _) => Err(CliError::usage(format!(
            "unknown secret command '{other}' (use set or list)"
        ))),
    }
}

fn tool() -> Result<std::path::PathBuf, CliError> {
    // Fail closed: a hook that is set but not allowed is an error, never a fall back to the
    // real keyring tool.
    let secrets = match std::env::var_os(TEST_TOOL_PATH_ENV) {
        Some(p) if super::test_mode() && test_path_allowed(&p, &std::env::temp_dir()) => {
            Secrets::on_path(p)
        }
        Some(_) => {
            return Err(CliError::usage(format!(
                "{TEST_TOOL_PATH_ENV} is a test hook: it needs GATO_TEST=1 and must point inside \
                 the temp dir"
            )))
        }
        None => Secrets::system(),
    };
    secrets
        .find_tool()
        .ok_or_else(|| CliError::refused("secret-tool is not installed (package libsecret)"))
}

/// The test hook counts only when every entry is an absolute path under `tmp` (no `..`), so a
/// stray variable in a real environment cannot redirect where secrets go.
fn test_path_allowed(path: &std::ffi::OsStr, tmp: &std::path::Path) -> bool {
    use std::path::Component;
    let mut any = false;
    for dir in std::env::split_paths(path) {
        any = true;
        if !dir.is_absolute()
            || !dir.starts_with(tmp)
            || dir.components().any(|c| c == Component::ParentDir)
        {
            return false;
        }
    }
    any
}

/// What the daemon accepts as a secret name: any non-empty text. Also refused here: control
/// characters (they would break the listing) and a leading `-`.
fn check_name(name: &str) -> Result<(), CliError> {
    if name.is_empty() {
        return Err(CliError::usage("secret name is empty"));
    }
    if name.chars().any(char::is_control) {
        return Err(CliError::usage(
            "secret name must not contain control characters",
        ));
    }
    if name.starts_with('-') {
        return Err(CliError::usage("secret name must not start with '-'"));
    }
    Ok(())
}

/// The secret from stdin. Piped input is read whole. On a terminal there is one line, asked for
/// on stderr (so stdout stays clean), with echo switched off when the terminal allows it.
fn read_value(name: &str) -> Result<Vec<u8>, CliError> {
    use std::io::{BufRead, IsTerminal, Write};
    let read_err = |e: std::io::Error| CliError::invalid(format!("cannot read stdin: {e}"));
    let stdin = std::io::stdin();
    let mut value = Vec::new();
    if !stdin.is_terminal() {
        stdin
            .lock()
            .take(MAX_VALUE as u64 + 1)
            .read_to_end(&mut value)
            .map_err(read_err)?;
        return Ok(value);
    }
    let echo_off = EchoOff::new();
    let note = if echo_off.is_some() {
        "input hidden"
    } else {
        "input may be shown"
    };
    eprint!("Secret for {} ({note}; end with Enter): ", clean(name));
    let _ = std::io::stderr().flush();
    let r = stdin
        .lock()
        .take(MAX_VALUE as u64 + 1)
        .read_until(b'\n', &mut value);
    drop(echo_off);
    eprintln!();
    r.map_err(read_err)?;
    Ok(value)
}

/// Terminal settings the signal handler works from. Both are written before any handler is
/// installed and only read afterwards, so the handler touches nothing that can change under it.
static mut SAVED_TERMIOS: std::mem::MaybeUninit<libc::termios> = std::mem::MaybeUninit::uninit();
static mut HIDDEN_TERMIOS: std::mem::MaybeUninit<libc::termios> = std::mem::MaybeUninit::uninit();

/// Signals that would end or stop the process without running `Drop`.
const GUARDED: [libc::c_int; 4] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGTSTP];

/// Restore the terminal, then take the signal's default action (which is why the handler is
/// installed with `SA_RESETHAND | SA_NODEFER`). After a stop and `SIGCONT` the process is back
/// here: hide the input again and put the handler back. Only async-signal-safe calls.
extern "C" fn restore_and_reraise(sig: libc::c_int) {
    // SAFETY: the statics were initialised before the handler was installed.
    unsafe {
        libc::tcsetattr(
            0,
            libc::TCSANOW,
            std::ptr::addr_of!(SAVED_TERMIOS).cast::<libc::termios>(),
        );
        libc::raise(sig);
        // Only reached when the default action was a stop and the process was continued.
        libc::tcsetattr(
            0,
            libc::TCSANOW,
            std::ptr::addr_of!(HIDDEN_TERMIOS).cast::<libc::termios>(),
        );
        let _ = install(sig);
    }
}

/// Install [`restore_and_reraise`] for `sig`; returns the previous action. A signal that is
/// ignored (SIGHUP under `nohup`) stays ignored: `None`, nothing installed.
unsafe fn install(sig: libc::c_int) -> Option<libc::sigaction> {
    let mut cur: libc::sigaction = std::mem::zeroed();
    libc::sigaction(sig, std::ptr::null(), &mut cur);
    if cur.sa_sigaction == libc::SIG_IGN {
        return None;
    }
    let mut new: libc::sigaction = std::mem::zeroed();
    new.sa_sigaction = restore_and_reraise as extern "C" fn(libc::c_int) as usize;
    new.sa_flags = libc::SA_RESETHAND | libc::SA_NODEFER | libc::SA_RESTART;
    libc::sigemptyset(&mut new.sa_mask);
    let mut old: libc::sigaction = std::mem::zeroed();
    libc::sigaction(sig, &new, &mut old);
    Some(old)
}

/// Terminal echo on stdin switched off until dropped. While it is off, a signal that would kill
/// or stop the process puts the terminal back first.
struct EchoOff {
    saved: libc::termios,
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

impl EchoOff {
    fn new() -> Option<EchoOff> {
        // SAFETY: plain termios and sigaction calls on fd 0 with zeroed, then filled, structs;
        // the statics are written before the handlers that read them exist.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return None;
            }
            let saved = t;
            t.c_lflag &= !libc::ECHO;
            std::ptr::addr_of_mut!(SAVED_TERMIOS).write(std::mem::MaybeUninit::new(saved));
            std::ptr::addr_of_mut!(HIDDEN_TERMIOS).write(std::mem::MaybeUninit::new(t));
            let previous: Vec<(libc::c_int, libc::sigaction)> = GUARDED
                .iter()
                .filter_map(|&s| install(s).map(|old| (s, old)))
                .collect();
            if libc::tcsetattr(0, libc::TCSANOW, &t) != 0 {
                for (s, old) in &previous {
                    libc::sigaction(*s, old, std::ptr::null_mut());
                }
                return None;
            }
            Some(EchoOff { saved, previous })
        }
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        // SAFETY: restores the handlers and attributes saved in `new`. Handlers go first, so a
        // signal can never put the hidden-input settings back after the terminal is restored.
        unsafe {
            for (s, old) in &self.previous {
                libc::sigaction(*s, old, std::ptr::null_mut());
            }
            libc::tcsetattr(0, libc::TCSANOW, &self.saved);
        }
    }
}

fn set(ctx: &Ctx, name: &str) -> Result<(), CliError> {
    check_name(name)?;
    let mut value = read_value(name)?;
    if value.len() > MAX_VALUE {
        return Err(CliError::invalid("the secret is over 4 KiB"));
    }
    if value.last() == Some(&b'\n') {
        value.pop();
    }
    if value.is_empty() {
        return Err(CliError::usage(
            "no secret on stdin (pipe it in, e.g. printf %s \"$TOKEN\" | gato secret set <name>)",
        ));
    }
    let mut cmd = Command::new(tool()?);
    cmd.args([
        "store",
        "--label",
        &format!("Gato {name}"),
        "gato",
        name,
        "app",
        "gato",
    ]);
    let out = run_bounded_input(&mut cmd, STORE_TIMEOUT, MAX_VALUE, None, Some(value))
        .map_err(|e| CliError::invalid(format!("secret-tool: {}", clean(&e))))?;
    if out.timed_out {
        return Err(CliError::invalid(
            "secret-tool timed out (is the keyring locked?)",
        ));
    }
    if !out.success() {
        return Err(CliError::invalid(format!(
            "secret-tool could not store '{}' (is the keyring unlocked?)",
            clean(name)
        )));
    }
    if !emit_json(ctx, &json!({"ok": true, "name": name})) {
        println!("stored secret '{}'", clean(name));
    }
    Ok(())
}

fn list(ctx: &Ctx) -> Result<(), CliError> {
    // `secret-tool search` has no names-only mode: it prints every matching item's secret
    // value too, so those values pass through this process's memory (capped at LIST_CAP) and
    // are dropped unread; only the `attribute.gato` lines (the names) are kept. Listing names
    // without the values would mean talking to the Secret Service over D-Bus directly, not
    // worth a D-Bus client for this one command.
    let mut cmd = Command::new(tool()?);
    cmd.args(["search", "--all", "app", "gato"]);
    let out = run_bounded_input(&mut cmd, Duration::from_secs(10), LIST_CAP, None, None)
        .map_err(|e| CliError::invalid(format!("secret-tool: {}", clean(&e))))?;
    if out.timed_out {
        return Err(CliError::invalid(
            "secret-tool timed out (is the keyring locked?)",
        ));
    }
    // `search` exits 1 both when nothing matches and when the keyring is locked or broken, and
    // there is no telling them apart, so an empty result after a failure is exit 3, not a quiet
    // empty list.
    // Only `attribute.gato = <name>` lines are read; the
    // `secret = ...` lines are never looked at.
    let names: BTreeSet<&str> = out
        .stdout
        .lines()
        .filter_map(|l| l.strip_prefix("attribute.gato = "))
        .filter(|n| !n.is_empty())
        .collect();
    if names.is_empty() && !out.success() {
        return Err(CliError::refused(
            "no secrets found (or the keyring is locked)",
        ));
    }
    if !emit_json(ctx, &json!({"secrets": names})) {
        for n in &names {
            println!("{}", clean(n));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn the_test_hook_only_honors_paths_under_the_temp_dir() {
        let tmp = std::path::Path::new("/tmp/x");
        let ok = |p: &str| test_path_allowed(&OsString::from(p), tmp);
        assert!(ok("/tmp/x/bin:/tmp/x/other"));
        assert!(!ok("/tmp/x/bin:/usr/bin"));
        assert!(!ok("/usr/bin"));
        assert!(!ok("/tmp/x/../etc"));
        assert!(!ok("relative/bin"));
        assert!(!ok(""));
    }
}
