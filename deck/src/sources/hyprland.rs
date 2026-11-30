//! The Hyprland event socket (socket2): one reader for auto page switching and the `hyprland`
//! state behavior.
//!
//! The socket is `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket2.sock`, or, when that
//! variable is unset or stale (Hyprland restarted under the daemon), the newest
//! `$XDG_RUNTIME_DIR/hypr/*/.socket2.sock`. It is looked up again on every reconnect, with a
//! backoff of 1 s doubling to 5 min (reset once a connection lasted 60 s). No `hypr` folder at
//! all (another compositor) turns the feature off; the caller logs that once.
//!
//! Each line is `EVENT>>DATA`, at most 16 KiB (a longer one is skipped whole). A change of the
//! focused window's class (`activewindow>>CLASS,TITLE`; the class is the text before the first
//! comma, since titles contain commas) goes to the daemon as [`Ev::Focus`]; title changes of the
//! same window do not. Every event also goes to the `hyprland` sources subscribed to its name:
//!
//! - `activewindow`: `{class, title}`
//! - `workspace` (`NAME`) and `workspacev2` (`ID,NAME`): `{workspace}` (the name)
//! - anything else: `{event, data}`
//!
//! On every (re)connect the focused window is asked for once (`hyprctl -j activewindow`, 2 s,
//! 64 KiB) and fed in as an `activewindow` event, so decks follow the app focused when the daemon
//! starts. `{}` (no window) is an empty class.
//!
//! With `field`, a source's state keeps only that field, plus `value` set to it (so a key that
//! shows the class does not redraw on every title change). A new source gets the last state of
//! its event at once, if one came since the reader connected.

use super::shared::{self, Emit, OnDrop, Subscribers};
use super::{known_params, string_param, SourceSpec};
use crate::actions::run_bounded_capped;
use crate::daemon::Ev;
use crate::paths;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Longest event line.
pub const LINE_CAP: usize = 16 * 1024;
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// A connection that lasted this long starts the backoff over.
const HEALTHY_AFTER: Duration = Duration::from_secs(60);
const SOCKET: &str = ".socket2.sock";
/// Deadline and output cap of the `hyprctl -j activewindow` query on connect.
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const QUERY_CAP: usize = 64 * 1024;

/// What the reader needs: where the socket is and the `PATH` `hyprctl` is found on.
#[derive(Debug, Clone)]
pub struct Config {
    pub socket: SocketAt,
    pub path: OsString,
}

/// Where the socket is.
#[derive(Debug, Clone)]
pub enum SocketAt {
    /// Exactly this path (tests).
    Fixed(PathBuf),
    /// Under this `$XDG_RUNTIME_DIR`, with this `HYPRLAND_INSTANCE_SIGNATURE` if set.
    Runtime {
        dir: PathBuf,
        signature: Option<String>,
    },
}

impl SocketAt {
    /// From the daemon's environment; `None` when there is no `$XDG_RUNTIME_DIR/hypr` folder.
    pub fn from_env() -> Option<SocketAt> {
        let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        dir.join("hypr").is_dir().then(|| SocketAt::Runtime {
            dir,
            signature: std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
                .ok()
                .filter(|s| !s.is_empty()),
        })
    }

    /// The socket to try now.
    pub fn locate(&self) -> Option<PathBuf> {
        match self {
            SocketAt::Fixed(p) => Some(p.clone()),
            SocketAt::Runtime { dir, signature } => locate(&dir.join("hypr"), signature.as_deref()),
        }
    }
}

/// The signature's socket if it exists, else the newest instance folder that has one.
fn locate(hypr: &Path, signature: Option<&str>) -> Option<PathBuf> {
    if let Some(sig) = signature.filter(|s| !s.contains('/') && *s != "..") {
        let p = hypr.join(sig).join(SOCKET);
        if p.exists() {
            return Some(p);
        }
    }
    std::fs::read_dir(hypr)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let sock = e.path().join(SOCKET);
            let modified = e.metadata().ok()?.modified().ok()?;
            sock.exists().then_some((modified, sock))
        })
        .max_by_key(|(m, _)| *m)
        .map(|(_, p)| p)
}

/// Split `EVENT>>DATA`.
pub fn parse_line(line: &str) -> Option<(&str, &str)> {
    let (event, data) = line.split_once(">>")?;
    (!event.is_empty()).then_some((event, data))
}

/// The class in `activewindow` data: the text before the first comma.
pub fn focus_class(data: &str) -> &str {
    data.split_once(',').map_or(data, |(c, _)| c)
}

