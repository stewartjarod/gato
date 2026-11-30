//! `gato-deck`: the Gato Stream Deck daemon.

use gato_deck::daemon::{self, Options};
use gato_deck::device::{Availability, Enumerator, FakeEnumerator, HidEnumerator};
use gato_deck::model::{kind_from_name, kind_name, Layout, KINDS};
use gato_deck::paths;
use gato_deck::sources::hyprland::{self, SocketAt};
use gato_deck::VERSION;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
gato-deck: Stream Deck daemon for Gato

USAGE:
    gato-deck [OPTIONS]

OPTIONS:
    --socket <PATH>     client socket (default $XDG_RUNTIME_DIR/gato/deck.sock)
    --config <PATH>     deck.json to read (default $XDG_CONFIG_HOME/omarchy/gato/deck.json)
    --list              print connected decks as JSON and exit (never opens a device)
    --takeover-check    refuse to start (exit 3) while any deck is held by another process
    --fake <MODEL>      use an in-process fake deck that renders to a directory (dev and tests)
    --fake-dir <PATH>   where the fake deck writes its images (default $XDG_RUNTIME_DIR/gato/fake)
    -h, --help          show this help
    -V, --version       show the version

ENVIRONMENT:
    RUST_LOG            log level for stderr (error, warn, info, debug, trace); default warn

FAKE MODELS:
";

struct Args {
    socket: Option<PathBuf>,
    config: Option<PathBuf>,
    list: bool,
    takeover_check: bool,
    fake: Option<String>,
    fake_dir: Option<PathBuf>,
    help: bool,
    version: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        socket: None,
        config: None,
        list: false,
        takeover_check: false,
        fake: None,
        fake_dir: None,
        help: false,
        version: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--socket" => args.socket = Some(PathBuf::from(value("--socket")?)),
            "--config" => args.config = Some(PathBuf::from(value("--config")?)),
            "--fake" => args.fake = Some(value("--fake")?),
            "--fake-dir" => args.fake_dir = Some(PathBuf::from(value("--fake-dir")?)),
            "--list" => args.list = true,
            "--takeover-check" => args.takeover_check = true,
            "-h" | "--help" => args.help = true,
            "-V" | "--version" => args.version = true,
            other => return Err(format!("unknown argument '{other}' (see --help)")),
        }
    }
    Ok(args)
}

fn usage() -> String {
    let models: Vec<&str> = KINDS.iter().map(|(n, _)| *n).collect();
    format!("{USAGE}    {}\n", models.join(", "))
}

fn fake_enumerator(model: &str, dir: Option<PathBuf>) -> Result<Box<dyn Enumerator>, String> {
    let kind = kind_from_name(model)
        .ok_or_else(|| format!("unknown fake model '{model}' (see --help)"))?;
    let dir = dir.unwrap_or_else(|| paths::runtime_dir().join("gato").join("fake"));
    // The input sender is dropped: a fake deck gets no presses from the command line.
    let (enumerator, _inputs) = FakeEnumerator::new(kind, "FAKE0001", dir);
    Ok(Box::new(enumerator))
}

fn availability_name(a: Availability) -> &'static str {
    match a {
        Availability::Available => "available",
        Availability::Busy => "busy",
        Availability::Permission => "permission",
        Availability::NoHid => "nohid",
    }
}

fn list(enumerator: &mut dyn Enumerator) -> Value {
    let decks: Vec<Value> = enumerator
        .scan()
        .into_iter()
        .map(|f| {
            let l = Layout::of(f.kind);
            json!({
                "serial": f.serial,
                "kind": kind_name(f.kind),
                "keys": l.keys,
                "cols": l.cols,
                "rows": l.rows,
                "dials": l.dials,
                "strip": l.strip.map(|s| json!({"segments": s.segments, "w": s.w, "h": s.h})),
                "pedals": l.pedals,
                "status": availability_name(f.availability),
            })
        })
        .collect();
    Value::Array(decks)
}

fn run() -> Result<ExitCode, String> {
    let args = parse_args()?;
    if args.help {
        print!("{}", usage());
        return Ok(ExitCode::SUCCESS);
    }
    if args.version {
        println!("gato-deck {VERSION}");
        return Ok(ExitCode::SUCCESS);
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .target(env_logger::Target::Stderr)
        .init();

    let mut enumerator: Box<dyn Enumerator> = match &args.fake {
        Some(model) => fake_enumerator(model, args.fake_dir.clone())?,
        None => Box::new(HidEnumerator::new()?),
    };

    if args.list {
        println!("{}", list(enumerator.as_mut()));
        return Ok(ExitCode::SUCCESS);
    }

    if args.takeover_check {
        let busy: Vec<String> = enumerator
            .scan()
            .into_iter()
            .filter(|f| f.availability == Availability::Busy)
            .map(|f| f.serial)
            .collect();
        if !busy.is_empty() {
            eprintln!(
                "gato-deck: {} deck(s) held by another process; stop streamdeck-ui first",
                busy.len()
            );
            println!(
                "{}",
                json!({"ev": "error", "code": "busy", "message": "deck held by another process"})
            );
            return Ok(ExitCode::from(3));
        }
    }

    let opts = Options {
        socket: args.socket.unwrap_or_else(paths::default_socket_path),
        config: args.config.unwrap_or_else(paths::default_config_path),
        blocks: paths::blocks_dir(),
        enumerator,
        watch_lock: true,
        watch_hotplug: args.fake.is_none(),
        hyprland: hyprland_socket(),
        vars: paths::vars_path(),
        resolver: None,
        hyprctl_path: None,
        path: None,
    };
    daemon::install_stop_signals();
    let handle = daemon::spawn(opts).map_err(|e| format!("cannot start: {e}"))?;
    log::info!(
        "gato-deck {VERSION} listening on {}",
        handle.socket.display()
    );
    handle.wait();
    Ok(ExitCode::SUCCESS)
}

/// Where the Hyprland event socket is; logs once when there is no Hyprland here.
fn hyprland_socket() -> Option<hyprland::Config> {
    let Some(socket) = SocketAt::from_env() else {
        log::info!("no Hyprland runtime folder: auto page switching and hyprland sources are off");
        return None;
    };
    Some(hyprland::Config {
        socket,
        path: std::env::var_os("PATH").unwrap_or_default(),
    })
}

fn main() -> ExitCode {
    // Invoked as `gato` (setup.sh links ~/.local/bin/gato to this binary): the agent command line.
    let invoked = std::env::args_os().next().map(PathBuf::from);
    if invoked.as_ref().and_then(|p| p.file_name()) == Some(std::ffi::OsStr::new("gato")) {
        let args = std::env::args().skip(1).collect();
        std::process::exit(gato_deck::cli::run(args));
    }
    match run() {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("gato-deck: {msg}");
            ExitCode::from(1)
        }
    }
}
