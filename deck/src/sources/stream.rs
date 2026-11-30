//! Long-running children: the supervision shared by `program` streams and the `pipewire` /
//! `mpris` monitors.
//!
//! A supervisor thread runs the child in its own process group, cuts its stdout into items
//! ([`Framing`]), hands each to a [`Fold`] and restarts the child when it ends or floods, after a
//! backoff of 1 s doubling to 5 min (reset once a run lasted 60 s). What the fold returns is
//! coalesced to the newest and passed on by a forwarder thread at most every
//! [`FORWARD_EVERY`], so a burst costs a few events and its last item is always delivered.
//! Stopping (or dropping) the handle kills the group at once and never blocks.
//!
//! Children also get `PR_SET_PDEATHSIG = SIGKILL`, so a daemon killed outright (SIGTERM outside
//! systemd, SIGKILL) does not leave them behind. Linux sends it when the *thread* that spawned
//! the child exits, not the process: that is the supervisor thread, which lives exactly as long
//! as the child does, so the caveat does not bite here.

use crate::actions::{kill_group, size_text};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Updates are coalesced: at most one event per this interval, always the newest.
pub const FORWARD_EVERY: Duration = Duration::from_millis(50);
/// CPU guard: more items a second than this, for [`FLOOD_SECS`] seconds in a row, is a flood
/// (an error and a restart).
pub const FLOOD_LINES_PER_SEC: u32 = 1000;
pub const FLOOD_SECS: u32 = 2;
const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// A child that ran this long before ending starts over at the shortest backoff.
const HEALTHY_AFTER: Duration = Duration::from_secs(60);

/// How a child's stdout is cut into items.
#[derive(Debug, Clone, Copy)]
pub enum Framing {
    /// One item per non-blank line, at most this many bytes.
    Lines(usize),
    /// One item per top-level JSON array (`pw-dump --monitor`): at most `first` bytes for a
    /// run's first array (a full dump), `rest` for each later one (a change).
    JsonArrays { first: usize, rest: usize },
}

/// Turns the child's items into what gets forwarded. Runs on the supervisor thread and sees
/// every item, so it may keep state across them (a registry of deltas).
pub trait Fold: Send + 'static {
    /// A new child is starting (the first run, or a restart). Returning something forwards it.
    fn restart(&mut self) -> Option<String> {
        None
    }
    /// One item; `None` forwards nothing.
    fn item(&mut self, text: String) -> Option<String>;
}

/// What the forwarder hands on.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    Data(String),
    Failed(String),
}

#[derive(Default)]
struct StreamState {
    stopped: bool,
    /// Process group of the running child.
    pgid: Option<i32>,
}

#[derive(Default)]
struct Pending {
    latest: Option<StreamEvent>,
    /// The supervisor has exited; the forwarder delivers what is left and ends.
    done: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<StreamState>,
    wake: Condvar,
    pending: Mutex<Pending>,
    pending_ready: Condvar,
}

impl Shared {
    /// Replace the pending event with a newer one (older ones are coalesced away).
    fn push(&self, ev: StreamEvent) {
        self.pending.lock().unwrap().latest = Some(ev);
        self.pending_ready.notify_all();
    }

    fn finish(&self, discard: bool) {
        let mut p = self.pending.lock().unwrap();
        p.done = true;
        if discard {
            p.latest = None;
        }
        self.pending_ready.notify_all();
    }
}

/// A running child. Stopping (or dropping) it kills the child's process group at once; the
/// supervisor thread reaps it and exits. Never blocks.
pub struct StreamHandle {
    shared: Arc<Shared>,
}

