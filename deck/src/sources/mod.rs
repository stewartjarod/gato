//! The source hub: runs the state sources visible controls need and reports their results.
//!
//! Sources are keyed by [`SourceKey`], so identical `(block, inputs)` pairs share one running
//! source across keys and decks. The hub never blocks its caller (the daemon loop): polls run on
//! short-lived threads (one in flight per key), streams on a supervisor thread per child, and
//! every result goes out as [`Ev::Source`]. The hub also keeps each key's latest result, as of
//! its last [`SourceHub::tick`].
//!
//! Native behaviors: `clock` (a timer thread per source), `http` (a poll), and `file`,
//! `pipewire` and `mpris`, which share one subscription per kind (one notify watcher, one
//! `pw-dump --monitor`, one `busctl monitor`) that runs only while some source uses it.
//! `hyprland` sources share the daemon's one Hyprland event reader, which always runs (auto page
//! switching needs it too). `obs` sources share one websocket per OBS ([`crate::obs`]).
//!
//! The `gato` behavior is not run here (Ruling R3): the daemon reads it from the pushed states.

pub mod art;
pub mod clock;
pub mod file;
pub mod http;
pub mod hyprland;
pub mod mpris;
pub mod pipewire;
pub mod program;
pub mod shared;
pub mod stream;
pub mod tz;

use crate::daemon::Ev;
use crate::render::LiveOutcome;
use crate::resolve::ResolvedControl;
use crate::secrets::Secrets;
use crate::template::{
    check_shell_line, check_template, has_placeholder, render_str, Scope, VALUE_PROGRAM,
};
use program::{Mode, Plan};
use serde_json::{json, Map, Value};
use shared::Emit;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use stream::StreamHandle;

/// The environment variable naming the control a block script runs for.
pub const CONTROL_ENV: &str = "GATO_CONTROL";

/// How long an unwanted stream keeps running, so a quick page flip back does not restart it.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// How long an unwanted poll keeps its schedule and last result, so a page flip back within
/// `every` does not run it again (as v1 kept each key's last run across flips).
pub const POLL_RETAIN: Duration = Duration::from_secs(600);
/// After an action, the source runs at once and again this much later (effects that land in the
/// background: a recorder starting, the night light fading).
pub const RECHECK_AFTER: Duration = Duration::from_secs(1);

/// Identifies one running source: canonical JSON of the behavior, its params as written, the
/// block folder, the inputs as written (secret placeholders, never values), extra env and the
/// block's hosts (so a hosts-only edit restarts the source).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceKey(String);

impl SourceKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Everything needed to start a source.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceSpec {
    pub behavior: String,
    pub params: Map<String, Value>,
    /// The block folder; `None` for a v1 inline source.
    pub dir: Option<PathBuf>,
    /// Extra environment for the child, on top of `PATH` and `GATO_INPUT_*`.
    pub env: Vec<(String, String)>,
    pub hosts: Vec<String>,
    /// The control's inputs as written; `"secret:<name>"` stays a placeholder until spawn.
    pub inputs: BTreeMap<String, Value>,
}

impl SourceSpec {
    /// The source a resolved control needs, if any (`gato` state is the daemon's, not a source).
    /// `control` is the control's `GATO_CONTROL`: a block `program` source with
    /// `per_control: true` gets it in its environment, which also makes the source the
    /// control's own (the env is part of the [`SourceKey`]). Other sources are shared by
    /// identical `(block, inputs)` controls, so they get no control id.
    pub fn for_control(rc: &ResolvedControl, control: &str) -> Option<SourceSpec> {
        let state = rc.state.as_ref()?;
        // `gato` and `var` state is the daemon's own, not a running source.
        if state.behavior == "gato" || state.behavior == "var" {
            return None;
        }
        let per_control = rc.dir.is_some()
            && state.behavior == "program"
            && state.params.get("per_control") == Some(&Value::Bool(true));
        let env = if per_control {
            vec![(CONTROL_ENV.to_string(), control.to_string())]
        } else {
            Vec::new()
        };
        Some(SourceSpec {
            behavior: state.behavior.clone(),
            params: state.params.clone(),
            dir: rc.dir.clone(),
            env,
            hosts: rc.hosts.clone(),
            inputs: rc.inputs.clone(),
        })
    }

