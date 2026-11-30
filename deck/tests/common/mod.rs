//! Shared helpers for the socket tests: a temp directory, a daemon on the fake deck, and a
//! line-oriented client.

// Each test binary uses its own subset of these helpers.
#![allow(dead_code)]

use elgato_streamdeck::info::Kind;
use gato_deck::daemon::{self, Handle, Options};
use gato_deck::device::{FakeEnumerator, RawInput};
use gato_deck::sources::hyprland::Config;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

pub mod fake_obs;

pub const SERIAL: &str = "TEST0001";
pub const WAIT: Duration = Duration::from_secs(8);

/// Longest socket path the tests allow (the kernel limit is 108 bytes with the NUL; keep room).
pub const MAX_SOCKET_PATH: usize = 100;

/// A fresh folder for one test: `<tmp>/gato-deck-test-<prefix><pid>-<n>`, made with `create_dir`
/// so an existing path is never reused. It lives under the system temp dir, not
/// `CARGO_TARGET_TMPDIR`: a worktree's long target path pushed socket paths inside it past the
/// 108-byte Unix socket limit. The `gato-deck-test-` prefix is what the orphan check looks for, so
/// a folder a test forgets to remove is noticed.
pub fn fresh_tmp(prefix: &str) -> TestDir {
    static N: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir();
    loop {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = base.join(format!("gato-deck-test-{prefix}{}-{n}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return TestDir(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("{}: {e}", dir.display()),
        }
    }
}

/// A fresh folder for a test whose file must sit where the daemon's file scope allows (inside
/// `$HOME` or `$XDG_RUNTIME_DIR`): under `CARGO_TARGET_TMPDIR` when the checkout is inside one of
/// them. Otherwise (a CI container checks out under `/__w`, outside `$HOME`) under
/// `$XDG_RUNTIME_DIR`, or, only when `CI` is set, under `$HOME`. Keep in step with
/// `testutil::scoped_base`. Never bind a socket here: the path can be too long.
pub fn home_tmp(prefix: &str) -> TestDir {
    static N: AtomicU64 = AtomicU64::new(0);
    let base = scoped_base(Path::new(env!("CARGO_TARGET_TMPDIR")));
    loop {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = base.join(format!("{prefix}{}-{n}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return TestDir(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("{}: {e}", dir.display()),
        }
    }
}

fn scoped_base(preferred: &Path) -> PathBuf {
    std::fs::create_dir_all(preferred).unwrap();
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let (home, runtime) = (var("HOME"), var("XDG_RUNTIME_DIR"));
    let here = std::fs::canonicalize(preferred).unwrap();
    let inside = [&home, &runtime]
        .into_iter()
        .flatten()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .any(|r| r != Path::new("/") && here.starts_with(r));
    if inside {
        return preferred.to_path_buf();
    }
    let base = match (runtime.filter(|r| r.is_dir()), home) {
        (Some(r), _) => r.join("gato-deck-scoped-tmp"),
        (None, Some(h)) if std::env::var_os("CI").is_some() => h.join("gato-deck-scoped-tmp"),
        _ => panic!(
            "{} is outside $HOME and $XDG_RUNTIME_DIR, and XDG_RUNTIME_DIR is not set",
            preferred.display()
        ),
    };
    std::fs::create_dir_all(&base).unwrap();
    base
}

/// A test's temp folder, removed (with everything in it) when the test ends, pass or fail.
pub struct TestDir(PathBuf);

impl std::ops::Deref for TestDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        remove_tree(&self.0);
    }
}

/// Remove `dir` and everything in it. A daemon thread that outlives its test (a fake deck writing
/// one last key PNG) can add a file while the folder is being removed, and `remove_dir_all` then
/// fails with "directory not empty"; try again for up to a second so no `gato-deck-test-*`
/// folder is left behind.
pub fn remove_tree(dir: &Path) {
    let until = Instant::now() + Duration::from_secs(1);
    loop {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if Instant::now() < until => thread::sleep(Duration::from_millis(20)),
            Err(_) => return,
        }
    }
}

/// Panic unless `socket` is short enough to bind on every machine.
pub fn assert_socket_path(socket: &Path) {
    assert!(
        socket.as_os_str().len() < MAX_SOCKET_PATH,
        "socket path too long for a Unix socket ({} bytes): {}",
        socket.as_os_str().len(),
        socket.display()
    );
}