impl StreamHandle {
    pub fn stop(&self) {
        let mut st = self.shared.state.lock().unwrap();
        st.stopped = true;
        if let Some(pgid) = st.pgid {
            kill_group(pgid);
        }
        self.shared.wake.notify_all();
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start supervising the child that `make` builds (called again for every restart, off the
/// caller's thread, so it may resolve secrets).
pub fn start(
    make: impl Fn() -> Result<Command, String> + Send + 'static,
    framing: Framing,
    mut fold: impl Fold,
    emit: impl Fn(StreamEvent) + Send + 'static,
) -> StreamHandle {
    let shared = Arc::new(Shared::default());
    let sup = shared.clone();
    thread::spawn(move || {
        supervise(&make, framing, &mut fold, &sup);
        sup.finish(true);
    });
    let fwd = shared.clone();
    thread::spawn(move || forward(&fwd, &emit));
    StreamHandle { shared }
}

fn forward(shared: &Shared, emit: &dyn Fn(StreamEvent)) {
    loop {
        let ev = {
            let p = shared.pending.lock().unwrap();
            let mut p = shared
                .pending_ready
                .wait_while(p, |p| p.latest.is_none() && !p.done)
                .unwrap();
            match p.latest.take() {
                Some(ev) => ev,
                None => return,
            }
        };
        emit(ev);
        thread::sleep(FORWARD_EVERY);
    }
}

fn supervise(
    make: &dyn Fn() -> Result<Command, String>,
    framing: Framing,
    fold: &mut dyn Fold,
    shared: &Shared,
) {
    let mut backoff = Backoff::new();
    loop {
        let started = Instant::now();
        if let Some(failure) = run_once(make, framing, fold, shared) {
            if shared.state.lock().unwrap().stopped {
                return;
            }
            shared.push(StreamEvent::Failed(failure));
        }
        let wait = backoff.after(started.elapsed());
        let st = shared.state.lock().unwrap();
        let (st, _) = shared
            .wake
            .wait_timeout_while(st, wait, |s| !s.stopped)
            .unwrap();
        if st.stopped {
            return;
        }
    }
}

/// The wait before a restart: 1 s doubling to 5 min, back to 1 s after a run that lasted
/// [`HEALTHY_AFTER`]. Shared by streams and OBS connections.
#[derive(Debug)]
pub(crate) struct Backoff {
    next: Duration,
}

impl Backoff {
    pub(crate) fn new() -> Backoff {
        Backoff { next: BACKOFF_MIN }
    }

    /// How long to wait after a run that lasted `ran`.
    pub(crate) fn after(&mut self, ran: Duration) -> Duration {
        if ran >= HEALTHY_AFTER {
            self.next = BACKOFF_MIN;
        }
        let wait = self.next;
        self.next = (self.next * 2).min(BACKOFF_MAX);
        wait
    }
}

/// Counts items per second; trips after [`FLOOD_SECS`] whole seconds in a row over
/// [`FLOOD_LINES_PER_SEC`]. Coalescing keeps the daemon safe from bursts; this only guards the
/// reader's CPU against a child that never stops printing.
pub(crate) struct FloodGuard {
    second: Instant,
    lines: u32,
    hot_secs: u32,
}

impl FloodGuard {
    pub(crate) fn new() -> FloodGuard {
        FloodGuard {
            second: Instant::now(),
            lines: 0,
            hot_secs: 0,
        }
    }

    /// Count one item; true when the child is flooding.
    pub(crate) fn line(&mut self) -> bool {
        if self.second.elapsed() >= Duration::from_secs(1) {
            let whole = self.second.elapsed().as_secs() == 1;
            self.hot_secs = if whole && self.lines > FLOOD_LINES_PER_SEC {
                self.hot_secs + 1
            } else {
                0
            };
            self.second = Instant::now();
            self.lines = 0;
        }
        self.lines += 1;
        self.hot_secs >= FLOOD_SECS
    }
}

/// Run the child once and read its items until it ends. Returns why it ended (`None` when it
/// was stopped before starting).
///
/// Caveat: a grandchild that leaves the process group (`setsid`) and keeps stdout open is not
/// killed with the group, so the read below (and this thread) waits until that grandchild exits
/// or closes stdout. A stop still kills the group; only this thread lingers.
fn run_once(
    make: &dyn Fn() -> Result<Command, String>,
    framing: Framing,
    fold: &mut dyn Fold,
    shared: &Shared,
) -> Option<String> {
    // Secrets resolve before taking the lock, so stop() never waits on the keyring.
    let mut cmd = match make() {
        Ok(c) => c,
        Err(e) => return Some(e),
    };
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: only async-signal-safe calls (prctl, getppid) between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // The daemon died between fork and prctl: the signal will never come.
            if libc::getppid() != parent {
                return Err(std::io::Error::other("parent exited"));
            }
            Ok(())
        });
    }
    cmd.process_group(0)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let mut child = {
        let mut st = shared.state.lock().unwrap();
        if st.stopped {
            return None;
        }
        match crate::actions::spawn_retry(&mut cmd) {
            Ok(child) => {
                st.pgid = Some(child.id() as i32);
                child
            }
            Err(e) => return Some(format!("spawn failed: {e}")),
        }
    };
    if let Some(text) = fold.restart() {
        shared.push(StreamEvent::Data(text));
    }
    let mut reader = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut guard = FloodGuard::new();
    let mut first = true;
    let failure = loop {
        let item = match framing {
            Framing::Lines(cap) => next_line(&mut reader, cap),
            Framing::JsonArrays { first: f, rest } => {
                next_array(&mut reader, if first { f } else { rest })
            }
        };
        first = false;
        match item {
            Ok(None) => break None,
            Err(e) => break Some(e),
            Ok(Some(text)) => {
                // Every line read counts toward the flood guard, blank ones included; a blank
                // line is no update.
                if guard.line() {
                    break Some(format!("stream over {FLOOD_LINES_PER_SEC} lines a second"));
                }
                if text.trim().is_empty() {
                    continue;
                }
                if let Some(out) = fold.item(text) {
                    shared.push(StreamEvent::Data(out));
                }
            }
        }
    };
    // The child is not reaped yet, so its group id cannot have been reused.
    let pgid = shared.state.lock().unwrap().pgid.take();
    if let Some(pgid) = pgid {
        kill_group(pgid);
    }
    let _ = child.kill();
    let status = child.wait().ok();
    Some(
        failure.unwrap_or_else(|| match status.and_then(|s| s.code()) {
            Some(code) => format!("stream ended (exit {code})"),
            None => "stream ended (killed)".into(),
        }),
    )
}

