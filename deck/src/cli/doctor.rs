//! `gato doctor [--fix] [--json]`: what is wrong with this machine's Gato, in plain words.
//!
//! Checks, in order: the daemon (unit active, socket answers, hello caps v2), deck permissions
//! (decks the daemon cannot open), the udev rule (present and equal to the plugin's packaging
//! copy), deck.json (as `gato check`), installed blocks and the programs they `require`, Key
//! Lights (each remembered light answers at its last address, or an active mDNS browse sees it)
//! and the camera (the plugin's `bin/gato-webcam list`). Every outside program runs bounded.
//!
//! Gato starts with Stream Deck support off ("Take over" in the Stream Deck tab turns it on, "Hand
//! back" stops gato-deck on purpose), so a stopped daemon is a problem only while deck support is
//! on: state.json `deck.enabled` is true, or, when state.json has no such key, the gato-deck unit
//! is enabled or failed (an explicit `false` wins, as after Hand back). With
//! support off and no daemon answering, the daemon, deck-permissions and udev checks are ok and
//! `--fix` never starts the daemon.
//!
//! `--fix` applies only the safe fix: `systemctl --user restart gato-deck`. The mDNS browse
//! runs in every mode, for diagnosis only.
//! Anything that needs a password, edits system files or installs packages is only suggested.
//! Untrusted text (labels, helper output, daemon messages, paths) enters a summary through
//! [`clean`], so both the human and the JSON output are safe to show.

use super::args::Args;
use super::out::{clean, print_json, CliError};
use super::{check, daemon_client, test_mode, Ctx};
use crate::actions::run_bounded_capped;
use crate::{config, paths};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The installed plugin, relative to `$HOME`.
const PLUGIN_REL: &str = ".config/omarchy/plugins/stewartjarod.gato";
/// Test hook (only with `GATO_TEST=1`): the plugin folder.
pub const PLUGIN_DIR_ENV: &str = "GATO_PLUGIN_DIR";
/// Test hook (only with `GATO_TEST=1`): the installed udev rule.
pub const UDEV_RULE_ENV: &str = "GATO_TEST_UDEV_RULE";
const UDEV_RULE: &str = "/etc/udev/rules.d/70-omagato.rules";
const UDEV_MAX: u64 = 64 * 1024;
/// The shell's session memory (Service.qml): `$HOME/.local/state/gato/state.json`.
const STATE_REL: &str = ".local/state/gato/state.json";
/// GatoStore's cap for state.json (STORE_SMALL_MAX_BYTES).
const STATE_MAX: u64 = 1024 * 1024;
const SUPPORT_OFF: &str =
    "Stream Deck support is off (turn it on with Take over in the Stream Deck tab)";
/// lights.json as LightsService reads it: `$HOME/.config/omarchy/gato/lights.json`.
const LIGHTS_REL: &str = ".config/omarchy/gato/lights.json";
const LIGHTS_MAX: u64 = 1024 * 1024;
/// The camera's remembered settings (CameraService.qml): an entry with `off: true` and a `usb`
/// path is a camera Gato switched off (its USB port de-authorized, so `gato-webcam list` is empty).
const CAMERA_REL: &str = ".config/omarchy/gato/camera.json";
const CAMERA_MAX: u64 = 1024 * 1024;
const DEFAULT_LIGHT_PORT: u64 = 9123;
/// Most lights probed in one run; the rest are reported as not checked.
const MAX_LIGHT_PROBES: usize = 16;
/// Lights asked at once. Each request is bounded by [`CURL_TIMEOUT`], so the probes take at most
/// two rounds (10 s), plus one browse ([`BROWSE_TIMEOUT`]) when a light does not answer.
const PROBE_THREADS: usize = 8;

const RESTART: &str = "systemctl --user restart gato-deck";
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(3);
const RESTART_TIMEOUT: Duration = Duration::from_secs(15);
/// How long to wait for a restarted daemon to answer.
const RESTART_WAIT: Duration = Duration::from_secs(5);
const CURL_TIMEOUT: Duration = Duration::from_secs(5);
const CURL_MAX: usize = 65536;
/// The browse's deadline (`timeout 8` in LightsService) and output cap.
const BROWSE_TIMEOUT: Duration = Duration::from_secs(8);
const BROWSE_MAX: usize = 256 * 1024;
const WEBCAM_TIMEOUT: Duration = Duration::from_secs(10);
const WEBCAM_MAX: usize = 256 * 1024;
/// Most items named in one summary; the rest are counted.
const LIST_MAX: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Status {
    Ok,
    Fixed,
    Warn,
    Fail,
}

impl Status {
    fn word(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Fixed => "fixed",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }

    fn problem(self) -> bool {
        matches!(self, Status::Warn | Status::Fail)
    }
}

struct Fix {
    command: String,
    safe: bool,
    applied: bool,
}

struct Check {
    id: &'static str,
    status: Status,
    summary: String,
    fix: Option<Fix>,
}

