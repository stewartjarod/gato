//! The daemon: one event loop that owns the decks, the config, the client sockets and the
//! timers. Device I/O, action processes and state sources run on their own threads and report
//! back over one channel, so the loop itself never blocks on hardware or on a child process.
//!
//! Every configured control is resolved ([`crate::controls`]) and drawn with
//! [`render::control_visual`]; its state comes from the [`SourceHub`], which runs only the sources
//! of controls on the current page of a connected deck (asleep or not, as in v1).

use crate::actions::{self, Nav, Step, ACTION_TIMEOUT, SEQUENCE_TIMEOUT};
use crate::autopage::{AutoPage, FocusDebounce};
use crate::block::BlockStore;
use crate::config::{Action, ConfigStore, DeckCfg, HttpAction, HttpBody, ObsAction};
use crate::controls::{self, ControlError, ControlId, Controls};
use crate::device::{self, Availability, DevCmd, Enumerator, OpenError, RawInput};
use crate::gesture::{Fire, Gestures};
use crate::hotplug;
use crate::input::{self, InputEvent};
use crate::lock;
use crate::model::{kind_name, Layout};
use crate::protocol::{self, Op, PageTarget};
use crate::render::{self, KeyVisual, LiveOutcome, Palette, Renderer, SegmentVisual};
use crate::resolve::ResolvedControl;
use crate::server;
use crate::sources::art::{self, UrlIcons};
use crate::sources::http::HttpRequest;
use crate::sources::{hyprland, program, SourceHub, SourceKey};
use crate::template::{eval, parse_expr, render_str, Scope};
use crate::vars::{VarOp, Vars};
use elgato_streamdeck::info::Kind;
use image::RgbImage;
use notify::{Event as NotifyEvent, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Brightness of a deck that has no `brightness` in deck.json.
pub const DEFAULT_BRIGHTNESS: u8 = 70;
/// How often devices are scanned without udev events, or while a deck reports a problem.
const SCAN_EVERY: Duration = Duration::from_secs(2);
/// How often devices are scanned while udev events report hotplug (a safety net only).
const IDLE_SCAN_EVERY: Duration = Duration::from_secs(30);
/// A udev event is answered this much later, so one plug-in (several events) costs one scan.
const HOTPLUG_SETTLE: Duration = Duration::from_millis(300);
/// Loop granularity for timers and animations.
const TICK: Duration = Duration::from_millis(20);
/// How long the identify flash lasts.
const FLASH_FOR: Duration = Duration::from_millis(1500);
/// How long a key shows its error face after its `http` request failed.
const ERROR_FACE_FOR: Duration = Duration::from_millis(1500);
/// Longest an `http` request can count as in flight (a sequence is capped at 10 s).
const HTTP_BUSY_EXPIRY: Duration = Duration::from_secs(15);
/// deck.json is read this long after the last change, so an editor's write settles first.
const CONFIG_DEBOUNCE: Duration = Duration::from_millis(200);
/// Most native state keys a client may set (`state` op).
const MAX_STATE_KEYS: usize = 256;
/// Most bytes of native state in all (keys plus the JSON text of the values).
const MAX_STATE_BYTES: usize = 1024 * 1024;
/// Upper bound on repeats for one dial twist.
const MAX_TICKS: u8 = 20;

/// The stop signal (SIGTERM or SIGINT) caught by [`install_stop_signals`], or 0.
static STOP_SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn on_stop_signal(sig: libc::c_int) {
    // Only an atomic store: async-signal-safe.
    STOP_SIGNAL.store(sig, std::sync::atomic::Ordering::SeqCst);
}

/// Catch SIGTERM and SIGINT (a service stop, Ctrl-C) for the daemon process. The loop then
/// writes pending variables and ends the process by the same signal, exactly as it ended
/// before: nothing else of the shutdown changes (no brightness change, no other clean-up).
/// The catch is one-shot (`SA_RESETHAND`: the kernel puts the default action back as the
/// handler starts), so a second signal ends a daemon wedged after the first.
pub fn install_stop_signals() {
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: a zeroed sigaction with an empty mask and a handler that only stores an atomic.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_stop_signal as extern "C" fn(libc::c_int) as usize;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_RESTART | libc::SA_RESETHAND;
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}

/// End the process by `sig` with its default action, as if it had never been caught.
fn end_by_signal(sig: i32) -> ! {
    // SAFETY: restoring the default action and raising the signal the process received.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
    std::process::exit(128 + sig)
}

/// Everything that reaches the event loop.
pub enum Ev {
    ClientConnected(u64, server::ClientTx),
    /// A line from a client; the ticket lets its reader read on once the line is handled.
    ClientLine(u64, String, server::Ticket),
    ClientGone(u64),
    DeviceInput {
        serial: String,
        gen: u64,
        input: RawInput,
    },
    DeviceGone {
        serial: String,
        gen: u64,
        error: String,
    },
    ConfigChanged,
    /// A `block.json` or a block folder changed. `root`: the blocks folder itself went away or
    /// was replaced, so its watch is dead.
    BlocksChanged {
        root: bool,
    },
    /// A key's action ended: refresh that key's source so a toggle shows its new state now.
    ActionDone(SourceKey),
    /// A sequence's page or back step, applied here rather than on its worker thread.
    Nav {
        serial: String,
        nav: Nav,
    },
    /// A shared state source reported (from `sources::SourceHub`).
    Source {
        key: SourceKey,
        outcome: LiveOutcome,
    },
    Locked(bool),
    /// The focused window's class changed (Hyprland `activewindow`; empty: no window).
    Focus {
        class: String,
    },
    /// udev reported a hidraw device added, removed or changed.
    Hotplug,
    /// The udev listener failed: go back to scanning every 2 s.
    HotplugStopped,
    /// A `url:` key icon download ended (cached or failed): redraw.
    IconFetched,
    Shutdown,
}

/// Daemon start-up options.
pub struct Options {
    pub socket: PathBuf,
    pub config: PathBuf,
    /// The blocks folder (`paths::blocks_dir()` in production).
    pub blocks: PathBuf,
    pub enumerator: Box<dyn Enumerator>,
    /// Poll Hyprland and `hyprlock` for the screen lock.
    pub watch_lock: bool,
    /// Learn about plugged decks from udev events and scan rarely, instead of every 2 s.
    pub watch_hotplug: bool,
    /// The Hyprland event socket, for auto page switching and `hyprland` sources. `None`: both off.
    pub hyprland: Option<hyprland::Config>,
    /// Where daemon variables persist (`paths::vars_path()` in production).
    pub vars: PathBuf,
    /// Looks up `.local` names for `http` sources and actions; `None` is the system resolver
    /// (tests pass a fixed table, never real DNS).
    pub resolver: Option<crate::lan::Resolver>,
    /// The `PATH` `hyprctl` is found on for hotkeys sent to a window; `None` is the daemon's own
    /// `PATH` (tests pass a folder with a stub, so the real one is never run).
    pub hyprctl_path: Option<std::ffi::OsString>,
    /// The `PATH` sources and actions run their programs from, which is also the only place
    /// `secret-tool` is looked for; `None` is the daemon's own `PATH` with the system
    /// `secret-tool` (tests put a fake `secret-tool` first, so the real keyring is never read).
    pub path: Option<std::ffi::OsString>,
}

/// A running daemon. Dropping it does not stop the daemon; call [`Handle::stop`] or [`Handle::wait`].
pub struct Handle {
    pub socket: PathBuf,
    events: Sender<Ev>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Handle {
    /// Ask the loop to stop and wait for it.
    pub fn stop(mut self) {
        let _ = self.events.send(Ev::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    /// Tell the daemon the screen is locked or unlocked, as the lock watcher would (tests).
    #[doc(hidden)]
    pub fn set_locked(&self, locked: bool) {
        let _ = self.events.send(Ev::Locked(locked));
    }

    /// Block until the daemon stops (it stops only on `Shutdown` or a fatal error).
    pub fn wait(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Bind the socket and start the daemon's threads.
pub fn spawn(opts: Options) -> io::Result<Handle> {
    let listener = server::bind(&opts.socket)?;
    let (tx, rx) = mpsc::channel::<Ev>();
    {
        let tx = tx.clone();
        thread::spawn(move || server::accept_loop(listener, tx));
    }
    if opts.watch_lock {
        lock::spawn(tx.clone());
    }
    let hotplug = opts.watch_hotplug && hotplug::spawn(tx.clone());
    let watcher = watch_config(&opts.config, tx.clone());
    let blocks_watcher = watch_blocks(&opts.blocks, tx.clone());
    let socket = opts.socket.clone();
    let mut hub = match opts.path {
        Some(path) => SourceHub::with_path(tx.clone(), path),
        None => SourceHub::new(tx.clone()),
    };
    if let Some(r) = opts.resolver {
        hub.set_resolver(r);
    }
    if let Some(cfg) = opts.hyprland {
        hub.set_hyprland(hyprland::Monitor::start(cfg, tx.clone()));
    }
    let url_icons = {
        let tx = tx.clone();
        UrlIcons::new(
            art::default_dir(),
            hub.base_path().to_os_string(),
            Arc::new(move || {
                let _ = tx.send(Ev::IconFetched);
            }),
        )
    };
    let mut daemon = Daemon {
        hyprctl_path: opts
            .hyprctl_path
            .unwrap_or_else(|| std::env::var_os("PATH").unwrap_or_default()),
        url_icons,
        vars: Vars::load(opts.vars),
        var_error: None,
        key_errors: HashMap::new(),
        http_busy: HashMap::new(),
        next_claim: 1,
        http_busy_logged: HashSet::new(),
        background_over: BTreeSet::new(),
        redraw_due: BTreeSet::new(),
        tx: tx.clone(),
        rx,
        enumerator: opts.enumerator,
        config: ConfigStore::new(opts.config),
        watcher,
        config_due: None,
        blocks: BlockStore::load(&opts.blocks),
        blocks_dir: opts.blocks,
        blocks_watcher,
        blocks_due: None,
        blocks_stamp_check: Instant::now() + SCAN_EVERY,
        controls: Controls::default(),
        gestures: HashMap::new(),
        hub,
        outcomes: HashMap::new(),
        wanted: HashMap::new(),
        sources_dirty: true,
        theme: Palette::default(),
        palette: Palette::default().for_keys(),
        renderer: Renderer::new(),
        states: BTreeMap::new(),
        state_bytes: 0,
        decks: BTreeMap::new(),
        known: BTreeMap::new(),
        device_errors: BTreeMap::new(),
        clients: BTreeMap::new(),
        locked: false,
        focus: None,
        focus_debounce: FocusDebounce::default(),
        hotplug,
        next_scan: Instant::now(),
        next_gen: 1,
        config_stamp_check: Instant::now() + SCAN_EVERY,
    };
    if let Err(msg) = daemon.config.reload() {
        log::warn!("{msg}");
    }
    daemon.re_resolve();
    let thread = thread::spawn(move || {
        daemon.run();
        // Dropping the daemon drops the source hub, which kills every poll and stream child
        // before `Handle::stop` returns.
        drop(daemon);
        let _ = std::fs::remove_file(&socket);
    });
    Ok(Handle {
        socket: opts.socket,
        events: tx,
        thread: Some(thread),
    })
}

/// Watch the config's directory for changes to the config file. Returns `None` when the
/// directory does not exist yet; the loop then polls the file instead.
fn watch_config(path: &Path, tx: Sender<Ev>) -> Option<RecommendedWatcher> {
    let dir = path.parent()?.to_path_buf();
    let name = path.file_name()?.to_os_string();
    if !dir.is_dir() {
        return None;
    }
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<NotifyEvent>| {
        if let Ok(ev) = res {
            // Only real changes: reading the file (our own reload) raises Access events, which
            // would otherwise trigger another reload in a loop.
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                return;
            }
            if ev
                .paths
                .iter()
                .any(|p| p.file_name() == Some(name.as_os_str()))
            {
                let _ = tx.send(Ev::ConfigChanged);
            }
        }
    })
    .ok()?;
    watcher.watch(&dir, RecursiveMode::NonRecursive).ok()?;
    Some(watcher)
}

/// Whether a watch event under the blocks folder `dir` calls for a reload: a change to a
/// `block.json`, or a block folder created, removed or renamed (depth 1). Other files a block
/// writes into its folder (a cache, a state file) do not. `Some(true)` when the folder itself was
/// removed or renamed.
fn blocks_event(dir: &Path, ev: &NotifyEvent) -> Option<bool> {
    use notify::EventKind;
    // Our own reads of block.json raise Access events; only real changes count.
    if matches!(ev.kind, EventKind::Access(_)) {
        return None;
    }
    let root = ev.paths.iter().any(|p| p == dir)
        && matches!(
            ev.kind,
            EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_))
        );
    let relevant = ev.paths.iter().any(|p| {
        p == dir || p.parent() == Some(dir) || p.file_name().is_some_and(|n| n == "block.json")
    });
    (root || relevant).then_some(root)
}

/// Watch the blocks folder, recursively, for changes. Returns `None` when it does not exist yet;
/// the loop then polls it instead.
fn watch_blocks(dir: &Path, tx: Sender<Ev>) -> Option<RecommendedWatcher> {
    if !dir.is_dir() {
        return None;
    }
    let root = dir.to_path_buf();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<NotifyEvent>| {
        if let Some(gone) = res.ok().and_then(|ev| blocks_event(&root, &ev)) {
            let _ = tx.send(Ev::BlocksChanged { root: gone });
        }
    })
    .ok()?;
    watcher.watch(dir, RecursiveMode::Recursive).ok()?;
    Some(watcher)
}

/// Per-key drawing state.
#[derive(Default)]
struct KeySlot {
    drawn: Option<KeyVisual>,
    frames: Vec<(RgbImage, Duration)>,
    frame: usize,
    next: Option<Instant>,
}

/// Why a deck is dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sleep {
    /// `sleepAfterMin` elapsed. The first press wakes the deck and is swallowed.
    Idle,
    /// The `sleep` op. Behaves like Idle.
    Manual,
    /// The screen is locked. Presses do nothing until unlock.
    Lock,
}

