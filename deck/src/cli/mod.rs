//! The `gato` command: the agent-facing command line built into the `gato-deck` binary
//! (it runs when the binary is invoked as `gato`).

pub mod args;
pub mod blockcopy;
pub mod browse;
pub mod check;
pub mod ctl;
pub mod daemon_client;
pub mod deckfile;
pub mod doctor;
pub mod edit;
pub mod out;
pub mod registry;
pub mod remote;
pub mod render;
pub mod secret;
pub mod show;

use crate::paths;
use args::Args;
use out::{print_json, report_error, CliError};
use std::path::PathBuf;

/// What every command needs: output mode and where the deck, blocks and daemon socket are.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub json: bool,
    pub config: PathBuf,
    pub blocks: PathBuf,
    pub socket: PathBuf,
}

const HELP: &str = "\
gato: build and edit your Stream Deck from the command line

USAGE:
    gato <command> [options]

COMMANDS:
    search [query]                 installed blocks and registry items matching a word
    info <item>                    everything about a block: inputs, controls, files, requirements
    add <item>                     install a block from the registry (or owner/repo#item[@sha])
    remove <name>                  uninstall a block
    show                           the deck as the daemon sees it: pages, controls, blocks
    set <control> <block> [--with k=v]   REPLACE a control with a block, or --label/--run
    unset <control>                clear a control
    page add|rename|apps|remove    page edits, including auto page switching classes
    check [deck.json | block-dir]  validate the live deck and every installed block
    doctor [--fix]                 what is wrong and how to fix it; --fix restarts the daemon; all else is a suggestion
    render <control> --out f.png   draw one control to a PNG (or --block <name> --with k=v)
    ctl devices|page|brightness|reload|press|state|var   talk to the running daemon (var: list|get|set|unset daemon variables)
    secret set|list                keep secrets for blocks in the keyring
    registry build <dir>           regenerate a registry index (registry.json)

GLOBAL OPTIONS:
    --json               machine output on stdout
    --config <deck.json> deck file (default $XDG_CONFIG_HOME/omarchy/gato/deck.json)
    --blocks <dir>       blocks folder (default $XDG_CONFIG_HOME/omarchy/gato/blocks)
    --socket <path>      daemon socket (default $XDG_RUNTIME_DIR/gato/deck.sock)

EDIT OPTIONS (set, unset, page):
    --page <index|name>  page to edit (default the first page)
    --deck <serial|name> deck to edit (default the only deck)
    --model <kind>       the deck's model when deck.json and the daemon cannot tell (Mk2, Plus, ...)
    --label <text>, --run <command>, --with key=value, --on <gesture>=<action JSON>
    --state <json|@file> fake block state for render; --control key|dial|strip|pedal with --block
    --dry-run            print the change, write nothing
    --force              write a version 2 deck.json even if the running daemon lacks v2; replace an edited block (add); remove a block in use (remove)
    --as <name>          install a block under another name (add)
    --yes                install from a git repository without asking (add); show the person the
                         confirmation first (gato add owner/repo#item --json prints it as `confirm`)
    --registry <dir>     registry folder (default $GATO_REGISTRY, else the plugin's registry/)
                         owner/repo is looked up under $GATO_GIT_BASE (default https://github.com/;
                         https:// only), fetched under $XDG_CACHE_HOME/gato/fetch, at most 16 MiB
    -h, --help           show this help
    -V, --version        show the version

EXAMPLES:
    gato search volume
    gato info clock
    gato add clock
    gato remove clock
    gato show --json
    gato set 5 clock --with format=%H:%M
    gato unset 5
    gato page add Media
    gato check --json
    gato doctor --json
    gato render 5 --out /tmp/key5.png
    gato ctl brightness 40
    gato secret list
    gato registry build ./registry

CONTROLS:
    5, key:5, key:1,0 (row,col), dial:1, strip:0, pedal:2

EXIT CODES:
    0 ok   1 invalid   2 usage   3 refused or conflict   4 not found
";

/// Run `gato` with the arguments after the program name; returns the exit status.
/// The switch for the test hooks (`GATO_TEST_SECRET_TOOL_PATH`, a `file://` `GATO_GIT_BASE`):
/// they count only when `GATO_TEST` is exactly `1`, so a stray variable in a real environment
/// changes nothing. The test suite sets it.
pub const TEST_ENV: &str = "GATO_TEST";

/// Whether `GATO_TEST=1` is set (see [`TEST_ENV`]).
pub fn test_mode() -> bool {
    std::env::var_os(TEST_ENV).is_some_and(|v| v == "1")
}

pub fn run(args: Vec<String>) -> i32 {
    let early_json = args.iter().any(|a| a == "--json");
    match dispatch(args) {
        Ok(code) => code,
        Err((json, e)) => {
            report_error(json.unwrap_or(early_json), &e);
            e.exit
        }
    }
}

type Failure = (Option<bool>, CliError);

/// The exit status on success: 0, except for `doctor`, which prints its own report and exits 1
/// when problems remain (never with a second error document).
fn dispatch(args: Vec<String>) -> Result<i32, Failure> {
    let mut args = Args::new(args);
    let json = args.flag("--json");
    let fail = |e: CliError| (Some(json), e);
    let config = args.value("--config").map_err(fail)?;
    let blocks = args.value("--blocks").map_err(fail)?;
    let socket = args.value("--socket").map_err(fail)?;
    let ctx = Ctx {
        json,
        config: config.map_or_else(paths::default_config_path, PathBuf::from),
        blocks: blocks.map_or_else(paths::blocks_dir, PathBuf::from),
        socket: socket.map_or_else(paths::default_socket_path, PathBuf::from),
    };
    let help = args.flag("--help") | args.flag("-h");
    let version = args.flag("--version") | args.flag("-V");
    if help || version {
        if version {
            println!("gato {}", crate::VERSION);
        } else {
            print!("{HELP}");
        }
        return Ok(0);
    }
    let Some(command) = args.next_positional() else {
        eprint!("{HELP}");
        return Err(fail(CliError::usage("no command given")));
    };
    let result = match command.as_str() {
        "help" => {
            print!("{HELP}");
            Ok(())
        }
        "check" => check::run(&ctx, args),
        "show" => show::run(&ctx, args),
        "set" => edit::run_set(&ctx, args),
        "unset" => edit::run_unset(&ctx, args),
        "page" => edit::run_page(&ctx, args),
        "render" => render::run(&ctx, args),
        "search" => browse::run_search(&ctx, args),
        "info" => browse::run_info(&ctx, args),
        "add" => blockcopy::run_add(&ctx, args),
        "remove" => blockcopy::run_remove(&ctx, args),
        "registry" => registry::run(&ctx, args),
        "ctl" => ctl::run(&ctx, args),
        "secret" => secret::run(&ctx, args),
        "doctor" => return doctor::run(&ctx, args).map_err(fail),
        other => Err(CliError::usage(format!(
            "unknown command '{other}' (see gato --help)"
        ))),
    };
    result.map(|()| 0).map_err(fail)
}

/// Print `v` in `--json` mode; callers print their human text otherwise.
pub(crate) fn emit_json(ctx: &Ctx, v: &serde_json::Value) -> bool {
    if ctx.json {
        print_json(v);
    }
    ctx.json
}
