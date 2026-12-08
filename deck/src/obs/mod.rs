//! OBS over obs-websocket v5: the `obs` state behavior and the `obs` action.
//!
//! - Where: `host` (default `127.0.0.1`) must be on the user's network ([`lan::check_host_value`]:
//!   loopback, a private IPv4 address or a `.local` name, looked up on every connect and refused
//!   when any address it gives is public), `port` defaults to 4455. Plain `ws://` only.
//! - Password: only from a `secret:<name>` input, looked up in-process on a worker thread; it
//!   never reaches argv, an environment or a log line.
//! - One shared connection per `(host, port, sha256(password))`, alive while some `obs` source
//!   uses it, on its own thread; it reconnects after 1 s doubling to 5 min (back to 1 s after a
//!   connection that lasted 60 s). The daemon loop never waits on it.
//! - State: `{connected, scene, streaming, recording, studio, preview}`, read once on connect
//!   and then kept current by events (no request polling; the socket is read every 100 ms). A
//!   burst of events reaches subscribers as the newest state at most every [`FORWARD_EVERY`];
//!   coming up and going down are immediate. `connected: false` while down.
//! - Caps: 1 MiB per message, 10 s per request, at most 64 requests waiting, connect and
//!   handshake deadlines, a ping after 30 s of silence, and a flood guard.
//! - Actions: only [`REQUESTS`]. They use the source's connection when there is one, else a
//!   short-lived connection of their own (10 s in all).

pub mod codec;
pub mod session;

use crate::lan::{self, Resolver};
use crate::render::LiveOutcome;
use crate::secrets::Secrets;
use crate::sources::shared::{self, Emit, OnDrop, Subscribers};
use crate::sources::stream::{Backoff, FORWARD_EVERY};
use crate::sources::SourceSpec;
use crate::template::{placeholder_paths, render_str, Scope};
use serde_json::{json, Map, Value};
use session::{Incoming, Session};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The host an `obs` source or action uses when none is given.
pub const DEFAULT_HOST: &str = "127.0.0.1";
/// obs-websocket's default port.
pub const DEFAULT_PORT: u16 = 4455;
/// How long one request may wait for its answer.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Most requests waiting for an answer on one connection.
pub const MAX_OUTSTANDING: usize = 64;
/// Longest `data` text an action may send (as written and once rendered).
pub const MAX_DATA_TEXT: usize = 256;
/// Longest scene name kept in the state.
const MAX_NAME: usize = 256;

/// The kind of value an action's `data` field takes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    Text,
    Bool,
}

/// The requests an `obs` action may send, with the `data` fields each needs (all required).
pub const REQUESTS: &[(&str, &[(&str, Field)])] = &[
    ("SetCurrentProgramScene", &[("sceneName", Field::Text)]),
    ("ToggleStream", &[]),
    ("ToggleRecord", &[]),
    ("StartStream", &[]),
    ("StopStream", &[]),
    ("StartRecord", &[]),
    ("StopRecord", &[]),
    ("ToggleInputMute", &[("inputName", Field::Text)]),
    (
        "SetStudioModeEnabled",
        &[("studioModeEnabled", Field::Bool)],
    ),
];

/// The `data` fields of an allowlisted request (none for an unknown one).
pub fn request_fields(request: &str) -> &'static [(&'static str, Field)] {
    REQUESTS
        .iter()
        .find(|(r, _)| *r == request)
        .map_or(&[], |(_, f)| f)
}

/// Render an action's `data` with the control's inputs (pass the visible ones: secret inputs
/// blank). Text must be non-empty and at most [`MAX_DATA_TEXT`] bytes once rendered; a
/// true/false field written as a template must render to `true` or `false`.
pub fn render_data(
    request: &str,
    data: &Map<String, Value>,
    inputs: &BTreeMap<String, Value>,
) -> Result<Map<String, Value>, String> {
    let empty = Value::Object(Map::new());
    let scope = Scope {
        state: &empty,
        input: inputs,
    };
    let mut out = Map::new();
    for (name, kind) in request_fields(request) {
        let what = format!("obs 'data.{name}'");
        let v = match (kind, data.get(*name)) {
            (Field::Bool, Some(Value::Bool(b))) => Value::Bool(*b),
            (Field::Bool, Some(Value::String(tpl))) => match render_str(tpl, &scope).trim() {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => return Err(format!("{what} must come out as true or false")),
            },
            (Field::Text, Some(Value::String(tpl))) => {
                let text = render_str(tpl, &scope);
                if text.trim().is_empty() {
                    return Err(format!("{what} is empty"));
                }
                if text.len() > MAX_DATA_TEXT {
                    return Err(format!("{what} is longer than {MAX_DATA_TEXT} bytes"));
                }
                Value::String(text)
            }
            _ => return Err(format!("obs {request} needs 'data.{name}'")),
        };
        out.insert(name.to_string(), v);
    }
    Ok(out)
}

/// The params an `obs` state takes.
const PARAMS: &[&str] = &["host", "port", "password", "input"];
/// How often a press may cut a down connection's backoff short.
pub const KICK_EVERY: Duration = Duration::from_secs(5);

/// The input a `password` param names: `Some("pw")` for exactly `{input.pw}`.
fn password_input(tpl: &str) -> Option<&str> {
    lan::host_placeholder(tpl.trim())
}