    /// Render a string param's template with the inputs; secret inputs render empty (they may
    /// only reach an environment or an http header). `None` when the param is absent.
    pub fn param_text(&self, name: &str) -> Option<String> {
        let tpl = self.params.get(name)?.as_str()?;
        let visible: BTreeMap<String, Value> = self
            .inputs
            .iter()
            .map(|(k, v)| {
                let v = if crate::secrets::secret_name(v).is_some() {
                    Value::Null
                } else {
                    v.clone()
                };
                (k.clone(), v)
            })
            .collect();
        let empty = Value::Object(Map::new());
        Some(render_str(
            tpl,
            &Scope {
                state: &empty,
                input: &visible,
            },
        ))
    }

    pub fn key(&self) -> SourceKey {
        // serde_json keeps insertion order (preserve_order), so sort every object to make the
        // text canonical.
        SourceKey(
            canonical(json!({
                "behavior": self.behavior,
                "params": self.params,
                "dir": self.dir,
                "inputs": self.inputs,
                "env": self.env,
                "hosts": self.hosts,
            }))
            .to_string(),
        )
    }
}

/// `v` with every object's keys sorted, recursively.
fn canonical(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<String, Value> =
                m.into_iter().map(|(k, v)| (k, canonical(v))).collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(canonical).collect()),
        other => other,
    }
}

/// Refuse params a behavior does not know.
pub(crate) fn known_params(
    behavior: &str,
    params: &Map<String, Value>,
    keys: &[&str],
) -> Result<(), String> {
    match params.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(format!(
            "{behavior}: unknown param '{k}' (use {})",
            keys.join(", ")
        )),
        None => Ok(()),
    }
}

/// Check every string inside a param value (lists and header maps included) as a template.
fn check_param_templates(v: &Value) -> Result<(), String> {
    match v {
        Value::String(s) if s.contains('{') => check_template(s),
        Value::Array(a) => a.iter().try_for_each(check_param_templates),
        Value::Object(m) => m.values().try_for_each(check_param_templates),
        _ => Ok(()),
    }
}

/// A param that must be a string when present (`required`: and non-empty).
pub(crate) fn string_param(
    behavior: &str,
    params: &Map<String, Value>,
    name: &str,
    required: bool,
) -> Result<(), String> {
    match params.get(name) {
        None if !required => Ok(()),
        Some(Value::String(s)) if !required || !s.trim().is_empty() => Ok(()),
        _ if required => Err(format!("{behavior} needs a non-empty string '{name}'")),
        _ => Err(format!("{behavior}: '{name}' must be a string")),
    }
}

/// Validate a state behavior's params (from `block.json`). Unknown behaviors are refused by
/// `block.json` loading, not here.
pub fn validate_params(behavior: &str, params: &Map<String, Value>) -> Result<(), String> {
    // Every string param is rendered as a template when the source starts.
    for (name, v) in params {
        check_param_templates(v).map_err(|e| format!("{behavior} '{name}': {e}"))?;
    }
    match behavior {
        "program" => validate_program(params),
        "gato" => {
            known_params(behavior, params, &["key"])?;
            string_param(behavior, params, "key", true)
        }
        "var" => {
            known_params(behavior, params, &["name"])?;
            string_param(behavior, params, "name", true)?;
            // A fixed name is checked now; a templated one may use only `{input.…}` and is
            // checked again once rendered with the inputs.
            let name = params["name"].as_str().unwrap_or_default();
            crate::vars::check_name_template(name).map_err(|e| format!("var 'name': {e}"))
        }
        "clock" => {
            known_params(behavior, params, &["format", "date", "tz"])?;
            string_param(behavior, params, "format", false)?;
            string_param(behavior, params, "date", false)?;
            string_param(behavior, params, "tz", false)?;
            // A fixed name is checked now; a templated one when the source starts.
            // Trimmed like the running source trims it; empty means local time.
            match params.get("tz").and_then(Value::as_str).map(str::trim) {
                Some(name) if !name.contains('{') && !name.is_empty() => {
                    tz::check_name(name).map_err(|e| format!("clock 'tz': {e}"))
                }
                _ => Ok(()),
            }
        }
        "file" => file::validate(params),
        "http" => http::validate(params),
        "pipewire" => {
            known_params(behavior, params, &["target"])?;
            string_param(behavior, params, "target", false)
        }
        "mpris" => {
            known_params(behavior, params, &["player"])?;
            string_param(behavior, params, "player", false)
        }
        "hyprland" => hyprland::validate(params),
        "obs" => crate::obs::validate_params(params),
        _ => Ok(()),
    }
}

