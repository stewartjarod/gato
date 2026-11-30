//! The `program` state behavior: run a script and read JSON reports from its stdout.
//!
//! - `poll` runs the program every `every` seconds (default 60) with a deadline of
//!   `min(every, 20)` s; its whole stdout (at most 64 KiB) is one report.
//! - `stream` keeps the program running and reads one report per line (at most 16 KiB).
//!   Updates are coalesced to the newest, at most 20 a second. When the program ends or floods
//!   (a longer line, or over 1000 lines a second for 2 s) it is restarted after a backoff of 1 s
//!   doubling to 5 min, reset once a run lasted 60 s.
//!
//! Block programs run with cwd = the block folder, `PATH` = the daemon's plus `~/.local/bin`,
//! and every input in `GATO_INPUT_<NAME>`. A `per_control: true` source also gets
//! `GATO_CONTROL` (see [`super::SourceSpec::for_control`]); act scripts always do. Secrets (`"secret:<name>"`) are resolved on the
//! worker thread right before the spawn and only ever reach the environment: an `args`
//! template that mentions a secret input renders it as the empty string. `run` takes no
//! placeholder (validation), only `{{`.
//!
//! v1 inline sources (no block folder) run exactly as before: `sh -c <run>` verbatim, with the
//! daemon's cwd and environment.

use super::stream::{self, Fold, Framing, StreamEvent, StreamHandle};
use super::{validate_params, SourceSpec};
use crate::actions::{
    parse_live, parse_report, run_bounded_cancellable, run_bounded_capped, shell_command,
    LIVE_TIMEOUT_CAP,
};
use crate::paths;
use crate::render::LiveOutcome;
use crate::secrets::{secret_name, Secrets};
use crate::template::{render_str, shell_line, Scope};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

/// Largest poll output.
pub const POLL_CAP: usize = 64 * 1024;
/// Largest stream line.
pub const LINE_CAP: usize = 16 * 1024;
/// Default poll interval in seconds.
pub const DEFAULT_EVERY: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Poll,
    Stream,
}

#[derive(Debug)]
enum Launch {
    /// `sh -c <script>`.
    Shell(String),
    /// A program and its arguments, no shell.
    Argv(PathBuf, Vec<String>),
}

#[derive(Debug)]
enum EnvValue {
    Plain(String),
    /// Looked up in the keyring at spawn time.
    Secret(String),
}

/// A program source ready to run: templates rendered, environment planned, secrets unresolved.
#[derive(Debug)]
pub struct Plan {
    launch: Launch,
    cwd: Option<PathBuf>,
    env: Vec<(String, EnvValue)>,
    pub mode: Mode,
    pub every: u64,
}

/// `GATO_INPUT_<NAME>`: upper case, `-` becomes `_`.
pub fn env_name(input: &str) -> String {
    format!("GATO_INPUT_{}", input.to_uppercase().replace('-', "_"))
}

fn input_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Render a program spec into a [`Plan`]. `base_path` is the daemon's `PATH`.
pub fn prepare(spec: &SourceSpec, base_path: &OsStr) -> Result<Plan, String> {
    let p = &spec.params;
    let run = p
        .get("run")
        .and_then(Value::as_str)
        .ok_or("program needs a string 'run'")?;
    let every = p
        .get("every")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_EVERY)
        .max(1);
    let mode = match p.get("mode").and_then(Value::as_str) {
        Some("stream") => Mode::Stream,
        _ => Mode::Poll,
    };
    let Some(dir) = &spec.dir else {
        // v1 inline source: verbatim, as today (Ruling R1).
        return Ok(Plan {
            launch: Launch::Shell(run.to_string()),
            cwd: None,
            env: Vec::new(),
            mode,
            every,
        });
    };
    validate_params("program", p)?;

    // Secrets never reach a template: they render empty, and a mention is worth a warning.
    let templates: Vec<&str> = std::iter::once(run)
        .chain(
            p.get("args")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        )
        .collect();
    let mut visible: BTreeMap<String, Value> = BTreeMap::new();
    for (name, v) in &spec.inputs {
        if secret_name(v).is_some() {
            let mention = format!("input.{name}");
            if templates.iter().any(|t| t.contains(&mention)) {
                log::warn!(
                    "input '{name}' is a secret: it renders empty in run and args; read it from {}",
                    env_name(name)
                );
            }
            visible.insert(name.clone(), Value::Null);
        } else {
            visible.insert(name.clone(), v.clone());
        }
    }
    let empty = Value::Object(Default::default());
    let scope = Scope {
        state: &empty,
        input: &visible,
    };

    let launch = if p.get("shell").and_then(Value::as_bool).unwrap_or(false) {
        Launch::Shell(shell_line(run)?)
    } else {
        let prog = render_str(run, &scope);
        if prog.is_empty() {
            return Err("program 'run' rendered empty".into());
        }
        // A relative path names a file in the block folder; a bare name is looked up on PATH.
        let prog_path = Path::new(&prog);
        let prog_path = if prog.contains('/') && prog_path.is_relative() {
            if prog_path.components().any(|c| c == Component::ParentDir) {
                return Err(format!(
                    "program '{prog}' must stay inside the block folder"
                ));
            }
            dir.join(prog_path)
        } else {
            prog_path.to_path_buf()
        };
        let args = templates[1..]
            .iter()
            .map(|a| render_str(a, &scope))
            .collect();
        Launch::Argv(prog_path, args)
    };

    let mut env = block_env(&spec.inputs, base_path);
    env.extend(
        spec.env
            .iter()
            .map(|(k, v)| (k.clone(), EnvValue::Plain(v.clone()))),
    );
    Ok(Plan {
        launch,
        cwd: Some(dir.clone()),
        env,
        mode,
        every,
    })
}