/// Validate an `obs` state's params as written in block.json.
pub fn validate_params(params: &Map<String, Value>) -> Result<(), String> {
    crate::sources::known_params("obs", params, PARAMS)?;
    let input_only = |name: &str, tpl: &str| -> Result<bool, String> {
        let paths = placeholder_paths(tpl).map_err(|e| format!("obs '{name}': {e}"))?;
        if paths.iter().any(|p| !p.starts_with("input.")) {
            return Err(format!("obs '{name}' may only use {{input.…}} values"));
        }
        Ok(!paths.is_empty())
    };
    match params.get("host") {
        None => {}
        Some(Value::String(h)) => {
            if !input_only("host", h)? {
                lan::check_host_value(h).map_err(|e| format!("obs 'host' {e}"))?;
            }
        }
        Some(_) => return Err("obs: 'host' must be text".into()),
    }
    match params.get("port") {
        None => {}
        Some(Value::Number(n)) => {
            port_number(&number_text(n))?;
        }
        Some(Value::String(p)) => {
            if !input_only("port", p)? {
                port_number(p)?;
            }
        }
        Some(_) => return Err(PORT_RANGE.into()),
    }
    match params.get("input") {
        None => {}
        Some(Value::String(i)) if !i.trim().is_empty() => {
            input_only("input", i)?;
            if i.len() > MAX_DATA_TEXT {
                return Err(format!("obs 'input' is longer than {MAX_DATA_TEXT} bytes"));
            }
        }
        Some(_) => return Err(INPUT_TEXT.into()),
    }
    match params.get("password") {
        None => Ok(()),
        Some(Value::String(p)) if password_input(p).is_some() => Ok(()),
        Some(_) => Err(PASSWORD_FORM.into()),
    }
}

const PORT_RANGE: &str = "obs 'port' must be a whole number from 1 to 65535";
const INPUT_TEXT: &str = "obs 'input' must be non-empty text";

/// A JSON number as text: an integral float (`4455.0`) as an integer, like JavaScript reads it.
fn number_text(n: &serde_json::Number) -> String {
    match (n.as_u64(), n.as_f64()) {
        (Some(u), _) => u.to_string(),
        (None, Some(f)) if f.fract() == 0.0 && (0.0..=1e9).contains(&f) => format!("{}", f as u64),
        _ => n.to_string(),
    }
}

/// Render a text param with the control's inputs (a secret input is refused), trimmed; `None`
/// when absent or empty.
fn render_param(
    params: &Map<String, Value>,
    inputs: &BTreeMap<String, Value>,
    name: &str,
) -> Result<Option<String>, String> {
    let tpl = match params.get(name) {
        None => return Ok(None),
        Some(Value::Number(n)) => return Ok(Some(number_text(n))),
        Some(Value::String(s)) => s,
        Some(_) => return Err(format!("obs: '{name}' must be text")),
    };
    for p in placeholder_paths(tpl).map_err(|e| format!("obs '{name}': {e}"))? {
        let input = p.strip_prefix("input.").unwrap_or(&p);
        let input = input.split(['|', '.']).next().unwrap_or(input);
        if inputs
            .get(input)
            .is_some_and(|v| crate::secrets::secret_name(v).is_some())
        {
            return Err(format!(
                "obs '{name}' cannot use the secret input '{input}'"
            ));
        }
    }
    let empty = Value::Object(Map::new());
    let rendered = render_str(
        tpl,
        &Scope {
            state: &empty,
            input: inputs,
        },
    );
    let rendered = rendered.trim();
    Ok((!rendered.is_empty()).then(|| rendered.to_string()))
}

/// The OBS input whose mute an `obs` state follows (its `input` param, rendered), if any.
pub fn input_param(
    params: &Map<String, Value>,
    inputs: &BTreeMap<String, Value>,
) -> Result<Option<String>, String> {
    if !params.contains_key("input") {
        return Ok(None);
    }
    match render_param(params, inputs, "input")? {
        None => Err("obs 'input' is empty".into()),
        Some(i) if i.len() > MAX_DATA_TEXT => {
            Err(format!("obs 'input' is longer than {MAX_DATA_TEXT} bytes"))
        }
        Some(i) => Ok(Some(i)),
    }
}
const PASSWORD_FORM: &str = "obs 'password' must be {input.<name>}, an input set to secret:<name>";

fn port_number(text: &str) -> Result<u16, String> {
    match text.trim().parse::<u16>() {
        Ok(p) if p > 0 => Ok(p),
        _ => Err(PORT_RANGE.into()),
    }
}

/// Where an `obs` state connects, for people (`gato info`, the add confirmation): the host and
/// port as written, an input-bound host said as such.
pub fn describe(params: &Map<String, Value>) -> String {
    let shown = |name: &str, default: &str| match params.get(name) {
        None => default.to_string(),
        Some(Value::String(s)) => match lan::host_placeholder(s.trim()) {
            Some(input) if name == "host" => {
                format!("a host you choose on your network (input `{input}`)")
            }
            Some(input) => format!("input `{input}`"),
            None => s.clone(),
        },
        Some(v) => v.to_string(),
    };
    format!(
        "OBS websocket (ws://) at {}, port {}",
        shown("host", DEFAULT_HOST),
        shown("port", &DEFAULT_PORT.to_string())
    )
}