impl Check {
    fn new(id: &'static str, status: Status, summary: impl Into<String>) -> Check {
        Check {
            id,
            status,
            summary: summary.into(),
            fix: None,
        }
    }

    fn fix(mut self, command: impl Into<String>, safe: bool, applied: bool) -> Check {
        self.fix = Some(Fix {
            command: command.into(),
            safe,
            applied,
        });
        self
    }

    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "status": self.status.word(),
            "summary": self.summary,
            "fix": self.fix.as_ref().map(|f| json!({
                "command": f.command,
                "safe": f.safe,
                "applied": f.applied,
            })),
        })
    }
}

pub fn run(ctx: &Ctx, mut args: Args) -> Result<i32, CliError> {
    let fix = args.flag("--fix");
    let rest = args.finish()?;
    if !rest.is_empty() {
        return Err(CliError::usage("doctor takes no arguments"));
    }
    let plugin = plugin_dir();
    let (daemon, greeting, deck_on) = check_daemon(&ctx.socket, fix, &plugin);
    let checks = vec![
        daemon,
        check_deck_permissions(greeting.as_ref(), deck_on, &plugin),
        check_udev(&plugin, deck_on),
        check_deck(ctx),
        check_requires(&ctx.blocks),
        check_lights(),
        check_camera(&plugin),
    ];
    let ok = !checks.iter().any(|c| c.status.problem());
    if ctx.json {
        print_json(&json!({
            "checks": checks.iter().map(Check::to_json).collect::<Vec<_>>(),
            "ok": ok,
        }));
    } else {
        print_human(&checks);
    }
    Ok(if ok { 0 } else { 1 })
}

fn print_human(checks: &[Check]) {
    let width = checks.iter().map(|c| c.id.len()).max().unwrap_or(0);
    for c in checks {
        println!(
            "{:<5} {:<width$}  {}",
            c.status.word(),
            c.id,
            clean(&c.summary)
        );
    }
    let ran: Vec<&Fix> = checks
        .iter()
        .filter_map(|c| c.fix.as_ref())
        .filter(|f| f.applied)
        .collect();
    if !ran.is_empty() {
        println!();
        println!("Ran:");
        for f in ran {
            println!("    {}", clean(&f.command));
        }
    }
    let suggested: Vec<&Fix> = checks
        .iter()
        .filter(|c| c.status.problem())
        .filter_map(|c| c.fix.as_ref())
        .filter(|f| !f.applied)
        .collect();
    if !suggested.is_empty() {
        println!();
        println!("Suggested:");
        for f in suggested {
            let note = if f.safe {
                "safe; gato doctor --fix runs it"
            } else {
                "asks for your password; run it yourself"
            };
            println!("    {}    # {note}", clean(&f.command));
        }
    }
}

/// The plugin folder: `$HOME/.config/omarchy/plugins/stewartjarod.gato`, or `GATO_PLUGIN_DIR`
/// with `GATO_TEST=1`.
fn plugin_dir() -> PathBuf {
    test_override(PLUGIN_DIR_ENV).unwrap_or_else(|| paths::home().join(PLUGIN_REL))
}