/// Bind a listener for a fake daemon at `socket`, creating its folder (0700).
pub fn bind_socket(socket: &Path) -> std::os::unix::net::UnixListener {
    assert_socket_path(socket);
    let dir = socket.parent().unwrap();
    std::fs::create_dir_all(dir).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::net::UnixListener::bind(socket).unwrap()
}

/// A fresh temp directory for one test (`name` only documents the call site; the folder name
/// is short so the daemon's socket path inside it stays under [`MAX_SOCKET_PATH`]).
pub fn temp_dir(_name: &str) -> TestDir {
    fresh_tmp("d")
}

/// Start a daemon with one fake deck. Returns the handle, the socket path, the fake's output
/// directory (`<out>/<serial>/` holds the images) and the input injector.
pub fn start_daemon(
    dir: &Path,
    kind: Kind,
    config: Option<&str>,
) -> (Handle, PathBuf, PathBuf, Sender<RawInput>) {
    start_daemon_with_blocks(dir, kind, config, &dir.join("blocks"))
}

/// [`start_daemon`] with an explicit blocks folder.
pub fn start_daemon_with_blocks(
    dir: &Path,
    kind: Kind,
    config: Option<&str>,
    blocks: &Path,
) -> (Handle, PathBuf, PathBuf, Sender<RawInput>) {
    start_daemon_full(dir, kind, config, blocks, None)
}