/// Where an `obs` source or action connects: a checked LAN host, a port and the keyring name
/// of the password (never the password itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub password: Option<String>,
}

impl Default for Target {
    fn default() -> Target {
        Target {
            host: DEFAULT_HOST.into(),
            port: DEFAULT_PORT,
            password: None,
        }
    }
}

impl Target {
    /// The target an `obs` state's params name, with the control's inputs. Errors name the
    /// param; a plain-text password is refused.
    pub fn from_params(
        params: &Map<String, Value>,
        inputs: &BTreeMap<String, Value>,
    ) -> Result<Target, String> {
        let render = |name: &str| render_param(params, inputs, name);
        let host = render("host")?.unwrap_or_else(|| DEFAULT_HOST.into());
        let host = lan::check_host_value(&host).map_err(|e| format!("obs 'host' {e}"))?;
        let port = match render("port")? {
            None => DEFAULT_PORT,
            Some(p) => port_number(&p)?,
        };
        let password = match params.get("password") {
            None => None,
            Some(Value::String(tpl)) => {
                let input = password_input(tpl).ok_or(PASSWORD_FORM)?;
                match inputs.get(input) {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) if s.is_empty() => None,
                    Some(v) => match crate::secrets::secret_name(v) {
                        Some(name) if !name.is_empty() => Some(name.to_string()),
                        _ => {
                            return Err(format!(
                                "obs 'password' must come from the keyring: set input '{input}' \
                                 to secret:<name>"
                            ))
                        }
                    },
                }
            }
            Some(_) => return Err(PASSWORD_FORM.into()),
        };
        Ok(Target {
            host,
            port,
            password,
        })
    }

    /// `host:port`, for log lines.
    pub fn label(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// The password's value from the keyring (blocking: call on a worker).
    pub fn password(&self, secrets: &Secrets) -> Result<Option<String>, String> {
        self.password
            .as_deref()
            .map(|name| secrets.lookup(name))
            .transpose()
    }
}

/// What a shared connection is keyed by: host, port and the password's SHA-256 (different
/// passwords never share a connection; the key never holds the password, and its `Debug`
/// leaves the hash out too).
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Key {
    host: String,
    port: u16,
    password_sha: String,
}

impl Key {
    pub fn new(target: &Target, password: Option<&str>) -> Key {
        use sha2::{Digest, Sha256};
        let password_sha = match password {
            None => String::new(),
            Some(p) => Sha256::digest(p.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        };
        Key {
            host: target.host.clone(),
            port: target.port,
            password_sha,
        }
    }

    fn label(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Key")
            .field("host", &self.host)
            .field("port", &self.port)
            .field(
                "password",
                &if self.password_sha.is_empty() {
                    "none"
                } else {
                    "set"
                },
            )
            .finish()
    }
}

/// The address to connect to: `localhost` is 127.0.0.1 (OBS listens on IPv4), a literal is
/// itself, and a `.local` name is looked up now and must give only private addresses.
fn address(host: &str, port: u16, resolver: &Resolver) -> Result<SocketAddr, String> {
    let ip = if host == "localhost" {
        Ipv4Addr::LOCALHOST
    } else if let Ok(ip) = host.parse::<Ipv4Addr>() {
        ip
    } else {
        resolver
            .pin(host)?
            .ok_or_else(|| format!("{host} is not a host on your network"))?
    };
    Ok(SocketAddr::new(IpAddr::V4(ip), port))
}

/// OBS's state as a block sees it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    pub connected: bool,
    pub scene: String,
    pub streaming: bool,
    pub recording: bool,
    pub studio: bool,
    pub preview: String,
    /// Mute state of the inputs some source follows, by input name.
    pub mutes: BTreeMap<String, bool>,
}

impl State {
    /// The state a source sees; `input` (its `input` param) adds `muted` for that input
    /// (false until read, or when OBS has no such input).
    pub fn to_json(&self, input: Option<&str>) -> Value {
        let mut v = json!({
            "connected": self.connected,
            "scene": self.scene,
            "streaming": self.streaming,
            "recording": self.recording,
            "studio": self.studio,
            "preview": self.preview,
        });
        if let Some(i) = input {
            v["muted"] = json!(self.mutes.get(i).copied().unwrap_or(false));
        }
        v
    }

    fn outcome(&self, input: Option<&str>) -> LiveOutcome {
        shared::state(self.to_json(input))
    }
}

fn name_of(d: &Map<String, Value>, keys: &[&str]) -> String {
    let name = keys
        .iter()
        .find_map(|k| d.get(*k).and_then(Value::as_str))
        .unwrap_or("");
    let mut end = name.len().min(MAX_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].to_string()
}

fn flag(d: &Map<String, Value>, key: &str) -> Option<bool> {
    d.get(key).and_then(Value::as_bool)
}

/// The initial reads, and the preview scene read when studio mode is on.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Read {
    Scene,
    Stream,
    Record,
    Studio,
    Preview,
}