fn test_override(name: &str) -> Option<PathBuf> {
    if !test_mode() {
        return None;
    }
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// `s` as one shell word.
fn sh_word(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%~,=".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// `cd <plugin> && ./setup.sh <args>`: always a suggestion (it asks for a password).
fn setup_command(plugin: &Path, args: &str) -> String {
    format!(
        "cd {} && ./setup.sh {args}",
        sh_word(&plugin.display().to_string())
    )
}

/// Attach the `setup.sh` suggestion (never safe: it asks for a password), or, when the plugin
/// has no setup.sh, say to reinstall the plugin instead of printing a command that cannot run.
fn with_setup(check: Check, plugin: &Path, args: &str) -> Check {
    if plugin.join("setup.sh").is_file() {
        return check.fix(setup_command(plugin, args), false, false);
    }
    Check {
        summary: format!(
            "{}; setup.sh is missing from {}: reinstall the Gato plugin",
            check.summary,
            clean(&plugin.display().to_string())
        ),
        fix: None,
        ..check
    }
}

/// Up to [`LIST_MAX`] items, then "and N more".
fn list(items: &[String]) -> String {
    let mut s = items
        .iter()
        .take(LIST_MAX)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > LIST_MAX {
        s.push_str(&format!(" and {} more", items.len() - LIST_MAX));
    }
    s
}

// ---------------------------------------------------------------- daemon

#[derive(Debug, PartialEq)]
enum Unit {
    Active,
    /// What `is-active` printed (inactive, failed, activating, ...).
    NotActive(String),
    /// systemctl could not be run.
    Unknown,
}

fn unit_state() -> Unit {
    let mut cmd = Command::new("systemctl");
    cmd.args(["--user", "is-active", "gato-deck"]);
    match run_bounded_capped(&mut cmd, SYSTEMCTL_TIMEOUT, 4096) {
        Ok(c) => {
            let state = c.stdout.trim();
            if c.success() && state == "active" {
                Unit::Active
            } else if state.is_empty() {
                Unit::NotActive("not active".into())
            } else {
                Unit::NotActive(clean(state))
            }
        }
        Err(_) => Unit::Unknown,
    }
}

/// state.json's `deck.enabled` (a flat key, as GatoStore keeps it): `Some(true)` only for `true`,
/// `Some(false)` for any other value, `None` when the key is absent. A missing, unreadable,
/// refused (not a regular file, over 1 MiB) or invalid file has no key.
fn state_deck_enabled() -> Option<bool> {
    let path = paths::home().join(STATE_REL);
    let v = config::read_regular_capped(&path, STATE_MAX, "state.json", "1 MiB")
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())?;
    let key = v.as_object()?.get("deck.enabled")?;
    Some(*key == true)
}

/// `systemctl --user is-enabled gato-deck` says the unit starts with the session.
fn unit_enabled() -> bool {
    let mut cmd = Command::new("systemctl");
    cmd.args(["--user", "is-enabled", "gato-deck"]);
    match run_bounded_capped(&mut cmd, SYSTEMCTL_TIMEOUT, 4096) {
        Ok(c) => matches!(c.stdout.trim(), "enabled" | "enabled-runtime"),
        Err(_) => false,
    }
}

/// Is the Stream Deck in use? A daemon answers or is busy, the unit is active, or deck support is
/// switched on: state.json's `deck.enabled` decides when present (an explicit `false`, as Hand back
/// leaves it, wins over an enabled or failed unit); without the key, an enabled or failed unit
/// counts as on. Cheapest tests first.
fn deck_in_use(unit: &Unit, answered: bool, busy: bool) -> bool {
    if answered || busy || matches!(unit, Unit::Active) {
        return true;
    }
    match state_deck_enabled() {
        Some(on) => on,
        None => {
            matches!(unit, Unit::NotActive(s) if s == "failed")
                || (!matches!(unit, Unit::Unknown) && unit_enabled())
        }
    }
}

enum Restart {
    Done,
    /// systemctl is not installed (the shell could not find it).
    NoSystemctl,
    /// It ran and failed: its first message line, cleaned.
    Failed(String),
}

/// `systemctl --user restart gato-deck`, bounded. A fixed `sh -c` (no outside text in it) only
/// to read systemctl's error message, which goes to stderr.
fn restart_daemon() -> Restart {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "exec systemctl --user restart gato-deck 2>&1"]);
    match run_bounded_capped(&mut cmd, RESTART_TIMEOUT, 4096) {
        Ok(c) if c.success() => Restart::Done,
        Ok(c) if c.timed_out => Restart::Failed(format!(
            "it did not finish within {} s",
            RESTART_TIMEOUT.as_secs()
        )),
        Ok(c) if c.status.and_then(|s| s.code()) == Some(127) => Restart::NoSystemctl,
        Ok(c) => {
            let line = c.stdout.lines().map(str::trim).find(|l| !l.is_empty());
            Restart::Failed(match line {
                Some(l) => clean(l),
                None => match c.status.and_then(|s| s.code()) {
                    Some(n) => format!("systemctl exited with status {n}"),
                    None => "systemctl was killed".into(),
                },
            })
        }
        Err(e) => Restart::Failed(clean(&e)),
    }
}

fn has_v2(g: &daemon_client::Greeting) -> bool {
    daemon_client::has_cap(&g.hello, "v2")
}

fn daemon_version(g: &daemon_client::Greeting) -> String {
    g.hello["daemon"]
        .as_str()
        .map(|v| format!(" (gato-deck {})", clean(v)))
        .unwrap_or_default()
}

/// Judge the daemon from its unit state and greeting, before any fix.
fn judge_daemon(
    unit: &Unit,
    g: Option<&daemon_client::Greeting>,
    busy: bool,
    plugin: &Path,
) -> Check {
    match (unit, g) {
        (Unit::Active | Unit::Unknown, Some(g)) if has_v2(g) => Check::new(
            "daemon",
            Status::Ok,
            format!("running and answering{}", daemon_version(g)),
        ),
        (Unit::Active, Some(g)) => Check::new(
            "daemon",
            Status::Warn,
            format!(
                "daemon is older than this gato{}; restart it, and if that does not help reinstall with setup.sh",
                daemon_version(g)
            ),
        )
        .fix(RESTART, true, false),
        (Unit::Unknown, Some(g)) => with_setup(
            Check::new(
                "daemon",
                Status::Warn,
                format!(
                    "daemon is older than this gato{}, and systemctl could not be run to restart it",
                    daemon_version(g)
                ),
            ),
            plugin,
            "--only daemon",
        ),
        (Unit::NotActive(state), Some(_)) => Check::new(
            "daemon",
            Status::Warn,
            format!(
                "a daemon answers, but the gato-deck service is {state} (started by hand?); \
                 stop that one and start the service"
            ),
        ),
        (_, None) if busy => Check::new(
            "daemon",
            Status::Warn,
            "running, but serving its maximum number of clients; close an editor and try again",
        ),
        (Unit::Active, None) => Check::new(
            "daemon",
            Status::Fail,
            "the gato-deck service is active, but its socket does not answer",
        )
        .fix(RESTART, true, false),
        (Unit::NotActive(state), None) => Check::new(
            "daemon",
            Status::Fail,
            format!("the gato-deck service is {state}: the deck is not driven"),
        )
        .fix(RESTART, true, false),
        (Unit::Unknown, None) => with_setup(
            Check::new(
                "daemon",
                Status::Fail,
                "no daemon answers, and systemctl could not be run to check the gato-deck service",
            ),
            plugin,
            "--only daemon",
        ),
    }
}