fn validate_program(params: &Map<String, Value>) -> Result<(), String> {
    known_params(
        "program",
        params,
        &["run", "args", "mode", "every", "shell", "per_control"],
    )?;
    match params.get("per_control") {
        None | Some(Value::Bool(_)) => {}
        Some(_) => return Err("program: 'per_control' must be true or false".into()),
    }
    let run = match params.get("run") {
        Some(Value::String(s)) if !s.trim().is_empty() => s,
        _ => return Err("program needs a non-empty string 'run'".into()),
    };
    let shell = match params.get("shell") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("program: 'shell' must be true or false".into()),
    };
    match params.get("args") {
        None => {}
        Some(_) if shell => {
            return Err("program: 'args' needs shell: false (put arguments in 'run')".into())
        }
        Some(Value::Array(a)) if a.iter().all(Value::is_string) => {}
        Some(_) => return Err("program: 'args' must be a list of strings".into()),
    }
    match params.get("mode") {
        None => {}
        Some(Value::String(m)) if m == "poll" || m == "stream" => {}
        Some(_) => return Err("program: 'mode' must be \"poll\" or \"stream\"".into()),
    }
    match params.get("every") {
        None => {}
        Some(v) if v.as_u64().is_some_and(|n| n >= 1) => {}
        Some(_) => {
            return Err("program: 'every' must be a whole number of seconds, 1 or more".into())
        }
    }
    if shell {
        check_shell_line(run).map_err(|e| format!("program 'run': {e}"))?;
    } else {
        // The program itself must be named by the block, not chosen by an input (values go in
        // `args`), and a relative one must stay inside the block folder.
        if has_placeholder(run)? {
            return Err(format!("program 'run': {VALUE_PROGRAM}"));
        }
        if run.split('/').any(|seg| seg == "..") {
            return Err("program 'run' must stay inside the block folder (no '..')".into());
        }
    }
    Ok(())
}

/// What a poll runs.
enum PollPlan {
    Program(Plan),
    Http(http::HttpPlan),
}

impl PollPlan {
    fn every(&self) -> u64 {
        match self {
            PollPlan::Program(p) => p.every,
            PollPlan::Http(h) => h.every,
        }
    }

    /// One run (blocking, on a worker thread).
    fn run(&self, secrets: &Secrets, cancel: &AtomicBool) -> LiveOutcome {
        match self {
            PollPlan::Program(p) => program::run_poll(p, secrets, cancel),
            PollPlan::Http(h) => h.run(secrets, cancel),
        }
    }
}

struct PollSlot {
    plan: Arc<PollPlan>,
    running: Arc<AtomicBool>,
    /// Set when the slot goes away (removed, or the hub dropped): an in-flight run kills its
    /// child's process group and reports nothing.
    cancel: Arc<AtomicBool>,
    last_run: Option<Instant>,
    /// Run as soon as the slot is free, whatever the interval.
    due_now: bool,
    /// One more run at this time.
    recheck_at: Option<Instant>,
}

impl PollSlot {
    fn new(plan: PollPlan) -> PollSlot {
        PollSlot {
            plan: Arc::new(plan),
            running: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            last_run: None,
            due_now: false,
            recheck_at: None,
        }
    }
}