impl Read {
    fn request(self) -> &'static str {
        match self {
            Read::Scene => "GetCurrentProgramScene",
            Read::Stream => "GetStreamStatus",
            Read::Record => "GetRecordStatus",
            Read::Studio => "GetStudioModeEnabled",
            Read::Preview => "GetCurrentPreviewScene",
        }
    }

    /// Apply a successful answer; true when the preview scene must be read next.
    fn apply(self, st: &mut State, d: &Map<String, Value>) -> bool {
        match self {
            Read::Scene => st.scene = name_of(d, &["sceneName", "currentProgramSceneName"]),
            Read::Preview => st.preview = name_of(d, &["sceneName", "currentPreviewSceneName"]),
            Read::Stream => st.streaming = flag(d, "outputActive").unwrap_or(false),
            Read::Record => st.recording = flag(d, "outputActive").unwrap_or(false),
            Read::Studio => {
                st.studio = flag(d, "studioModeEnabled").unwrap_or(false);
                return st.studio;
            }
        }
        false
    }
}

/// Apply an event; true when the preview scene must be read next.
fn apply_event(st: &mut State, kind: &str, d: &Map<String, Value>) -> bool {
    match kind {
        "CurrentProgramSceneChanged" => st.scene = name_of(d, &["sceneName"]),
        "CurrentPreviewSceneChanged" => st.preview = name_of(d, &["sceneName"]),
        "StreamStateChanged" => {
            if let Some(on) = flag(d, "outputActive") {
                st.streaming = on;
            }
        }
        "RecordStateChanged" => {
            if let Some(on) = flag(d, "outputActive") {
                st.recording = on;
            }
        }
        "StudioModeStateChanged" => {
            if let Some(on) = flag(d, "studioModeEnabled") {
                st.studio = on;
                if !on {
                    st.preview.clear();
                }
                return on;
            }
        }
        // Only inputs some source follows are kept (their names are in `mutes` once read).
        "InputMuteStateChanged" => {
            let name = name_of(d, &["inputName"]);
            if let (Some(m), Some(muted)) = (st.mutes.get_mut(&name), flag(d, "inputMuted")) {
                *m = muted;
            }
        }
        _ => {}
    }
    false
}

/// A request an action asked a shared connection to send.
struct Outgoing {
    request: &'static str,
    data: Map<String, Value>,
    reply: mpsc::Sender<Result<(), String>>,
    /// The caller stops waiting here: an action still queued past it is dropped, never sent late.
    deadline: Instant,
}

enum Pending {
    Read(Read),
    /// `GetInputMute` for this input.
    Mute(String),
    Action(mpsc::Sender<Result<(), String>>),
}

#[derive(Default)]
struct Inner {
    /// Identified and the initial reads done.
    up: bool,
    stopped: bool,
    /// A press while down asked for a connection attempt now (ends the backoff wait).
    retry_now: bool,
    /// When a press last did (at most once per [`KICK_EVERY`]).
    kicked: Option<Instant>,
    /// Why the last attempt failed (for an action's error while down).
    reason: Option<String>,
    outbox: Vec<Outgoing>,
    state: State,
}

/// One shared connection: its subscribers and the worker's view.
struct Conn {
    key: Key,
    /// Each subscriber's `input` param.
    subs: Subscribers<Option<String>>,
    inner: Mutex<Inner>,
    wake: Condvar,
}

impl Conn {
    fn stopped(&self) -> bool {
        self.inner.lock().unwrap().stopped
    }

    fn publish(&self, st: &State) {
        self.subs.with(|m| {
            for sub in m.values_mut() {
                let outcome = st.outcome(sub.param.as_deref());
                sub.send(outcome);
            }
        });
    }

    /// The inputs whose mute some subscriber follows.
    fn wanted_inputs(&self) -> std::collections::BTreeSet<String> {
        self.subs
            .with(|m| m.values().filter_map(|s| s.param.clone()).collect())
    }

    fn set_up(&self, st: &State) {
        {
            let mut g = self.inner.lock().unwrap();
            g.up = true;
            g.reason = None;
            // A press that asked for a retry while connecting is answered.
            g.retry_now = false;
            g.state = st.clone();
        }
        // Actions waiting for the connection go on.
        self.wake.notify_all();
        self.publish(st);
    }

    fn set_state(&self, st: &State) {
        self.inner.lock().unwrap().state = st.clone();
        self.publish(st);
    }

    /// Down: every waiting action fails, subscribers get `connected: false`.
    fn set_down(&self, reason: &str) {
        let outbox = {
            let mut g = self.inner.lock().unwrap();
            g.up = false;
            g.reason = Some(reason.to_string());
            g.state = State::default();
            std::mem::take(&mut g.outbox)
        };
        for o in outbox {
            let _ = o.reply.send(Err(reason.to_string()));
        }
        self.publish(&State::default());
    }

    fn take_outbox(&self) -> Vec<Outgoing> {
        std::mem::take(&mut self.inner.lock().unwrap().outbox)
    }
}

/// The shared OBS connections, keyed by [`Key`].
#[derive(Default)]
pub struct Pool {
    conns: Mutex<HashMap<Key, Arc<Conn>>>,
}

impl Pool {
    /// Subscribe `emit` to the connection for `key`, starting it if this is the first user.
    /// The subscriber gets the current state at once.
    fn join(
        &self,
        key: Key,
        password: Option<String>,
        resolver: Resolver,
        input: Option<String>,
        emit: Emit,
    ) -> u64 {
        let mut conns = self.conns.lock().unwrap();
        let conn = conns
            .entry(key.clone())
            .or_insert_with(|| {
                let conn = Arc::new(Conn {
                    key,
                    subs: Subscribers::default(),
                    inner: Mutex::new(Inner::default()),
                    wake: Condvar::new(),
                });
                let worker = conn.clone();
                thread::spawn(move || run(&worker, password.as_deref(), &resolver));
                conn
            })
            .clone();
        let (id, _) = conn.subs.add(input, emit);
        let st = conn.inner.lock().unwrap().state.clone();
        conn.subs.with(|m| {
            if let Some(sub) = m.get_mut(&id) {
                let outcome = st.outcome(sub.param.as_deref());
                sub.send(outcome);
            }
        });
        id
    }