/// A connected deck.
struct Deck {
    serial: String,
    gen: u64,
    layout: Layout,
    cmd: Sender<DevCmd>,
    page: usize,
    /// The page shown before the last page change, for `back`.
    previous_page: Option<usize>,
    brightness: u8,
    sleep: Option<Sleep>,
    last_input: Instant,
    keys: Vec<KeySlot>,
    strip: Option<Vec<SegmentVisual>>,
    info: Option<String>,
    flash_until: Option<Instant>,
    /// Presses that woke the deck; their releases are swallowed too.
    swallowed: Vec<(&'static str, u8)>,
    autopage: AutoPage,
}

impl Deck {
    fn send(&self, cmd: DevCmd) {
        let _ = self.cmd.send(cmd);
    }

    fn invalidate(&mut self) {
        for slot in &mut self.keys {
            slot.drawn = None;
            slot.frames.clear();
            slot.next = None;
        }
        self.strip = None;
        self.info = None;
    }
}

/// What a command or hotkey from a v2 document is rendered against: the control's inputs (secrets
/// blanked) and its current state.
struct TemplateCtx {
    input: BTreeMap<String, Value>,
    state: Value,
}

/// What an action runs for: its control, the input that fired it and, in a v2 document, the
/// template context.
struct ActCx {
    id: ControlId,
    /// `press`, `hold`, `cw`, …: the argument a block action passes its script.
    input: &'static str,
    /// Dial turn count, passed to a block action's script.
    ticks: Option<u8>,
    tpl: Option<TemplateCtx>,
}

struct Daemon {
    tx: Sender<Ev>,
    rx: Receiver<Ev>,
    enumerator: Box<dyn Enumerator>,
    config: ConfigStore,
    watcher: Option<RecommendedWatcher>,
    config_due: Option<Instant>,
    blocks: BlockStore,
    blocks_dir: PathBuf,
    blocks_watcher: Option<RecommendedWatcher>,
    blocks_due: Option<Instant>,
    /// When the blocks folder is polled instead of watched.
    blocks_stamp_check: Instant,
    /// Every configured control, resolved against the last good config and the blocks.
    controls: Controls,
    /// Keys with a gesture in progress, by (serial, page, key). Small: only keys held down or
    /// waiting out a double-press window.
    gestures: HashMap<(String, usize, u8), Gestures>,
    hub: SourceHub,
    /// `url:` key icons: the art cache, downloads in the background.
    url_icons: UrlIcons,
    /// Daemon variables (`var` state, `set`/`toggle`/`add` actions, the `var` op).
    vars: Vars,
    /// The `PATH` `hyprctl` is found on for hotkeys sent to a window.
    hyprctl_path: std::ffi::OsString,
    /// The last refused variable change, logged once until the message changes.
    var_error: Option<String>,
    /// Keys showing their error face (a failed `http` request) until the given time.
    key_errors: HashMap<ControlId, Instant>,
    /// Controls with requests (`http`, `obs`, window hotkey) in flight: the claim's number and
    /// a safety expiry. A press meanwhile sends nothing; a reload clears them all.
    http_busy: HashMap<ControlId, (u64, Instant)>,
    /// The number the next claim gets.
    next_claim: u64,
    /// Controls whose dropped press was logged since their request began (one line each).
    http_busy_logged: HashSet<ControlId>,
    /// Background sources over the cap, logged once each time the list changes.
    background_over: BTreeSet<SourceKey>,
    /// Decks to redraw at the end of this tick (variable changes).
    redraw_due: BTreeSet<String>,
    /// The latest result of each source, kept across page flips and sleep so a key shows its
    /// last value until the source reports again.
    outcomes: HashMap<SourceKey, LiveOutcome>,
    /// Sources wanted now, with the decks that show them.
    wanted: HashMap<SourceKey, BTreeSet<String>>,
    /// The wanted set must be recomputed (page, deck, config or blocks change).
    sources_dirty: bool,
    /// The palette as the shell pushed it; partial `theme` ops apply on top of this.
    theme: Palette,
    /// `theme` made fit for keys (always a dark base). Everything draws with this.
    palette: Palette,
    renderer: Renderer,
    states: BTreeMap<String, Value>,
    /// Size of `states` (keys plus JSON text of the values), kept under [`MAX_STATE_BYTES`].
    state_bytes: usize,
    decks: BTreeMap<String, Deck>,
    /// Decks seen this session that are unplugged now, with their model.
    known: BTreeMap<String, Kind>,
    /// Current error per device serial (code, message). Sent once when it appears, replayed to new clients.
    device_errors: BTreeMap<String, (String, String)>,
    clients: BTreeMap<u64, server::ClientTx>,
    locked: bool,
    /// The focused window's class, once settled; `None` before the first focus event.
    focus: Option<String>,
    focus_debounce: FocusDebounce,
    /// udev events report hotplug, so the scan is only a slow safety net.
    hotplug: bool,
    next_scan: Instant,
    next_gen: u64,
    /// When the config file is polled instead of watched.
    config_stamp_check: Instant,
}

impl Daemon {
    fn run(&mut self) {
        loop {
            match self.rx.recv_timeout(TICK) {
                Ok(Ev::Shutdown) => break,
                Ok(ev) => self.handle_event(ev),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.on_tick();
        }
        self.vars.flush();
        for deck in self.decks.values() {
            let _ = deck.cmd.send(DevCmd::Brightness(0));
        }
        log::info!("gato-deck stopped");
    }

    fn on_tick(&mut self) {
        let sig = STOP_SIGNAL.load(std::sync::atomic::Ordering::SeqCst);
        if sig != 0 {
            self.vars.flush();
            end_by_signal(sig);
        }
        let now = Instant::now();
        if self.config_due.is_some_and(|t| now >= t) {
            self.reload_config();
        }
        if self.watcher.is_none() && now >= self.config_stamp_check {
            self.config_stamp_check = now + SCAN_EVERY;
            if self.config.changed_on_disk() {
                self.reload_config();
            }
        }
        if self.blocks_due.is_some_and(|t| now >= t) {
            self.reload_blocks();
        }
        if self.blocks_watcher.is_none() && now >= self.blocks_stamp_check {
            self.blocks_stamp_check = now + SCAN_EVERY;
            if self.blocks.changed_on_disk() {
                self.reload_blocks();
            }
        }
        if now >= self.next_scan {
            self.scan_devices();
            self.next_scan = now + scan_interval(self.hotplug, !self.device_errors.is_empty());
        }
        self.tick_flash(now);
        self.tick_key_errors(now);
        self.tick_idle(now);
        self.tick_animations(now);
        if !self.gestures.is_empty() {
            self.tick_gestures(now);
        }
        if let Some(class) = self.focus_debounce.due(now) {
            self.apply_focus(class);
        }
        if self.sources_dirty {
            self.update_wanted();
        }
        self.hub.tick(now);
        if !self.redraw_due.is_empty() {
            for serial in std::mem::take(&mut self.redraw_due) {
                self.redraw_deck(&serial);
            }
        }
        self.vars.flush_due(now);
    }

    fn handle_event(&mut self, ev: Ev) {
        match ev {
            Ev::Shutdown => {}
            Ev::ClientConnected(id, tx) => {
                self.clients.insert(id, tx);
                self.send_to(id, protocol::ev_hello());
                self.send_devices(Some(id));
                if let Some(msg) = self.config.error().map(str::to_string) {
                    self.send_to(id, protocol::ev_error("config", &msg));
                }
                let errors: Vec<String> = self
                    .device_errors
                    .iter()
                    .map(|(serial, (code, msg))| protocol::ev_error_for(serial, code, msg))
                    .collect();
                for line in errors {
                    self.send_to(id, line);
                }
                let block_errors: Vec<String> = self
                    .controls
                    .errors
                    .iter()
                    .map(|(cid, e)| block_error_line(cid, e))
                    .collect();
                for line in block_errors {
                    self.send_to(id, line);
                }
            }
            // `_ticket` lives to the end of the arm: the reader reads on once this line is done.
            Ev::ClientLine(id, line, _ticket) => match protocol::parse_op(&line) {
                Ok(op) => self.handle_op(op, Some(id)),
                Err(e) => self.send_to(id, protocol::ev_error(e.code, &e.message)),
            },
            Ev::ClientGone(id) => {
                self.clients.remove(&id);
            }
            Ev::DeviceInput { serial, gen, input } => {
                if self.decks.get(&serial).is_some_and(|d| d.gen == gen) {
                    self.handle_input(&serial, input);
                }
            }
            Ev::DeviceGone { serial, gen, error } => {
                if self.decks.get(&serial).is_some_and(|d| d.gen == gen) {
                    log::info!("deck disconnected: {error}");
                    self.drop_deck(&serial);
                }
            }
            Ev::ConfigChanged => self.config_due = Some(Instant::now() + CONFIG_DEBOUNCE),
            Ev::BlocksChanged { root } => {
                if root {
                    // The watch went with the folder: poll until it is back, then watch again.
                    self.blocks_watcher = None;
                }
                self.blocks_due = Some(Instant::now() + CONFIG_DEBOUNCE);
            }
            Ev::Hotplug => self.next_scan = self.next_scan.min(Instant::now() + HOTPLUG_SETTLE),
            Ev::HotplugStopped => {
                self.hotplug = false;
                self.next_scan = Instant::now();
            }
            Ev::ActionDone(key) => self.hub.refresh(&key),
            Ev::IconFetched => self.redraw_all(),
            Ev::Nav { serial, nav } => match nav {
                Nav::To(target) => self.change_page(&serial, target),
                Nav::Back => self.go_back(&serial),
                Nav::Var(op) => self.key_var(&serial, &op),
                Nav::RequestDone {
                    control,
                    claim,
                    failed,
                } => {
                    // Only the end of the claim the control holds now: a request sent before a
                    // reload (or under an expired claim) changes nothing.
                    if self.http_busy.get(&control).map(|c| c.0) != Some(claim) {
                        return;
                    }
                    self.http_busy.remove(&control);
                    self.http_busy_logged.remove(&control);
                    if failed {
                        self.show_key_error(control);
                    }
                }
            },
            Ev::Source { key, outcome } => {
                // A stopped source can still deliver one late result: drop it.
                let Some(serials) = self.wanted.get(&key) else {
                    return;
                };
                let serials: Vec<String> = serials.iter().cloned().collect();
                if let LiveOutcome::Failed(msg) = &outcome {
                    if log_failure(self.outcomes.get(&key), &outcome) {
                        let what = self.controls.labels.get(&key).map_or("?", String::as_str);
                        log::warn!("source of {what} failed: {msg}");
                    }
                }
                self.outcomes.insert(key, outcome);
                for serial in serials {
                    self.redraw_deck(&serial);
                }
            }
            Ev::Focus { class } => self.focus_debounce.push(class, Instant::now()),
            Ev::Locked(now) => {
                self.locked = now;
                let serials: Vec<String> = self.decks.keys().cloned().collect();
                for serial in serials {
                    if now {
                        self.sleep_deck(&serial, Sleep::Lock);
                    } else if self
                        .decks
                        .get(&serial)
                        .is_some_and(|d| d.sleep == Some(Sleep::Lock))
                    {
                        self.wake_deck(&serial);
                    }
                }
            }
        }
    }

    fn handle_op(&mut self, op: Op, reply: Option<u64>) {
        match op {
            Op::Hello { .. } => {
                if let Some(id) = reply {
                    self.send_to(id, protocol::ev_hello());
                }
            }
            Op::Devices => self.send_devices(reply),
            Op::Palette => {
                if let Some(id) = reply {
                    self.send_to(id, protocol::ev_palette(&self.palette));
                }
            }
            Op::Page { serial, target } => {
                if !self.decks.contains_key(&serial) {
                    self.reply_error(
                        reply,
                        Some(&serial),
                        "bad-request",
                        "that deck is not connected",
                    );
                    return;
                }
                self.change_page(&serial, target);
            }
            Op::Brightness { serial, pct } => {
                let targets: Vec<String> = match serial {
                    Some(s) => vec![s],
                    None => self.decks.keys().cloned().collect(),
                };
                for serial in targets {
                    if let Some(deck) = self.decks.get_mut(&serial) {
                        deck.brightness = pct;
                        if deck.sleep.is_none() {
                            deck.send(DevCmd::Brightness(pct));
                        }
                    }
                }
            }
            Op::State { key, value } => {
                let size = |k: &str, v: &Value| k.len() + v.to_string().len();
                let old = self.states.get(&key).map_or(0, |v| size(&key, v));
                let new = size(&key, &value);
                if old == 0 && self.states.len() >= MAX_STATE_KEYS {
                    let msg = format!("state: at most {MAX_STATE_KEYS} keys");
                    self.reply_error(reply, None, "bad-request", &msg);
                } else if self.state_bytes - old + new > MAX_STATE_BYTES {
                    self.reply_error(reply, None, "bad-request", "state: over 1 MiB in all");
                } else {
                    self.state_bytes = self.state_bytes - old + new;
                    self.states.insert(key, value);
                    self.redraw_all();
                }
            }
            Op::Var(req) => self.var_op(req, reply),
            Op::Theme { palette } => match self.theme.with_overrides(&palette) {
                Ok(p) => {
                    self.theme = p;
                    self.palette = p.for_keys();
                    for deck in self.decks.values_mut() {
                        deck.invalidate();
                    }
                    self.redraw_all();
                }
                Err(msg) => self.reply_error(reply, None, "bad-request", &msg),
            },
            Op::Sleep => {
                let serials: Vec<String> = self.decks.keys().cloned().collect();
                for serial in serials {
                    self.sleep_deck(&serial, Sleep::Manual);
                }
            }
            Op::Wake => {
                let serials: Vec<String> = self.decks.keys().cloned().collect();
                for serial in serials {
                    self.wake_deck(&serial);
                }
            }
            Op::Reload => self.reload_config(),
            Op::Press {
                serial,
                control,
                index,
            } => self.press_control(reply, &serial, &control, index),
            Op::Identify { serial } => {
                if let Some(deck) = self.decks.get_mut(&serial) {
                    deck.flash_until = Some(Instant::now() + FLASH_FOR);
                    deck.invalidate();
                    self.redraw_deck(&serial);
                } else {
                    self.reply_error(
                        reply,
                        Some(&serial),
                        "bad-request",
                        "that deck is not connected",
                    );
                }
            }
        }
    }

    fn reply_error(&mut self, reply: Option<u64>, serial: Option<&str>, code: &str, message: &str) {
        let line = match serial {
            Some(s) => protocol::ev_error_for(s, code, message),
            None => protocol::ev_error(code, message),
        };
        match reply {
            Some(id) => self.send_to(id, line),
            None => self.broadcast(line),
        }
    }

    // ----- clients -------------------------------------------------------------------------

    fn send_to(&mut self, id: u64, line: String) {
        if let Some(tx) = self.clients.get(&id) {
            if !tx.send(line) {
                self.clients.remove(&id);
            }
        }
    }

    fn broadcast(&mut self, line: String) {
        self.clients.retain(|_, tx| tx.send(line.clone()));
    }

    fn send_devices(&mut self, reply: Option<u64>) {
        let line = protocol::ev_devices(self.devices_json());
        match reply {
            Some(id) => self.send_to(id, line),
            None => self.broadcast(line),
        }
    }

    fn devices_json(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for deck in self.decks.values() {
            out.push(self.deck_json(
                &deck.serial,
                deck.layout,
                true,
                deck.page,
                deck.sleep.is_some(),
                deck.autopage.source(),
            ));
        }
        for (serial, kind) in &self.known {
            if !self.decks.contains_key(serial) {
                out.push(self.deck_json(serial, Layout::of(*kind), false, 0, false, "manual"));
            }
        }
        out
    }

    fn deck_json(
        &self,
        serial: &str,
        layout: Layout,
        connected: bool,
        page: usize,
        sleeping: bool,
        page_source: &str,
    ) -> Value {
        let cfg = self.deck_cfg(serial);
        let strip = match layout.strip {
            Some(s) => json!({"segments": s.segments, "w": s.w, "h": s.h}),
            None => Value::Null,
        };
        json!({
            "serial": serial,
            "kind": kind_name(layout.kind),
            "keys": layout.keys,
            "cols": layout.cols,
            "rows": layout.rows,
            "dials": layout.dials,
            "strip": strip,
            "pedals": layout.pedals,
            "page": page,
            "connected": connected,
            "name": cfg.and_then(|c| c.name.clone()),
            "pages": self.page_count(serial),
            "brightness": self.decks.get(serial).map(|d| d.brightness).unwrap_or(DEFAULT_BRIGHTNESS),
            "sleeping": sleeping,
            "pageSource": page_source,
        })
    }

    // ----- config --------------------------------------------------------------------------

    fn deck_cfg(&self, serial: &str) -> Option<&DeckCfg> {
        self.config.current().and_then(|f| f.decks.get(serial))
    }

    fn page_count(&self, serial: &str) -> usize {
        self.deck_cfg(serial)
            .map(|d| d.pages.len().max(1))
            .unwrap_or(1)
    }

    fn reload_config(&mut self) {
        self.config_due = None;
        if let Err(msg) = self.config.reload() {
            log::warn!("{msg}");
            self.broadcast(protocol::ev_error("config", &msg));
            return;
        }
        let before: HashSet<SourceKey> = self.wanted.keys().cloned().collect();
        // Error faces and request claims belong to the controls as they were; a new config
        // starts clean (a request still in flight then ends without effect).
        self.key_errors.clear();
        self.http_busy.clear();
        self.http_busy_logged.clear();
        self.re_resolve();
        self.update_wanted();
        // Sources still wanted keep running; run them now, as a fresh config always did.
        for key in before.iter().filter(|k| self.wanted.contains_key(*k)) {
            self.hub.refresh(key);
        }
        let serials: Vec<String> = self.decks.keys().cloned().collect();
        for serial in serials {
            let count = self.page_count(&serial);
            let brightness = self
                .deck_cfg(&serial)
                .and_then(|d| d.brightness)
                .map(|b| b.min(100) as u8)
                .unwrap_or(DEFAULT_BRIGHTNESS);
            if let Some(deck) = self.decks.get_mut(&serial) {
                if deck.page >= count {
                    deck.page = 0;
                }
                deck.autopage.clamp(count);
                if deck.brightness != brightness {
                    deck.brightness = brightness;
                    if deck.sleep.is_none() {
                        deck.send(DevCmd::Brightness(brightness));
                    }
                }
                deck.invalidate();
            }
        }
        // Follow the focus with the new `apps` lists (a hand pick stays). This also sets the
        // source right for a page reset to 0 above.
        let serials: Vec<String> = self.decks.keys().cloned().collect();
        for serial in serials {
            let pages = self.page_apps(&serial);
            if let Some(next) = self
                .decks
                .get_mut(&serial)
                .and_then(|d| d.autopage.reapply(&pages))
            {
                self.move_to(&serial, next);
            }
        }
        // A page past the new end went back to 0.
        self.sources_dirty = true;
        self.redraw_all();
        self.send_devices(None);
    }

    fn reload_blocks(&mut self) {
        self.blocks_due = None;
        self.blocks = BlockStore::load(&self.blocks_dir);
        if self.blocks_watcher.is_none() {
            self.blocks_watcher = watch_blocks(&self.blocks_dir, self.tx.clone());
        }
        self.re_resolve();
        self.redraw_all();
    }

    /// Resolve every control again (config or blocks changed) and report changed errors.
    fn re_resolve(&mut self) {
        let next = controls::resolve_file(self.config.current(), &self.blocks);
        // Pending gestures belong to controls that may have changed.
        self.gestures.clear();
        let changed: Vec<String> = next
            .errors
            .iter()
            .filter(|(id, e)| self.controls.errors.get(*id) != Some(*e))
            .map(|(id, e)| {
                log::warn!("deck {} {} {}: {}", id.0, id.2, id.3, e.message);
                block_error_line(id, e)
            })
            .collect();
        self.controls = next;
        self.outcomes
            .retain(|k, _| self.controls.specs.contains_key(k));
        self.sources_dirty = true;
        for line in changed {
            self.broadcast(line);
        }
    }

    /// Tell the hub which sources are wanted: those of controls on the current page of a
    /// connected deck, plus up to [`controls::MAX_BACKGROUND`] `background` ones on its other
    /// pages. A sleeping deck keeps its sources running, as v1 did, so it wakes to fresh values.
    fn update_wanted(&mut self) {
        self.sources_dirty = false;
        let shown: BTreeMap<String, usize> = self
            .decks
            .values()
            .map(|d| (d.serial.clone(), d.page))
            .collect();
        let controls::Wanted {
            sources: wanted,
            over_cap,
        } = self.controls.wanted(&shown);
        if over_cap != self.background_over {
            if !over_cap.is_empty() {
                let names: BTreeSet<&str> = over_cap
                    .iter()
                    .map(|k| self.controls.labels.get(k).map_or("?", String::as_str))
                    .collect();
                log::warn!(
                    "{} background source(s) over the cap of {} run only while shown: {}",
                    over_cap.len(),
                    controls::MAX_BACKGROUND,
                    names.into_iter().collect::<Vec<_>>().join(", ")
                );
            }
            self.background_over = over_cap;
        }
        let specs = wanted
            .keys()
            .filter_map(|k| Some((k.clone(), self.controls.specs.get(k)?.clone())))
            .collect();
        self.hub.want(wanted.keys().cloned().collect(), specs);
        // A stream wanted again within its stop grace kept running and may have reported while
        // its results were ignored here: take its latest from the hub.
        let mut redraw = BTreeSet::new();
        for (key, serials) in wanted.iter().filter(|(k, _)| !self.wanted.contains_key(*k)) {
            if let Some(outcome) = self.hub.last(key) {
                self.outcomes.insert(key.clone(), outcome.clone());
                redraw.extend(serials.iter().cloned());
            }
        }
        self.wanted = wanted;
        for serial in redraw {
            self.redraw_deck(&serial);
        }
    }

    /// A control's latest source result and its state for templates: the JSON its source
    /// printed, or `{"value": states[key]}` for a `gato` control.
    fn control_state(&self, id: &ControlId) -> (Option<&LiveOutcome>, Option<Value>) {
        if let Some(key) = self.controls.sources.get(id) {
            let live = self.outcomes.get(key);
            let state = match live {
                Some(LiveOutcome::Ok(r)) => r.data.clone(),
                _ => None,
            };
            return (live, state);
        }
        if let Some(key) = self.controls.gato.get(id) {
            let value = self.states.get(key).cloned().unwrap_or(Value::Null);
            return (None, Some(json!({ "value": value })));
        }
        if let Some(name) = self.controls.vars.get(id) {
            let value = self.vars.get(name).cloned().unwrap_or(Value::Null);
            return (None, Some(json!({ "value": value })));
        }
        (None, None)
    }

    // ----- variables -----------------------------------------------------------------------

    /// The `var` op: read or change variables over the socket.
    fn var_op(&mut self, req: protocol::VarRequest, reply: Option<u64>) {
        use protocol::VarRequest;
        let result = match req {
            VarRequest::Get { name } => crate::vars::check_name(&name).map(|()| {
                let value = self.vars.get(&name).cloned();
                if let Some(id) = reply {
                    self.send_to(id, protocol::ev_var(&name, value.as_ref()));
                }
            }),
            VarRequest::List => {
                if let Some(id) = reply {
                    let line = protocol::ev_vars(self.vars.all());
                    self.send_to(id, line);
                }
                Ok(())
            }
            VarRequest::Set { name, value } => {
                let op = VarOp::Set { name, value };
                self.vars.apply(&op).map(|changed| {
                    if changed {
                        self.var_changed(op.name());
                    }
                })
            }
            VarRequest::Unset { name } => self.vars.unset(&name).map(|changed| {
                if changed {
                    self.var_changed(&name);
                }
            }),
        };
        if let Err(msg) = result {
            self.reply_error(reply, None, "bad-request", &msg);
        }
    }

    /// Apply a variable change a deck action made. A refusal (bad name, wrong type, over a
    /// cap) stores nothing (see [`Self::key_var_refused`]).
    fn key_var(&mut self, serial: &str, op: &VarOp) {
        match self.vars.apply(op) {
            Ok(changed) => {
                self.var_error = None;
                if changed {
                    self.var_changed(op.name());
                }
            }
            Err(msg) => self.key_var_refused(serial, msg),
        }
    }

    /// Mark the decks that show a control reading variable `name` for a redraw on this tick
    /// (a storm of changes costs one redraw per deck per tick).
    fn var_changed(&mut self, name: &str) {
        let serials: BTreeSet<String> = self
            .controls
            .vars
            .iter()
            .filter(|(id, n)| {
                n.as_str() == name && self.decks.get(&id.0).is_some_and(|d| d.page == id.1)
            })
            .map(|(id, _)| id.0.clone())
            .collect();
        self.redraw_due.extend(serials);
    }

    /// The change a variable action makes: its `var` rendered with the control's inputs (never
    /// its state), `add` multiplied by the dial's ticks. `Err` when the name is not valid.
    fn var_action(&self, action: &Action, cx: &ActCx, repeat: u8) -> Option<Result<VarOp, String>> {
        // The control's inputs as written, so a secret input is recognised and refused.
        let none = BTreeMap::new();
        let inputs = match self.controls.resolved.get(&cx.id) {
            Some(Ok(rc)) => &rc.inputs,
            _ => &none,
        };
        let name = |var: &str| crate::vars::render_name(var, inputs);
        Some(match action {
            Action::Set { var, value } => name(var).map(|name| VarOp::Set {
                name,
                value: value.clone(),
            }),
            Action::ToggleVar { var } => name(var).map(|name| VarOp::Toggle { name }),
            Action::Add { var, by } => name(var).and_then(|name| {
                let by = if repeat > 1 {
                    let times = serde_json::Number::from(repeat);
                    crate::vars::mul_number(by, &times)
                        .ok_or_else(|| format!("var '{name}' would not be a finite number"))?
                } else {
                    by.clone()
                };
                Ok(VarOp::Add { name, by })
            }),
            _ => return None,
        })
    }

    // ----- devices -------------------------------------------------------------------------

    fn scan_devices(&mut self) {
        let found = self.enumerator.scan();
        let present: HashSet<String> = found.iter().map(|f| f.serial.clone()).collect();
        let gone: Vec<String> = self
            .decks
            .keys()
            .filter(|s| !present.contains(*s))
            .cloned()
            .collect();
        for serial in gone {
            self.drop_deck(&serial);
        }
        for f in found {
            if self.decks.contains_key(&f.serial) {
                continue;
            }
            match f.availability {
                Availability::Busy => self.report(
                    &f.serial,
                    "busy",
                    "another process holds this deck (streamdeck-ui?); stop it to take over",
                ),
                Availability::Permission => self.report(
                    &f.serial,
                    "permission",
                    "no permission to open this deck; install the udev rule",
                ),
                Availability::NoHid => self.report(
                    &f.serial,
                    "nohid",
                    "the deck has no HID node; replug it, or stop the process that claimed it",
                ),
                Availability::Available => match self.enumerator.open(&f.serial) {
                    Ok(dev) => self.attach(&f.serial, f.kind, dev),
                    Err(OpenError::Busy(m)) => {
                        self.report(&f.serial, "busy", &format!("held by another process ({m})"))
                    }
                    Err(OpenError::Permission(m)) => self.report(
                        &f.serial,
                        "permission",
                        &format!("no permission ({m}); install the udev rule"),
                    ),
                    Err(OpenError::Other(m)) => self.report(&f.serial, "open", &m),
                },
            }
        }
    }

    fn report(&mut self, serial: &str, code: &str, message: &str) {
        let current = (code.to_string(), message.to_string());
        if self.device_errors.get(serial) != Some(&current) {
            log::warn!("deck {serial}: {code}: {message}");
            self.device_errors.insert(serial.to_string(), current);
            self.broadcast(protocol::ev_error_for(serial, code, message));
        }
    }

    fn attach(&mut self, serial: &str, kind: Kind, dev: Box<dyn device::Device>) {
        let gen = self.next_gen;
        self.next_gen += 1;
        let layout = Layout::of(kind);
        let cmd = device::spawn_device_thread(dev, serial.to_string(), gen, self.tx.clone());
        let brightness = self
            .deck_cfg(serial)
            .and_then(|d| d.brightness)
            .map(|b| b.min(100) as u8)
            .unwrap_or(DEFAULT_BRIGHTNESS);
        let mut deck = Deck {
            serial: serial.to_string(),
            gen,
            layout,
            cmd,
            page: 0,
            previous_page: None,
            brightness,
            sleep: if self.locked { Some(Sleep::Lock) } else { None },
            last_input: Instant::now(),
            keys: (0..layout.keys).map(|_| KeySlot::default()).collect(),
            strip: None,
            info: None,
            flash_until: None,
            swallowed: Vec::new(),
            autopage: AutoPage::new(0),
        };
        if deck.sleep.is_some() {
            deck.autopage.pause();
        }
        deck.send(DevCmd::Brightness(if deck.sleep.is_some() {
            0
        } else {
            brightness
        }));
        log::info!("deck {} attached ({})", serial, kind_name(kind));
        self.known.remove(serial);
        self.device_errors.remove(serial);
        self.decks.insert(serial.to_string(), deck);
        self.sources_dirty = true;
        // A deck plugged in follows the current focus (a locked one once unlocked).
        if let Some(class) = self.focus.clone() {
            self.focus_deck(serial, &class);
        }
        self.redraw_deck(serial);
        self.send_devices(None);
    }

    fn drop_deck(&mut self, serial: &str) {
        self.cancel_gestures(serial);
        if let Some(deck) = self.decks.remove(serial) {
            log::info!("deck {serial} unplugged");
            self.known.insert(serial.to_string(), deck.layout.kind);
            self.sources_dirty = true;
            self.send_devices(None);
        }
    }

    // ----- drawing -------------------------------------------------------------------------

    fn redraw_all(&mut self) {
        let serials: Vec<String> = self.decks.keys().cloned().collect();
        for serial in serials {
            self.redraw_deck(&serial);
        }
    }

    fn redraw_deck(&mut self, serial: &str) {
        let Some(mut deck) = self.decks.remove(serial) else {
            return;
        };
        self.render_deck(&mut deck);
        self.decks.insert(serial.to_string(), deck);
    }

    /// Draw whatever changed since the last draw. Nothing is sent to a dark deck.
    fn render_deck(&self, deck: &mut Deck) {
        if deck.sleep.is_some() {
            return;
        }
        let now = Instant::now();
        let flash = deck.flash_until.is_some_and(|t| now < t);
        let cfg = self.deck_cfg(&deck.serial);
        let page_cfg = cfg.and_then(|d| d.pages.get(deck.page));
        let tail: String = {
            let s = &deck.serial;
            s.chars()
                .skip(s.chars().count().saturating_sub(4))
                .collect()
        };
        let mut dirty = false;
        for i in 0..deck.layout.keys {
            let visual = if flash {
                render::key_visual(None, &self.states, None, &self.palette, true)
            } else if cfg.is_none() {
                render::blank_home_visual(i, &tail, &self.palette)
            } else {
                let id: ControlId = (deck.serial.clone(), deck.page, "key", i);
                let failed = self.key_errors.get(&id).is_some_and(|t| now < *t);
                match self.controls.resolved.get(&id) {
                    None => render::key_visual(None, &self.states, None, &self.palette, false),
                    Some(r) if failed || r.is_err() => {
                        let k = page_cfg.and_then(|p| p.keys.get(&i.to_string()));
                        let title = k.and_then(|k| k.label.clone().or(k.use_block.clone()));
                        render::alarm_visual(title, &self.palette, false)
                    }
                    Some(rc) => {
                        let (live, state) = self.control_state(&id);
                        render::control_visual_with(
                            rc,
                            live,
                            state.as_ref(),
                            &self.states,
                            &self.palette,
                            false,
                            &|url| self.url_icons.icon(&controls::control_env(&id), url),
                        )
                    }
                }
            };
            if deck.keys[usize::from(i)].drawn.as_ref() == Some(&visual) {
                continue;
            }
            let frames = self.renderer.key_frames(deck.layout.key_px, &visual);
            let first = frames[0].0.clone();
            let first_delay = frames[0].1;
            let animated = frames.len() > 1;
            deck.send(DevCmd::Key(i, first));
            let slot = &mut deck.keys[usize::from(i)];
            if animated {
                slot.next = Some(now + first_delay);
                slot.frame = 0;
                slot.frames = frames;
            } else {
                slot.frames.clear();
                slot.next = None;
            }
            slot.drawn = Some(visual);
            dirty = true;
        }
        if let Some(strip) = deck.layout.strip {
            let segments: Vec<SegmentVisual> = (0..strip.segments)
                .map(|i| {
                    if cfg.is_none() {
                        return SegmentVisual::default();
                    }
                    let key = i.to_string();
                    let dial = page_cfg.and_then(|p| p.dials.get(&key));
                    let seg = page_cfg.and_then(|p| p.strip.get(&key));
                    // A block strip (or a block dial with no strip entry) draws from its state.
                    let block_id = match (seg, dial) {
                        (Some(s), _) if s.use_block.is_some() => Some(("strip", s.label.as_ref())),
                        (None, Some(d)) if d.use_block.is_some() => {
                            Some(("dial", d.label.as_ref()))
                        }
                        _ => None,
                    };
                    if let Some((kind, label)) = block_id {
                        let id: ControlId = (deck.serial.clone(), deck.page, kind, i);
                        if let Some(v) = self.block_segment(&id, label) {
                            return v;
                        }
                    }
                    let dial_value = dial.and_then(|d| d.value_from.as_deref());
                    let dial_label = dial.and_then(|d| d.label.as_deref());
                    render::segment_visual(seg, dial_label, dial_value, &self.states)
                })
                .collect();
            if deck.strip.as_ref() != Some(&segments) {
                let img = self
                    .renderer
                    .strip(strip.w, strip.h, &segments, &self.palette);
                deck.send(DevCmd::Lcd(img));
                deck.strip = Some(segments);
                dirty = true;
            }
        }
        if let Some((w, h)) = deck.layout.info_bar {
            let text = if cfg.is_none() {
                "Home".to_string()
            } else {
                page_cfg
                    .and_then(|p| p.name.clone())
                    .unwrap_or_else(|| format!("Page {}", deck.page + 1))
            };
            if deck.info.as_deref() != Some(text.as_str()) {
                let img = self.renderer.info_bar(w, h, &text, &self.palette);
                deck.send(DevCmd::Lcd(img));
                deck.info = Some(text);
                dirty = true;
            }
        }
        if dirty {
            deck.send(DevCmd::Flush);
        }
    }

    /// A block strip segment: title, value and progress from its render slots; `!` when the
    /// control failed to resolve or its source failed.
    fn block_segment(&self, id: &ControlId, label: Option<&String>) -> Option<SegmentVisual> {
        let alarm = |title: Option<String>| SegmentVisual {
            label: title,
            value: Some("!".into()),
            progress: None,
        };
        match self.controls.resolved.get(id)? {
            Err(_) => {
                let block = self.controls.errors.get(id).and_then(|e| e.block.clone());
                Some(alarm(label.cloned().or(block)))
            }
            Ok(rc) => {
                let (live, state) = self.control_state(id);
                let empty = Value::Object(Default::default());
                let report = crate::face::report_from(rc, state.as_ref().unwrap_or(&empty));
                if let Some(LiveOutcome::Failed(_)) = live {
                    return Some(alarm(report.title));
                }
                Some(SegmentVisual {
                    label: report.title,
                    value: report.value,
                    progress: report.progress,
                })
            }
        }
    }

    fn tick_animations(&mut self, now: Instant) {
        for deck in self.decks.values_mut() {
            if deck.sleep.is_some() {
                continue;
            }
            let mut dirty = false;
            for i in 0..deck.keys.len() {
                let slot = &mut deck.keys[i];
                let Some(due) = slot.next else { continue };
                if now < due || slot.frames.len() < 2 {
                    continue;
                }
                slot.frame = (slot.frame + 1) % slot.frames.len();
                let (img, delay) = (slot.frames[slot.frame].0.clone(), slot.frames[slot.frame].1);
                slot.next = Some(now + delay.max(render::MIN_FRAME_DELAY));
                let _ = deck.cmd.send(DevCmd::Key(i as u8, img));
                dirty = true;
            }
            if dirty {
                deck.send(DevCmd::Flush);
            }
        }
    }

    fn tick_flash(&mut self, now: Instant) {
        let ended: Vec<String> = self
            .decks
            .values()
            .filter(|d| d.flash_until.is_some_and(|t| now >= t))
            .map(|d| d.serial.clone())
            .collect();
        for serial in ended {
            if let Some(deck) = self.decks.get_mut(&serial) {
                deck.flash_until = None;
                deck.invalidate();
            }
            self.redraw_deck(&serial);
        }
    }

    // ----- sleep ---------------------------------------------------------------------------

    fn sleep_deck(&mut self, serial: &str, reason: Sleep) {
        // Nothing pending fires for a deck going dark (Review Focus 5).
        self.cancel_gestures(serial);
        if let Some(deck) = self.decks.get_mut(serial) {
            deck.autopage.pause();
            match deck.sleep {
                None => {
                    deck.sleep = Some(reason);
                    deck.send(DevCmd::Brightness(0));
                }
                Some(_) if reason == Sleep::Lock => deck.sleep = Some(Sleep::Lock),
                Some(_) => return,
            }
        } else {
            return;
        }
        self.send_devices(None);
    }

    fn wake_deck(&mut self, serial: &str) {
        if self.decks.get(serial).is_none_or(|d| d.sleep.is_none()) {
            return;
        }
        // The focus that came in while dark, once, before the deck lights up (one redraw).
        let pages = self.page_apps(serial);
        let Some(deck) = self.decks.get_mut(serial) else {
            return;
        };
        if let Some(next) = deck.autopage.resume(&pages) {
            self.move_to(serial, next);
        }
        let Some(deck) = self.decks.get_mut(serial) else {
            return;
        };
        deck.sleep = None;
        deck.swallowed.clear();
        deck.last_input = Instant::now();
        deck.invalidate();
        let brightness = deck.brightness;
        deck.send(DevCmd::Brightness(brightness));
        self.redraw_deck(serial);
        self.send_devices(None);
    }

    fn tick_idle(&mut self, now: Instant) {
        let due: Vec<String> = self
            .decks
            .values()
            .filter(|d| d.sleep.is_none())
            .filter_map(|d| {
                let mins = self
                    .deck_cfg(&d.serial)?
                    .sleep_after_min
                    .filter(|m| *m > 0)?;
                (now.duration_since(d.last_input) >= Duration::from_secs(mins * 60))
                    .then(|| d.serial.clone())
            })
            .collect();
        for serial in due {
            self.sleep_deck(&serial, Sleep::Idle);
        }
    }

    // ----- input and actions ---------------------------------------------------------------

    /// `press` op: feed the control's down and up through [`Self::handle_input`], the path a
    /// hardware press takes (so sleep, lock, gestures and the `input` events behave the same).
    fn press_control(&mut self, reply: Option<u64>, serial: &str, control: &str, index: u8) {
        let Some(deck) = self.decks.get(serial) else {
            return self.reply_error(
                reply,
                Some(serial),
                "bad-request",
                "that deck is not connected",
            );
        };
        let layout = deck.layout;
        let refusal = if self.locked || deck.sleep == Some(Sleep::Lock) {
            Some("deck is locked")
        } else if deck.sleep.is_some() {
            Some("deck is asleep")
        } else {
            None
        };
        if let Some(why) = refusal {
            return self.reply_error(reply, Some(serial), "bad-request", why);
        }
        let raws: Vec<RawInput> = match control {
            "key" if layout.pedals == 0 => [true, false]
                .map(|down| RawInput::Button { index, down })
                .to_vec(),
            "pedal" if layout.pedals > 0 => [true, false]
                .map(|down| RawInput::Button { index, down })
                .to_vec(),
            "dial" => [true, false]
                .map(|down| RawInput::Dial { index, down })
                .to_vec(),
            "strip" => match layout.strip {
                Some(s) if index < s.segments => {
                    let seg = s.w / u32::from(s.segments);
                    vec![RawInput::StripTap {
                        x: (u32::from(index) * seg + seg / 2).min(u32::from(u16::MAX)) as u16,
                    }]
                }
                _ => vec![],
            },
            _ => vec![],
        };
        if raws
            .first()
            .is_none_or(|r| input::map(&layout, r).is_empty())
        {
            return self.reply_error(
                reply,
                Some(serial),
                "bad-request",
                &format!("this deck has no {control} {index}"),
            );
        }
        for raw in raws {
            self.handle_input(serial, raw);
        }
    }

    fn handle_input(&mut self, serial: &str, raw: RawInput) {
        let events = match self.decks.get_mut(serial) {
            Some(deck) => {
                deck.last_input = Instant::now();
                input::map(&deck.layout, &raw)
            }
            None => return,
        };
        if events.is_empty() {
            return;
        }
        for e in &events {
            self.broadcast(protocol::ev_input(
                serial, e.control, e.index, e.action, e.ticks,
            ));
        }
        if self.locked {
            return;
        }
        let asleep = self.decks.get(serial).and_then(|d| d.sleep);
        if let Some(reason) = asleep {
            if reason == Sleep::Lock {
                return;
            }
            // The press that wakes an idle or manually slept deck does nothing else.
            if let Some(deck) = self.decks.get_mut(serial) {
                for e in events.iter().filter(|e| is_press(e)) {
                    deck.swallowed.push((e.control, e.index));
                }
            }
            self.wake_deck(serial);
            return;
        }
        for e in events {
            if is_release(&e) {
                let swallowed = self.decks.get_mut(serial).and_then(|d| {
                    let pos = d
                        .swallowed
                        .iter()
                        .position(|s| *s == (e.control, e.index))?;
                    Some(d.swallowed.remove(pos))
                });
                if swallowed.is_some() {
                    continue;
                }
            }
            self.dispatch(serial, &e);
        }
    }

    fn dispatch(&mut self, serial: &str, e: &InputEvent) {
        let page = match self.decks.get(serial) {
            Some(d) => d.page,
            None => return,
        };
        if e.control == "strip" {
            // A strip segment's own `tap` / `swipe-*` win; without one, a swipe changes the page.
            let id: ControlId = (serial.to_string(), page, "strip", e.index);
            if self.action_for(&id, e.action).is_some() {
                return self.fire(serial, id, e.action, None);
            }
            match e.action {
                "swipe-left" => return self.change_page(serial, PageTarget::Next),
                "swipe-right" => return self.change_page(serial, PageTarget::Prev),
                _ => {}
            }
        }
        if e.control == "key" {
            return self.key_input(serial, page, e.index, e.action == "down");
        }
        // Gestures are for keys only: dials, strip and pedals fire as they come.
        let (control, input) = match (e.control, e.action) {
            ("dial", a @ ("cw" | "ccw" | "press" | "release")) => ("dial", a),
            // Tapping a strip segment presses its dial.
            ("strip", "tap") => ("dial", "press"),
            ("pedal", a @ ("press" | "release")) => ("pedal", a),
            _ => return,
        };
        let id: ControlId = (serial.to_string(), page, control, e.index);
        self.fire(serial, id, input, e.ticks);
    }

    /// A key down or up, through its [`Gestures`]. A key with neither `hold` nor `double` fires
    /// `press` right here on down, as v1 did.
    fn key_input(&mut self, serial: &str, page: usize, index: u8, down: bool) {
        let now = Instant::now();
        let slot = (serial.to_string(), page, index);
        let fires = if down {
            let id: ControlId = (serial.to_string(), page, "key", index);
            let Some(Ok(rc)) = self.controls.resolved.get(&id) else {
                return;
            };
            let (hold, double) = (rc.on.contains_key("hold"), rc.on.contains_key("double"));
            self.gestures
                .entry(slot.clone())
                .or_insert_with(|| Gestures::new(hold, double))
                .down(now)
        } else {
            match self.gestures.get_mut(&slot) {
                Some(g) => g.up(now),
                None => return,
            }
        };
        if self.gestures.get(&slot).is_some_and(Gestures::is_idle) {
            self.gestures.remove(&slot);
        }
        self.fire_key(slot, fires);
    }

    /// Run what a key's gestures fired, in order.
    fn fire_key(&mut self, slot: (String, usize, u8), fires: Vec<Fire>) {
        let (serial, page, index) = slot;
        for f in fires {
            // An earlier one may have changed the page; the rest belong to a page now hidden.
            if self.decks.get(&serial).map(|d| d.page) != Some(page) {
                return;
            }
            self.fire(
                &serial,
                (serial.clone(), page, "key", index),
                f.input(),
                None,
            );
        }
    }

    /// Fire due holds and ended double-press windows. Runs only while a gesture is pending.
    fn tick_gestures(&mut self, now: Instant) {
        let mut due = Vec::new();
        for (slot, g) in &mut self.gestures {
            let fires = g.tick(now);
            if !fires.is_empty() {
                due.push((slot.clone(), fires));
            }
        }
        self.gestures.retain(|_, g| !g.is_idle());
        for (slot, fires) in due {
            self.fire_key(slot, fires);
        }
    }

    /// Drop a deck's pending gestures without firing them (page change, sleep, lock, unplug).
    fn cancel_gestures(&mut self, serial: &str) {
        self.gestures.retain(|(s, _, _), _| s != serial);
    }

    /// Run the action control `id` has for `input`, if any.
    fn fire(&mut self, serial: &str, id: ControlId, input: &'static str, ticks: Option<u8>) {
        let Some(action) = self.action_for(&id, input) else {
            return;
        };
        let repeat = ticks.unwrap_or(1).clamp(1, MAX_TICKS);
        let refresh = if id.2 == "key" {
            self.controls.sources.get(&id).cloned()
        } else {
            None
        };
        let v2 = self.config.current().is_some_and(|f| f.version >= 2);
        let tpl = match self.controls.resolved.get(&id) {
            Some(Ok(rc)) if v2 => Some(self.template_ctx(&id, rc)),
            _ => None,
        };
        let cx = ActCx {
            id,
            input,
            ticks,
            tpl,
        };
        self.run_action(serial, action, repeat, refresh, &cx);
    }

    /// The action a control has for an input. A control that failed to resolve has none.
    fn action_for(&self, id: &ControlId, input: &str) -> Option<Action> {
        let rc = self.controls.resolved.get(id)?.as_ref().ok()?;
        rc.on.get(input).cloned()
    }

    fn template_ctx(&self, id: &ControlId, rc: &ResolvedControl) -> TemplateCtx {
        let state = self
            .control_state(id)
            .1
            .unwrap_or_else(|| Value::Object(Default::default()));
        TemplateCtx {
            input: controls::visible_inputs(&rc.inputs),
            state,
        }
    }

    /// Run an action. `refresh` is the source of the deck key that pressed it: it runs again when
    /// the action ends. `repeat` (dial ticks) repeats command, gato and hotkey actions; a block
    /// action gets the ticks as an argument instead, and a sequence runs once.
    fn run_action(
        &mut self,
        serial: &str,
        action: Action,
        repeat: u8,
        refresh: Option<SourceKey>,
        cx: &ActCx,
    ) {
        match action {
            Action::Page { to } => {
                if let Some(target) = PageTarget::from_json(&to) {
                    self.change_page(serial, target);
                }
            }
            Action::Back => self.go_back(serial),
            Action::Toggle { r#if, then, r#else } => {
                let branch = if self.toggle_holds(&r#if, cx) {
                    *then
                } else {
                    *r#else
                };
                self.run_action(serial, branch, repeat, refresh, cx);
            }
            // Refused at load (the control is an error); never the focused window instead.
            Action::Hotkey {
                window_not_text: true,
                ..
            } => self.window_not_text(cx),
            // Dial ticks repeat inside the one step: the window is looked up once.
            Action::Hotkey {
                keys,
                window: Some(window),
                ..
            } => {
                if let Some(step) = self.window_key_step(&keys, &window, repeat, cx, &mut []) {
                    self.spawn_steps(serial, vec![step], ACTION_TIMEOUT, refresh);
                }
            }
            Action::Command { .. } | Action::Gato { .. } | Action::Hotkey { .. } => {
                // The last repeat reports back; earlier ones just run.
                for i in 0..repeat {
                    let Some(cmd) = self.build_command(&action, cx) else {
                        break;
                    };
                    let refresh = if i + 1 == repeat {
                        refresh.clone()
                    } else {
                        None
                    };
                    self.spawn_command(cmd, refresh);
                }
            }
            Action::Block { input } => {
                if let Some(plan) = self.act_plan(input.as_deref(), cx) {
                    self.spawn_steps(
                        serial,
                        vec![Step::Act(Box::new(plan))],
                        ACTION_TIMEOUT,
                        refresh,
                    );
                }
            }
            Action::Sequence { .. } => {
                let mut steps = Vec::new();
                self.plan_steps(&action, cx, &mut steps);
                self.spawn_steps(serial, steps, SEQUENCE_TIMEOUT, refresh);
            }
            Action::Wait { .. } => log::warn!("wait is only valid inside a sequence"),
            // One request per press, however many dial ticks.
            Action::Http(h) => {
                if let Some(step) = self.http_step(&h, cx, &mut []) {
                    self.spawn_steps(serial, vec![step], ACTION_TIMEOUT, refresh);
                }
            }
            Action::Obs(o) => {
                if let Some(step) = self.obs_step(&o, cx, &mut []) {
                    self.spawn_steps(serial, vec![step], ACTION_TIMEOUT, refresh);
                }
            }
            Action::Set { .. } | Action::ToggleVar { .. } | Action::Add { .. } => {
                match self.var_action(&action, cx, repeat) {
                    Some(Ok(op)) => self.key_var(serial, &op),
                    Some(Err(msg)) => self.key_var_refused(serial, msg),
                    None => {}
                }
            }
        }
    }

    /// Report a refused variable action: a log line and an `error` event with code `var` (no
    /// `serial`: the deck itself is fine, and the shell keeps a deck's serial errors as its
    /// status). Once per message until a key's change succeeds, so a storm of presses neither
    /// floods the log nor the clients.
    fn key_var_refused(&mut self, serial: &str, msg: String) {
        if self.var_error.as_deref() == Some(msg.as_str()) {
            return;
        }
        log::warn!("deck {serial}: {msg}");
        self.broadcast(protocol::ev_error("var", &msg));
        self.var_error = Some(msg);
    }

    /// Flatten an action into worker steps on this thread: templates rendered, toggles decided
    /// against the state at press time, block scripts planned (their secrets are looked up on
    /// the worker).
    fn plan_steps(&mut self, action: &Action, cx: &ActCx, out: &mut Vec<Step>) {
        match action {
            Action::Hotkey {
                window_not_text: true,
                ..
            } => self.window_not_text(cx),
            Action::Hotkey {
                keys,
                window: Some(window),
                ..
            } => {
                if let Some(step) = self.window_key_step(keys, window, 1, cx, out) {
                    out.push(step);
                }
            }
            Action::Command { .. } | Action::Gato { .. } | Action::Hotkey { .. } => {
                if let Some(cmd) = self.build_command(action, cx) {
                    out.push(Step::Run(cmd));
                }
            }
            Action::Page { to } => {
                if let Some(target) = PageTarget::from_json(to) {
                    out.push(Step::Nav(Nav::To(target)));
                }
            }
            Action::Back => out.push(Step::Nav(Nav::Back)),
            Action::Wait { ms } => out.push(Step::Wait(Duration::from_millis(*ms))),
            Action::Toggle { r#if, then, r#else } => {
                let branch = if self.toggle_holds(r#if, cx) {
                    then
                } else {
                    r#else
                };
                self.plan_steps(branch, cx, out);
            }
            Action::Sequence { steps } => {
                for step in steps {
                    self.plan_steps(step, cx, out);
                }
            }
            Action::Block { input } => {
                if let Some(plan) = self.act_plan(input.as_deref(), cx) {
                    out.push(Step::Act(Box::new(plan)));
                }
            }
            Action::Http(h) => {
                if let Some(step) = self.http_step(h, cx, out) {
                    out.push(step);
                }
            }
            Action::Obs(o) => {
                if let Some(step) = self.obs_step(o, cx, out) {
                    out.push(step);
                }
            }
            // Applied by the daemon when the worker reaches the step, after earlier waits.
            Action::Set { .. } | Action::ToggleVar { .. } | Action::Add { .. } => {
                match self.var_action(action, cx, 1) {
                    Some(Ok(op)) => out.push(Step::Nav(Nav::Var(op))),
                    Some(Err(msg)) => log::warn!("variable step skipped: {msg}"),
                    None => {}
                }
            }
        }
    }

    /// An `http` action as a worker step: the url and body rendered with the control's inputs
    /// (secret inputs render empty; resolve refuses them there anyway), headers left as
    /// templates for the worker to fill with secrets. A block's action is held to the block's
    /// hosts; one written in deck.json (a literal url) is not. The step takes the control's
    /// request claim or shares the one an earlier step in `planned` holds
    /// ([`Self::claim_for`]).
    fn http_step(&mut self, h: &HttpAction, cx: &ActCx, planned: &mut [Step]) -> Option<Step> {
        let (shared, claim) = self.claim_for(&cx.id, planned)?;
        let Some(Ok(rc)) = self.controls.resolved.get(&cx.id) else {
            self.release_unless_shared(&cx.id, shared);
            return None;
        };
        let visible = controls::visible_inputs(&rc.inputs);
        let empty = Value::Object(Default::default());
        let scope = Scope {
            state: &empty,
            input: &visible,
        };
        let body = h.body.as_ref().map(|b| match b {
            HttpBody::Json(v) => (render_json(v, &scope).to_string(), "application/json"),
            HttpBody::Text(t) => (render_str(t, &scope), "text/plain; charset=utf-8"),
        });
        let step = Step::Http(Box::new(actions::HttpStep {
            request: HttpRequest {
                method: h.method,
                url: render_str(&h.url, &scope),
                hosts: (!h.from_deck).then(|| rc.hosts.clone()),
                headers: h.headers.clone(),
                inputs: rc.inputs.clone(),
                body,
                base_path: self.hub.base_path().to_os_string(),
                resolver: self.hub.resolver(),
            },
            control: cx.id.clone(),
            claim,
            report: true,
        }));
        hand_over_report(planned, &cx.id);
        Some(step)
    }

    /// An `obs` action as a worker step: the target from the control's `obs` state (or
    /// 127.0.0.1:4455 without a password when it has none) and the data rendered with the
    /// control's visible inputs. A refusal is a log line and the key's error face. The claim as
    /// for [`Self::http_step`].
    fn obs_step(&mut self, o: &ObsAction, cx: &ActCx, planned: &mut [Step]) -> Option<Step> {
        let (shared, claim) = self.claim_for(&cx.id, planned)?;
        let Some(Ok(rc)) = self.controls.resolved.get(&cx.id) else {
            self.release_unless_shared(&cx.id, shared);
            return None;
        };
        let target = match rc.state.as_ref().filter(|s| s.behavior == "obs") {
            Some(state) => crate::obs::Target::from_params(&state.params, &rc.inputs),
            None => Ok(crate::obs::Target::default()),
        };
        let visible = controls::visible_inputs(&rc.inputs);
        let data = target
            .and_then(|t| crate::obs::render_data(o.request, &o.data, &visible).map(|d| (t, d)));
        let (target, data) = match data {
            Ok(v) => v,
            Err(e) => {
                log::warn!("obs action {} not sent: {e}", o.request);
                self.release_unless_shared(&cx.id, shared);
                self.show_key_error(cx.id.clone());
                return None;
            }
        };
        let step = Step::Obs(Box::new(actions::ObsStep {
            target,
            request: o.request,
            data,
            pool: self.hub.obs(),
            resolver: self.hub.resolver(),
            control: cx.id.clone(),
            claim,
            report: true,
        }));
        hand_over_report(planned, &cx.id);
        Some(step)
    }

    /// A hotkey sent to a window as a worker step. `keys` renders like any hotkey's; `window`
    /// with the control's visible inputs only (secret inputs render empty), and both are
    /// checked here: a refusal is a log line and the key's error face, and no `hyprctl` runs.
    /// The claim as for [`Self::http_step`].
    fn window_key_step(
        &mut self,
        keys: &str,
        window: &str,
        times: u8,
        cx: &ActCx,
        planned: &mut [Step],
    ) -> Option<Step> {
        if times == 0 {
            return None;
        }
        let empty = Value::Object(Default::default());
        let none = BTreeMap::new();
        let (keys, class) = match &cx.tpl {
            Some(c) => {
                let full = Scope {
                    state: &c.state,
                    input: &c.input,
                };
                let inputs = Scope {
                    state: &empty,
                    input: &c.input,
                };
                (render_str(keys, &full), render_str(window, &inputs))
            }
            None => (
                keys.to_string(),
                render_str(
                    window,
                    &Scope {
                        state: &empty,
                        input: &none,
                    },
                ),
            ),
        };
        let checked = actions::hotkey_lua(&keys)
            .and_then(|_| actions::check_window_class(&class))
            .map_err(|e| format!("hotkey to a window not sent: {e}"));
        if let Err(msg) = checked {
            log::warn!("{msg}");
            self.show_key_error(cx.id.clone());
            return None;
        }
        let (_, claim) = self.claim_for(&cx.id, planned)?;
        let step = Step::WindowKey(Box::new(actions::WindowKeyStep {
            keys,
            class,
            times,
            path: self.hyprctl_path.clone(),
            control: cx.id.clone(),
            claim,
            report: true,
        }));
        hand_over_report(planned, &cx.id);
        Some(step)
    }

    /// The request claim for a new request step (`http`, `obs`, window hotkey) of control `id`:
    /// one claim per planned action. When an earlier request step of the same action
    /// (`planned`) holds it, the new step shares it (`Some((true, claim))`); otherwise it takes
    /// a new one (`Some((false, claim))`), or `None` while an earlier press's requests are still in flight (the
    /// press is dropped, see [`Self::claim_request`]).
    fn claim_for(&mut self, id: &ControlId, planned: &[Step]) -> Option<(bool, u64)> {
        let earlier = planned
            .iter()
            .filter_map(Step::request_claim)
            .find(|(c, _)| *c == id);
        match earlier {
            Some((_, claim)) => Some((true, claim)),
            None => self.claim_request(id).map(|claim| (false, claim)),
        }
    }

    /// A request step was not planned after all: give its claim back, unless an earlier step of
    /// the same action holds it.
    fn release_unless_shared(&mut self, id: &ControlId, shared: bool) {
        if !shared {
            self.http_busy.remove(id);
        }
    }

    /// A hotkey whose `window` is not text: refused, never sent to the focused window instead.
    /// Such a control is already an error at load, so this is a guard only.
    fn window_not_text(&mut self, cx: &ActCx) {
        log::warn!("hotkey not sent: 'window' must be text");
        self.show_key_error(cx.id.clone());
    }

    /// Mark a control's requests (`http`, `obs`, window hotkey) as in flight. False (and one log
    /// line until they are done) while an earlier action's still are: at most one action's
    /// requests per control at a time.
    fn claim_request(&mut self, id: &ControlId) -> Option<u64> {
        let now = Instant::now();
        if self
            .http_busy
            .get(id)
            .is_some_and(|(_, until)| now < *until)
        {
            if self.http_busy_logged.insert(id.clone()) {
                log::warn!(
                    "request action of {}:{}:{}: still waiting for the last request; press dropped",
                    id.1,
                    id.2,
                    id.3
                );
            }
            return None;
        }
        let claim = self.next_claim;
        self.next_claim += 1;
        self.http_busy
            .insert(id.clone(), (claim, now + HTTP_BUSY_EXPIRY));
        self.http_busy_logged.remove(id);
        Some(claim)
    }

    /// Show a key's error face for [`ERROR_FACE_FOR`] after its `http` request failed. Only keys
    /// have a face; a dial's failure is the log line alone.
    fn show_key_error(&mut self, id: ControlId) {
        if id.2 != "key" {
            return;
        }
        let serial = id.0.clone();
        self.key_errors.insert(id, Instant::now() + ERROR_FACE_FOR);
        self.redraw_deck(&serial);
    }

    /// Take down error faces whose time is up.
    fn tick_key_errors(&mut self, now: Instant) {
        if self.key_errors.is_empty() {
            return;
        }
        let ended: BTreeSet<String> = self
            .key_errors
            .iter()
            .filter(|(_, t)| now >= **t)
            .map(|(id, _)| id.0.clone())
            .collect();
        self.key_errors.retain(|_, t| now < *t);
        for serial in ended {
            self.redraw_deck(&serial);
        }
    }

    /// A command, gato or hotkey action as a process. In a v2 document `command.run` and
    /// `hotkey.keys` are templates (`{{` is a literal `{`; a templated command runs without a
    /// shell, see [`actions::command_action`]); a v1 document runs them verbatim.
    fn build_command(&self, action: &Action, cx: &ActCx) -> Option<std::process::Command> {
        let scope = cx.tpl.as_ref().map(|c| Scope {
            state: &c.state,
            input: &c.input,
        });
        let built = match action {
            Action::Command { run } => match &scope {
                None => Ok(actions::shell_command(run)),
                Some(scope) => {
                    actions::command_action(run, scope).map_err(|e| format!("command not run: {e}"))
                }
            },
            Action::Gato { method, args } => actions::gato_command(method, args),
            // Sent to a window on the worker instead (see `window_key_step`).
            Action::Hotkey {
                window: Some(_), ..
            }
            | Action::Hotkey {
                window_not_text: true,
                ..
            } => return None,
            Action::Hotkey {
                keys, window: None, ..
            } => match &scope {
                None => actions::hotkey_command(keys),
                Some(scope) => actions::hotkey_command(&render_str(keys, scope)),
            },
            _ => return None,
        };
        built.map_err(|msg| log::warn!("{msg}")).ok()
    }

    /// Whether a toggle's `if` holds for the control's last state (a v1 document has no
    /// toggles, so no template context means an empty state).
    fn toggle_holds(&self, expr: &str, cx: &ActCx) -> bool {
        let empty = Value::Object(Default::default());
        let none = BTreeMap::new();
        let scope = match &cx.tpl {
            Some(c) => Scope {
                state: &c.state,
                input: &c.input,
            },
            None => Scope {
                state: &empty,
                input: &none,
            },
        };
        match parse_expr(expr) {
            Ok(e) => eval(&e, &scope),
            Err(e) => {
                log::warn!("toggle 'if': {e}");
                false
            }
        }
    }

    /// A block action's run of the block's own script (Ruling R4): `<script> act <input>
    /// [ticks]`. `input` overrides the input that fired.
    fn act_plan(&self, input: Option<&str>, cx: &ActCx) -> Option<program::Plan> {
        let rc = self.controls.resolved.get(&cx.id)?.as_ref().ok()?;
        let (Some(dir), Some(script)) = (&rc.dir, &rc.act) else {
            log::warn!("block action without a block script");
            return None;
        };
        Some(program::act_plan(
            dir,
            script,
            input.unwrap_or(cx.input),
            cx.ticks,
            &rc.inputs,
            self.hub.base_path(),
            &crate::controls::control_env(&cx.id),
        ))
    }

    fn spawn_command(&self, cmd: std::process::Command, refresh: Option<SourceKey>) {
        match refresh {
            Some(k) => {
                let tx = self.tx.clone();
                actions::spawn_then(cmd, ACTION_TIMEOUT, move || {
                    let _ = tx.send(Ev::ActionDone(k));
                });
            }
            None => actions::spawn_detached(cmd, ACTION_TIMEOUT),
        }
    }

    /// Run steps on a worker thread within `cap`; page steps come back as [`Ev::Nav`].
    fn spawn_steps(
        &self,
        serial: &str,
        steps: Vec<Step>,
        cap: Duration,
        refresh: Option<SourceKey>,
    ) {
        let tx = self.tx.clone();
        let secrets = self.hub.secrets();
        let serial = serial.to_string();
        thread::spawn(move || {
            actions::run_steps(steps, cap, &secrets, |nav| {
                let _ = tx.send(Ev::Nav {
                    serial: serial.clone(),
                    nav,
                });
            });
            if let Some(k) = refresh {
                let _ = tx.send(Ev::ActionDone(k));
            }
        });
    }

    /// `back`: the page shown before the last page change. Nothing to go back to is a no-op.
    fn go_back(&mut self, serial: &str) {
        let count = self.page_count(serial);
        let Some(prev) = self.decks.get(serial).and_then(|d| d.previous_page) else {
            return;
        };
        // A reload may have removed that page.
        if prev < count {
            self.change_page(serial, PageTarget::Index(prev));
        }
    }

    /// A page change by hand (page op, page key, swipe, sequence step, `back`): it becomes the
    /// page auto switching returns to.
    fn change_page(&mut self, serial: &str, target: PageTarget) {
        let count = self.page_count(serial);
        let Some(deck) = self.decks.get_mut(serial) else {
            return;
        };
        let next = actions::resolve_page(deck.page, count, target);
        let was = deck.autopage.source();
        deck.autopage.on_manual(next);
        // A focus change still settling happened before this pick: it must not undo it.
        if let Some(class) = self.focus_debounce.pending() {
            deck.autopage.note_focus(class);
        }
        let flipped = was != deck.autopage.source();
        self.cancel_gestures(serial);
        if let Some(deck) = self.decks.get_mut(serial) {
            if next != deck.page {
                deck.previous_page = Some(deck.page);
            }
            deck.page = next;
            deck.invalidate();
        }
        self.sources_dirty = true;
        self.redraw_deck(serial);
        self.broadcast(protocol::ev_page(serial, next));
        if flipped {
            self.send_devices(None);
        }
    }

    /// Show `next` without counting it as picked by hand, and without drawing (the caller does).
    /// Nothing happens when the deck already shows it.
    fn move_to(&mut self, serial: &str, next: usize) {
        let Some(deck) = self.decks.get_mut(serial) else {
            return;
        };
        if deck.page == next {
            return;
        }
        deck.previous_page = Some(deck.page);
        deck.page = next;
        deck.invalidate();
        self.cancel_gestures(serial);
        self.sources_dirty = true;
        self.broadcast(protocol::ev_page(serial, next));
    }

    /// Each page's `apps` on a deck (none for a deck without a config).
    fn page_apps(&self, serial: &str) -> Vec<Vec<String>> {
        self.deck_cfg(serial)
            .map(|d| d.pages.iter().map(|p| p.apps.clone()).collect())
            .unwrap_or_default()
    }

    /// The focus settled on `class`: every deck follows it.
    fn apply_focus(&mut self, class: String) {
        let serials: Vec<String> = self.decks.keys().cloned().collect();
        let mut flipped = false;
        for serial in serials {
            let before = self.decks.get(&serial).map(|d| d.page);
            flipped |= self.focus_deck(&serial, &class);
            if self.decks.get(&serial).map(|d| d.page) != before {
                self.redraw_deck(&serial);
            }
        }
        self.focus = Some(class);
        if flipped {
            self.send_devices(None);
        }
    }

    /// Feed one deck a focus change and move it if its auto page says so. Returns whether its
    /// `pageSource` changed. Does not draw.
    fn focus_deck(&mut self, serial: &str, class: &str) -> bool {
        let pages = self.page_apps(serial);
        let Some(deck) = self.decks.get_mut(serial) else {
            return false;
        };
        let was = deck.autopage.source();
        let next = deck.autopage.on_focus(class, &pages);
        let flipped = was != deck.autopage.source();
        if let Some(next) = next {
            self.move_to(serial, next);
        }
        flipped
    }
}

/// `v` with every string rendered as a template (object keys stay as written): an `http`
/// action's JSON body.
fn render_json(v: &Value, scope: &Scope) -> Value {
    match v {
        Value::String(s) => Value::String(render_str(s, scope)),
        Value::Array(a) => Value::Array(a.iter().map(|x| render_json(x, scope)).collect()),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, x)| (k.clone(), render_json(x, scope)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Whether a source result is a failure worth a log line: it just started failing, or the
/// message changed. A source failing the same way every run logs once.
fn log_failure(prev: Option<&LiveOutcome>, new: &LiveOutcome) -> bool {
    match (prev, new) {
        (Some(LiveOutcome::Failed(old)), LiveOutcome::Failed(msg)) => old != msg,
        (_, LiveOutcome::Failed(_)) => true,
        _ => false,
    }
}

/// The `block-error` line for a failed control.
fn block_error_line(id: &ControlId, e: &ControlError) -> String {
    protocol::ev_block_error(&id.0, id.2, id.3, e.block.as_deref(), &e.message)
}

/// Time to the next device scan. With udev events a scan is only a safety net, except while a deck
/// reports a problem (busy, permission, no HID node): those clear without a hidraw event.
fn scan_interval(hotplug: bool, problems: bool) -> Duration {
    if hotplug && !problems {
        IDLE_SCAN_EVERY
    } else {
        SCAN_EVERY
    }
}

fn is_press(e: &InputEvent) -> bool {
    matches!(
        e.action,
        "down" | "press" | "tap" | "cw" | "ccw" | "swipe-left" | "swipe-right"
    )
}

fn is_release(e: &InputEvent) -> bool {
    matches!(e.action, "up" | "release")
}

/// A new request step of control `id` reports the end of the action's requests: the earlier
/// ones in `planned` no longer do (their failures still count, see [`actions::run_steps`]).
fn hand_over_report(planned: &mut [Step], id: &ControlId) {
    for step in planned {
        if step.request_claim().is_some_and(|(c, _)| c == id) {
            if let Some(report) = step.request_report() {
                *report = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_block_json_and_block_folders_reload_the_blocks() {
        use notify::event::{CreateKind, DataChange, ModifyKind, RemoveKind};
        use notify::EventKind;
        let dir = Path::new("/run/test/blocks");
        let ev = |kind: EventKind, p: &str| NotifyEvent::new(kind).add_path(dir.join(p));
        let write = EventKind::Modify(ModifyKind::Data(DataChange::Any));
        assert_eq!(blocks_event(dir, &ev(write, "x/block.json")), Some(false));
        assert_eq!(blocks_event(dir, &ev(write, "x/cache.txt")), None);
        assert_eq!(
            blocks_event(
                dir,
                &ev(EventKind::Create(CreateKind::File), "x/state/now.json")
            ),
            None
        );
        assert_eq!(
            blocks_event(dir, &ev(EventKind::Create(CreateKind::Folder), "y")),
            Some(false)
        );
        assert_eq!(
            blocks_event(dir, &ev(EventKind::Remove(RemoveKind::Folder), "x")),
            Some(false)
        );
        assert_eq!(
            blocks_event(
                dir,
                &ev(
                    EventKind::Access(notify::event::AccessKind::Any),
                    "x/block.json"
                )
            ),
            None
        );
        let gone =
            NotifyEvent::new(EventKind::Remove(RemoveKind::Folder)).add_path(dir.to_path_buf());
        assert_eq!(blocks_event(dir, &gone), Some(true));
    }

    #[test]
    fn a_source_failure_is_logged_when_it_starts_or_its_message_changes() {
        let ok = LiveOutcome::Ok(Default::default());
        let failed = |m: &str| LiveOutcome::Failed(m.into());
        assert!(log_failure(None, &failed("x")));
        assert!(log_failure(Some(&ok), &failed("x")));
        assert!(!log_failure(Some(&failed("x")), &failed("x")));
        assert!(log_failure(Some(&failed("x")), &failed("y")));
        assert!(!log_failure(Some(&failed("x")), &ok));
        assert!(!log_failure(None, &ok));
    }

    #[test]
    fn udev_events_slow_the_scan_unless_a_deck_has_a_problem() {
        assert_eq!(scan_interval(true, false), IDLE_SCAN_EVERY);
        assert_eq!(scan_interval(true, true), SCAN_EVERY);
        assert_eq!(scan_interval(false, false), SCAN_EVERY);
    }
}
