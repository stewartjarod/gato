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
    let (mods, key) = parse_hotkey(spec)?;
    Ok(format!(
        "hl.dispatch(hl.dsp.send_shortcut({{ mods = '{mods}', key = '{key}' }}))"
    ))
}

/// A hotkey spec as `(mods, key)`: the modifiers upper-cased and space-separated, each part
/// letters, digits and `_` only (see [`hotkey_lua`]).
fn parse_hotkey(spec: &str) -> Result<(String, String), String> {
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
    Ok((mods.join(" "), key.to_string()))
}

/// Longest window class a hotkey's `window` may name.
pub const MAX_WINDOW_CLASS: usize = 128;
/// Why a hotkey's `window` is refused (the editor shows the same text).
pub const WINDOW_CLASS: &str = "hotkey 'window' must be a window class: letters, digits, . _ and -, no leading . or -, no .., at most 128 characters";
/// Deadline and output cap of the `hyprctl -j clients` lookup before a hotkey goes to a window.
pub const WINDOW_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);
pub const WINDOW_LOOKUP_CAP: usize = 1024 * 1024;
/// How long a hotkey sent to a window holds its keys down: Omarchy's own down, 50 ms, up, which
/// keeps synthetic modifiers from sticking (hyprwm/Hyprland discussion #14099).
pub const WINDOW_KEY_HOLD: Duration = Duration::from_millis(50);
/// Deadline of each `hyprctl eval` of a hotkey sent to a window.
const WINDOW_EVAL_TIMEOUT: Duration = Duration::from_secs(2);

/// A hotkey's `window`, once rendered: `[A-Za-z0-9._-]`, no leading `-` or `.`, no `..`, at most
/// [`MAX_WINDOW_CLASS`] bytes (the launch block's class rule).
pub fn check_window_class(class: &str) -> Result<(), String> {
    let ok = !class.is_empty()
        && class.len() <= MAX_WINDOW_CLASS
        && class
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !class.starts_with(['-', '.'])
        && !class.contains("..");
    if ok {
        Ok(())
    } else {
        Err(WINDOW_CLASS.into())
    }
}