    /// Unsubscribe; the last one out stops the connection.
    fn leave(&self, key: &Key, id: u64) {
        let mut conns = self.conns.lock().unwrap();
        let Some(conn) = conns.get(key).cloned() else {
            return;
        };
        if let (_, true) = conn.subs.remove(id) {
            conns.remove(key);
            conn.inner.lock().unwrap().stopped = true;
            conn.wake.notify_all();
        }
    }

    /// How many shared connections are open (tests).
    pub fn len(&self) -> usize {
        self.conns.lock().unwrap().len()
    }

    /// Whether no shared connection is open.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Send a request on the shared connection for `key` and wait for the answer until
    /// `deadline`. `None` when there is no such connection. While it is down the press cuts
    /// its backoff short (at most once per [`KICK_EVERY`]) and waits for it, within `deadline`.
    fn request(
        &self,
        key: &Key,
        request: &'static str,
        data: &Map<String, Value>,
        deadline: Instant,
    ) -> Option<Result<(), String>> {
        let conn = self.conns.lock().unwrap().get(key).cloned()?;
        let (tx, rx) = mpsc::channel();
        {
            let mut g = conn.inner.lock().unwrap();
            if !g.up && !g.stopped {
                if g.kicked.is_none_or(|t| t.elapsed() >= KICK_EVERY) {
                    g.kicked = Some(Instant::now());
                    g.retry_now = true;
                    conn.wake.notify_all();
                }
                let left = deadline.saturating_duration_since(Instant::now());
                g = conn
                    .wake
                    .wait_timeout_while(g, left, |i| !i.up && !i.stopped)
                    .unwrap()
                    .0;
            }
            if !g.up {
                let why = g.reason.as_deref().unwrap_or("still connecting");
                return Some(Err(format!("not connected to OBS ({why})")));
            }
            if g.outbox.len() >= MAX_OUTSTANDING {
                return Some(Err("too many OBS requests waiting".into()));
            }
            g.outbox.push(Outgoing {
                request,
                data: data.clone(),
                reply: tx,
                deadline,
            });
        }
        Some(
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(r) => r,
                Err(mpsc::RecvTimeoutError::Timeout) => Err(late()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    Err("the connection to OBS dropped".into())
                }
            },
        )
    }
}

fn late() -> String {
    format!("OBS did not answer within {} s", REQUEST_TIMEOUT.as_secs())
}

/// The worker of one shared connection: connect, serve until it fails, back off, again, until
/// the last subscriber leaves.
fn run(conn: &Conn, password: Option<&str>, resolver: &Resolver) {
    let mut backoff = Backoff::new();
    let mut last_reason: Option<String> = None;
    let label = conn.key.label();
    loop {
        if conn.stopped() {
            return;
        }
        let started = Instant::now();
        let reason = match serve(conn, password, resolver, &mut last_reason) {
            Ok(()) => return,
            Err(r) => r,
        };
        conn.set_down(&reason);
        let wait = backoff.after(started.elapsed());
        if last_reason.as_deref() != Some(reason.as_str()) {
            log::warn!(
                "OBS at {label}: {reason}; trying again in {} s (and longer after each failure)",
                wait.as_secs()
            );
            last_reason = Some(reason);
        }
        let g = conn.inner.lock().unwrap();
        let (mut g, _) = conn
            .wake
            .wait_timeout_while(g, wait, |i| !i.stopped && !i.retry_now)
            .unwrap();
        if g.stopped {
            return;
        }
        g.retry_now = false;
    }
}

