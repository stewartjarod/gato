//! Running things: bounded child processes, command / gato / hotkey actions and live sources.
//!
//! Every child runs in its own process group. On timeout the whole group is killed and the
//! child is always waited for, so nothing is left as a zombie. Action output is discarded.

use crate::paths::omarchy_shell_bin;
use crate::protocol::PageTarget;
use crate::render::{LiveOutcome, LiveReport};
use crate::secrets::Secrets;
use crate::sources::program::Plan;
use crate::template::{self, Scope};
use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Timeout for command, gato and hotkey actions.
pub const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for a whole `sequence` action.
pub const SEQUENCE_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for one live-source run.
pub const LIVE_TIMEOUT_CAP: Duration = Duration::from_secs(20);

/// Outcome of a bounded run.
#[derive(Debug)]
pub struct Captured {
    pub status: Option<ExitStatus>,
    pub stdout: String,
    pub timed_out: bool,
}

impl Captured {
    pub fn success(&self) -> bool {
        !self.timed_out && self.status.map(|s| s.success()).unwrap_or(false)
    }
}

/// Run `cmd` for at most `timeout`. The child gets its own process group, which is SIGKILLed on
/// timeout, and it is always reaped. With `capture`, stdout is returned; otherwise it is discarded.
pub fn run_bounded(
    cmd: &mut Command,
    timeout: Duration,
    capture: bool,
) -> std::io::Result<Captured> {
    run_inner(cmd, timeout, capture, None, None, None).map(|(c, _)| c)
}

/// Like [`run_bounded`] with stdout captured, but output over `cap_bytes` is an error: the
/// group is killed as soon as it goes over, and nothing is truncated. Spawn failures are errors
/// too; a timeout is an `Ok` with `timed_out` set.
pub fn run_bounded_capped(
    cmd: &mut Command,
    timeout: Duration,
    cap_bytes: usize,
) -> Result<Captured, String> {
    run_bounded_cancellable(cmd, timeout, cap_bytes, None)
}

/// [`run_bounded_capped`] that also kills the group (within ~10 ms) once `cancel` is set, and
/// then returns `Err("stopped")`.
pub fn run_bounded_cancellable(
    cmd: &mut Command,
    timeout: Duration,
    cap_bytes: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Captured, String> {
    run_bounded_input(cmd, timeout, cap_bytes, cancel, None)
}

/// [`run_bounded_cancellable`] that writes `input` to the child's stdin (on its own thread, then
/// closes it) instead of giving it `/dev/null`. Keeps things like a curl config off argv.
pub fn run_bounded_input(
    cmd: &mut Command,
    timeout: Duration,
    cap_bytes: usize,
    cancel: Option<&AtomicBool>,
    input: Option<Vec<u8>>,
) -> Result<Captured, String> {
    match run_inner(cmd, timeout, true, Some(cap_bytes), cancel, input) {
        _ if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) => Err("stopped".into()),
        Ok((_, true)) => Err(format!("output over {}", size_text(cap_bytes))),
        Ok((c, false)) => Ok(c),
        Err(e) => Err(format!("spawn failed: {e}")),
    }
}

/// `64 KiB` for whole KiB, else bytes.
pub fn size_text(bytes: usize) -> String {
    if bytes.is_multiple_of(1024) {
        format!("{} KiB", bytes / 1024)
    } else {
        format!("{bytes} bytes")
    }
}

/// Shared runner; the flag is true when the output went over `cap`.
/// `Command::spawn` that retries a few times on ETXTBSY ("Text file busy").
///
/// Another thread that has just written an executable (a script, in tests or a block installer) may
/// still hold its write fd when a concurrent fork() copies the fd table into a child that has not
/// exec'd yet; exec of that file then fails with ETXTBSY until the child execs. The window is a
/// few milliseconds, so retry up to 5 times with 10 ms sleeps.
pub fn spawn_retry(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    let mut tries = 0;
    loop {
        match cmd.spawn() {
            Err(e) if e.raw_os_error() == Some(libc_etxtbsy()) && tries < 5 => {
                tries += 1;
                thread::sleep(Duration::from_millis(10));
            }
            other => return other,
        }
    }
}

