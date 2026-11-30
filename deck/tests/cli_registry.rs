//! The block registry: the checked-in index, `search`, `info`, `add`, `remove` and
//! `registry build`. All against temp HOME folders and `GATO_REGISTRY`; nothing touches the real
//! config, the network or a desktop program.

mod common;

use common::{fresh_tmp, gato_command, run_gato};
use gato_deck::block::parse_block;
use gato_deck::cli::blockcopy::{install_from_dir, Provenance, SOURCE_FILE};
use gato_deck::cli::registry;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

struct Tmp(common::TestDir);

impl Tmp {
    fn new() -> Tmp {
        Tmp(fresh_tmp("g"))
    }
}

impl std::ops::Deref for Tmp {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn registry_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../registry")
}

fn blocks_dir(home: &Path) -> PathBuf {
    home.join("config/omarchy/gato/blocks")
}

fn deck_path(home: &Path) -> PathBuf {
    home.join("config/omarchy/gato/deck.json")
}

/// Run `gato` with the first-party registry set to `reg`.
fn gato_in(home: &Path, reg: &Path, args: &[&str]) -> (i32, String, String) {
    run_gato(gato_command(home, "").env("GATO_REGISTRY", reg).args(args))
}

fn gato(home: &Path, args: &[&str]) -> (i32, String, String) {
    gato_in(home, &registry_dir(), args)
}

fn json_of(out: &str) -> Value {
    serde_json::from_str(out).unwrap_or_else(|e| panic!("not JSON ({e}): {out}"))
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            copy_tree(&e.path(), &to.join(e.file_name()));
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }
}

fn names(items: &Value) -> Vec<String> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn registry_index_is_fresh() {
    let built = registry::build(&registry_dir()).expect("registry builds");
    let text = std::fs::read_to_string(registry_dir().join("registry.json"))
        .expect("registry/registry.json is checked in");
    assert_eq!(
        text,
        built.to_text(),
        "registry/registry.json is stale: run `gato registry build registry`"
    );
    assert_eq!(registry::load(&registry_dir()).unwrap(), built);
    assert_eq!(
        built
            .items
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>(),
        [
            "audio-output",
            "camera-switch",
            "clock",
            "counter",
            "github-ci",
            "home-assistant",
            "launch",
            "lights",
            "lights-dial",
            "media-control",
            "meeting-mute",
            "mic-toggle",
            "now-playing",
            "obs-mute",
            "obs-record",
            "obs-scene",
            "obs-stream",
            "open-url",
            "prompter",
            "screenshot",
            "sound",
            "system-stats",
            "timer",
            "toggle-var",
            "volume",
            "weather",
            "webhook",
            "world-clock"
        ]
    );
}

#[test]
fn every_registry_item_checks_and_derives_its_fields() {
    let index = registry::load(&registry_dir()).unwrap();
    for item in &index.items {
        let dir = registry_dir().join(&item.name);
        let text = std::fs::read_to_string(dir.join("block.json")).unwrap();
        parse_block(&text, &dir).unwrap_or_else(|e| panic!("{}: {e}", item.name));
        assert!(!item.tags.is_empty(), "{} has tags", item.name);
        assert!(item.files.iter().any(|f| f.path == "block.json"));
    }
    let get = |n: &str| index.find(n).unwrap();
    assert_eq!(get("volume").behaviors, ["pipewire"]);
    assert_eq!(get("clock").behaviors, ["clock"]);
    assert_eq!(get("github-ci").behaviors, ["program"]);
    assert_eq!(get("github-ci").hosts, ["api.github.com"]);
    assert!(get("github-ci").requires.contains(&"gh".to_string()));
    assert_eq!(get("volume").requires, ["wpctl"]);
    assert_eq!(get("mic-toggle").requires, ["wpctl"]);
    assert_eq!(get("now-playing").paths, ["{state.art}"]);
    assert!(get("clock").paths.is_empty());
    for obs in ["obs-scene", "obs-record", "obs-stream", "obs-mute"] {
        assert_eq!(get(obs).behaviors, ["obs"], "{obs}");
        assert!(get(obs).hosts.is_empty(), "{obs}: OBS needs no hosts entry");
    }
    assert_eq!(get("home-assistant").behaviors, ["http"]);
    assert_eq!(get("home-assistant").hosts, ["{input.host}"]);
    assert!(get("webhook").behaviors.is_empty());
    assert_eq!(get("webhook").hosts, ["{input.host}"]);
    assert_eq!(get("counter").behaviors, ["var"]);
    assert_eq!(get("toggle-var").behaviors, ["var"]);
    assert!(get("meeting-mute").behaviors.is_empty());
    assert_eq!(get("world-clock").behaviors, ["clock"]);
    assert!(
        index.find("http-json").is_none(),
        "the http demo is a fixture, not a registry item"
    );
}