/// One connection's life. `Ok` when stopped; otherwise why it ended.
fn serve(
    conn: &Conn,
    password: Option<&str>,
    resolver: &Resolver,
    last_reason: &mut Option<String>,
) -> Result<(), String> {
    let addr = address(&conn.key.host, conn.key.port, resolver)?;
    let subscriptions =
        |inputs: bool| codec::EVENT_SUBSCRIPTIONS | if inputs { codec::EVENTS_INPUTS } else { 0 };
    let mut with_inputs = !conn.wanted_inputs().is_empty();
    let mut s = Session::open(
        addr,
        &conn.key.host,
        password,
        subscriptions(with_inputs),
        Instant::now() + session::HANDSHAKE_TIMEOUT,
    )?;
    let mut pending: HashMap<String, (Pending, Instant)> = HashMap::new();
    for read in [Read::Scene, Read::Stream, Read::Record, Read::Studio] {
        let id = s.send(read.request(), &Map::new())?;
        pending.insert(id, (Pending::Read(read), Instant::now() + REQUEST_TIMEOUT));
    }
    let mut st = State {
        connected: true,
        ..State::default()
    };
    let mut up = false;
    // What subscribers last got, and when: a burst of events is coalesced into the newest
    // state at most every FORWARD_EVERY (coming up and going down stay immediate).
    let mut published = st.clone();
    let mut published_at = Instant::now();
    loop {
        if conn.stopped() {
            s.close();
            return Ok(());
        }
        for out in conn.take_outbox() {
            if Instant::now() >= out.deadline {
                let _ = out.reply.send(Err(late()));
                continue;
            }
            if pending.len() >= MAX_OUTSTANDING {
                let _ = out.reply.send(Err("too many OBS requests waiting".into()));
                continue;
            }
            let id = match s.send_by(out.request, &out.data, out.deadline) {
                Ok(id) => id,
                Err(e) => {
                    let _ = out.reply.send(Err(e.clone()));
                    return Err(e);
                }
            };
            pending.insert(
                id,
                (Pending::Action(out.reply), Instant::now() + REQUEST_TIMEOUT),
            );
        }
        // Follow the inputs subscribers ask for: Inputs events on, one GetInputMute each.
        let wanted = conn.wanted_inputs();
        if !wanted.is_empty() && !with_inputs {
            s.reidentify(subscriptions(true))?;
            with_inputs = true;
        }
        st.mutes.retain(|name, _| wanted.contains(name));
        for name in &wanted {
            let asked = pending
                .values()
                .any(|(p, _)| matches!(p, Pending::Mute(n) if n == name));
            if st.mutes.contains_key(name) || asked || pending.len() >= MAX_OUTSTANDING {
                continue;
            }
            let mut data = Map::new();
            data.insert("inputName".into(), json!(name));
            let id = s.send("GetInputMute", &data)?;
            pending.insert(
                id,
                (
                    Pending::Mute(name.clone()),
                    Instant::now() + REQUEST_TIMEOUT,
                ),
            );
        }
        let mut read_preview = false;
        match s.poll()? {
            Incoming::Nothing => {}
            Incoming::Event(kind, d) => read_preview = apply_event(&mut st, &kind, &d),
            Incoming::Response(r) => match pending.remove(&r.id) {
                Some((Pending::Read(read), _)) => {
                    if let Ok(d) = &r.result {
                        read_preview = read.apply(&mut st, d);
                    }
                }
                Some((Pending::Mute(name), _)) => {
                    // No such input reads as not muted, and is not asked again on this
                    // connection.
                    let muted = r.result.ok().and_then(|d| flag(&d, "inputMuted"));
                    st.mutes.insert(name, muted.unwrap_or(false));
                }
                Some((Pending::Action(reply), _)) => {
                    let _ = reply.send(r.result.map(|_| ()));
                }
                None => {}
            },
        }
        // One preview read at a time, within the cap: a burst of studio-mode events must not
        // queue a read each.
        let preview_pending = pending
            .values()
            .any(|(p, _)| matches!(p, Pending::Read(Read::Preview)));
        if read_preview && !preview_pending && pending.len() < MAX_OUTSTANDING {
            let id = s.send(Read::Preview.request(), &Map::new())?;
            pending.insert(
                id,
                (
                    Pending::Read(Read::Preview),
                    Instant::now() + REQUEST_TIMEOUT,
                ),
            );
        }
        if !up && !pending.values().any(|(p, _)| matches!(p, Pending::Read(_))) {
            up = true;
            if last_reason.take().is_some() {
                log::info!("OBS at {}: connected", conn.key.label());
            }
            conn.set_up(&st);
            published = st.clone();
            published_at = Instant::now();
        } else if up && st != published && published_at.elapsed() >= FORWARD_EVERY {
            conn.set_state(&st);
            published = st.clone();
            published_at = Instant::now();
        }
        let now = Instant::now();
        if pending.values().any(|(_, deadline)| now >= *deadline) {
            for (p, _) in pending.into_values() {
                if let Pending::Action(reply) = p {
                    let _ = reply.send(Err(late()));
                }
            }
            return Err("OBS stopped answering requests".into());
        }
    }
}

/// Start an `obs` source: check its params now (on the daemon thread: no lookups), report
/// `connected: false` at once, then look the password up and join the shared connection on a
/// helper thread. Dropping the handle leaves it (the last one out stops it).
pub fn subscribe(
    pool: &Arc<Pool>,
    spec: &SourceSpec,
    emit: Emit,
    secrets: Arc<Secrets>,
    resolver: Resolver,
) -> Result<OnDrop, String> {
    let target = Target::from_params(&spec.params, &spec.inputs)?;
    let input = input_param(&spec.params, &spec.inputs)?;
    emit(State::default().outcome(input.as_deref()));
    let cancel = Arc::new(AtomicBool::new(false));
    let joined: Arc<Mutex<Option<(Key, u64)>>> = Arc::default();
    {
        let (pool, cancel, joined) = (pool.clone(), cancel.clone(), joined.clone());
        thread::spawn(move || {
            let password = match target.password(&secrets) {
                Ok(p) => p,
                Err(e) => {
                    if !cancel.load(Ordering::SeqCst) {
                        emit(LiveOutcome::Failed(format!("obs: {e}")));
                    }
                    return;
                }
            };
            let key = Key::new(&target, password.as_deref());
            let mut slot = joined.lock().unwrap();
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            let id = pool.join(key.clone(), password, resolver, input, emit);
            *slot = Some((key, id));
        });
    }
    let pool = pool.clone();
    Ok(OnDrop::new(move || {
        cancel.store(true, Ordering::SeqCst);
        if let Some((key, id)) = joined.lock().unwrap().take() {
            pool.leave(&key, id);
        }
    }))
}