/// Linux errno for ETXTBSY (no libc dependency).
fn libc_etxtbsy() -> i32 {
    26
}

fn run_inner(
    cmd: &mut Command,
    timeout: Duration,
    capture: bool,
    cap: Option<usize>,
    cancel: Option<&AtomicBool>,
    input: Option<Vec<u8>>,
) -> std::io::Result<(Captured, bool)> {
    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err(std::io::Error::other("stopped"));
    }
    cmd.process_group(0);
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stderr(Stdio::null());
    cmd.stdout(if capture {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = spawn_retry(cmd)?;
    let pid = child.id() as i32;
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        // A child that never reads its stdin must not block us: write on a thread.
        thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let over = Arc::new(AtomicBool::new(false));
    let reader = child.stdout.take().map(|out| {
        let (tx, rx) = std::sync::mpsc::channel();
        let over = over.clone();
        thread::spawn(move || {
            let mut buf = Vec::new();
            let limit = cap.map(|c| c as u64 + 1).unwrap_or(u64::MAX);
            let _ = out.take(limit).read_to_end(&mut buf);
            if cap.is_some_and(|c| buf.len() > c) {
                over.store(true, Ordering::SeqCst);
                buf.clear();
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
        });
        rx
    });
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None if over.load(Ordering::SeqCst)
                || cancel.is_some_and(|c| c.load(Ordering::SeqCst)) =>
            {
                kill_group(pid);
                let _ = child.kill();
                break child.wait().ok();
            }
            None if started.elapsed() >= timeout => {
                timed_out = true;
                kill_group(pid);
                let _ = child.kill();
                break child.wait().ok();
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };
    // Grandchildren of a killed group are gone; a normal exit may leave a detached one holding
    // stdout, so never wait on the pipe for long.
    let stdout = match reader {
        Some(rx) => rx
            .recv_timeout(Duration::from_millis(500))
            .unwrap_or_default(),
        None => String::new(),
    };
    let over = over.load(Ordering::SeqCst);
    Ok((
        Captured {
            status,
            stdout,
            timed_out,
        },
        over,
    ))
}

pub(crate) fn kill_group(pgid: i32) {
    // SAFETY: plain libc call; a negative pid addresses the process group we created.
    unsafe {
        libc::kill(-pgid, libc::SIGKILL);
    }
}

/// The shell for `sh -c` commands, by absolute path so a `sh` earlier on `PATH` is never run.
pub const SHELL: &str = "/bin/sh";

/// `sh -c <run>` as a command.
pub fn shell_command(run: &str) -> Command {
    let mut c = Command::new(SHELL);
    c.arg("-c").arg(run);
    c
}

/// A v2 `command.run`. With a placeholder it is an argv command: split into words and exec'd
/// directly, every value raw inside its word, no shell ([`template::render_argv`]). Without one
/// it is `sh -c` with `{{` as `{`, as before.
pub fn command_action(run: &str, scope: &Scope) -> Result<Command, String> {
    if !template::has_placeholder(run)? {
        return Ok(shell_command(&template::shell_line(run)?));
    }
    let argv = template::render_argv(run, scope)?;
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..]);
    Ok(c)
}