/// A Hyprland window address as `hyprctl -j clients` prints it: `0x` and 1 to 16 hex digits.
fn valid_address(address: &str) -> bool {
    address.strip_prefix("0x").is_some_and(|hex| {
        (1..=16).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// The Lua for one half of a hotkey sent to the window at `address`: its keys going down
/// (`down`) or up. Only a checked address and [`hotkey_lua`]'s names reach the Lua source.
pub fn key_state_lua(spec: &str, address: &str, down: bool) -> Result<String, String> {
    let (mods, key) = parse_hotkey(spec)?;
    if !valid_address(address) {
        return Err("bad window address".into());
    }
    let state = if down { "down" } else { "up" };
    Ok(format!(
        "hl.dispatch(hl.dsp.send_key_state({{ mods = '{mods}', key = '{key}', state = '{state}', window = 'address:{address}' }}))"
    ))
}

/// The address of the window of `class` (exact, ignoring ASCII case) from `hyprctl -j clients`
/// output; with several, the one focused most recently (lowest `focusHistoryID`; a window with
/// none, or a negative one, comes last). Unmapped windows and bad addresses are skipped.
/// `None` when no window matches.
pub fn pick_window(clients: &str, class: &str) -> Result<Option<String>, String> {
    let list: Value =
        serde_json::from_str(clients).map_err(|_| "window list is not JSON".to_string())?;
    let list = list
        .as_array()
        .ok_or_else(|| "window list is not a JSON array".to_string())?;
    Ok(list
        .iter()
        .filter(|c| {
            c["class"]
                .as_str()
                .is_some_and(|k| k.eq_ignore_ascii_case(class))
        })
        .filter(|c| c["mapped"].as_bool() != Some(false))
        .filter_map(|c| {
            let address = c["address"].as_str().filter(|a| valid_address(a))?;
            let order = c["focusHistoryID"]
                .as_i64()
                .filter(|n| *n >= 0)
                .unwrap_or(i64::MAX);
            Some((order, address))
        })
        .min_by_key(|(order, _)| *order)
        .map(|(_, address)| address.to_string()))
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
/// the end of an action's requests (`http`, `obs`, window hotkey): `claim` is the claim they
/// held, so an end that arrives after the claim was dropped (a config reload) or taken again
/// by a later press is ignored. A failed one shows its control's error face for a moment.
#[derive(Debug, Clone, PartialEq)]
pub enum Nav {
    To(PageTarget),
    Back,
    Var(crate::vars::VarOp),
    RequestDone {
        control: crate::controls::ControlId,
        claim: u64,
        failed: bool,
    },
}

/// An `http` action step: the request and the control that sent it. Only the request step
/// planned last for a control in one action reports its end (`report`).
#[derive(Debug)]
pub struct HttpStep {
    pub request: crate::sources::http::HttpRequest,
    pub control: crate::controls::ControlId,
    /// The control's request claim this step holds (shared by the action's request steps).
    pub claim: u64,
    pub report: bool,
}

/// A hotkey sent to a window: the rendered (and checked) key spec and class, how many times
/// (dial ticks), the `PATH` `hyprctl` is found on, and the control that sent it. Only the
/// request step planned last for a control in one action reports its end (`report`).
#[derive(Debug)]
pub struct WindowKeyStep {
    pub keys: String,
    pub class: String,
    pub times: u8,
    pub path: std::ffi::OsString,
    pub control: crate::controls::ControlId,
    pub claim: u64,
    pub report: bool,
}

/// An `obs` action step: where it goes, the request with its rendered data, and the control
/// that sent it. The password is looked up on the worker. Only the request step planned last
/// for a control in one action reports its end (`report`).
pub struct ObsStep {
    pub target: crate::obs::Target,
    pub request: &'static str,
    pub data: serde_json::Map<String, serde_json::Value>,
    pub pool: std::sync::Arc<crate::obs::Pool>,
    pub resolver: crate::lan::Resolver,
    pub control: crate::controls::ControlId,
    pub claim: u64,
    pub report: bool,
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
    /// A hotkey sent to a window by class; its end comes back as [`Nav::RequestDone`] (failed:
    /// no such window, or `hyprctl` failing).
    WindowKey(Box<WindowKeyStep>),
    /// Applied by the daemon (`nav` in [`run_steps`]), never by the worker: page moves and
    /// variable changes.
    Nav(Nav),
}

impl Step {
    /// A request step (`http`, `obs`, window hotkey): the control and the claim it holds.
    pub fn request_claim(&self) -> Option<(&crate::controls::ControlId, u64)> {
        match self {
            Step::Http(h) => Some((&h.control, h.claim)),
            Step::Obs(o) => Some((&o.control, o.claim)),
            Step::WindowKey(w) => Some((&w.control, w.claim)),
            _ => None,
        }
    }

    /// Whether a request step reports the end of the action's requests (`None`: not one).
    pub fn request_report(&mut self) -> Option<&mut bool> {
        match self {
            Step::Http(h) => Some(&mut h.report),
            Step::Obs(o) => Some(&mut o.report),
            Step::WindowKey(w) => Some(&mut w.report),
            _ => None,
        }
    }
}

/// A sequence ended before its reporting request step ran (the cap): report that step's control
/// as failed, which releases its claim at once instead of when it expires.
fn release_unrun(rest: impl IntoIterator<Item = Step>, nav: &impl Fn(Nav)) {
    for mut step in rest {
        if step.request_report().is_some_and(|r| *r) {
            if let Some((control, claim)) = step.request_claim() {
                nav(Nav::RequestDone {
                    control: control.clone(),
                    claim,
                    failed: true,
                });
            }
        }
    }
}

/// Run `steps` in order (blocking) within `cap` in all. Each process gets the time left, at
/// most [`ACTION_TIMEOUT`]; at the cap the running step's process group is killed and the
/// remaining steps are skipped (a skipped request step that would have reported reports a
/// failure, releasing the control's claim). Page steps are handed to `nav`.
pub fn run_steps(steps: Vec<Step>, cap: Duration, secrets: &Secrets, nav: impl Fn(Nav)) {
    let deadline = Instant::now() + cap;
    // Whether a request step failed so far: only the last one reports, for all of them.
    let mut failed = false;
    let mut steps = steps.into_iter();
    while let Some(step) = steps.next() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            log::warn!("action stopped at its {} ms cap", cap.as_millis());
            release_unrun(std::iter::once(step).chain(steps), &nav);
            return;
        }
        match step {
            Step::Wait(d) => thread::sleep(d.min(left)),
            Step::Nav(n) => nav(n),
            Step::Run(mut cmd) => run_step(&mut cmd, left),
            Step::Http(step) => run_http(*step, deadline, secrets, &mut failed, &nav),
            Step::Obs(step) => run_obs(*step, deadline, secrets, &mut failed, &nav),
            Step::WindowKey(step) => run_window_key(*step, deadline, &mut failed, &nav),
            Step::Act(plan) => match plan.command(secrets) {
                Ok(mut cmd) => {
                    // Secret lookups may have used up the rest of the cap.
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        log::warn!("action stopped at its {} ms cap", cap.as_millis());
                        release_unrun(steps, &nav);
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
/// or reason (never the path, query, headers or body), then [`Nav::RequestDone`] if the step
/// reports. `failed` is shared by the action's request steps, so a report also covers an
/// earlier step that failed.
fn run_http(
    step: HttpStep,
    deadline: Instant,
    secrets: &Secrets,
    failed: &mut bool,
    nav: &impl Fn(Nav),
) {
    let host = step.request.host();
    let this_failed = match step.request.send(secrets, deadline) {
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
    *failed |= this_failed;
    if step.report {
        nav(Nav::RequestDone {
            control: step.control,
            claim: step.claim,
            failed: *failed,
        });
    }
}

/// Send an `obs` step's request and report a failure: a log line with the request, the host
/// and the reason (never the password), then [`Nav::RequestDone`] if the step reports (`failed`
/// as for [`run_http`]).
fn run_obs(
    step: ObsStep,
    deadline: Instant,
    secrets: &Secrets,
    failed: &mut bool,
    nav: &impl Fn(Nav),
) {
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
    *failed |= result.is_err();
    if step.report {
        nav(Nav::RequestDone {
            control: step.control,
            claim: step.claim,
            failed: *failed,
        });
    }
}

/// Send a hotkey to a window and report a failure: a log line with the class and the reason
/// (never the window's title), then [`Nav::RequestDone`] if the step reports (`failed` as for
/// [`run_http`]).
fn run_window_key(step: WindowKeyStep, deadline: Instant, failed: &mut bool, nav: &impl Fn(Nav)) {
    if let Err(e) = send_to_window(&step, deadline) {
        log::warn!("hotkey to window '{}' not sent: {e}", step.class);
        *failed = true;
    }
    if step.report {
        nav(Nav::RequestDone {
            control: step.control,
            claim: step.claim,
            failed: *failed,
        });
    }
}

/// Look the class up (`hyprctl -j clients`, 2 s, 1 MiB) and send the keys to that one window:
/// keys down, [`WINDOW_KEY_HOLD`], keys up, `times` over. Never the focused window instead.
fn send_to_window(step: &WindowKeyStep, deadline: Instant) -> Result<(), String> {
    let hyprctl = crate::paths::find_in(&step.path, "hyprctl").ok_or("hyprctl not found")?;
    let left = || deadline.saturating_duration_since(Instant::now());
    let mut lookup = Command::new(&hyprctl);
    lookup.arg("-j").arg("clients");
    let got = run_bounded_capped(
        &mut lookup,
        left().min(WINDOW_LOOKUP_TIMEOUT),
        WINDOW_LOOKUP_CAP,
    )
    .map_err(|e| format!("window lookup: {e}"))?;
    if got.timed_out {
        return Err("window lookup timed out".into());
    }
    if !got.success() {
        return Err("window lookup failed".into());
    }
    let address = pick_window(&got.stdout, &step.class)?.ok_or("not running")?;
    let down = key_state_lua(&step.keys, &address, true)?;
    let up = key_state_lua(&step.keys, &address, false)?;
    let eval = |lua: &str, timeout: Duration| {
        let mut c = Command::new(&hyprctl);
        c.arg("-q").arg("eval").arg(lua);
        match run_bounded(&mut c, timeout, false) {
            Ok(r) if r.success() => Ok(()),
            Ok(r) if r.timed_out => Err("hyprctl eval timed out".to_string()),
            Ok(_) => Err("hyprctl eval failed".to_string()),
            Err(e) => Err(format!("hyprctl eval failed to start: {e}")),
        }
    };
    for _ in 0..step.times {
        if left().is_zero() {
            return Err("stopped at the action's cap".into());
        }
        let pressed = eval(&down, left().min(WINDOW_EVAL_TIMEOUT));
        thread::sleep(WINDOW_KEY_HOLD.min(left()));
        // Always let go, even past the cap: keys left down are worse than a late release.
        let released = eval(&up, WINDOW_EVAL_TIMEOUT);
        pressed.and(released)?;
    }
    Ok(())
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
    fn hotkeys_to_a_window_build_key_state_lua_and_reject_injection() {
        assert_eq!(
            key_state_lua("ctrl+shift, m", "0x55d1c0a3e8f0", true).unwrap(),
            "hl.dispatch(hl.dsp.send_key_state({ mods = 'CTRL SHIFT', key = 'm', state = 'down', window = 'address:0x55d1c0a3e8f0' }))"
        );
        assert_eq!(
            key_state_lua("F5", "0xABC", false).unwrap(),
            "hl.dispatch(hl.dsp.send_key_state({ mods = '', key = 'F5', state = 'up', window = 'address:0xABC' }))"
        );
        for bad in [
            "",
            "0x",
            "55d1",
            "0x55d1'})",
            "0xg1",
            "0x12345678901234567",
            "address:0x1",
            " 0x1",
        ] {
            assert!(key_state_lua("CTRL, M", bad, true).is_err(), "{bad}");
        }
        assert!(key_state_lua("CTRL, M'}) os.exit()", "0x1", true).is_err());
        assert!(key_state_lua("CTRL;, M", "0x1", true).is_err());
    }

    #[test]
    fn window_classes_follow_the_launch_rule() {
        for good in [
            "discord",
            "com.obsproject.Studio",
            "Chromium-browser_2",
            "a",
            &"a".repeat(128),
        ] {
            assert!(check_window_class(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "-x",
            ".x",
            "a..b",
            "a b",
            "a'b",
            "class:x",
            "^(x)$",
            "x\n",
            "d\u{ef}scord",
            &"a".repeat(129),
        ] {
            assert_eq!(check_window_class(bad).unwrap_err(), WINDOW_CLASS, "{bad}");
        }
    }

    #[test]
    fn the_window_picked_is_the_class_focused_most_recently() {
        let clients = r#"[
            {"address": "0xa1", "class": "firefox", "mapped": true, "focusHistoryID": 0},
            {"address": "0xb2", "class": "Discord", "mapped": true, "focusHistoryID": -1},
            {"address": "0xb3", "class": "discord", "mapped": true, "focusHistoryID": 4},
            {"address": "0xb4", "class": "discord", "mapped": true, "focusHistoryID": 2},
            {"address": "0xb5", "class": "discord", "mapped": false, "focusHistoryID": 1},
            {"address": "0xb6'})", "class": "discord", "mapped": true, "focusHistoryID": 0},
            {"address": "0xc1", "class": "discord-canary", "mapped": true, "focusHistoryID": 0}
        ]"#;
        assert_eq!(
            pick_window(clients, "discord").unwrap().as_deref(),
            Some("0xb4")
        );
        assert_eq!(
            pick_window(clients, "DISCORD").unwrap().as_deref(),
            Some("0xb4")
        );
        // A window never focused still counts, after every focused one.
        let unfocused = r#"[{"address": "0xb2", "class": "Discord", "focusHistoryID": -1}]"#;
        assert_eq!(
            pick_window(unfocused, "discord").unwrap().as_deref(),
            Some("0xb2")
        );
        // Exact class only: no prefix, regex or title match.
        assert_eq!(pick_window(clients, "disc").unwrap(), None);
        assert_eq!(pick_window(clients, "zoom").unwrap(), None);
        assert_eq!(pick_window("[]", "discord").unwrap(), None);
        // Only bad addresses: nothing to send to.
        let hostile =
            r#"[{"address": "0x1'}) os.exit() --", "class": "discord", "focusHistoryID": 0}]"#;
        assert_eq!(pick_window(hostile, "discord").unwrap(), None);
        assert!(pick_window("not json", "discord").is_err());
        assert!(pick_window("{}", "discord").is_err());
    }

    /// A stub `hyprctl` in `dir/bin`: `-j clients` prints `dir/clients.json`, anything else is
    /// appended (one line per call) to `dir/calls`.
    fn stub_hyprctl(dir: &std::path::Path, clients: &str) -> std::ffi::OsString {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(dir.join("clients.json"), clients).unwrap();
        let tool = bin.join("hyprctl");
        std::fs::write(
            &tool,
            format!(
                "#!/bin/sh\nif [ \"$1 $2\" = \"-j clients\" ]; then exec cat '{0}/clients.json'; fi\nprintf '%s\\n' \"$*\" >> '{0}/calls'\n",
                dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin.into_os_string()
    }

    fn window_step(path: std::ffi::OsString, keys: &str, class: &str, times: u8) -> Step {
        Step::WindowKey(Box::new(WindowKeyStep {
            keys: keys.into(),
            class: class.into(),
            times,
            path,
            control: ("S".into(), 0, "key", 3),
            claim: 7,
            report: true,
        }))
    }

    fn run_window(step: Step) -> Vec<Nav> {
        let got = std::sync::Mutex::new(Vec::new());
        run_steps(vec![step], ACTION_TIMEOUT, &Secrets::on_path(""), |n| {
            got.lock().unwrap().push(n)
        });
        got.into_inner().unwrap()
    }

    fn calls(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn a_window_hotkey_presses_and_releases_in_the_matched_window_only() {
        let dir = crate::testutil::unit_tmp("winkey");
        let clients = r#"[{"address": "0x5d1", "class": "firefox", "focusHistoryID": 0},
                          {"address": "0x7e2", "class": "discord", "focusHistoryID": 3}]"#;
        let path = stub_hyprctl(&dir, clients);
        let done = run_window(window_step(path.clone(), "CTRL SHIFT, M", "Discord", 2));
        assert_eq!(
            done,
            vec![Nav::RequestDone {
                control: ("S".into(), 0, "key", 3),
                claim: 7,
                failed: false
            }]
        );
        let down = "-q eval hl.dispatch(hl.dsp.send_key_state({ mods = 'CTRL SHIFT', key = 'M', state = 'down', window = 'address:0x7e2' }))";
        let up = "-q eval hl.dispatch(hl.dsp.send_key_state({ mods = 'CTRL SHIFT', key = 'M', state = 'up', window = 'address:0x7e2' }))";
        assert_eq!(calls(&dir), vec![down, up, down, up]);

        // No window of the class: nothing is sent (never the focused window), and it fails.
        std::fs::remove_file(dir.join("calls")).unwrap();
        let done = run_window(window_step(path.clone(), "CTRL SHIFT, M", "zoom", 1));
        assert!(matches!(done[..], [Nav::RequestDone { failed: true, .. }]));
        assert!(calls(&dir).is_empty());

        // A window list over 1 MiB is refused.
        let big = format!(
            "[{}{{\"address\": \"0x7e2\", \"class\": \"discord\"}}]",
            " ".repeat(WINDOW_LOOKUP_CAP)
        );
        let path = stub_hyprctl(&dir, &big);
        let done = run_window(window_step(path, "CTRL SHIFT, M", "discord", 1));
        assert!(matches!(done[..], [Nav::RequestDone { failed: true, .. }]));
        assert!(calls(&dir).is_empty());

        // No hyprctl on the path at all.
        let done = run_window(window_step(
            dir.join("none").into_os_string(),
            "F5",
            "discord",
            1,
        ));
        assert!(matches!(done[..], [Nav::RequestDone { failed: true, .. }]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only the last window step of an action reports, but an earlier one that failed still makes
    /// the report a failure (the key shows its error face).
    #[test]
    fn an_earlier_failed_window_step_makes_the_reported_end_a_failure() {
        let dir = crate::testutil::unit_tmp("winkey2");
        let clients = r#"[{"address": "0x7e2", "class": "discord", "focusHistoryID": 0}]"#;
        let path = stub_hyprctl(&dir, clients);
        let step = |class: &str, report: bool| {
            let Step::WindowKey(mut s) = window_step(path.clone(), "F5", class, 1) else {
                unreachable!()
            };
            s.report = report;
            Step::WindowKey(s)
        };
        let got = std::sync::Mutex::new(Vec::new());
        run_steps(
            vec![step("zoom", false), step("discord", true)],
            ACTION_TIMEOUT,
            &Secrets::on_path(""),
            |n| got.lock().unwrap().push(n),
        );
        assert!(matches!(
            got.into_inner().unwrap()[..],
            [Nav::RequestDone { failed: true, .. }]
        ));
        // The second step was still sent (key down and key up).
        assert_eq!(calls(&dir).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A sequence cut short at its cap before the step that reports still releases the claim
    /// (a failed `RequestDone`), so the key does not stay busy until the claim expires.
    #[test]
    fn a_sequence_cut_short_before_its_reporting_step_releases_the_claim() {
        let dir = crate::testutil::unit_tmp("winkey3");
        let path = stub_hyprctl(&dir, "[]");
        let got = std::sync::Mutex::new(Vec::new());
        run_steps(
            vec![
                Step::Wait(Duration::from_millis(300)),
                window_step(path, "F5", "discord", 1),
            ],
            Duration::from_millis(100),
            &Secrets::on_path(""),
            |n| got.lock().unwrap().push(n),
        );
        assert_eq!(
            got.into_inner().unwrap(),
            vec![Nav::RequestDone {
                control: ("S".into(), 0, "key", 3),
                claim: 7,
                failed: true
            }]
        );
        assert!(calls(&dir).is_empty(), "the cut step never ran");
        let _ = std::fs::remove_dir_all(&dir);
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