/// Send one action request (blocking: on a worker), only one of [`REQUESTS`]: on the shared
/// connection for the target when there is one, else on a connection of its own, within
/// [`REQUEST_TIMEOUT`] and `deadline`.
pub fn send_action(
    pool: &Pool,
    target: &Target,
    password: Option<&str>,
    resolver: &Resolver,
    request: &'static str,
    data: &Map<String, Value>,
    deadline: Instant,
) -> Result<(), String> {
    if !REQUESTS.iter().any(|(r, _)| *r == request) {
        return Err(format!("obs request '{request}' is not allowed"));
    }
    let deadline = deadline.min(Instant::now() + REQUEST_TIMEOUT);
    let key = Key::new(target, password);
    if let Some(r) = pool.request(&key, request, data, deadline) {
        return r;
    }
    let addr = address(&target.host, target.port, resolver)?;
    let mut s = Session::open(
        addr,
        &target.host,
        password,
        codec::EVENT_SUBSCRIPTIONS,
        deadline,
    )?;
    let id = s.send_by(request, data, deadline)?;
    loop {
        if Instant::now() >= deadline {
            return Err(late());
        }
        if let Incoming::Response(r) = s.poll()? {
            if r.id == id {
                s.close();
                return r.result.map(|_| ());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn inputs(v: Value) -> BTreeMap<String, Value> {
        v.as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    #[test]
    fn targets_come_from_params_and_inputs() {
        let t = Target::from_params(&params(json!({})), &BTreeMap::new()).unwrap();
        assert_eq!(t, Target::default());
        let t = Target::from_params(
            &params(json!({"host": "{input.host}", "port": "{input.port}",
                           "password": "{input.pw}"})),
            &inputs(json!({"host": " Studio.Local ", "port": 4460, "pw": "secret:obs"})),
        )
        .unwrap();
        assert_eq!(
            t,
            Target {
                host: "studio.local".into(),
                port: 4460,
                password: Some("obs".into())
            }
        );
        // An empty host or password input means the default host and no password.
        let t = Target::from_params(
            &params(json!({"host": "{input.host}", "password": "{input.pw}"})),
            &inputs(json!({"host": "", "pw": ""})),
        )
        .unwrap();
        assert_eq!(t, Target::default());
        let bad = |p: Value, i: Value| Target::from_params(&params(p), &inputs(i)).unwrap_err();
        assert!(bad(json!({"host": "{input.h}"}), json!({"h": "8.8.8.8"})).contains("network"));
        assert!(bad(
            json!({"host": "{input.h}"}),
            json!({"h": "169.254.169.254"})
        )
        .contains("metadata"));
        assert!(bad(json!({"host": "{input.h}"}), json!({"h": "secret:x"})).contains("secret"));
        assert_eq!(
            bad(json!({"port": "{input.p}"}), json!({"p": "0"})),
            PORT_RANGE
        );
        assert_eq!(
            bad(json!({"port": "{input.p}"}), json!({"p": "70000"})),
            PORT_RANGE
        );
        let e = bad(json!({"password": "{input.pw}"}), json!({"pw": "hunter2"}));
        assert!(e.contains("keyring"), "{e}");
        assert!(!e.contains("hunter2"), "{e}");
    }

    #[test]
    fn params_are_validated() {
        let ok = |v: Value| validate_params(&params(v));
        assert!(ok(json!({})).is_ok());
        assert!(ok(json!({"host": "192.168.1.9", "port": 4455, "password": "{input.pw}"})).is_ok());
        assert!(ok(json!({"host": "{input.host}", "port": "{input.port}"})).is_ok());
        assert_eq!(
            ok(json!({"hots": "x"})).unwrap_err(),
            "obs: unknown param 'hots' (use host, port, password, input)"
        );
        assert!(ok(json!({"host": "obs.example.com"}))
            .unwrap_err()
            .starts_with("obs 'host' 'obs.example.com' must be on your network"));
        assert_eq!(
            ok(json!({"host": "{state.h}"})).unwrap_err(),
            "obs 'host' may only use {input.…} values"
        );
        assert_eq!(ok(json!({"port": 0})).unwrap_err(), PORT_RANGE);
        assert_eq!(ok(json!({"port": "x"})).unwrap_err(), PORT_RANGE);
        assert_eq!(ok(json!({"port": true})).unwrap_err(), PORT_RANGE);
        assert_eq!(
            ok(json!({"password": "hunter2"})).unwrap_err(),
            PASSWORD_FORM
        );
        assert_eq!(
            ok(json!({"password": "x{input.pw}"})).unwrap_err(),
            PASSWORD_FORM
        );
    }

    #[test]
    fn connections_are_described_for_people() {
        assert_eq!(
            describe(&params(json!({}))),
            "OBS websocket (ws://) at 127.0.0.1, port 4455"
        );
        assert_eq!(
            describe(&params(
                json!({"host": "{input.host}", "port": "{input.port}"})
            )),
            "OBS websocket (ws://) at a host you choose on your network (input `host`), \
             port input `port`"
        );
        assert_eq!(
            describe(&params(json!({"host": "studio.local", "port": 4460}))),
            "OBS websocket (ws://) at studio.local, port 4460"
        );
    }

    #[test]
    fn the_input_param_and_float_ports() {
        let p = params(json!({"input": "{input.mic}", "port": 4460.0}));
        let i = inputs(json!({"mic": " Mic/Aux "}));
        assert_eq!(input_param(&p, &i), Ok(Some("Mic/Aux".into())));
        assert_eq!(Target::from_params(&p, &i).unwrap().port, 4460);
        assert_eq!(input_param(&params(json!({})), &i), Ok(None));
        assert_eq!(
            input_param(&p, &inputs(json!({"mic": ""}))),
            Err("obs 'input' is empty".into())
        );
        assert!(input_param(&p, &inputs(json!({"mic": "secret:x"})))
            .unwrap_err()
            .contains("secret"));
        assert!(input_param(&p, &inputs(json!({"mic": "m".repeat(257)})))
            .unwrap_err()
            .contains("256"));
        let mut st = State::default();
        assert!(st.to_json(None).get("muted").is_none());
        assert_eq!(st.to_json(Some("Mic"))["muted"], false);
        st.mutes.insert("Mic".into(), false);
        let d = |v: Value| v.as_object().unwrap().clone();
        apply_event(
            &mut st,
            "InputMuteStateChanged",
            &d(json!({"inputName": "Mic", "inputMuted": true})),
        );
        apply_event(
            &mut st,
            "InputMuteStateChanged",
            &d(json!({"inputName": "Other", "inputMuted": true})),
        );
        assert_eq!(st.to_json(Some("Mic"))["muted"], true);
        assert!(
            !st.mutes.contains_key("Other"),
            "only followed inputs are kept"
        );
    }

    #[test]
    fn keys_hash_the_password() {
        let t = Target::default();
        let a = Key::new(&t, Some("one"));
        assert_ne!(a, Key::new(&t, Some("two")));
        assert_ne!(a, Key::new(&t, None));
        assert_eq!(a, Key::new(&t, Some("one")));
        let shown = format!("{a:?}");
        assert!(!shown.contains("\"one\""), "{shown}");
        assert!(!shown.contains(&a.password_sha), "{shown}");
        assert!(shown.contains("password: \"set\""), "{shown}");
    }

    #[test]
    fn events_and_reads_update_the_state() {
        let mut st = State {
            connected: true,
            ..State::default()
        };
        let d = |v: Value| v.as_object().unwrap().clone();
        assert!(!Read::Scene.apply(&mut st, &d(json!({"currentProgramSceneName": "Intro"}))));
        assert_eq!(st.scene, "Intro");
        assert!(Read::Studio.apply(&mut st, &d(json!({"studioModeEnabled": true}))));
        Read::Preview.apply(&mut st, &d(json!({"sceneName": "Next"})));
        assert_eq!(st.preview, "Next");
        apply_event(
            &mut st,
            "StreamStateChanged",
            &d(json!({"outputActive": true, "outputState": "OBS_WEBSOCKET_OUTPUT_STARTED"})),
        );
        assert!(st.streaming);
        apply_event(
            &mut st,
            "RecordStateChanged",
            &d(json!({"outputActive": true})),
        );
        assert!(st.recording);
        apply_event(
            &mut st,
            "CurrentProgramSceneChanged",
            &d(json!({"sceneName": "Live"})),
        );
        assert_eq!(st.scene, "Live");
        assert!(!apply_event(
            &mut st,
            "StudioModeStateChanged",
            &d(json!({"studioModeEnabled": false}))
        ));
        assert_eq!(st.preview, "");
        apply_event(&mut st, "SomethingElse", &d(json!({"sceneName": "x"})));
        assert_eq!(
            st.to_json(None),
            json!({"connected": true, "scene": "Live", "streaming": true, "recording": true,
                   "studio": false, "preview": ""})
        );
        let long = "é".repeat(200);
        apply_event(
            &mut st,
            "CurrentProgramSceneChanged",
            &d(json!({"sceneName": long})),
        );
        assert!(st.scene.len() <= MAX_NAME && st.scene.chars().all(|c| c == 'é'));
    }

    #[test]
    fn addresses_pin_local_names() {
        let r = Resolver::table(
            [
                (
                    "obs.local".to_string(),
                    vec!["192.168.1.9".parse().unwrap()],
                ),
                ("evil.local".to_string(), vec!["8.8.8.8".parse().unwrap()]),
            ]
            .into_iter()
            .collect(),
        );
        assert_eq!(
            address("localhost", 4455, &r).unwrap(),
            "127.0.0.1:4455".parse().unwrap()
        );
        assert_eq!(
            address("obs.local", 1, &r).unwrap(),
            "192.168.1.9:1".parse().unwrap()
        );
        assert!(address("evil.local", 1, &r)
            .unwrap_err()
            .contains("outside your network"));
    }
    /// A press during the first connect asks for a retry; once connected that request is spent,
    /// so a later drop still waits out its backoff.
    #[test]
    fn coming_up_clears_a_pending_retry() {
        let conn = Conn {
            key: Key {
                host: "127.0.0.1".into(),
                port: 4455,
                password_sha: String::new(),
            },
            subs: Subscribers::default(),
            inner: Mutex::new(Inner {
                retry_now: true,
                ..Inner::default()
            }),
            wake: Condvar::new(),
        };
        conn.set_up(&State::default());
        assert!(!conn.inner.lock().unwrap().retry_now);
    }
}