impl Drop for PollSlot {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

enum Kind {
    Poll(PollSlot),
    /// Held only so that dropping it kills the child.
    Stream {
        _child: StreamHandle,
    },
    /// A native source (clock timer, shared subscription): dropping it stops it.
    Held {
        _handle: Box<dyn Send>,
    },
    /// Could not start (bad params, unsupported behavior); the failure was reported.
    Broken,
}

struct Running {
    kind: Kind,
    /// When it stopped being wanted (streams and polls; a broken source goes at once).
    unwanted_since: Option<Instant>,
}

pub struct SourceHub {
    tx: Sender<Ev>,
    results_tx: Sender<(SourceKey, LiveOutcome)>,
    results_rx: Receiver<(SourceKey, LiveOutcome)>,
    /// `PATH` children get (plus `~/.local/bin`) and `secret-tool` is found on.
    base_path: OsString,
    secrets: Arc<Secrets>,
    /// Looks up `.local` names for `http` sources and actions (the system resolver by default).
    resolver: crate::lan::Resolver,
    sources: HashMap<SourceKey, Running>,
    last: HashMap<SourceKey, LiveOutcome>,
    files: Arc<file::Watch>,
    pipewire: Arc<pipewire::Monitor>,
    mpris: Arc<mpris::Monitor>,
    hyprland: hyprland::Monitor,
    /// The shared OBS connections (`obs` sources and actions).
    obs: Arc<crate::obs::Pool>,
}

impl SourceHub {
    /// A hub whose children use the daemon's `PATH`, with the system `secret-tool`.
    pub fn new(tx: Sender<Ev>) -> SourceHub {
        let path = std::env::var_os("PATH").unwrap_or_default();
        SourceHub::build(tx, path, Secrets::system())
    }

    /// A hub with an explicit base `PATH`, which is also the only place `secret-tool` is looked
    /// for (tests put fake tools first).
    pub fn with_path(tx: Sender<Ev>, base_path: impl Into<OsString>) -> SourceHub {
        let base_path = base_path.into();
        let secrets = Secrets::on_path(base_path.clone());
        SourceHub::build(tx, base_path, secrets)
    }

    fn build(tx: Sender<Ev>, base_path: OsString, secrets: Secrets) -> SourceHub {
        let (results_tx, results_rx) = channel();
        SourceHub {
            tx,
            results_tx,
            results_rx,
            secrets: Arc::new(secrets),
            resolver: crate::lan::Resolver::system(),
            files: Arc::new(file::Watch::default()),
            pipewire: Arc::new(pipewire::Monitor::new(base_path.clone())),
            mpris: Arc::new(mpris::Monitor::new(base_path.clone(), art::default_dir())),
            hyprland: hyprland::Monitor::disabled(),
            obs: Arc::default(),
            base_path,
            sources: HashMap::new(),
            last: HashMap::new(),
        }
    }

    /// The `PATH` children get (before `~/.local/bin` is added).
    pub fn base_path(&self) -> &OsStr {
        &self.base_path
    }

    /// The keyring lookups children's secrets go through.
    pub fn secrets(&self) -> Arc<Secrets> {
        self.secrets.clone()
    }

    /// The name lookups `http` sources and actions pin `.local` hosts with.
    pub fn resolver(&self) -> crate::lan::Resolver {
        self.resolver.clone()
    }

    /// The shared OBS connections, which `obs` actions send through when a source holds one.
    pub fn obs(&self) -> Arc<crate::obs::Pool> {
        self.obs.clone()
    }

    /// Replace the resolver (tests: a fixed table, never real DNS). Sources started earlier keep
    /// the one they started with.
    pub fn set_resolver(&mut self, resolver: crate::lan::Resolver) {
        self.resolver = resolver;
    }

    /// Where cover art is cached (default `~/.cache/gato/art`). Set it before any `mpris`
    /// source starts; tests point it at a temp folder.
    pub fn set_art_dir(&mut self, dir: PathBuf) {
        self.mpris = Arc::new(mpris::Monitor::new(self.base_path.clone(), dir));
    }

    /// The Hyprland event reader `hyprland` sources subscribe to (none by default: they fail).
    pub fn set_hyprland(&mut self, monitor: hyprland::Monitor) {
        self.hyprland = monitor;
    }