/// `omarchy-shell stewartjarod.gato <method> <args…>`. The method must be a plain identifier.
pub fn gato_command(method: &str, args: &[Value]) -> Result<Command, String> {
    if method.is_empty()
        || !method
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(format!("gato method '{method}' must be a plain identifier"));
    }
    let mut c = Command::new(omarchy_shell_bin());
    c.arg("stewartjarod.gato").arg(method);
    for a in args {
        c.arg(match a {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
    }
    Ok(c)
}

/// Build the Lua snippet that sends a shortcut through Hyprland 0.56's `hyprctl eval`.
/// Input is `"MODS, KEY"`, for example `"SUPER, Return"` or `"CTRL SHIFT, T"`. Modifiers are
/// separated by spaces or `+`. Only letters, digits and `_` are accepted, so nothing else can
/// reach the Lua source.
pub fn hotkey_lua(spec: &str) -> Result<String, String> {
    let (mods_part, key) = match spec.split_once(',') {
        Some((m, k)) => (m, k.trim()),
        None => ("", spec.trim()),
    };
    let word = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !word(key) {
        return Err(format!(
            "hotkey '{spec}': key '{key}' must be a key name such as Return or T"
        ));
    }
    let mut mods: Vec<String> = Vec::new();
    for m in mods_part
        .split(|c: char| c.is_whitespace() || c == '+')
        .filter(|s| !s.is_empty())
    {
        if !word(m) {
            return Err(format!("hotkey '{spec}': modifier '{m}' is not a name"));
        }
        mods.push(m.to_ascii_uppercase());
    }
    Ok(format!(
        "hl.dispatch(hl.dsp.send_shortcut({{ mods = '{}', key = '{}' }}))",
        mods.join(" "),
        key
    ))
}

/// `hyprctl -q eval <lua>` for a hotkey action.
pub fn hotkey_command(spec: &str) -> Result<Command, String> {
    let lua = hotkey_lua(spec)?;
    // `hyprctl` stays a PATH lookup: Hyprland is installed in different places (distro package
    // in /usr/bin, a source build in /usr/local/bin, Nix), and the daemon runs as the user with
    // the session's PATH, so a fixed path would break hotkeys on those setups for no gain.
    let mut c = Command::new("hyprctl");
    c.arg("-q").arg("eval").arg(lua);
    Ok(c)
}

/// Turn a page target into a page index, given the current index and the page count.
pub fn resolve_page(current: usize, count: usize, target: PageTarget) -> usize {
    let count = count.max(1);
    match target {
        PageTarget::Index(i) => i.min(count - 1),
        PageTarget::Next => (current + 1) % count,
        PageTarget::Prev => (current + count - 1) % count,
    }
}

/// Parse a live source's stdout into an outcome. Only a JSON object is accepted; its fields
/// (`title`, `value`, `text`, `icon`, `iconColor`, `color`, `band`, `bandColor`, `state`) are all
/// optional.
pub fn parse_live(run: &Captured) -> LiveOutcome {
    if run.timed_out {
        return LiveOutcome::Failed("timed out".into());
    }
    if !run.success() {
        return LiveOutcome::Failed(match run.status.and_then(|s| s.code()) {
            Some(code) => format!("exit {code}"),
            None => "killed".into(),
        });
    }
    parse_report(&run.stdout)
}

/// Parse one report (a poll's whole stdout, or one stream line). Only a JSON object is accepted.
pub fn parse_report(text: &str) -> LiveOutcome {
    match serde_json::from_str::<Value>(text.trim()) {
        Ok(Value::Object(map)) => {
            // Text slots accept numbers too ({"value": 7}); null and other types count as absent.
            let text_of = |k: &str| match map.get(k) {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Number(n)) => {
                    Some(crate::render::value_text(&Value::Number(n.clone())))
                }
                _ => None,
            };
            LiveOutcome::Ok(LiveReport {
                title: text_of("title"),
                value: text_of("value"),
                text: text_of("text"),
                icon: text_of("icon"),
                icon_color: text_of("iconColor"),
                color: text_of("color"),
                band: text_of("band"),
                band_color: text_of("bandColor"),
                state: map.get("state").filter(|v| !v.is_null()).cloned(),
                progress: match map.get("progress") {
                    Some(Value::Number(n)) => n.as_f64().map(|f| f as f32),
                    _ => None,
                },
                data: Some(Value::Object(map)),
            })
        }
        _ => LiveOutcome::Failed("output is not a JSON object".into()),
    }
}

/// Run a live source to completion (blocking). Timeout is `min(every, 20 s)`.
/// Output over 64 KiB is an error.
pub fn run_live(run: &str, every: u64) -> LiveOutcome {
    crate::sources::program::run_inline(run, every)
}