/// `PATH` (the daemon's plus `~/.local/bin`) and one `GATO_INPUT_<NAME>` per input, secrets
/// left to be looked up at spawn time.
fn block_env(inputs: &BTreeMap<String, Value>, base_path: &OsStr) -> Vec<(String, EnvValue)> {
    let mut path = base_path.to_os_string();
    if !path.is_empty() {
        path.push(":");
    }
    path.push(paths::home().join(".local/bin"));
    let mut env = vec![(
        "PATH".to_string(),
        EnvValue::Plain(path.to_string_lossy().into_owned()),
    )];
    for (name, v) in inputs {
        let value = match secret_name(v) {
            Some(secret) => EnvValue::Secret(secret.to_string()),
            None => EnvValue::Plain(input_text(v)),
        };
        env.push((env_name(name), value));
    }
    env
}

/// A block's own script run by a `block` action: `<script> act <input> [ticks]`, no shell, with
/// cwd = the block folder and the same `PATH` and `GATO_INPUT_*` environment as its program
/// sources, plus `GATO_CONTROL` (`control`, the control that fired). Inputs never reach argv.
pub fn act_plan(
    dir: &Path,
    script: &Path,
    input: &str,
    ticks: Option<u8>,
    inputs: &BTreeMap<String, Value>,
    base_path: &OsStr,
    control: &str,
) -> Plan {
    let mut args = vec!["act".to_string(), input.to_string()];
    args.extend(ticks.map(|t| t.to_string()));
    let mut env = block_env(inputs, base_path);
    env.push((
        super::CONTROL_ENV.to_string(),
        EnvValue::Plain(control.to_string()),
    ));
    Plan {
        launch: Launch::Argv(script.to_path_buf(), args),
        cwd: Some(dir.to_path_buf()),
        env,
        mode: Mode::Poll,
        every: DEFAULT_EVERY,
    }
}

impl Plan {
    /// Build the command, resolving secrets into the environment. May take up to 2 s per
    /// uncached secret, so call it off the daemon thread.
    pub fn command(&self, secrets: &Secrets) -> Result<Command, String> {
        let mut cmd = match &self.launch {
            Launch::Shell(script) => shell_command(script),
            Launch::Argv(prog, args) => {
                let mut c = Command::new(prog);
                c.args(args);
                c
            }
        };
        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }
        for (k, v) in &self.env {
            match v {
                EnvValue::Plain(s) => {
                    cmd.env(k, s);
                }
                EnvValue::Secret(name) => {
                    cmd.env(k, secrets.lookup(name)?);
                }
            }
        }
        Ok(cmd)
    }

    fn poll_timeout(&self) -> Duration {
        Duration::from_secs(self.every).min(LIVE_TIMEOUT_CAP)
    }
}

/// One poll run (blocking): deadline `min(every, 20)` s, 64 KiB cap. Setting `cancel` kills
/// the child's process group (the source was removed); the result is then `Failed("stopped")`.
pub fn run_poll(plan: &Plan, secrets: &Secrets, cancel: &AtomicBool) -> LiveOutcome {
    match plan.command(secrets) {
        Ok(mut cmd) => {
            match run_bounded_cancellable(&mut cmd, plan.poll_timeout(), POLL_CAP, Some(cancel)) {
                Ok(c) => parse_live(&c),
                Err(e) => LiveOutcome::Failed(e),
            }
        }
        Err(e) => LiveOutcome::Failed(e),
    }
}

/// A v1 inline live source (blocking), as `actions::run_live` always ran it.
pub fn run_inline(run: &str, every: u64) -> LiveOutcome {
    let timeout = Duration::from_secs(every.max(1)).min(LIVE_TIMEOUT_CAP);
    poll_command(&mut shell_command(run), timeout)
}

fn poll_command(cmd: &mut Command, timeout: Duration) -> LiveOutcome {
    match run_bounded_capped(cmd, timeout, POLL_CAP) {
        Ok(c) => parse_live(&c),
        Err(e) => LiveOutcome::Failed(e),
    }
}

// ------------------------------------------------------------------ streams

/// Start a stream source: [`stream::start`] with one report per line (at most 16 KiB), each
/// parsed only when it is forwarded.
pub fn start_stream(
    plan: Plan,
    secrets: Arc<Secrets>,
    emit: impl Fn(LiveOutcome) + Send + 'static,
) -> StreamHandle {
    stream::start(
        move || plan.command(&secrets),
        Framing::Lines(LINE_CAP),
        PassLines,
        move |ev| {
            emit(match ev {
                StreamEvent::Data(text) => parse_report(&text),
                StreamEvent::Failed(msg) => LiveOutcome::Failed(msg),
            })
        },
    )
}

/// Every line is forwarded as is (and coalesced to the newest).
struct PassLines;

impl Fold for PassLines {
    fn item(&mut self, text: String) -> Option<String> {
        Some(text)
    }
}