/// The daemon check, the greeting it got and whether the Stream Deck is in use
/// ([`deck_in_use`]). Not in use: ok, no fix, and nothing is started even with `--fix`.
fn check_daemon(
    socket: &Path,
    fix: bool,
    plugin: &Path,
) -> (Check, Option<daemon_client::Greeting>, bool) {
    let unit = unit_state();
    let greeting = daemon_client::greeting(socket);
    let busy = greeting.is_none() && daemon_client::is_busy(socket);
    if !deck_in_use(&unit, greeting.is_some(), busy) {
        return (Check::new("daemon", Status::Ok, SUPPORT_OFF), None, false);
    }
    let (check, greeting) = judge_and_fix(socket, fix, plugin, unit, greeting, busy);
    (check, greeting, true)
}

/// Judge the daemon and, with `--fix`, restart it when that is the fix.
fn judge_and_fix(
    socket: &Path,
    fix: bool,
    plugin: &Path,
    unit: Unit,
    greeting: Option<daemon_client::Greeting>,
    busy: bool,
) -> (Check, Option<daemon_client::Greeting>) {
    let first = judge_daemon(&unit, greeting.as_ref(), busy, plugin);
    let wants_restart = first.fix.as_ref().is_some_and(|f| f.command == RESTART);
    if !fix || !wants_restart {
        return (first, greeting);
    }
    match restart_daemon() {
        Restart::Done => {}
        Restart::NoSystemctl => {
            let c = Check {
                summary: format!(
                    "{}; could not restart the gato-deck service: systemctl not found",
                    first.summary
                ),
                fix: None,
                ..first
            };
            return (with_setup(c, plugin, "--only daemon"), greeting);
        }
        Restart::Failed(why) => {
            let c = Check {
                summary: format!(
                    "{}; could not restart the gato-deck service: {why}",
                    first.summary
                ),
                fix: None,
                ..first
            };
            // The unit file is not installed: setup.sh's `unit` step puts it in place.
            let c = if why.to_ascii_lowercase().contains("not found") {
                with_setup(c, plugin, "--only unit")
            } else {
                c.fix(RESTART, true, false)
            };
            return (c, greeting);
        }
    }
    // A restarted daemon takes a moment to bind its socket.
    let deadline = Instant::now() + RESTART_WAIT;
    let (unit, greeting) = loop {
        let unit = unit_state();
        let greeting = daemon_client::greeting(socket);
        let healthy =
            matches!(unit, Unit::Active | Unit::Unknown) && greeting.as_ref().is_some_and(has_v2);
        if healthy || Instant::now() >= deadline {
            break (unit, greeting);
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let after = judge_daemon(&unit, greeting.as_ref(), false, plugin);
    let check = match after.status {
        Status::Ok => Check::new(
            "daemon",
            Status::Fixed,
            format!(
                "restarted the gato-deck service; it answers now{}",
                greeting.as_ref().map(daemon_version).unwrap_or_default()
            ),
        )
        .fix(RESTART, true, true),
        // Restarted and still old: the installed binary is old. Reinstalling is the next step.
        _ if greeting.as_ref().is_some_and(|g| !has_v2(g)) => with_setup(
            Check::new(
                "daemon",
                Status::Warn,
                format!(
                    "restarted, but the daemon is still older than this gato{}; reinstall it with setup.sh",
                    greeting.as_ref().map(daemon_version).unwrap_or_default()
                ),
            ),
            plugin,
            "--only daemon",
        ),
        _ => Check {
            summary: format!("restarted, but still: {}", after.summary),
            fix: Some(Fix {
                command: RESTART.into(),
                safe: true,
                applied: true,
            }),
            ..after
        },
    };
    (check, greeting)
}

// ---------------------------------------------------------------- deck permissions

fn check_deck_permissions(
    g: Option<&daemon_client::Greeting>,
    deck_on: bool,
    plugin: &Path,
) -> Check {
    const ID: &str = "deck-permissions";
    if !deck_on {
        return Check::new(ID, Status::Ok, "not checked: Stream Deck support is off");
    }
    let Some(g) = g else {
        return Check::new(ID, Status::Warn, "not checked: the daemon is not answering");
    };
    let serial = |e: &Value| clean(e["serial"].as_str().unwrap_or("?"));
    let denied: Vec<String> = g
        .deck_errors
        .iter()
        .filter(|e| e["code"] == "permission")
        .map(serial)
        .collect();
    if !denied.is_empty() {
        let c = Check::new(
            ID,
            Status::Fail,
            format!(
                "no permission to open Stream Deck {}; install the udev rule (setup.sh asks for your password)",
                list(&denied)
            ),
        );
        return with_setup(c, plugin, "--only udev");
    }
    let other: Vec<String> = g
        .deck_errors
        .iter()
        .map(|e| {
            format!(
                "{}: {}",
                serial(e),
                clean(e["message"].as_str().unwrap_or("cannot be opened"))
            )
        })
        .collect();
    if !other.is_empty() {
        return Check::new(
            ID,
            Status::Warn,
            format!("a Stream Deck cannot be opened ({})", other.join("; ")),
        );
    }
    let connected = g.devices.iter().filter(|d| d["connected"] == true).count();
    let summary = match connected {
        0 => "no Stream Deck is connected".to_string(),
        1 => "1 Stream Deck open".to_string(),
        n => format!("{n} Stream Decks open"),
    };
    Check::new(ID, Status::Ok, summary)
}

// ---------------------------------------------------------------- udev

/// The udev rule. With deck support off a missing, unreadable or old rule is ok and nothing is
/// suggested: only a Stream Deck needs it.
fn check_udev(plugin: &Path, deck_on: bool) -> Check {
    const ID: &str = "udev";
    let installed = test_override(UDEV_RULE_ENV).unwrap_or_else(|| PathBuf::from(UDEV_RULE));
    let shown = clean(&installed.display().to_string());
    let suggest = |c: Check| {
        if deck_on {
            return with_setup(c, plugin, "--only udev");
        }
        Check {
            status: Status::Ok,
            summary: format!("{}; needed only for a Stream Deck", c.summary),
            ..c
        }
    };
    let rule = match config::read_regular_capped(&installed, UDEV_MAX, "the udev rule", "64 KiB") {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let why = if deck_on {
                "; Stream Decks need it to open without root"
            } else {
                ""
            };
            return suggest(Check::new(
                ID,
                Status::Warn,
                format!("the udev rule {shown} is not installed{why}"),
            ));
        }
        Err(e) => {
            return suggest(Check::new(
                ID,
                Status::Warn,
                format!(
                    "cannot read the udev rule {shown}: {}",
                    clean(&e.to_string())
                ),
            ));
        }
    };
    let packaged = plugin.join("packaging").join("70-omagato.rules");
    match config::read_regular_capped(&packaged, UDEV_MAX, "the plugin's udev rule", "64 KiB") {
        Ok(p) if p == rule => {
            Check::new(ID, Status::Ok, format!("{shown} is installed and current"))
        }
        Ok(_) => suggest(Check::new(
            ID,
            Status::Warn,
            format!("the udev rule {shown} is out of date (it differs from the plugin's copy)"),
        )),
        Err(_) => Check::new(
            ID,
            Status::Ok,
            format!("{shown} is installed (the plugin's copy was not found to compare)"),
        ),
    }
}

// ---------------------------------------------------------------- deck.json and blocks

fn check_deck(ctx: &Ctx) -> Check {
    const ID: &str = "deck";
    let shown = clean(&ctx.config.display().to_string());
    if !ctx.config.exists() {
        return Check::new(ID, Status::Ok, format!("no deck.json yet ({shown})"));
    }
    let item = check::check_deck(&ctx.config, &ctx.blocks);
    if let Some(e) = &item.error {
        let first = e.lines().next().unwrap_or_default();
        return Check::new(
            ID,
            Status::Fail,
            format!(
                "{shown} is not valid: {}; gato check shows every problem",
                clean(first)
            ),
        );
    }
    if !item.warnings.is_empty() {
        let w: Vec<String> = item.warnings.iter().map(|w| clean(w)).collect();
        return Check::new(ID, Status::Warn, format!("{shown}: {}", list(&w)));
    }
    Check::new(ID, Status::Ok, format!("{shown} is valid"))
}

fn check_requires(blocks: &Path) -> Check {
    const ID: &str = "requires";
    let items = check::check_blocks(blocks);
    let name = |i: &check::Item| {
        clean(
            &i.path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
    };
    let broken: Vec<String> = items
        .iter()
        .filter_map(|i| {
            i.error.as_ref().map(|e| {
                format!(
                    "{}: {}",
                    name(i),
                    clean(e.lines().next().unwrap_or_default())
                )
            })
        })
        .collect();
    if !broken.is_empty() {
        return Check::new(
            ID,
            Status::Fail,
            format!("broken blocks: {}", broken.join("; ")),
        );
    }
    let missing: Vec<String> = items
        .iter()
        .filter(|i| !i.missing.is_empty())
        .map(|i| {
            let progs: Vec<String> = i.missing.iter().map(|p| clean(p)).collect();
            format!("{} needs {}", name(i), progs.join(", "))
        })
        .collect();
    if !missing.is_empty() {
        return Check::new(
            ID,
            Status::Warn,
            format!(
                "programs blocks need are not on PATH: {}; install them with your package manager",
                list(&missing)
            ),
        );
    }
    match items.len() {
        0 => Check::new(ID, Status::Ok, "no blocks installed"),
        n => Check::new(
            ID,
            Status::Ok,
            format!("{n} installed blocks have what they need"),
        ),
    }
}

// ---------------------------------------------------------------- lights

/// The four octets of a private IPv4 (10/8, 172.16/12, 192.168/16, 169.254/16), as LightsModel's
/// `isPrivateIPv4` accepts it (1-3 digits per octet, leading zeros allowed). `None` otherwise.
fn private_ipv4(s: &str) -> Option<[u8; 4]> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut o = [0u8; 4];
    for (i, p) in parts.iter().enumerate() {
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        o[i] = p.parse::<u16>().ok().filter(|v| *v <= 255)? as u8;
    }
    let private = match o[0] {
        10 => true,
        172 => (16..=31).contains(&o[1]),
        192 => o[1] == 168,
        169 => o[1] == 254,
        _ => false,
    };
    private.then_some(o)
}

/// A port as LightsModel's `isPort` takes it: a JSON integer 1-65535; absent means 9123.
fn light_port(v: &Value) -> Option<u16> {
    if v.is_null() {
        return Some(DEFAULT_LIGHT_PORT as u16);
    }
    let n = v.as_f64()?;
    (n.fract() == 0.0 && (1.0..=65535.0).contains(&n)).then_some(n as u16)
}

struct Light {
    id: String,
    discovery_id: String,
    label: String,
    /// The validated last address, as `a.b.c.d:port` in plain decimal.
    target: Option<String>,
}

enum Seen {
    Answers,
    /// An mDNS row names this light, at this address; `asked` is true when curl ran against
    /// the last address and got no answer from this light.
    Browsed {
        at: String,
        asked: bool,
    },
    Missing,
}

/// The serial `curl` gets from a light's accessory-info: `Ok(None)` when it did not answer with
/// JSON naming one, `Err` when curl could not be run.
fn probe(target: &str) -> Result<Option<String>, ()> {
    let url = format!("http://{target}/elgato/accessory-info");
    let mut cmd = Command::new("curl");
    cmd.args([
        "--silent",
        "--fail",
        "--max-time",
        "3",
        "--connect-timeout",
        "2",
        "--max-filesize",
        "65536",
        "--noproxy",
        "*",
        "--proto",
        "=http",
        &url,
    ]);
    let out = match run_bounded_capped(&mut cmd, CURL_TIMEOUT, CURL_MAX) {
        Ok(o) => o,
        // Output over the cap is a bad answer, not a missing curl.
        Err(e) if e.starts_with("output over") => return Ok(None),
        Err(_) => return Err(()),
    };
    if !out.success() {
        return Ok(None);
    }
    Ok(serde_json::from_str::<Value>(&out.stdout)
        .ok()
        .and_then(|v| v["serialNumber"].as_str().map(str::to_string)))
}

/// [`probe`] every light that has a last address, [`PROBE_THREADS`] at a time, in order.
/// `None` for a light without one.
fn probe_all(lights: &[Light]) -> Vec<Option<Result<Option<String>, ()>>> {
    lights
        .chunks(PROBE_THREADS)
        .flat_map(|chunk| {
            std::thread::scope(|s| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|l| s.spawn(move || l.target.as_deref().map(probe)))
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or(Some(Ok(None))))
                    .collect::<Vec<_>>()
            })
        })
        .collect()
}