/// [`start_daemon_with_blocks`] with a Hyprland event socket.
pub fn start_daemon_full(
    dir: &Path,
    kind: Kind,
    config: Option<&str>,
    blocks: &Path,
    hyprland: Option<Config>,
) -> (Handle, PathBuf, PathBuf, Sender<RawInput>) {
    let cfg_dir = dir.join("cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let config_path = cfg_dir.join("deck.json");
    if let Some(text) = config {
        std::fs::write(&config_path, text).unwrap();
    }
    let out = dir.join("out");
    let socket = dir.join("gato").join("deck.sock");
    assert_socket_path(&socket);
    let (enumerator, inputs) = FakeEnumerator::new(kind, SERIAL, out.clone());
    let present = enumerator.presence();
    PRESENCE.with(|p| *p.borrow_mut() = Some(present));
    let handle = daemon::spawn(Options {
        socket: socket.clone(),
        config: config_path,
        blocks: blocks.to_path_buf(),
        enumerator: Box::new(enumerator),
        watch_lock: false,
        watch_hotplug: false,
        hyprland,
        vars: dir.join("state").join("gato").join("vars.json"),
        resolver: RESOLVER.with(|r| r.borrow_mut().take()),
        // Never the real `hyprctl`: a stub folder from `use_hyprctl`, or one with nothing in it.
        hyprctl_path: Some(
            HYPRCTL
                .with(|h| h.borrow_mut().take())
                .unwrap_or_else(|| dir.join("no-hyprctl").into_os_string()),
        ),
        path: PATH.with(|p| p.borrow_mut().take()),
    })
    .expect("daemon starts");
    (handle, socket, out.join(SERIAL), inputs)
}

thread_local! {
    /// The resolver the next daemon this thread starts uses (see [`use_resolver`]).
    static RESOLVER: std::cell::RefCell<Option<gato_deck::lan::Resolver>> =
        const { std::cell::RefCell::new(None) };
}

/// Make the next daemon this test thread starts look names up in `resolver` (never real DNS).
#[allow(dead_code)]
pub fn use_resolver(resolver: gato_deck::lan::Resolver) {
    RESOLVER.with(|r| *r.borrow_mut() = Some(resolver));
}

thread_local! {
    /// The `PATH` the next daemon this thread starts finds `hyprctl` on (see [`use_hyprctl`]).
    static HYPRCTL: std::cell::RefCell<Option<std::ffi::OsString>> =
        const { std::cell::RefCell::new(None) };
}

/// Make the next daemon this test thread starts send hotkeys to windows through the `hyprctl`
/// in `bin` (a stub).
#[allow(dead_code)]
pub fn use_hyprctl(bin: &Path) {
    HYPRCTL.with(|h| *h.borrow_mut() = Some(bin.as_os_str().to_os_string()));
}

thread_local! {
    /// The `PATH` (and `secret-tool` lookup) the next daemon this thread starts uses.
    static PATH: std::cell::RefCell<Option<std::ffi::OsString>> =
        const { std::cell::RefCell::new(None) };
}

/// Make the next daemon this test thread starts run programs from `path` and look `secret-tool`
/// up only there (put a fake one first; never the real keyring).
#[allow(dead_code)]
pub fn use_path(path: std::ffi::OsString) {
    PATH.with(|p| *p.borrow_mut() = Some(path));
}

thread_local! {
    /// The plug switch of the last fake deck this thread started (see [`unplug`]).
    static PRESENCE: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

/// Unplug (`false`) or plug back in (`true`) the fake deck of the daemon this test thread
/// started last. The daemon notices on its next scan (every 2 s in tests).
pub fn set_plugged(plugged: bool) {
    PRESENCE.with(|p| {
        p.borrow()
            .as_ref()
            .expect("a daemon started on this thread")
            .store(plugged, Ordering::SeqCst)
    });
}

/// A client connected to the daemon socket. Events are read on a thread and queued.
pub struct Client {
    stream: UnixStream,
    queue: Receiver<Value>,
    pending: Vec<Value>,
}

impl Client {
    pub fn connect(socket: &Path) -> Client {
        let deadline = Instant::now() + WAIT;
        let stream = loop {
            match UnixStream::connect(socket) {
                Ok(s) => break s,
                Err(e) if Instant::now() < deadline => {
                    let _ = e;
                    thread::sleep(Duration::from_millis(20));
                }
                Err(e) => panic!("connect {}: {e}", socket.display()),
            }
        };
        let reader = stream.try_clone().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(reader).lines() {
                let Ok(line) = line else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if tx.send(v).is_err() {
                        break;
                    }
                }
            }
        });
        Client {
            stream,
            queue: rx,
            pending: Vec::new(),
        }
    }

    /// Close the connection (both directions), as a client that quits would.
    pub fn close(self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    pub fn send(&mut self, line: &str) {
        self.stream.write_all(line.as_bytes()).unwrap();
        self.stream.write_all(b"\n").unwrap();
    }

    /// Wait for an event matching `pred`. Non-matching events stay queued for later calls.
    pub fn expect(&mut self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        if let Some(i) = self.pending.iter().position(&pred) {
            return self.pending.remove(i);
        }
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.queue.recv_timeout(left) {
                Ok(v) if pred(&v) => return v,
                Ok(v) => self.pending.push(v),
                Err(_) => panic!(
                    "timed out waiting for {what}; other events: {:?}",
                    self.pending
                ),
            }
        }
    }

    /// Wait until no event matches `pred` for `quiet` (used for "nothing is sent" checks).
    pub fn none_matching(&mut self, quiet: Duration, pred: impl Fn(&Value) -> bool) -> bool {
        let deadline = Instant::now() + quiet;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.queue.recv_timeout(left) {
                Ok(v) if pred(&v) => return false,
                Ok(v) => self.pending.push(v),
                Err(_) => break,
            }
        }
        true
    }
}

pub fn is_event(name: &'static str) -> impl Fn(&Value) -> bool {
    move |v: &Value| v["ev"] == name
}

pub fn deck_connected(v: &Value) -> bool {
    v["ev"] == "devices"
        && v["devices"].as_array().is_some_and(|d| {
            d.iter()
                .any(|x| x["serial"] == SERIAL && x["connected"] == true)
        })
}

/// Poll `cond` until it holds or the test times out.
pub fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

/// The `gato` command: the daemon binary run with `argv[0]` set to `gato`, in a sandbox where
/// `HOME`, `XDG_CONFIG_HOME` and `XDG_RUNTIME_DIR` are folders under `home` and `PATH` is `path`
/// (an empty string means no program is found). `GATO_TEST=1` is set.
pub fn gato_command(home: &Path, path: &str) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_gato-deck"));
    cmd.arg0("gato")
        .env_clear()
        .env("PATH", path)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        // The test hooks (GATO_TEST_SECRET_TOOL_PATH, a file:// GATO_GIT_BASE) count only with
        // GATO_TEST=1; a test about their refusal removes it.
        .env("GATO_TEST", "1");
    cmd
}

/// Run a `gato` command; returns (exit status, stdout, stderr).
pub fn run_gato(cmd: &mut std::process::Command) -> (i32, String, String) {
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}