/// A page move or variable change a sequence step asks the daemon to make (in step order), or
/// the end of an `http` or `obs` request (a failed one shows its control's error face for a
/// moment).
#[derive(Debug, Clone, PartialEq)]
pub enum Nav {
    To(PageTarget),
    Back,
    Var(crate::vars::VarOp),
    RequestDone {
        control: crate::controls::ControlId,
        failed: bool,
    },
}

/// An `http` action step: the request and the control that sent it.
#[derive(Debug)]
pub struct HttpStep {
    pub request: crate::sources::http::HttpRequest,
    pub control: crate::controls::ControlId,
}

/// An `obs` action step: where it goes, the request with its rendered data, and the control
/// that sent it. The password is looked up on the worker.
pub struct ObsStep {
    pub target: crate::obs::Target,
    pub request: &'static str,
    pub data: serde_json::Map<String, serde_json::Value>,
    pub pool: std::sync::Arc<crate::obs::Pool>,
    pub resolver: crate::lan::Resolver,
    pub control: crate::controls::ControlId,
}

impl std::fmt::Debug for ObsStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObsStep")
            .field("target", &self.target.label())
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

/// One prepared step of an action run off the daemon thread: templates already rendered and
/// toggles already decided.
pub enum Step {
    Run(Command),
    /// A block's own script; its secrets are looked up when it runs.
    Act(Box<Plan>),
    Wait(Duration),
    /// An `http` request; its end comes back as [`Nav::RequestDone`] (failed: an error or a status
    /// outside 2xx).
    Http(Box<HttpStep>),
    /// An `obs` request; its end comes back as [`Nav::RequestDone`] (failed: an error or OBS
    /// refusing it).
    Obs(Box<ObsStep>),
    /// Applied by the daemon (`nav` in [`run_steps`]), never by the worker: page moves and
    /// variable changes.
    Nav(Nav),
}

/// Run `steps` in order (blocking) within `cap` in all. Each process gets the time left, at
/// most [`ACTION_TIMEOUT`]; at the cap the running step's process group is killed and the
/// remaining steps are skipped. Page steps are handed to `nav`.
pub fn run_steps(steps: Vec<Step>, cap: Duration, secrets: &Secrets, nav: impl Fn(Nav)) {
    let deadline = Instant::now() + cap;
    for step in steps {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            log::warn!("action stopped at its {} ms cap", cap.as_millis());
            return;
        }
        match step {
            Step::Wait(d) => thread::sleep(d.min(left)),
            Step::Nav(n) => nav(n),
            Step::Run(mut cmd) => run_step(&mut cmd, left),
            Step::Http(step) => run_http(*step, deadline, secrets, &nav),
            Step::Obs(step) => run_obs(*step, deadline, secrets, &nav),
            Step::Act(plan) => match plan.command(secrets) {
                Ok(mut cmd) => {
                    // Secret lookups may have used up the rest of the cap.
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        log::warn!("action stopped at its {} ms cap", cap.as_millis());
                        return;
                    }
                    run_step(&mut cmd, left)
                }
                Err(e) => log::warn!("block action not run: {e}"),
            },
        }
    }
}

/// Send an `http` step's request and report a failure: a log line with the host and the status
/// or reason (never the path, query, headers or body), then [`Nav::RequestDone`] either way.
fn run_http(step: HttpStep, deadline: Instant, secrets: &Secrets, nav: &impl Fn(Nav)) {
    let host = step.request.host();
    let failed = match step.request.send(secrets, deadline) {
        Ok(code) if (200..300).contains(&code) => false,
        Ok(code) => {
            log::warn!("http action to {host}: status {code}");
            true
        }
        Err(e) => {
            log::warn!("http action to {host} failed: {e}");
            true
        }
    };
    nav(Nav::RequestDone {
        control: step.control,
        failed,
    });
}

/// Send an `obs` step's request and report a failure: a log line with the request, the host
/// and the reason (never the password), then [`Nav::RequestDone`] either way.
fn run_obs(step: ObsStep, deadline: Instant, secrets: &Secrets, nav: &impl Fn(Nav)) {
    let result = step.target.password(secrets).and_then(|password| {
        crate::obs::send_action(
            &step.pool,
            &step.target,
            password.as_deref(),
            &step.resolver,
            step.request,
            &step.data,
            deadline,
        )
    });
    if let Err(e) = &result {
        log::warn!(
            "obs action {} to {} failed: {e}",
            step.request,
            step.target.label()
        );
    }
    nav(Nav::RequestDone {
        control: step.control,
        failed: result.is_err(),
    });
}