    /// Set the sources visible controls need. Newly wanted ones start (streams at once, polls on
    /// the next tick) from `specs`; polls no longer wanted stop being scheduled; streams no
    /// longer wanted stop after [`STOP_GRACE`] unless wanted again first. Polls no longer wanted
    /// stop being scheduled but keep their last run time and result (an in-flight run finishes
    /// and is recorded) for [`POLL_RETAIN`], so wanting them again resumes their schedule.
    pub fn want(&mut self, wanted: HashSet<SourceKey>, mut specs: HashMap<SourceKey, SourceSpec>) {
        let now = Instant::now();
        let mut drop_keys = Vec::new();
        for (key, running) in &mut self.sources {
            if wanted.contains(key) {
                running.unwanted_since = None;
            } else if !matches!(running.kind, Kind::Broken) {
                running.unwanted_since.get_or_insert(now);
            } else {
                drop_keys.push(key.clone());
            }
        }
        for key in drop_keys {
            self.remove(&key);
        }
        for key in wanted {
            if self.sources.contains_key(&key) {
                continue;
            }
            match specs.remove(&key) {
                Some(spec) => self.start(key, &spec),
                None => log::warn!("source wanted without a spec: {}", key.as_str()),
            }
        }
    }

    fn remove(&mut self, key: &SourceKey) {
        // Dropping a stream handle kills its child.
        self.sources.remove(key);
        self.last.remove(key);
    }

    fn start(&mut self, key: SourceKey, spec: &SourceSpec) {
        let kind = match self.start_kind(&key, spec) {
            Ok(kind) => kind,
            Err(e) => {
                self.report(&key, LiveOutcome::Failed(e));
                Kind::Broken
            }
        };
        self.sources.insert(
            key,
            Running {
                kind,
                unwanted_since: None,
            },
        );
    }

    fn start_kind(&self, key: &SourceKey, spec: &SourceSpec) -> Result<Kind, String> {
        let emit = || -> Emit { Arc::new(self.emitter(key.clone())) };
        match spec.behavior.as_str() {
            "program" => {
                let plan = program::prepare(spec, &self.base_path)?;
                Ok(match plan.mode {
                    Mode::Poll => Kind::Poll(PollSlot::new(PollPlan::Program(plan))),
                    Mode::Stream => Kind::Stream {
                        _child: program::start_stream(
                            plan,
                            self.secrets.clone(),
                            self.emitter(key.clone()),
                        ),
                    },
                })
            }
            "http" => {
                let plan = http::prepare(spec, &self.base_path, &self.resolver)?;
                Ok(Kind::Poll(PollSlot::new(PollPlan::Http(plan))))
            }
            "clock" => Ok(Kind::Held {
                _handle: Box::new(clock::start(spec, emit())?),
            }),
            "file" => Ok(Kind::Held {
                _handle: Box::new(file::subscribe(&self.files, spec, emit())?),
            }),
            "pipewire" => Ok(Kind::Held {
                _handle: Box::new(pipewire::subscribe(&self.pipewire, spec, emit())?),
            }),
            "mpris" => Ok(Kind::Held {
                _handle: Box::new(mpris::subscribe(&self.mpris, spec, emit())?),
            }),
            "hyprland" => Ok(Kind::Held {
                _handle: Box::new(self.hyprland.subscribe(spec, emit())?),
            }),
            "obs" => Ok(Kind::Held {
                _handle: Box::new(crate::obs::subscribe(
                    &self.obs,
                    spec,
                    emit(),
                    self.secrets.clone(),
                    self.resolver.clone(),
                )?),
            }),
            other => Err(format!("behavior '{other}' is not supported yet")),
        }
    }

    /// A callback that sends one key's results to the daemon and to this hub.
    fn emitter(&self, key: SourceKey) -> impl Fn(LiveOutcome) + Send + Sync + 'static {
        let (tx, results) = (self.tx.clone(), self.results_tx.clone());
        move |outcome: LiveOutcome| {
            let _ = results.send((key.clone(), outcome.clone()));
            let _ = tx.send(Ev::Source {
                key: key.clone(),
                outcome,
            });
        }
    }

    /// Report a result from the hub's own thread.
    fn report(&mut self, key: &SourceKey, outcome: LiveOutcome) {
        self.last.insert(key.clone(), outcome.clone());
        let _ = self.tx.send(Ev::Source {
            key: key.clone(),
            outcome,
        });
    }