/// One resolved IPv4 row of `avahi-browse -rtp`: (TXT `id=` value or host name, `addr:port`).
fn parse_browse(output: &str) -> Vec<(String, String)> {
    // Only complete lines: a cut last line is never read.
    let complete = &output[..output.rfind('\n').map_or(0, |i| i + 1)];
    complete
        .lines()
        .filter_map(|raw| {
            let f: Vec<&str> = raw.trim_end_matches('\r').split(';').collect();
            if f.len() < 9 || f[0] != "=" || f[2] != "IPv4" {
                return None;
            }
            let o = private_ipv4(f[7])?;
            let port: u16 = f[8].parse().ok().filter(|p| *p >= 1)?;
            let txt = f[9..].join(";");
            let id = txt
                .split("\"id=")
                .nth(1)
                .and_then(|r| r.split('"').next())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(f[6])
                .to_string();
            Some((id, format!("{}.{}.{}.{}:{port}", o[0], o[1], o[2], o[3])))
        })
        .collect()
}

/// The active browse (diagnosis only; it changes nothing). `None` when the network was not
/// searched: avahi-browse could not be run, went over its cap, or failed (non-zero exit, not
/// timed out) without a single row, as it does when avahi-daemon is not running.
fn browse() -> Option<Vec<(String, String)>> {
    let mut cmd = Command::new("avahi-browse");
    cmd.args(["-rtp", "_elg._tcp"]);
    let out = run_bounded_capped(&mut cmd, BROWSE_TIMEOUT, BROWSE_MAX).ok()?;
    let rows = parse_browse(&out.stdout);
    if rows.is_empty() && !out.timed_out && !out.success() {
        return None;
    }
    Some(rows)
}