/// The next line, blank or not (the caller counts it, then skips a blank one); `Ok(None)` at
/// the end of the stream.
fn next_line(reader: &mut impl BufRead, cap: usize) -> Result<Option<String>, String> {
    let mut line = Vec::new();
    match reader
        .by_ref()
        .take(cap as u64 + 1)
        .read_until(b'\n', &mut line)
    {
        Ok(0) | Err(_) => Ok(None),
        Ok(_) => {
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.len() > cap {
                return Err(format!("line over {}", size_text(cap)));
            }
            Ok(Some(String::from_utf8_lossy(&line).into_owned()))
        }
    }
}

/// The next top-level JSON array, found by bracket depth outside strings; bytes between arrays
/// are skipped. `Ok(None)` at the end of the stream.
fn next_array(reader: &mut impl BufRead, cap: usize) -> Result<Option<String>, String> {
    let mut buf: Vec<u8> = Vec::new();
    let (mut depth, mut in_str, mut escaped) = (0usize, false, false);
    loop {
        let chunk = match reader.fill_buf() {
            Ok([]) | Err(_) => return Ok(None),
            Ok(c) => c,
        };
        let mut used = 0;
        let mut done = false;
        for &b in chunk {
            used += 1;
            if depth == 0 {
                if b == b'[' {
                    depth = 1;
                    buf.push(b);
                }
                continue;
            }
            buf.push(b);
            if in_str {
                match (escaped, b) {
                    (true, _) => escaped = false,
                    (false, b'\\') => escaped = true,
                    (false, b'"') => in_str = false,
                    _ => {}
                }
            } else {
                match b {
                    b'"' => in_str = true,
                    b'[' | b'{' => depth += 1,
                    b']' | b'}' => depth -= 1,
                    _ => {}
                }
            }
            if depth == 0 {
                done = true;
                break;
            }
        }
        reader.consume(used);
        if buf.len() > cap {
            return Err(format!("update over {}", size_text(cap)));
        }
        if done {
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_to_five_minutes_and_resets_after_a_healthy_run() {
        let mut b = Backoff::new();
        let short = Duration::from_secs(2);
        let waits: Vec<u64> = (0..11).map(|_| b.after(short).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300]);
        assert_eq!(b.after(HEALTHY_AFTER), Duration::from_secs(1));
        assert_eq!(b.after(short), Duration::from_secs(2));
    }

    #[test]
    fn json_arrays_are_cut_by_depth() {
        let text = "junk\n[\n {\"a\": \"]x[\\\"\"},\n [1, 2]\n]\n[]\n[ {\"b\": 1}";
        let mut r = std::io::Cursor::new(text.as_bytes());
        let first = next_array(&mut r, 1024).unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(v[0]["a"], "]x[\"");
        assert_eq!(next_array(&mut r, 1024).unwrap().unwrap(), "[]");
        assert_eq!(next_array(&mut r, 1024).unwrap(), None, "unfinished at EOF");
        let mut big = std::io::Cursor::new(format!("[\"{}\"]", "x".repeat(100)).into_bytes());
        assert!(next_array(&mut big, 50).unwrap_err().contains("over"));
    }

    #[test]
    fn first_array_gets_the_larger_cap() {
        // Two 2 MB arrays: the first fits the 4 MiB dump cap, the second breaks the 1 MiB one.
        let script = r#"for i in 1 2; do printf '["'; head -c 2000000 /dev/zero | tr '\0' a; printf '"]\n'; done; exec sleep 30"#;
        let (tx, rx) = std::sync::mpsc::channel();
        let make = move || {
            let mut c = Command::new("sh");
            c.arg("-c").arg(script);
            Ok(c)
        };
        struct Sizes;
        impl Fold for Sizes {
            fn item(&mut self, text: String) -> Option<String> {
                Some(text.len().to_string())
            }
        }
        let handle = start(
            make,
            Framing::JsonArrays {
                first: 4 * 1024 * 1024,
                rest: 1024 * 1024,
            },
            Sizes,
            move |ev| {
                let _ = tx.send(ev);
            },
        );
        let mut seen = Vec::new();
        while let Ok(ev) = rx.recv_timeout(Duration::from_secs(5)) {
            seen.push(ev);
            if matches!(seen.last(), Some(StreamEvent::Failed(_))) {
                break;
            }
        }
        drop(handle);
        assert!(
            matches!(&seen[0], StreamEvent::Data(n) if n == "2000004"),
            "{seen:?}"
        );
        assert!(
            matches!(seen.last(), Some(StreamEvent::Failed(m)) if m.contains("over 1024 KiB")),
            "{seen:?}"
        );
    }
}