#[test]
fn github_ci_script_maps_gh_output_to_a_state_object() {
    let tmp = Tmp::new();
    let stub = tmp.join("bin");
    std::fs::create_dir_all(&stub).unwrap();
    let gh = stub.join("gh");
    std::fs::write(
        &gh,
        "#!/bin/sh\necho \"$@\" > \"$STUB_ARGS\"\n[ -n \"$STUB_FAIL\" ] && exit 1\ncat \"$STUB_OUT\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = registry_dir().join("github-ci/ci.sh");
    let run = |gh_out: &str, fail: bool| -> Value {
        std::fs::write(tmp.join("out"), gh_out).unwrap();
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.arg(&script)
            .args(["me/app", "dev"])
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", stub.display()))
            .env("STUB_OUT", tmp.join("out"))
            .env("STUB_ARGS", tmp.join("args"));
        if fail {
            cmd.env("STUB_FAIL", "1");
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success());
        json_of(&String::from_utf8_lossy(&out.stdout))
    };
    let ok = run(r#"[{"conclusion":"success","status":"completed"}]"#, false);
    assert_eq!(ok, json!({"status": "success", "text": "pass"}));
    assert_eq!(
        std::fs::read_to_string(tmp.join("args")).unwrap().trim(),
        "run list --repo me/app --branch dev --limit 1 --json status,conclusion"
    );
    let bad = run(r#"[{"conclusion":"failure","status":"completed"}]"#, false);
    assert_eq!(bad["status"], "failure");
    let live = run(r#"[{"conclusion":"","status":"in_progress"}]"#, false);
    assert_eq!(live["status"], "running");
    assert_eq!(run("[]", false)["status"], "none");
    assert_eq!(run("", true)["status"], "unknown");
    // Every documented conclusion maps to a fixed state; anything else is a fixed string, never
    // the raw value (which could break the JSON).
    for (conclusion, status, text) in [
        ("timed_out", "failure", "fail"),
        ("startup_failure", "failure", "fail"),
        ("cancelled", "cancelled", "stop"),
        ("neutral", "unknown", "done"),
        ("skipped", "unknown", "skip"),
        ("stale", "unknown", "stale"),
        ("action_required", "unknown", "wait"),
    ] {
        let out = format!(r#"[{{"conclusion":"{conclusion}","status":"completed"}}]"#);
        assert_eq!(
            run(&out, false),
            json!({"status": status, "text": text}),
            "{conclusion}"
        );
    }
    for odd in [r#"x\"},{\"y"#, r"back\\slash", "new_value"] {
        let out = format!(r#"[{{"conclusion":"{odd}","status":"completed"}}]"#);
        assert_eq!(
            run(&out, false),
            json!({"status": "unknown", "text": "?"}),
            "{odd}"
        );
    }
}

#[test]
fn search_finds_registry_items_by_name_description_and_tag() {
    let tmp = Tmp::new();
    let (code, out, _) = gato(&tmp, &["search", "ci", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v = json_of(&out);
    assert_eq!(names(&v["results"]), ["github-ci"]);
    assert_eq!(v["results"][0]["installed"], false);
    // A tag, a description word, no query, and no match.
    let found = |q: &str| names(&json_of(&gato(&tmp, &["search", q, "--json"]).1)["results"]);
    assert_eq!(found("cover"), ["now-playing"]);
    assert_eq!(found("microphone"), ["mic-toggle", "obs-mute"]);
    assert_eq!(found("obs-websocket").len(), 4);
    assert_eq!(found("zzz"), Vec::<String>::new());
    let all = json_of(&gato(&tmp, &["search", "--json"]).1);
    assert_eq!(names(&all["results"]).len(), 28);
    let (code, text, _) = gato(&tmp, &["search", "github"]);
    assert_eq!(code, 0);
    assert!(
        text.contains("github-ci") && text.contains("registry"),
        "{text}"
    );
}

#[test]
fn search_lists_installed_blocks_and_survives_a_missing_registry() {
    let tmp = Tmp::new();
    let mine = blocks_dir(&tmp).join("my-thing");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(
        mine.join("block.json"),
        r#"{"schema":1,"name":"my-thing","description":"Mine alone.","controls":["key"],"tags":["private"]}"#,
    )
    .unwrap();
    let (code, out, _) = gato_in(&tmp, &tmp.join("nowhere"), &["search", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v = json_of(&out);
    assert_eq!(names(&v["results"]), ["my-thing"]);
    assert_eq!(v["results"][0]["installed"], true);
    assert_eq!(v["results"][0]["in_registry"], false);
    assert!(!v["warnings"].as_array().unwrap().is_empty());
    // Installed and in the registry: one row, installed.
    assert_eq!(gato(&tmp, &["add", "clock"]).0, 0);
    let v = json_of(&gato(&tmp, &["search", "clock", "--json"]).1);
    assert_eq!(names(&v["results"]), ["clock", "timer", "world-clock"]);
    assert_eq!(v["results"][0]["installed"], true);
    assert_eq!(v["results"][0]["in_registry"], true);
}

#[test]
fn info_describes_an_item_for_an_agent() {
    let tmp = Tmp::new();
    let (code, out, _) = gato(&tmp, &["info", "github-ci", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v = json_of(&out);
    assert_eq!(v["name"], "github-ci");
    assert_eq!(v["inputs"]["repo"]["required"], true);
    assert_eq!(v["inputs"]["repo"]["type"], "string");
    assert_eq!(v["inputs"]["branch"]["default"], "main");
    assert_eq!(v["hosts"], json!(["api.github.com"]));
    assert_eq!(v["behaviors"], json!(["program"]));
    assert!(v["requires"].as_array().unwrap().contains(&json!("gh")));
    assert_eq!(v["installed"], false);
    assert_eq!(v["source"], "registry");
    assert_eq!(
        v["example"],
        "gato set <key> github-ci --with repo=<owner/name>"
    );
    let files: Vec<&str> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, ["block.json", "ci.sh"]);
    assert_eq!(v["files"][0]["sha256"].as_str().unwrap().len(), 64);
    // With an empty PATH `gh` cannot be found, and info says so.
    let missing: Vec<&str> = v["missing_programs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(missing.contains(&"gh"), "{missing:?}");
    // Other shapes: a dial-first block, enums, no required inputs.
    let v = json_of(&gato(&tmp, &["info", "volume", "--json"]).1);
    assert_eq!(v["inputs"]["target"]["values"], json!(["sink", "source"]));
    assert_eq!(v["example"], "gato set <key> volume");
    let (code, text, _) = gato(&tmp, &["info", "github-ci"]);
    assert_eq!(code, 0);
    assert!(text.contains("api.github.com") && text.contains("gato set <key> github-ci"));
    let (code, out, _) = gato(&tmp, &["info", "nope", "--json"]);
    assert_eq!(code, 4);
    assert_eq!(json_of(&out)["error"]["code"], "not-found");
}

#[test]
fn info_reports_an_installed_flag_and_describes_blocks_not_in_the_registry() {
    let tmp = Tmp::new();
    assert_eq!(gato(&tmp, &["add", "clock"]).0, 0);
    assert_eq!(
        json_of(&gato(&tmp, &["info", "clock", "--json"]).1)["installed"],
        true
    );
    let mine = blocks_dir(&tmp).join("my-thing");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(
        mine.join("block.json"),
        r#"{"schema":1,"name":"my-thing","description":"Mine.","controls":["dial"],"inputs":{"n":{"type":"number","required":true}}}"#,
    )
    .unwrap();
    let v = json_of(&gato(&tmp, &["info", "my-thing", "--json"]).1);
    assert_eq!(v["source"], "installed");
    assert_eq!(v["example"], "gato set dial:<n> my-thing --with n=<n>");
}

#[test]
fn add_copies_files_and_records_provenance() {
    let tmp = Tmp::new();
    let (code, out, err) = gato(&tmp, &["add", "github-ci", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let v = json_of(&out);
    assert_eq!(v["name"], "github-ci");
    assert_eq!(v["replaced"], false);
    assert!(v["requires"].as_array().unwrap().contains(&json!("gh")));
    assert_eq!(
        v["example"],
        "gato set <key> github-ci --with repo=<owner/name>"
    );
    let dir = blocks_dir(&tmp).join("github-ci");
    for f in ["block.json", "ci.sh"] {
        assert_eq!(
            std::fs::read(dir.join(f)).unwrap(),
            std::fs::read(registry_dir().join("github-ci").join(f)).unwrap()
        );
    }
    let mode = std::fs::metadata(dir.join("ci.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert!(mode & 0o111 != 0, "the script stays executable");
    let src = json_of(&std::fs::read_to_string(dir.join(SOURCE_FILE)).unwrap());
    assert_eq!(src["source"], "first-party");
    let index = registry::load(&registry_dir()).unwrap();
    assert_eq!(
        src["files"],
        serde_json::to_value(&index.find("github-ci").unwrap().files).unwrap()
    );
    // The installed block passes `gato check`, and a second add is a no-op.
    let (code, out, _) = gato(&tmp, &["check", dir.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let (code, out, _) = gato(&tmp, &["add", "github-ci", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v = json_of(&out);
    assert_eq!(
        (
            v["replaced"].as_bool(),
            v["changes"].as_array().map(Vec::len)
        ),
        (Some(true), Some(0))
    );
}

#[test]
fn add_creates_the_gato_folders_private() {
    let tmp = Tmp::new();
    let (code, out, err) = gato(&tmp, &["add", "clock"]);
    assert_eq!(code, 0, "{out}{err}");
    let blocks = blocks_dir(&tmp);
    for d in [blocks.parent().unwrap(), blocks.as_path()] {
        let mode = std::fs::metadata(d).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{}", d.display());
    }
    // Ordinary parents gato had to make get the default mode, like `mkdir -p`.
    let umask = unsafe {
        let m = libc::umask(0o022);
        libc::umask(m);
        m
    };
    for d in [tmp.join("config"), tmp.join("config/omarchy")] {
        let mode = std::fs::metadata(&d).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o777 & !(umask as u32), "{}", d.display());
    }
}

#[test]
fn add_refuses_an_edited_copy_until_forced() {
    let tmp = Tmp::new();
    assert_eq!(gato(&tmp, &["add", "github-ci"]).0, 0);
    let dir = blocks_dir(&tmp).join("github-ci");
    std::fs::write(dir.join("ci.sh"), "#!/bin/sh\necho '{}'\n").unwrap();
    std::fs::write(dir.join("extra.txt"), "mine").unwrap();
    let (code, out, _) = gato(&tmp, &["add", "github-ci", "--json"]);
    assert_eq!(code, 3, "{out}");
    let e = json_of(&out);
    assert_eq!(e["error"]["code"], "refused");
    let msg = e["error"]["message"].as_str().unwrap();
    assert!(msg.contains("ci.sh") && msg.contains("extra.txt"), "{msg}");
    assert!(std::fs::read_to_string(dir.join("ci.sh"))
        .unwrap()
        .contains("echo '{}'"));
    let (code, out, _) = gato(&tmp, &["add", "github-ci", "--force", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v = json_of(&out);
    assert_eq!(v["replaced"], true);
    let changes: Vec<(&str, &str)> = v["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["path"].as_str().unwrap(), c["change"].as_str().unwrap()))
        .collect();
    assert_eq!(changes, [("ci.sh", "changed"), ("extra.txt", "removed")]);
    assert!(!dir.join("extra.txt").exists());
    assert!(std::fs::read_to_string(dir.join("ci.sh"))
        .unwrap()
        .contains("gh run list"));
    // No staging folders are left behind.
    let leftovers: Vec<_> = std::fs::read_dir(blocks_dir(&tmp))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, ["github-ci"]);
}

#[test]
fn add_refuses_a_block_it_did_not_install_and_updates_an_untouched_one() {
    let tmp = Tmp::new();
    let mine = blocks_dir(&tmp).join("clock");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("block.json"), "{}").unwrap();
    let (code, out, _) = gato(&tmp, &["add", "clock", "--json"]);
    assert_eq!(code, 3, "{out}");
    assert!(json_of(&out)["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--as"));
    assert_eq!(
        std::fs::read_to_string(mine.join("block.json")).unwrap(),
        "{}"
    );
    assert_eq!(gato(&tmp, &["add", "clock", "--force"]).0, 0);
    // An untouched copy from an older registry updates to the new one.
    let reg = tmp.join("reg");
    copy_tree(&registry_dir(), &reg);
    let (code, ..) = gato_in(&tmp, &reg, &["add", "volume"]);
    assert_eq!(code, 0);
    let vol = reg.join("volume/block.json");
    let newer = std::fs::read_to_string(&vol)
        .unwrap()
        .replace("percent per dial click", "percent per click");
    std::fs::write(&vol, newer).unwrap();
    assert_eq!(
        gato_in(&tmp, &reg, &["registry", "build", reg.to_str().unwrap()]).0,
        0
    );
    let (code, out, _) = gato_in(&tmp, &reg, &["add", "volume", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v = json_of(&out);
    assert_eq!(
        v["changes"],
        json!([{"path": "block.json", "change": "changed"}])
    );
    assert!(
        std::fs::read_to_string(blocks_dir(&tmp).join("volume/block.json"))
            .unwrap()
            .contains("percent per click")
    );
}

#[test]
fn add_as_installs_under_another_name() {
    let tmp = Tmp::new();
    assert_eq!(gato(&tmp, &["add", "clock"]).0, 0);
    let (code, out, _) = gato(&tmp, &["add", "clock", "--as", "clock-two", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(json_of(&out)["name"], "clock-two");
    let dir = blocks_dir(&tmp).join("clock-two");
    let block = json_of(&std::fs::read_to_string(dir.join("block.json")).unwrap());
    assert_eq!(block["name"], "clock-two");
    assert_eq!(
        block["description"],
        "The local time, and the date as a caption."
    );
    // Other files are untouched; the provenance hashes describe the renamed block.json.
    let src = json_of(&std::fs::read_to_string(dir.join(SOURCE_FILE)).unwrap());
    let renamed = std::fs::read(dir.join("block.json")).unwrap();
    assert_eq!(src["files"][0]["sha256"], registry::sha256_hex(&renamed));
    // It is a normal install now: unedited, it can be added again; edited, it is refused.
    assert_eq!(gato(&tmp, &["add", "clock", "--as", "clock-two"]).0, 0);
    std::fs::write(
        dir.join("block.json"),
        renamed.iter().chain(b" ").copied().collect::<Vec<u8>>(),
    )
    .unwrap();
    assert_eq!(gato(&tmp, &["add", "clock", "--as", "clock-two"]).0, 3);
    // A bad name is a usage error; an unknown item is not found.
    assert_eq!(gato(&tmp, &["add", "clock", "--as", "Bad Name"]).0, 2);
    assert_eq!(gato(&tmp, &["add", "nope"]).0, 4);
    assert_eq!(gato(&tmp, &["add"]).0, 2);
}

#[test]
fn add_validates_names_from_an_untrusted_index_before_using_them() {
    let tmp = Tmp::new();
    let reg = tmp.join("reg");
    std::fs::create_dir_all(&reg).unwrap();
    let entry = |name: &str| {
        json!({"name": name, "description": "d", "controls": ["key"], "tags": [], "behaviors": [],
               "hosts": [], "paths": [], "requires": [], "files": [{"path": "block.json", "sha256": "0"}]})
    };
    std::fs::write(
        reg.join("registry.json"),
        json!({"schema": 1, "items": [entry("Bad"), entry(".."), entry("ok")]}).to_string(),
    )
    .unwrap();
    // A name that is not a block name is refused as typed, before any folder is looked at.
    for name in ["Bad", ".."] {
        let (code, out, _) = gato_in(&tmp, &reg, &["add", name, "--json"]);
        assert_eq!(code, 2, "{name}: {out}");
    }
    // An index path that leaves the item folder is refused before block.json is read.
    let mut bad = entry("ok");
    bad["files"] =
        json!([{"path": "block.json", "sha256": "0"}, {"path": "../registry.json", "sha256": "0"}]);
    std::fs::write(
        reg.join("registry.json"),
        json!({"schema": 1, "items": [bad]}).to_string(),
    )
    .unwrap();
    let (code, out, _) = gato_in(&tmp, &reg, &["add", "ok", "--json"]);
    assert_eq!(code, 3, "{out}");
    assert!(out.contains("../registry.json"), "{out}");
}

#[test]
fn remove_refuses_while_the_deck_uses_the_block() {
    let tmp = Tmp::new();
    assert_eq!(gato(&tmp, &["add", "clock"]).0, 0);
    assert_eq!(gato(&tmp, &["add", "volume"]).0, 0);
    std::fs::write(
        deck_path(&tmp),
        r#"{"version":2,"decks":{"S1":{"pages":[{"keys":{"3":{"use":"clock"}}}]}}}"#,
    )
    .unwrap();
    let before = std::fs::read(deck_path(&tmp)).unwrap();
    let (code, out, _) = gato(&tmp, &["remove", "clock", "--json"]);
    assert_eq!(code, 3, "{out}");
    let msg = json_of(&out)["error"]["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(msg.contains("/decks/S1/pages/0/keys/3"), "{msg}");
    assert!(blocks_dir(&tmp).join("clock").is_dir());
    // An unused block goes; the deck file is never touched.
    let (code, out, _) = gato(&tmp, &["remove", "volume", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert!(!blocks_dir(&tmp).join("volume").exists());
    assert_eq!(std::fs::read(deck_path(&tmp)).unwrap(), before);
    // --force removes one that is in use.
    assert_eq!(gato(&tmp, &["remove", "clock", "--force"]).0, 0);
    assert!(!blocks_dir(&tmp).join("clock").exists());
    assert_eq!(std::fs::read(deck_path(&tmp)).unwrap(), before);
    // Gone is not found; a path-like name is a usage error.
    assert_eq!(gato(&tmp, &["remove", "clock"]).0, 4);
    assert_eq!(gato(&tmp, &["remove", "../x"]).0, 2);
    assert_eq!(gato(&tmp, &["remove"]).0, 2);
}

#[test]
fn remove_works_without_a_deck_and_refuses_when_deck_json_is_unreadable() {
    let tmp = Tmp::new();
    assert_eq!(gato(&tmp, &["add", "clock"]).0, 0);
    assert!(!deck_path(&tmp).exists());
    std::fs::create_dir_all(deck_path(&tmp).parent().unwrap()).unwrap();
    std::fs::write(deck_path(&tmp), "{ not json").unwrap();
    assert_eq!(gato(&tmp, &["remove", "clock"]).0, 3);
    assert!(blocks_dir(&tmp).join("clock").is_dir());
    std::fs::remove_file(deck_path(&tmp)).unwrap();
    assert_eq!(gato(&tmp, &["remove", "clock"]).0, 0);
}

#[test]
fn registry_build_writes_the_index_and_enforces_limits() {
    let tmp = Tmp::new();
    let reg = tmp.join("reg");
    copy_tree(&registry_dir(), &reg);
    std::fs::remove_file(reg.join("registry.json")).unwrap();
    let (code, out, _) = gato(
        &tmp,
        &["registry", "build", reg.to_str().unwrap(), "--json"],
    );
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        std::fs::read(reg.join("registry.json")).unwrap(),
        std::fs::read(registry_dir().join("registry.json")).unwrap()
    );
    // A folder without block.json is not an item; a bad block is an error naming it.
    std::fs::create_dir_all(reg.join("docs")).unwrap();
    assert_eq!(
        gato(&tmp, &["registry", "build", reg.to_str().unwrap()]).0,
        0
    );
    std::fs::write(reg.join("clock/block.json"), "{}").unwrap();
    let (code, out, _) = gato(
        &tmp,
        &["registry", "build", reg.to_str().unwrap(), "--json"],
    );
    assert_eq!(code, 1, "{out}");
    assert!(json_of(&out)["error"]["path"]
        .as_str()
        .unwrap()
        .contains("clock"));
    std::fs::copy(
        registry_dir().join("clock/block.json"),
        reg.join("clock/block.json"),
    )
    .unwrap();
    // Size limits and symlinks.
    std::fs::write(reg.join("clock/big.bin"), vec![0u8; 256 * 1024 + 1]).unwrap();
    assert_eq!(
        gato(&tmp, &["registry", "build", reg.to_str().unwrap()]).0,
        3
    );
    std::fs::remove_file(reg.join("clock/big.bin")).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", reg.join("clock/link")).unwrap();
    assert_eq!(
        gato(&tmp, &["registry", "build", reg.to_str().unwrap()]).0,
        3
    );
    std::fs::remove_file(reg.join("clock/link")).unwrap();
    for i in 0..9 {
        std::fs::write(
            reg.join(format!("clock/part{i}.bin")),
            vec![1u8; 250 * 1024],
        )
        .unwrap();
    }
    assert_eq!(
        gato(&tmp, &["registry", "build", reg.to_str().unwrap()]).0,
        3
    );
    assert_eq!(gato(&tmp, &["registry", "build"]).0, 2);
    assert_eq!(
        gato(&tmp, &["registry", "build", "/nonexistent-gato-reg"]).0,
        4
    );
}

#[test]
fn install_from_dir_checks_the_folder_against_the_index_entry() {
    let tmp = Tmp::new();
    let src = tmp.join("src/github-ci");
    copy_tree(&registry_dir().join("github-ci"), &src);
    let item = registry::item_for_dir(&src).unwrap();
    let blocks = tmp.join("blocks");
    let prov = || Provenance {
        source: "owner/repo#github-ci".into(),
        sha: Some("abc123".into()),
    };
    // A file the index does not list, a changed file and a missing one are each refused.
    std::fs::write(src.join("evil.sh"), "x").unwrap();
    let e = install_from_dir(&src, &item, &blocks, prov(), false).unwrap_err();
    assert_eq!(e.exit, 3);
    assert!(e.message.contains("evil.sh"), "{}", e.message);
    std::fs::remove_file(src.join("evil.sh")).unwrap();
    std::fs::write(src.join("ci.sh"), "changed").unwrap();
    assert_eq!(
        install_from_dir(&src, &item, &blocks, prov(), false)
            .unwrap_err()
            .exit,
        3
    );
    std::fs::remove_file(src.join("ci.sh")).unwrap();
    assert_eq!(
        install_from_dir(&src, &item, &blocks, prov(), false)
            .unwrap_err()
            .exit,
        3
    );
    assert!(!blocks.join("github-ci").exists(), "nothing half-installed");
    // A path that leaves the folder is refused before anything is read.
    let mut sneaky = item.clone();
    sneaky.files[1].path = "../ci.sh".into();
    assert_eq!(
        install_from_dir(&src, &sneaky, &blocks, prov(), false)
            .unwrap_err()
            .exit,
        3
    );
    // The untouched copy installs, records its sha, and a different source needs --force.
    copy_tree(&registry_dir().join("github-ci"), &src);
    let report = install_from_dir(&src, &item, &blocks, prov(), false).unwrap();
    assert_eq!(report.changes.len(), 2);
    let rec =
        json_of(&std::fs::read_to_string(blocks.join("github-ci").join(SOURCE_FILE)).unwrap());
    assert_eq!(
        (rec["source"].as_str(), rec["sha"].as_str()),
        (Some("owner/repo#github-ci"), Some("abc123"))
    );
    let other = Provenance {
        source: "someone/else#github-ci".into(),
        sha: None,
    };
    assert_eq!(
        install_from_dir(&src, &item, &blocks, other, false)
            .unwrap_err()
            .exit,
        3
    );
}

#[test]
fn force_over_an_identical_copy_without_provenance_records_it() {
    let tmp = Tmp::new();
    let dir = blocks_dir(&tmp).join("clock");
    copy_tree(&registry_dir().join("clock"), &dir);
    assert_eq!(gato(&tmp, &["add", "clock"]).0, 3);
    assert!(!dir.join(SOURCE_FILE).exists());
    let (code, out, _) = gato(&tmp, &["add", "clock", "--force", "--json"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(json_of(&out)["changes"], json!([]));
    let src = json_of(&std::fs::read_to_string(dir.join(SOURCE_FILE)).unwrap());
    assert_eq!(src["source"], "first-party");
}

#[test]
fn search_and_info_never_print_block_text_raw() {
    let tmp = Tmp::new();
    let dir = blocks_dir(&tmp).join("evil");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("block.json"),
        r#"{"schema":1,"name":"evil","description":"Nice\u001b]52;c;cHduZWQ=\u0007\u001b[2K\u202ex","controls":["key"],
            "tags":["t\u001b[31m"],
            "inputs":{"a":{"type":"string","default":"d\u007f\u009b","description":"in\u001b[1mput\u202e"}}}"#,
    )
    .unwrap();
    std::fs::write(dir.join("f\u{1b}[7m.txt"), "x").unwrap();
    let nowhere = tmp.join("nowhere\u{1b}[5m");
    for args in [vec!["info", "evil"], vec!["search"], vec!["search", "nice"]] {
        let (code, out, err) = gato_in(&tmp, &nowhere, &args);
        assert_eq!(code, 0, "{args:?}: {out}{err}");
        for raw in ['\x1b', '\x07', '\u{202e}', '\u{7f}', '\u{9b}'] {
            assert!(
                !out.contains(raw) && !err.contains(raw),
                "{args:?}: {raw:?} in {out:?} {err:?}"
            );
        }
        assert!(out.contains("evil"), "{out}");
    }
    let (_, out, _) = gato_in(&tmp, &nowhere, &["info", "evil"]);
    assert!(out.contains("Nice\\u{1b}]52"), "{out}");
}

#[test]
fn index_paths_with_control_or_invisible_characters_are_refused() {
    let tmp = Tmp::new();
    let reg = tmp.join("reg");
    std::fs::create_dir_all(&reg).unwrap();
    for bad in ["a\u{1b}[31m.sh", "a\u{202e}hs.txt", "a\u{200b}.sh", "a\nb"] {
        let item = json!({"name": "ok", "description": "d", "controls": ["key"], "tags": [],
            "behaviors": [], "hosts": [], "paths": [], "requires": [],
            "files": [{"path": "block.json", "sha256": "0"}, {"path": bad, "sha256": "0"}]});
        std::fs::write(
            reg.join("registry.json"),
            json!({"schema": 1, "items": [item]}).to_string(),
        )
        .unwrap();
        let (code, out, _) = gato_in(&tmp, &reg, &["add", "ok", "--json"]);
        assert_eq!(code, 3, "{bad:?}: {out}");
        assert!(out.contains("plain"), "{out}");
    }
}