fn read_lights() -> Result<Vec<Light>, String> {
    let path = paths::home().join(LIGHTS_REL);
    let text = match config::read_regular_capped(&path, LIGHTS_MAX, "lights.json", "1 MiB") {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "cannot read lights.json: {}",
                clean(&e.to_string())
            ))
        }
    };
    let v: Value =
        serde_json::from_str(&text).map_err(|_| "lights.json is not valid JSON".to_string())?;
    let known = v["known"].as_array().cloned().unwrap_or_default();
    Ok(known
        .iter()
        .filter_map(|k| {
            let id = k["id"].as_str()?.to_string();
            let label = k["label"].as_str().filter(|s| !s.trim().is_empty());
            let target = k["address"]
                .as_str()
                .and_then(private_ipv4)
                .zip(light_port(&k["port"]))
                .map(|(o, p)| format!("{}.{}.{}.{}:{p}", o[0], o[1], o[2], o[3]));
            Some(Light {
                label: clean(label.unwrap_or(&id)),
                discovery_id: k["discoveryId"].as_str().unwrap_or_default().to_string(),
                id,
                target,
            })
        })
        .collect())
}

fn check_lights() -> Check {
    const ID: &str = "lights";
    let lights = match read_lights() {
        Ok(l) => l,
        Err(e) => return Check::new(ID, Status::Warn, e),
    };
    if lights.is_empty() {
        return Check::new(ID, Status::Ok, "no Key Lights remembered");
    }
    let unchecked = lights.len().saturating_sub(MAX_LIGHT_PROBES);
    let lights = &lights[..lights.len().min(MAX_LIGHT_PROBES)];
    let mut curl_missing = false;
    let mut browsed: Option<Option<Vec<(String, String)>>> = None;
    let mut seen = Vec::new();
    for (l, answer) in lights.iter().zip(probe_all(lights)) {
        let asked = matches!(answer, Some(Ok(_)));
        let serial = match answer {
            Some(Ok(s)) => s,
            Some(Err(())) => {
                curl_missing = true;
                None
            }
            None => None,
        };
        if serial.as_deref() == Some(l.id.as_str()) {
            seen.push(Seen::Answers);
            continue;
        }
        let rows = browsed.get_or_insert_with(browse);
        let hit = rows.iter().flatten().find(|(id, _)| {
            id.eq_ignore_ascii_case(&l.id)
                || (!l.discovery_id.is_empty() && id.eq_ignore_ascii_case(&l.discovery_id))
        });
        seen.push(match hit {
            Some((_, at)) => Seen::Browsed {
                at: at.clone(),
                asked,
            },
            None => Seen::Missing,
        });
    }
    let searched = !matches!(browsed, Some(None));
    let mut parts = Vec::new();
    let mut answering = 0;
    for (l, s) in lights.iter().zip(&seen) {
        match s {
            Seen::Answers => answering += 1,
            Seen::Browsed { at, asked } if l.target.as_ref() == Some(at) => parts.push(if *asked {
                format!(
                    "{} seen on the network at its address but did not answer",
                    l.label
                )
            } else {
                format!("{} found on the network at its last address ({at})", l.label)
            }),
            Seen::Browsed { at, .. } => parts.push(format!(
                "{} found on the network at a new address ({at}); Gato updates it on its next poll; check again in a minute",
                l.label
            )),
            Seen::Missing if searched => parts.push(format!(
                "light {} not reachable (powered off or off the network?)",
                l.label
            )),
            Seen::Missing if l.target.is_some() => {
                parts.push(format!("light {} did not answer at its last address", l.label))
            }
            Seen::Missing => parts.push(format!("light {} has no last address", l.label)),
        }
    }
    if curl_missing {
        parts.push("curl could not be run, so no light was asked directly".into());
    }
    if !searched {
        parts.push(
            "avahi-browse could not be run or failed, so the network was not searched".into(),
        );
    }
    let problems = !parts.is_empty();
    if answering > 0 && problems {
        parts.insert(0, format!("{answering} answering"));
    }
    if !problems {
        parts.push(match answering {
            1 => "1 Key Light answers".to_string(),
            n => format!("{n} Key Lights answer"),
        });
    }
    if unchecked > 0 {
        parts.push(format!(
            "{unchecked} more not checked (doctor checks at most {MAX_LIGHT_PROBES})"
        ));
    }
    let status = if problems { Status::Warn } else { Status::Ok };
    Check::new(ID, status, parts.join("; "))
}