/// An event's state for `hyprland` sources.
pub fn event_state(event: &str, data: &str) -> Value {
    match event {
        "activewindow" => {
            let (class, title) = data.split_once(',').unwrap_or((data, ""));
            json!({"class": class, "title": title})
        }
        "workspace" => json!({"workspace": data}),
        "workspacev2" => json!({"workspace": data.split_once(',').map_or(data, |(_, n)| n)}),
        _ => json!({"event": event, "data": data}),
    }
}

/// A state narrowed to `field` (see the module doc).
fn narrow(state: &Value, field: Option<&str>) -> Value {
    match field {
        None => state.clone(),
        Some(f) => {
            let v = state.get(f).cloned().unwrap_or(Value::Null);
            json!({ f: v.clone(), "value": v })
        }
    }
}

/// `hyprland` params: a non-empty string `event`, an optional string `field`.
pub fn validate(params: &Map<String, Value>) -> Result<(), String> {
    known_params("hyprland", params, &["event", "field"])?;
    string_param("hyprland", params, "event", true)?;
    string_param("hyprland", params, "field", false)
}

struct Param {
    event: String,
    field: Option<String>,
}

#[derive(Default)]
struct Conn {
    stopped: bool,
    /// A handle on the live connection, so stopping can unblock the reader.
    stream: Option<UnixStream>,
}

struct Inner {
    subs: Subscribers<Param>,
    /// The last state of each event name since the reader connected.
    last: Mutex<HashMap<String, Value>>,
    conn: Mutex<Conn>,
    wake: Condvar,
}

impl Inner {
    fn stopped(&self) -> bool {
        self.conn.lock().unwrap().stopped
    }

    fn publish(&self, event: &str, data: &str) {
        let state = event_state(event, data);
        self.last
            .lock()
            .unwrap()
            .insert(event.to_string(), state.clone());
        self.subs.with(|subs| {
            for sub in subs.values_mut().filter(|s| s.param.event == event) {
                sub.send(shared::state(narrow(&state, sub.param.field.as_deref())));
            }
        });
    }
}

/// The socket2 reader. Dropping it stops the reader thread.
pub struct Monitor {
    inner: Arc<Inner>,
    /// `false`: no Hyprland here; `hyprland` sources fail.
    enabled: bool,
}

impl Monitor {
    fn new(enabled: bool) -> Monitor {
        Monitor {
            inner: Arc::new(Inner {
                subs: Subscribers::default(),
                last: Mutex::new(HashMap::new()),
                conn: Mutex::new(Conn::default()),
                wake: Condvar::new(),
            }),
            enabled,
        }
    }

    /// No reader: `hyprland` sources report that there is no Hyprland socket.
    pub fn disabled() -> Monitor {
        Monitor::new(false)
    }

    /// Start the reader. Focus changes go to `tx`; it ends once `tx` is closed.
    pub fn start(cfg: Config, tx: Sender<Ev>) -> Monitor {
        let m = Monitor::new(true);
        let inner = m.inner.clone();
        thread::spawn(move || read_loop(&cfg, &inner, &tx));
        m
    }

    /// Subscribe a `hyprland` source; dropping the handle unsubscribes it.
    pub fn subscribe(&self, spec: &SourceSpec, emit: Emit) -> Result<OnDrop, String> {
        validate(&spec.params)?;
        if !self.enabled {
            return Err("no Hyprland socket (is this a Hyprland session?)".into());
        }
        let event = spec.param_text("event").unwrap_or_default();
        let field = spec.param_text("field");
        let (id, _) = self.inner.subs.add(Param { event, field }, emit);
        // The last state of its event, at once. Read under the subscribers' lock: the reader
        // records a state before sending it, so a newer one is never overtaken by this.
        self.inner.subs.with(|subs| {
            let Some(sub) = subs.get_mut(&id) else { return };
            let last = self
                .inner
                .last
                .lock()
                .unwrap()
                .get(&sub.param.event)
                .cloned();
            if let Some(state) = last {
                let narrowed = narrow(&state, sub.param.field.as_deref());
                sub.send(shared::state(narrowed));
            }
        });
        let inner = self.inner.clone();
        Ok(OnDrop::new(move || {
            inner.subs.remove(id);
        }))
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        let mut conn = self.inner.conn.lock().unwrap();
        conn.stopped = true;
        if let Some(s) = conn.stream.take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        self.inner.wake.notify_all();
    }
}