    /// Take in finished results, stop streams whose grace ran out and start due polls.
    pub fn tick(&mut self, now: Instant) {
        while let Ok((key, outcome)) = self.results_rx.try_recv() {
            if self.sources.contains_key(&key) {
                self.last.insert(key, outcome);
            }
        }
        let expired: Vec<SourceKey> = self
            .sources
            .iter()
            .filter(|(_, r)| {
                let keep = match r.kind {
                    Kind::Poll(_) => POLL_RETAIN,
                    _ => STOP_GRACE,
                };
                r.unwanted_since
                    .is_some_and(|t| now.saturating_duration_since(t) >= keep)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in expired {
            self.remove(&key);
        }
        let mut due = Vec::new();
        for (key, running) in &mut self.sources {
            if running.unwanted_since.is_some() {
                continue;
            }
            let Kind::Poll(slot) = &mut running.kind else {
                continue;
            };
            if slot.running.load(Ordering::SeqCst) {
                continue;
            }
            let every = Duration::from_secs(slot.plan.every());
            let recheck = slot.recheck_at.is_some_and(|t| now >= t);
            if !slot.due_now
                && !recheck
                && slot
                    .last_run
                    .is_some_and(|t| now.saturating_duration_since(t) < every)
            {
                continue;
            }
            slot.due_now = false;
            if recheck {
                slot.recheck_at = None;
            }
            slot.last_run = Some(now);
            slot.running.store(true, Ordering::SeqCst);
            due.push((
                key.clone(),
                slot.plan.clone(),
                slot.running.clone(),
                slot.cancel.clone(),
            ));
        }
        for (key, plan, running, cancel) in due {
            let emit = self.emitter(key);
            let secrets = self.secrets.clone();
            thread::spawn(move || {
                let outcome = plan.run(&secrets, &cancel);
                running.store(false, Ordering::SeqCst);
                if !cancel.load(Ordering::SeqCst) {
                    emit(outcome);
                }
            });
        }
    }

    /// Run a poll source now (as soon as its current run ends) and once more a second later.
    /// Streams report on their own, so this does nothing for them.
    pub fn refresh(&mut self, key: &SourceKey) {
        if let Some(Running {
            kind: Kind::Poll(slot),
            ..
        }) = self.sources.get_mut(key)
        {
            slot.due_now = true;
            slot.recheck_at = Some(Instant::now() + RECHECK_AFTER);
        }
    }

    /// The latest result for a source, as of the last tick.
    pub fn last(&self, key: &SourceKey) -> Option<&LiveOutcome> {
        self.last.get(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn program_params_are_validated() {
        let ok = |v: Value| validate_params("program", &params(v));
        assert!(ok(json!({"run": "./ci.sh", "args": ["{input.repo}"], "every": 120})).is_ok());
        assert!(ok(json!({"run": "./s.sh", "mode": "stream"})).is_ok());
        assert!(ok(json!({"run": "printf '{{}' | cat", "shell": true})).is_ok());
        assert!(ok(json!({"run": ""})).is_err());
        assert!(ok(json!({"args": ["x"]})).is_err());
        assert!(ok(json!({"run": "x", "args": "y"})).is_err());
        assert!(ok(json!({"run": "x", "args": ["y"], "shell": true})).is_err());
        assert!(ok(json!({"run": "x", "mode": "push"})).is_err());
        assert!(ok(json!({"run": "x", "every": 0})).is_err());
        assert!(ok(json!({"run": "x", "every": 1.5})).is_err());
        assert!(ok(json!({"run": "x", "evry": 5})).is_err());
        assert!(ok(json!({"run": "{input.tool}"})).is_err());
        assert!(ok(json!({"run": "{input.tool} --x"})).is_err());
        assert!(ok(json!({"run": "../other/x.sh"})).is_err());
        assert!(ok(json!({"run": "./bin/../../x.sh"})).is_err());
        assert!(ok(json!({"run": "./bin/{{x}"})).is_ok());
        // Values go in `args`: a placeholder anywhere in `run` would choose the program, and a
        // shell line never takes one.
        for run in ["./bin/{input.tool}", "x-{input.tool}"] {
            let err = ok(json!({ "run": run })).unwrap_err();
            assert_eq!(
                err, "program 'run': a {…} value cannot choose the program",
                "{run}"
            );
        }
        for run in [
            "echo {input.x}",
            "echo '{input.x}'",
            "printf %s {state.v} | cat",
        ] {
            let err = ok(json!({"run": run, "shell": true})).unwrap_err();
            assert!(
                err.starts_with("program 'run': a line run by a shell cannot use {…} values"),
                "{run}: {err}"
            );
        }
    }

    #[test]
    fn native_params_are_validated() {
        let ok = |b: &str, v: Value| validate_params(b, &params(v));
        assert!(ok("gato", json!({"key": "lights.on"})).is_ok());
        assert!(ok("gato", json!({})).is_err());
        assert!(ok("gato", json!({"key": 3})).is_err());
        assert!(ok("pipewire", json!({"target": "{input.target}"})).is_ok());
        assert!(ok("pipewire", json!({})).is_ok());
        assert!(ok("pipewire", json!({"target": 1})).is_err());
        assert!(ok("pipewire", json!({"sink": "x"})).is_err());
        assert!(ok("mpris", json!({"player": "spotify"})).is_ok());
        assert!(ok("mpris", json!({"players": "x"})).is_err());
        assert!(ok("clock", json!({"format": "%H:%M", "date": "%a %d"})).is_ok());
        assert!(ok("clock", json!({"fmt": "%H"})).is_err());
        assert!(ok("clock", json!({"tz": "Europe/Paris"})).is_ok());
        assert!(ok("clock", json!({"tz": "{input.tz}"})).is_ok());
        assert!(ok("clock", json!({"tz": "../etc/passwd"})).is_err());
        assert!(ok("clock", json!({"tz": 1})).is_err());
        // Trimmed the same way the source trims it when it starts.
        assert!(ok("clock", json!({"tz": " Europe/Paris "})).is_ok());
        assert!(ok("clock", json!({"tz": "  "})).is_ok());
        assert!(ok("clock", json!({"tz": " ../x "})).is_err());
        assert!(ok("program", json!({"run": "./a", "per_control": true})).is_ok());
        assert!(ok("program", json!({"run": "./a", "per_control": "yes"}))
            .unwrap_err()
            .contains("'per_control' must be true or false"));
        assert!(ok("file", json!({"path": "~/x.json", "format": "kv"})).is_ok());
        assert!(ok("file", json!({"path": "~/x", "format": "yaml"})).is_err());
        assert!(ok("file", json!({"format": "json"})).is_err());
        let http = |v: Value| ok("http", v);
        assert!(http(json!({"url": "https://a.test/x", "path": "a.b", "every": 10})).is_ok());
        assert!(
            http(json!({"url": "https://a.test/", "headers": {"Authorization": "secret:t"}}))
                .is_ok()
        );
        assert!(http(json!({"url": "https://a.test/", "every": 9})).is_err());
        assert!(http(json!({"url": "https://a.test/", "headers": {"A": 1}})).is_err());
        assert!(http(json!({"url": "https://a.test/", "headers": {"Bad Name": "x"}})).is_err());
        assert!(http(json!({"url": "https://a.test/", "headers": {"A": "x\ny"}})).is_err());
        assert!(http(json!({"path": "a"})).is_err());
        assert!(ok(
            "hyprland",
            json!({"event": "activewindow", "field": "class"})
        )
        .is_ok());
        assert!(ok("hyprland", json!({})).is_err());
        assert!(ok("hyprland", json!({"event": 1})).is_err());
        assert!(ok("hyprland", json!({"event": "x", "data": "y"})).is_err());
    }

    #[test]
    fn hosts_are_part_of_the_key() {
        let mut a = SourceSpec {
            behavior: "http".into(),
            params: params(json!({"url": "https://a.test/"})),
            dir: None,
            env: Vec::new(),
            hosts: vec!["a.test".into()],
            inputs: BTreeMap::new(),
        };
        let before = a.key();
        a.hosts.push("b.test".into());
        assert_ne!(before, a.key());
    }

    #[test]
    fn gato_state_is_not_a_source() {
        let mut rc = crate::resolve::resolve_key(
            &serde_json::from_value(json!({"stateFrom": "lights.on"})).unwrap(),
            &crate::block::BlockStore::load(std::path::Path::new("/nonexistent")),
        )
        .unwrap();
        assert!(SourceSpec::for_control(&rc, "S:0:key:0").is_none());
        rc.state = None;
        assert!(SourceSpec::for_control(&rc, "S:0:key:0").is_none());
    }
}