// ---------------------------------------------------------------- camera

/// True when camera.json records a camera Gato switched off (same rule as CameraModel.offEntries:
/// `off === true` and a non-empty `usb` string). Anything unreadable counts as not switched off.
fn camera_switched_off() -> bool {
    let path = paths::home().join(CAMERA_REL);
    let Ok(text) = config::read_regular_capped(&path, CAMERA_MAX, "camera.json", "1 MiB") else {
        return false;
    };
    let Ok(Value::Object(store)) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    store
        .values()
        .any(|e| e["off"] == Value::Bool(true) && e["usb"].as_str().is_some_and(|u| !u.is_empty()))
}

fn check_camera(plugin: &Path) -> Check {
    const ID: &str = "camera";
    let helper = plugin.join("bin").join("gato-webcam");
    let shown = clean(&helper.display().to_string());
    if !helper.is_file() {
        return Check::new(
            ID,
            Status::Warn,
            format!("cannot look for a camera: {shown} is missing (is the plugin installed?)"),
        );
    }
    let mut cmd = Command::new(&helper);
    cmd.arg("list");
    let out = match run_bounded_capped(&mut cmd, WEBCAM_TIMEOUT, WEBCAM_MAX) {
        Ok(o) if o.success() => o,
        Ok(o) if o.timed_out => {
            return Check::new(ID, Status::Warn, "the camera list took too long")
        }
        Ok(_) => return Check::new(ID, Status::Warn, "the camera list failed"),
        Err(e) => {
            return Check::new(
                ID,
                Status::Warn,
                format!("the camera list failed: {}", clean(&e)),
            )
        }
    };
    let Ok(Value::Array(cams)) = serde_json::from_str::<Value>(&out.stdout) else {
        return Check::new(ID, Status::Warn, "the camera list was not readable");
    };
    if cams.is_empty() {
        if camera_switched_off() {
            return Check::new(
                ID,
                Status::Ok,
                "camera switched off in Gato (turn it on from the Camera tab)",
            );
        }
        return Check::new(ID, Status::Ok, "no camera connected");
    }
    let names: Vec<String> = cams
        .iter()
        .map(|c| clean(c["name"].as_str().unwrap_or("camera")))
        .collect();
    Check::new(ID, Status::Ok, format!("camera present: {}", list(&names)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_ipv4_matches_the_js_check() {
        for ok in [
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.010",
            "169.254.3.4",
        ] {
            assert!(private_ipv4(ok).is_some(), "{ok}");
        }
        assert_eq!(private_ipv4("192.168.001.010"), Some([192, 168, 1, 10]));
        for bad in [
            "8.8.8.8",
            "172.32.0.1",
            "172.15.0.1",
            "192.169.0.1",
            "10.0.0.256",
            "10.0.0",
            "10.0.0.1.2",
            "10.0.0.0001",
            "10.0.0.-1",
            "10.0.0.1 ",
            "",
            "localhost",
        ] {
            assert!(private_ipv4(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn ports_are_json_integers_in_range_and_default_to_9123() {
        assert_eq!(light_port(&Value::Null), Some(9123));
        assert_eq!(light_port(&json!(80)), Some(80));
        for bad in [json!(0), json!(65536), json!(1.5), json!("9123"), json!(-1)] {
            assert_eq!(light_port(&bad), None, "{bad}");
        }
    }

    #[test]
    fn browse_rows_take_the_txt_id_and_drop_public_or_cut_rows() {
        let out = "+;eth0;IPv4;Key Light;_elg._tcp;local\n\
                   =;eth0;IPv4;Key Light;_elg._tcp;local;kl.local;192.168.1.7;9123;\"mf=Elgato\" \"id=3C:6A\"\n\
                   =;eth0;IPv4;Pub;_elg._tcp;local;p.local;8.8.8.8;9123;\"id=X\"\n\
                   =;eth0;IPv6;Six;_elg._tcp;local;s.local;fe80::1;9123;\"id=Y\"\n\
                   =;eth0;IPv4;NoId;_elg._tcp;local;host.local;10.0.0.2;9123;\"mf=Elgato\"\n\
                   =;eth0;IPv4;Cut;_elg._tcp;local;c.local;10.0.0.3;9123;\"id=Z\"";
        assert_eq!(
            parse_browse(out),
            vec![
                ("3C:6A".to_string(), "192.168.1.7:9123".to_string()),
                ("host.local".to_string(), "10.0.0.2:9123".to_string()),
            ]
        );
    }

    #[test]
    fn shell_words_are_quoted_when_needed() {
        assert_eq!(sh_word("/opt/a/.config/x"), "/opt/a/.config/x");
        assert_eq!(sh_word("/home/a b"), "'/home/a b'");
        assert_eq!(sh_word("it's"), "'it'\\''s'");
    }
}