fn run_step(cmd: &mut Command, left: Duration) {
    match run_bounded(cmd, left.min(ACTION_TIMEOUT), false) {
        Ok(c) if c.timed_out => log::warn!("action step timed out"),
        Ok(_) => {}
        Err(e) => log::warn!("action failed to start: {e}"),
    }
}

/// Run a command on a helper thread so the caller never blocks.
pub fn spawn_detached(cmd: Command, timeout: Duration) {
    spawn_then(cmd, timeout, || {});
}

/// Like [`spawn_detached`], then call `done` once the command has ended (or failed to start).
pub fn spawn_then(mut cmd: Command, timeout: Duration, done: impl FnOnce() + Send + 'static) {
    thread::spawn(move || {
        if let Err(e) = run_bounded(&mut cmd, timeout, false) {
            log::warn!("action failed to start: {e}");
        }
        done();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    /// The shared verdict table (tests/fixtures/deck-v2/argv-cases.json).
    fn argv_cases() -> Vec<(String, Option<String>)> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/deck-v2/argv-cases.json");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        v["cases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["run"].as_str().unwrap().to_string(),
                    c["expect"].as_str().map(str::to_string),
                )
            })
            .collect()
    }

    fn scope_of<'a>(state: &'a Value, input: &'a BTreeMap<String, Value>) -> Scope<'a> {
        Scope { state, input }
    }

    /// Every row of the shared table that validation accepts, run with the review's hostile
    /// values: the value is one literal argument and nothing in it ever runs. The program is
    /// always a recorder stub in the test folder (never the real `xdg-open`, `notify-send`…), so
    /// the test has no effect outside that folder.
    #[test]
    fn accepted_templated_commands_never_run_a_hostile_value() {
        let dir = crate::testutil::unit_tmp("argv-probe");
        let canary = dir.join("RAN");
        let bin = dir.join("bin");
        let record = dir.join("record");
        std::fs::create_dir(&bin).unwrap();
        let hostile = [
            format!("$(touch {})", canary.display()),
            format!("x[$(touch {})]", canary.display()),
        ];
        let names = ["x", "n", "a", "b", "tool", "step", "repo"];
        let mut ran = 0;
        for (run, expect) in argv_cases() {
            let verdict = template::check_command(&run);
            assert_eq!(verdict.is_ok(), expect.is_none(), "{run:?}: {verdict:?}");
            if verdict.is_err() || !template::has_placeholder(&run).unwrap() {
                continue;
            }
            for value in &hostile {
                let state = serde_json::json!({ "x": value, "y": value });
                let input: BTreeMap<String, Value> = names
                    .iter()
                    .map(|k| (k.to_string(), Value::String(value.clone())))
                    .collect();
                let cmd = command_action(&run, &scope_of(&state, &input)).unwrap();
                assert_ne!(cmd.get_program(), SHELL, "{run:?} must not use a shell");
                // The same words as with a plain value: the hostile one never splits.
                let plain = serde_json::json!({ "x": "v", "y": "v" });
                let plain_input: BTreeMap<String, Value> = names
                    .iter()
                    .map(|k| (k.to_string(), Value::from("v")))
                    .collect();
                let words = template::render_argv(&run, &scope_of(&plain, &plain_input)).unwrap();
                assert_eq!(cmd.get_args().count() + 1, words.len(), "{run:?}");
                assert!(
                    cmd.get_args()
                        .any(|a| a.to_string_lossy().contains(value.as_str())),
                    "{run:?}: the value is one literal argument"
                );
                // Run the stub of the same name with the same arguments.
                let name = cmd.get_program().to_string_lossy().into_owned();
                assert!(!name.contains('/'), "{run:?}: a bare program name");
                let stub = bin.join(&name);
                std::fs::write(&stub, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$RECORD\"\n").unwrap();
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
                let args: Vec<String> = cmd
                    .get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                let mut stubbed = Command::new(&stub);
                stubbed
                    .args(&args)
                    .current_dir(&dir)
                    .env("PATH", &bin)
                    .env("RECORD", &record);
                let out = run_bounded(&mut stubbed, Duration::from_secs(2), false).unwrap();
                assert!(out.success(), "{run:?}");
                let seen = std::fs::read_to_string(&record).unwrap();
                assert_eq!(
                    seen,
                    args.iter().map(|a| format!("{a}\n")).collect::<String>()
                );
                assert!(!canary.exists(), "{run:?} ran the value {value:?}");
                ran += 1;
            }
        }
        assert!(ran >= 40, "only {ran} accepted runs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn templated_commands_exec_their_words_and_plain_ones_use_sh() {
        let state = serde_json::json!({"v": 2});
        let input: BTreeMap<String, Value> = [("x".to_string(), Value::from("a b; id"))]
            .into_iter()
            .collect();
        let s = scope_of(&state, &input);
        let cmd = command_action("notify-send 'Now: {input.x}' {state.v}", &s).unwrap();
        assert_eq!(cmd.get_program(), "notify-send");
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["Now: a b; id", "2"]);
        let cmd = command_action("echo {{x} | wc -c", &s).unwrap();
        assert_eq!(cmd.get_program(), "/bin/sh");
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["-c", "echo {x} | wc -c"]);
        assert!(command_action("echo {input.x} | wc -c", &s).is_err());
    }

    #[test]
    fn spawn_retry_passes_other_errors_through_and_spawns_normally() {
        let mut ok = Command::new("true");
        assert!(spawn_retry(&mut ok).unwrap().wait().unwrap().success());
        let mut missing = Command::new("/nonexistent/gato-no-such-binary");
        let err = spawn_retry(&mut missing).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn timeout_kills_the_whole_process_group() {
        let started = Instant::now();
        let mut cmd = shell_command("sleep 30 & sleep 30");
        let out = run_bounded(&mut cmd, Duration::from_millis(300), false).unwrap();
        assert!(out.timed_out);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "must not wait for the sleeps"
        );
    }

    #[test]
    fn finished_commands_report_success_and_output() {
        let out = run_bounded(&mut shell_command("echo hi"), Duration::from_secs(5), true).unwrap();
        assert!(out.success());
        assert_eq!(out.stdout.trim(), "hi");
        let quiet = run_bounded(
            &mut shell_command("echo hidden; exit 3"),
            Duration::from_secs(5),
            false,
        )
        .unwrap();
        assert!(!quiet.success());
        assert!(quiet.stdout.is_empty(), "action output is discarded");
    }

    #[test]
    fn live_output_parses_and_failures_are_reported() {
        let ok = run_bounded(
            &mut shell_command(r#"echo '{"text":"3","state":true}'"#),
            Duration::from_secs(5),
            true,
        )
        .unwrap();
        match parse_live(&ok) {
            LiveOutcome::Ok(r) => {
                assert_eq!(r.text.as_deref(), Some("3"));
                assert_eq!(r.state, Some(Value::Bool(true)));
            }
            other => panic!("{other:?}"),
        }
        let bad = run_bounded(
            &mut shell_command("echo nope"),
            Duration::from_secs(5),
            true,
        )
        .unwrap();
        assert!(matches!(parse_live(&bad), LiveOutcome::Failed(_)));
        let fails =
            run_bounded(&mut shell_command("exit 2"), Duration::from_secs(5), true).unwrap();
        assert_eq!(parse_live(&fails), LiveOutcome::Failed("exit 2".into()));
        let slow = run_bounded(
            &mut shell_command("sleep 30"),
            Duration::from_millis(200),
            true,
        )
        .unwrap();
        assert_eq!(parse_live(&slow), LiveOutcome::Failed("timed out".into()));
    }

    #[test]
    fn hotkeys_build_hyprland_lua_and_reject_injection() {
        assert_eq!(
            hotkey_lua("SUPER, Return").unwrap(),
            "hl.dispatch(hl.dsp.send_shortcut({ mods = 'SUPER', key = 'Return' }))"
        );
        assert_eq!(
            hotkey_lua("ctrl+shift, t").unwrap(),
            "hl.dispatch(hl.dsp.send_shortcut({ mods = 'CTRL SHIFT', key = 't' }))"
        );
        assert_eq!(
            hotkey_lua("F5").unwrap(),
            "hl.dispatch(hl.dsp.send_shortcut({ mods = '', key = 'F5' }))"
        );
        assert!(hotkey_lua("SUPER, Return'}) os.execute('x')").is_err());
        assert!(hotkey_lua("SUPER;, Return").is_err());
        assert!(hotkey_lua("SUPER, ").is_err());
    }

    #[test]
    fn page_targets_wrap() {
        assert_eq!(resolve_page(2, 3, PageTarget::Next), 0);
        assert_eq!(resolve_page(0, 3, PageTarget::Prev), 2);
        assert_eq!(resolve_page(0, 3, PageTarget::Index(9)), 2);
        assert_eq!(resolve_page(0, 0, PageTarget::Next), 0);
    }

    #[test]
    fn sequence_stops_at_the_cap_and_kills_the_running_step() {
        let dir = crate::testutil::unit_tmp("steps");
        let (marker, pidfile) = (dir.join("m"), dir.join("pid"));
        let echo = |w: &str| Step::Run(shell_command(&format!("echo {w} >> {}", marker.display())));
        let navs = std::sync::Mutex::new(Vec::new());
        let started = Instant::now();
        run_steps(
            vec![
                echo("a"),
                Step::Wait(Duration::from_millis(50)),
                Step::Nav(Nav::Back),
                echo("b"),
                Step::Run(shell_command(&format!(
                    "sleep 30 & echo $! > {}; wait",
                    pidfile.display()
                ))),
                echo("c"),
            ],
            Duration::from_millis(600),
            &Secrets::on_path(""),
            |n| navs.lock().unwrap().push(n),
        );
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(550) && took < Duration::from_secs(3),
            "{took:?}"
        );
        let text = std::fs::read_to_string(&marker).unwrap();
        assert_eq!(text, "a\nb\n", "steps in order, nothing after the cap");
        assert_eq!(*navs.lock().unwrap(), vec![Nav::Back]);
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Gone, or a zombie waiting for whoever adopted it to reap it.
        let dead = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|s| {
                    s.rsplit(')')
                        .next()
                        .unwrap_or("")
                        .trim_start()
                        .starts_with('Z')
                })
                .unwrap_or(true)
        };
        let until = Instant::now() + Duration::from_secs(2);
        while !dead() && Instant::now() < until {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(dead(), "the step's group was killed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slow_secret_lookup_counts_against_the_sequence_cap() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testutil::unit_tmp("slow-secret");
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let write_exe = |path: &std::path::Path, body: &str| {
            std::fs::write(path, body).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        write_exe(&bin.join("secret-tool"), "#!/bin/sh\nsleep 1\necho token\n");
        let marker = dir.join("ran");
        let script = dir.join("act.sh");
        write_exe(&script, &format!("#!/bin/sh\ntouch {}\n", marker.display()));
        let inputs = [("token".to_string(), serde_json::json!("secret:t"))].into();
        let plan = crate::sources::program::act_plan(
            &dir,
            &script,
            "press",
            None,
            &inputs,
            "/usr/bin:/bin".as_ref(),
            "S:0:key:0",
        );
        let started = Instant::now();
        run_steps(
            vec![Step::Act(Box::new(plan))],
            Duration::from_millis(600),
            &Secrets::on_path(bin.as_os_str()),
            |_| {},
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(100));
        assert!(
            !marker.exists(),
            "no time was left once the secret came back"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gato_method_must_be_an_identifier() {
        assert!(gato_command("lightsToggle", &[]).is_ok());
        assert!(gato_command("x; rm -rf ~", &[]).is_err());
    }
}