fn read_loop(cfg: &Config, inner: &Inner, tx: &Sender<Ev>) {
    let mut backoff = BACKOFF_MIN;
    let mut missing_logged = false;
    loop {
        if inner.stopped() {
            return;
        }
        let started = Instant::now();
        match cfg.socket.locate().map(|p| (UnixStream::connect(&p), p)) {
            Some((Ok(stream), path)) => {
                missing_logged = false;
                log::info!("hyprland: listening on {}", path.display());
                let current = current_window(&cfg.path, &path);
                if !read_connection(stream, current, inner, tx) {
                    return;
                }
                log::info!("hyprland: event socket closed; reconnecting");
            }
            Some((Err(_), _)) | None => {
                if !missing_logged {
                    log::warn!("hyprland: event socket not available; retrying");
                    missing_logged = true;
                }
            }
        }
        if started.elapsed() >= HEALTHY_AFTER {
            backoff = BACKOFF_MIN;
        }
        let conn = inner.conn.lock().unwrap();
        let (conn, _) = inner
            .wake
            .wait_timeout_while(conn, backoff, |c| !c.stopped)
            .unwrap();
        if conn.stopped {
            return;
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// The focused window's `CLASS,TITLE` (as `activewindow` data), asked of `hyprctl` for the
/// instance that owns `socket`. `None` when `hyprctl` is missing, fails or says nothing usable.
fn current_window(path: &OsStr, socket: &Path) -> Option<String> {
    let hyprctl = paths::find_in(path, "hyprctl")?;
    let mut cmd = std::process::Command::new(hyprctl);
    if let Some(sig) = socket.parent().and_then(Path::file_name) {
        cmd.arg("-i").arg(sig);
    }
    cmd.args(["-j", "activewindow"]);
    let out = match run_bounded_capped(&mut cmd, QUERY_TIMEOUT, QUERY_CAP) {
        Ok(out) if out.success() => out,
        Ok(_) => return None,
        Err(e) => {
            log::warn!("hyprland: hyprctl activewindow: {e}");
            return None;
        }
    };
    window_data(&out.stdout)
}

/// `hyprctl -j activewindow` output as `activewindow` data: `CLASS,TITLE`, `,` for `{}`.
pub fn window_data(json: &str) -> Option<String> {
    let Ok(Value::Object(w)) = serde_json::from_str::<Value>(json) else {
        return None;
    };
    let text = |k: &str| w.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    // A class with a comma would split wrongly; Hyprland's own event has the same limit.
    Some(format!("{},{}", text("class"), text("title")))
}

/// Handle one event: a focus class change goes to the daemon, every event to the sources.
/// `false` when the daemon is gone.
fn on_event(
    event: &str,
    data: &str,
    class: &mut Option<String>,
    inner: &Inner,
    tx: &Sender<Ev>,
) -> bool {
    if event == "activewindow" {
        let c = focus_class(data);
        if class.as_deref() != Some(c) {
            *class = Some(c.to_string());
            if tx
                .send(Ev::Focus {
                    class: c.to_string(),
                })
                .is_err()
            {
                return false;
            }
        }
    }
    inner.publish(event, data);
    true
}

/// Read one connection to its end, starting with the focused window asked for on connect.
/// `false` when the reader should stop for good.
fn read_connection(
    stream: UnixStream,
    current: Option<String>,
    inner: &Inner,
    tx: &Sender<Ev>,
) -> bool {
    {
        let mut conn = inner.conn.lock().unwrap();
        if conn.stopped {
            return false;
        }
        conn.stream = stream.try_clone().ok();
    }
    inner.last.lock().unwrap().clear();
    let mut reader = BufReader::new(stream);
    let mut class: Option<String> = None;
    let mut alive = current
        .as_deref()
        .is_none_or(|data| on_event("activewindow", data, &mut class, inner, tx));
    let mut long_logged = false;
    while alive {
        let Some(line) = next_line(&mut reader) else {
            break;
        };
        let Ok(line) = line else {
            if !long_logged {
                log::warn!(
                    "hyprland: skipped an event line over 16 KiB (logged once per connection)"
                );
                long_logged = true;
            }
            continue;
        };
        if let Some((event, data)) = parse_line(&line) {
            alive = on_event(event, data, &mut class, inner, tx);
        }
    }
    let mut conn = inner.conn.lock().unwrap();
    conn.stream = None;
    alive && !conn.stopped
}

/// The next line; `Some(Err(()))` for one over [`LINE_CAP`] (read past and dropped), `None` at
/// the end of the stream.
fn next_line(reader: &mut impl BufRead) -> Option<Result<String, ()>> {
    let mut line = Vec::new();
    match reader
        .by_ref()
        .take(LINE_CAP as u64 + 1)
        .read_until(b'\n', &mut line)
    {
        Ok(0) | Err(_) => return None,
        Ok(_) => {}
    }
    let ended = line.last() == Some(&b'\n');
    if ended {
        line.pop();
    }
    if line.len() > LINE_CAP {
        if !ended {
            // Drop the rest of the long line, so the next read starts at a real event.
            loop {
                let mut rest = Vec::new();
                match reader.by_ref().take(64 * 1024).read_until(b'\n', &mut rest) {
                    Ok(0) | Err(_) => return None,
                    Ok(_) if rest.last() == Some(&b'\n') => break,
                    Ok(_) => {}
                }
            }
        }
        return Some(Err(()));
    }
    Some(Ok(String::from_utf8_lossy(&line).into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_into_event_and_data() {
        assert_eq!(
            parse_line("activewindow>>firefox,Mozilla, Firefox"),
            Some(("activewindow", "firefox,Mozilla, Firefox"))
        );
        assert_eq!(parse_line("activewindow>>,"), Some(("activewindow", ",")));
        assert_eq!(parse_line("no separator"), None);
        assert_eq!(parse_line(">>x"), None);
        assert_eq!(focus_class("firefox,Mozilla, Firefox"), "firefox");
        assert_eq!(focus_class(","), "");
        assert_eq!(focus_class(""), "");
    }

    #[test]
    fn events_become_states() {
        assert_eq!(
            event_state("activewindow", "firefox,a, b"),
            json!({"class": "firefox", "title": "a, b"})
        );
        assert_eq!(event_state("workspace", "2"), json!({"workspace": "2"}));
        assert_eq!(
            event_state("workspacev2", "3,web, mail"),
            json!({"workspace": "web, mail"})
        );
        assert_eq!(
            event_state("openwindow", "a,1,b,c"),
            json!({"event": "openwindow", "data": "a,1,b,c"})
        );
        let s = event_state("activewindow", "firefox,t");
        assert_eq!(
            narrow(&s, Some("class")),
            json!({"class": "firefox", "value": "firefox"})
        );
        assert_eq!(
            narrow(&s, Some("nope")),
            json!({"nope": null, "value": null})
        );
    }

    #[test]
    fn long_lines_are_skipped_whole() {
        let text = format!(
            "a>>1\nb>>{}\nc>>3\n{}\n",
            "x".repeat(LINE_CAP + 100_000),
            "y".repeat(LINE_CAP)
        );
        let mut r = BufReader::new(text.as_bytes());
        assert_eq!(next_line(&mut r), Some(Ok("a>>1".into())));
        assert_eq!(next_line(&mut r), Some(Err(())));
        assert_eq!(next_line(&mut r), Some(Ok("c>>3".into())));
        assert_eq!(next_line(&mut r), Some(Ok("y".repeat(LINE_CAP))));
        assert_eq!(next_line(&mut r), None);
    }

    #[test]
    fn the_socket_is_found_by_signature_else_newest() {
        let hypr = crate::testutil::unit_tmp("hypr");
        for sig in ["old", "new", "empty"] {
            std::fs::create_dir(hypr.join(sig)).unwrap();
        }
        std::fs::write(hypr.join("old").join(SOCKET), "").unwrap();
        thread::sleep(Duration::from_millis(20));
        std::fs::write(hypr.join("new").join(SOCKET), "").unwrap();
        assert_eq!(
            locate(&hypr, Some("old")),
            Some(hypr.join("old").join(SOCKET))
        );
        assert_eq!(
            locate(&hypr, Some("gone")),
            Some(hypr.join("new").join(SOCKET))
        );
        assert_eq!(locate(&hypr, None), Some(hypr.join("new").join(SOCKET)));
        assert_eq!(
            locate(&hypr, Some("../x")),
            Some(hypr.join("new").join(SOCKET))
        );
        assert_eq!(locate(&hypr.join("nothing"), None), None);
        let _ = std::fs::remove_dir_all(&hypr);
    }

    #[test]
    fn hyprctl_activewindow_becomes_event_data() {
        assert_eq!(
            window_data(r#"{"class": "firefox", "title": "a, b", "pid": 3}"#).as_deref(),
            Some("firefox,a, b")
        );
        assert_eq!(window_data("{}").as_deref(), Some(","));
        assert_eq!(window_data("[]"), None);
        assert_eq!(window_data("not json"), None);
    }

    #[test]
    fn params_are_validated() {
        let ok = |v: Value| validate(v.as_object().unwrap());
        assert!(ok(json!({"event": "activewindow"})).is_ok());
        assert!(ok(json!({"event": "activewindow", "field": "class"})).is_ok());
        assert!(ok(json!({})).is_err());
        assert!(ok(json!({"event": ""})).is_err());
        assert!(ok(json!({"event": 3})).is_err());
        assert!(ok(json!({"event": "x", "field": 1})).is_err());
        assert!(ok(json!({"event": "x", "fields": "a"})).is_err());
    }
}
