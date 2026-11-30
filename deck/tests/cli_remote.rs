//! `gato add owner/repo#item[@sha]`: fetching a block from a git repository pinned to a commit.
//! Every repository here is a local bare repo reached through `file://` (`GATO_GIT_BASE`); nothing
//! touches the network, the real config or a desktop program.

mod common;

use common::{fresh_tmp, gato_command, run_gato};
use gato_deck::cli::blockcopy::SOURCE_FILE;
use gato_deck::cli::registry;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const SYS_PATH: &str = "/usr/bin:/bin";
const SAFETY_LINE: &str =
    "Hashes prove these files match the repo's registry.json, not that they are safe.";

struct Tmp(common::TestDir);

impl Tmp {
    fn new() -> Tmp {
        let t = Tmp(fresh_tmp("r"));
        std::fs::create_dir_all(t.tmpdir()).unwrap();
        std::fs::create_dir_all(t.home()).unwrap();
        t
    }
    fn home(&self) -> PathBuf {
        self.0.join("home")
    }
    /// gato's TMPDIR: must be empty after every run.
    fn tmpdir(&self) -> PathBuf {
        self.0.join("t")
    }
    fn base(&self) -> PathBuf {
        self.0.join("git")
    }
    fn base_url(&self) -> String {
        format!("file://{}/", self.base().display())
    }
    fn blocks(&self) -> PathBuf {
        self.home().join("config/omarchy/gato/blocks")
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

fn json_of(out: &str) -> Value {
    serde_json::from_str(out).unwrap_or_else(|e| panic!("not JSON ({e}): {out}"))
}

/// A git command for building fixtures, isolated from the user's git config (no signing, no
/// hooks, no templates).
fn fixture_git(tmp: &Tmp, dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env_clear()
        .env("PATH", SYS_PATH)
        .env("HOME", tmp.join("fixture-home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A working tree for `owner/repo`, pushed to a bare repo under the test's git base on `commit`.
struct Repo {
    work: PathBuf,
    bare: PathBuf,
}

impl Repo {
    fn new(tmp: &Tmp, slug: &str) -> Repo {
        let work = tmp.join("work").join(slug);
        let bare = tmp.base().join(slug);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&bare).unwrap();
        fixture_git(tmp, &bare, &["init", "-q", "--bare", "-b", "main"]);
        fixture_git(tmp, &work, &["init", "-q", "-b", "main"]);
        Repo { work, bare }
    }

    /// Commit everything in the working tree and push it; returns the commit SHA.
    fn commit(&self, tmp: &Tmp) -> String {
        fixture_git(tmp, &self.work, &["add", "-A"]);
        fixture_git(
            tmp,
            &self.work,
            &["commit", "-q", "-m", "c", "--allow-empty"],
        );
        let bare = self.bare.display().to_string();
        fixture_git(tmp, &self.work, &["push", "-q", &bare, "HEAD:main"]);
        fixture_git(tmp, &self.work, &["rev-parse", "HEAD"])
    }

    /// Write `registry.json` the way `gato registry build` does.
    fn build_index(&self) {
        let index = registry::build(&self.work).unwrap();
        std::fs::write(self.work.join("registry.json"), index.to_text()).unwrap();
    }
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

/// The github-ci seed block in a repo, with its index.
fn github_ci_repo(tmp: &Tmp) -> (Repo, String) {
    let repo = Repo::new(tmp, "acme/blocks");
    copy_tree(
        &registry_dir().join("github-ci"),
        &repo.work.join("github-ci"),
    );
    repo.build_index();
    let sha = repo.commit(tmp);
    (repo, sha)
}

fn minimal_block(name: &str) -> String {
    format!(r#"{{"schema":1,"name":"{name}","description":"d","controls":["key"]}}"#)
}

/// A hand-written index entry for `name` listing `files` (path, contents).
fn index_with(name: &str, files: &[(&str, &[u8])]) -> String {
    let entries: Vec<Value> = files
        .iter()
        .map(|(p, bytes)| json!({"path": p, "sha256": registry::sha256_hex(bytes)}))
        .collect();
    serde_json::to_string_pretty(&json!({
        "schema": 1,
        "items": [{
            "name": name, "description": "d", "controls": ["key"], "tags": [],
            "behaviors": [], "hosts": [], "paths": [], "requires": [], "files": entries,
        }]
    }))
    .unwrap()
}

/// Run gato against the test's git base, with stdin not a terminal. Asserts gato left nothing in
/// its temp folder.
fn gato_with(tmp: &Tmp, args: &[&str], extra: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = gato_command(&tmp.home(), SYS_PATH);
    cmd.env("GATO_GIT_BASE", tmp.base_url())
        .env("TMPDIR", tmp.tmpdir())
        .args(args);
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let r = run_gato(&mut cmd);
    let left: Vec<_> = std::fs::read_dir(tmp.tmpdir())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "gato left temp files: {left:?}");
    fetch_dir_is_clean(tmp);
    r
}

/// The fetch folder (`$HOME/.cache/gato/fetch`, where `gato add` fetches) is empty after every
/// run, errors included. A test that sets `XDG_CACHE_HOME` checks its own folder.
fn fetch_dir_is_clean(tmp: &Tmp) {
    let fetch = tmp.home().join(".cache/gato/fetch");
    if let Ok(d) = std::fs::read_dir(&fetch) {
        let left: Vec<_> = d.map(|e| e.unwrap().file_name()).collect();
        assert!(left.is_empty(), "gato left fetch folders: {left:?}");
    }
}

fn gato(tmp: &Tmp, args: &[&str]) -> (i32, String, String) {
    gato_with(tmp, args, &[])
}

fn nothing_installed(tmp: &Tmp) {
    let entries: Vec<_> = std::fs::read_dir(tmp.blocks())
        .map(|d| d.map(|e| e.unwrap().file_name()).collect())
        .unwrap_or_default();
    assert!(entries.is_empty(), "blocks folder has {entries:?}");
}

#[test]
fn add_with_yes_installs_the_pinned_commit_and_records_it() {
    let tmp = Tmp::new();
    let (_repo, sha) = github_ci_repo(&tmp);
    let (code, out, err) = gato(&tmp, &["add", "acme/blocks#github-ci", "--yes", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    let v = json_of(&out);
    assert_eq!(v["name"], "github-ci");
    assert_eq!(v["source"], "acme/blocks#github-ci");
    assert_eq!(v["sha"], sha.as_str());
    assert_eq!(v["replaced"], false);
    let dir = tmp.blocks().join("github-ci");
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
    assert_eq!(src["source"], "acme/blocks#github-ci");
    assert_eq!(src["sha"], sha.as_str());
    // The fetch kept nothing but the installed block.
    let names: Vec<_> = std::fs::read_dir(tmp.blocks())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["github-ci"]);
    // Human mode with --yes prints the confirmation and installs; again it is up to date.
    let (code, text, err) = gato(&tmp, &["add", "acme/blocks#github-ci", "--yes"]);
    assert_eq!(code, 0, "{text}{err}");
    assert!(text.contains(SAFETY_LINE), "{text}");
    assert!(text.contains("already up to date"), "{text}");
}

#[test]
fn add_at_a_sha_installs_that_commit_not_the_head() {
    let tmp = Tmp::new();
    let (repo, first) = github_ci_repo(&tmp);
    let block = repo.work.join("github-ci/block.json");
    let newer = std::fs::read_to_string(&block)
        .unwrap()
        .replace("green, red or running", "newer text");
    std::fs::write(&block, newer).unwrap();
    repo.build_index();
    let second = repo.commit(&tmp);
    assert_ne!(first, second);
    let spec = format!("acme/blocks#github-ci@{first}");
    let (code, out, err) = gato(&tmp, &["add", &spec, "--yes", "--json"]);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(json_of(&out)["sha"], first.as_str());
    let installed = std::fs::read_to_string(tmp.blocks().join("github-ci/block.json")).unwrap();
    assert!(installed.contains("green, red or running"));
    // Re-adding the same source at the head: files change, the recorded sha moves.
    let (code, out, _) = gato(&tmp, &["add", "acme/blocks#github-ci", "--yes", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v = json_of(&out);
    assert_eq!(v["sha"], second.as_str());
    assert_eq!(
        v["changes"],
        json!([{"path": "block.json", "change": "changed"}])
    );
    let src = json_of(
        &std::fs::read_to_string(tmp.blocks().join("github-ci").join(SOURCE_FILE)).unwrap(),
    );
    assert_eq!(src["sha"], second.as_str());
}

#[test]
fn same_files_at_a_new_sha_still_update_the_recorded_source() {
    let tmp = Tmp::new();
    let (repo, first) = github_ci_repo(&tmp);
    assert_eq!(gato(&tmp, &["add", "acme/blocks#github-ci", "--yes"]).0, 0);
    std::fs::write(repo.work.join("README"), "unrelated change").unwrap();
    let second = repo.commit(&tmp);
    assert_ne!(first, second);
    let (code, out, _) = gato(&tmp, &["add", "acme/blocks#github-ci", "--yes", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v = json_of(&out);
    assert_eq!(v["changes"], json!([]));
    let src_path = tmp.blocks().join("github-ci").join(SOURCE_FILE);
    let src = json_of(&std::fs::read_to_string(&src_path).unwrap());
    assert_eq!(src["sha"], second.as_str());
}

#[test]
fn force_over_a_first_party_copy_rewrites_the_provenance_even_when_files_match() {
    let tmp = Tmp::new();
    let (_repo, sha) = github_ci_repo(&tmp);
    let (code, ..) = gato_with(
        &tmp,
        &["add", "github-ci"],
        &[("GATO_REGISTRY", registry_dir().to_str().unwrap())],
    );
    assert_eq!(code, 0);
    let src_path = tmp.blocks().join("github-ci").join(SOURCE_FILE);
    // Without --force a copy from another source is refused.
    let (code, out, _) = gato(&tmp, &["add", "acme/blocks#github-ci", "--yes", "--json"]);
    assert_eq!(code, 3, "{out}");
    assert_eq!(
        json_of(&std::fs::read_to_string(&src_path).unwrap())["source"],
        "first-party"
    );
    let (code, out, _) = gato(
        &tmp,
        &["add", "acme/blocks#github-ci", "--yes", "--force", "--json"],
    );
    assert_eq!(code, 0, "{out}");
    let src = json_of(&std::fs::read_to_string(&src_path).unwrap());
    assert_eq!(src["source"], "acme/blocks#github-ci");
    assert_eq!(src["sha"], sha.as_str());
    // Same source, same sha, same files: nothing is rewritten.
    let before = std::fs::metadata(&src_path).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(gato(&tmp, &["add", "acme/blocks#github-ci", "--yes"]).0, 0);
    assert_eq!(
        std::fs::metadata(&src_path).unwrap().modified().unwrap(),
        before
    );
}

#[test]
fn without_yes_and_no_terminal_it_prints_the_confirmation_and_writes_nothing() {
    let tmp = Tmp::new();
    let (_repo, sha) = github_ci_repo(&tmp);
    let (code, text, err) = gato(&tmp, &["add", "acme/blocks#github-ci"]);
    assert_eq!(code, 3, "{text}{err}");
    nothing_installed(&tmp);
    assert!(text.contains(SAFETY_LINE), "{text}");
    assert!(text.contains(&sha), "{text}");
    assert!(text.contains("acme/blocks"), "{text}");
    let index = registry::build(&registry_dir()).unwrap();
    for f in &index.find("github-ci").unwrap().files {
        assert!(text.contains(&f.sha256), "full hash of {}: {text}", f.path);
    }
    assert!(
        text.contains("ci.sh") && text.contains("executable"),
        "{text}"
    );
    assert!(text.contains("api.github.com"), "{text}");
    assert!(text.contains("gh, xdg-open"), "{text}");
    // Every command it can run: the state program and the press action.
    assert!(
        text.contains("./ci.sh {input.repo} {input.branch}"),
        "{text}"
    );
    assert!(
        text.contains("xdg-open https://github.com/{input.repo}/actions"),
        "{text}"
    );
    // The script text itself.
    assert!(text.contains("gh run list --repo"), "{text}");
    assert!(err.contains("--yes"), "{err}");

    // --json: the structured confirmation rides on the error.
    let (code, out, _) = gato(&tmp, &["add", "acme/blocks#github-ci", "--json"]);
    assert_eq!(code, 3, "{out}");
    let v = json_of(&out);
    assert_eq!(v["error"]["code"], "refused");
    let c = &v["confirm"];
    assert_eq!(c["source"], "acme/blocks");
    assert_eq!(c["item"], "github-ci");
    assert_eq!(c["sha"], sha.as_str());
    assert_eq!(c["notice"], SAFETY_LINE);
    assert_eq!(c["hosts"], json!(["api.github.com"]));
    let ci = c["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "ci.sh")
        .unwrap();
    assert_eq!(ci["executable"], true);
    assert!(ci["text"].as_str().unwrap().contains("gh run list"));
    let script = std::fs::read_to_string(registry_dir().join("github-ci/ci.sh")).unwrap();
    assert_eq!(
        ci["lines"].as_u64().unwrap() as usize,
        script.lines().count()
    );
    let commands: Vec<&str> = c["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["run"].as_str().unwrap())
        .collect();
    assert!(commands.contains(&"xdg-open https://github.com/{input.repo}/actions"));
    nothing_installed(&tmp);
}

#[test]
fn long_scripts_are_cut_at_200_lines_with_a_count_and_control_characters_are_shown() {
    let tmp = Tmp::new();
    let repo = Repo::new(&tmp, "acme/long");
    let item = repo.work.join("long");
    std::fs::create_dir_all(&item).unwrap();
    std::fs::write(
        item.join("block.json"),
        r#"{"schema":1,"name":"long","description":"Long \u001b[2Kscript","controls":["key"],"act":"./act.sh","on":{"press":{"type":"block"}}}"#,
    )
    .unwrap();
    let mut script = String::from("#!/bin/sh\n");
    for i in 2..=300 {
        script.push_str(&format!("echo line{i}\n"));
    }
    script.push_str("echo hidden\r\x1b[2Kecho innocent\n");
    std::fs::write(item.join("act.sh"), &script).unwrap();
    repo.build_index();
    repo.commit(&tmp);
    let (code, text, _) = gato(&tmp, &["add", "acme/long#long"]);
    assert_eq!(code, 3);
    assert!(text.contains("echo line200\n"), "{text}");
    assert!(!text.contains("echo line201"), "{text}");
    assert!(text.contains("301 lines"), "{text}");
    assert!(text.contains("act.sh"), "{text}");
    assert!(
        !text.contains('\x1b'),
        "escape characters reach the terminal"
    );
    assert!(text.contains("Long \\u{1b}[2Kscript"), "{text}");
    // The act script is listed as a command even though it is not executable.
    assert!(text.contains("act: ./act.sh"), "{text}");
}

#[test]
fn templated_paths_are_described_not_shown_as_a_literal_path() {
    let tmp = Tmp::new();
    let repo = Repo::new(&tmp, "acme/media");
    copy_tree(
        &registry_dir().join("now-playing"),
        &repo.work.join("now-playing"),
    );
    repo.build_index();
    repo.commit(&tmp);
    let phrase = "a file path set by the mpris state ({state.art})";
    let (code, text, _) = gato(&tmp, &["add", "acme/media#now-playing"]);
    assert_eq!(code, 3);
    assert!(text.contains(phrase), "{text}");
    let (_, out, _) = gato(&tmp, &["add", "acme/media#now-playing", "--json"]);
    let c = &json_of(&out)["confirm"];
    assert_eq!(c["paths"], json!(["{state.art}"]));
    assert_eq!(c["paths_described"], json!([phrase]));
    // gato info renders it the same way; --json keeps paths raw, as in the index.
    let reg_dir = registry_dir();
    let reg = [("GATO_REGISTRY", reg_dir.to_str().unwrap())];
    let (code, text, _) = gato_with(&tmp, &["info", "now-playing"], &reg);
    assert_eq!(code, 0);
    assert!(text.contains(phrase), "{text}");
    let (_, out, _) = gato_with(&tmp, &["info", "now-playing", "--json"], &reg);
    let v = json_of(&out);
    assert_eq!(v["paths"], json!(["{state.art}"]));
    assert_eq!(v["paths_described"], json!([phrase]));
}

#[test]
fn input_bound_hosts_are_described_as_a_host_on_your_network() {
    let tmp = Tmp::new();
    let repo = Repo::new(&tmp, "acme/lan");
    let item = repo.work.join("lan-hook");
    std::fs::create_dir_all(&item).unwrap();
    std::fs::write(
        item.join("block.json"),
        r#"{"schema":1,"name":"lan-hook","description":"d","controls":["key"],
            "inputs":{"host":{"type":"string","required":true}},
            "hosts":["{input.host}","api.example.org"],
            "on":{"press":{"type":"http","method":"POST","url":"http://{input.host}:8123/api"}}}"#,
    )
    .unwrap();
    repo.build_index();
    repo.commit(&tmp);
    let phrase = "a host you choose on your network (input `host`)";
    let (code, text, _) = gato(&tmp, &["add", "acme/lan#lan-hook"]);
    assert_eq!(code, 3, "{text}");
    assert!(
        text.contains(&format!("hosts:     {phrase}, api.example.org")),
        "{text}"
    );
    assert!(!text.contains("{input.host}, "), "{text}");
    assert!(
        text.contains("on press: http POST http://{input.host}:8123/api"),
        "the http action is listed with its url as written: {text}"
    );
    let (_, out, _) = gato(&tmp, &["add", "acme/lan#lan-hook", "--json"]);
    let c = &json_of(&out)["confirm"];
    assert_eq!(c["hosts"], json!(["{input.host}", "api.example.org"]));
    assert_eq!(c["hosts_described"], json!([phrase, "api.example.org"]));
    // gato info says the same; --json keeps the raw entries, as in the index.
    let reg = [("GATO_REGISTRY", repo.work.to_str().unwrap())];
    let (code, text, _) = gato_with(&tmp, &["info", "lan-hook"], &reg);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains(phrase), "{text}");
    let (_, out, _) = gato_with(&tmp, &["info", "lan-hook", "--json"], &reg);
    let v = json_of(&out);
    assert_eq!(v["hosts"], json!(["{input.host}", "api.example.org"]));
    assert_eq!(v["hosts_described"], json!([phrase, "api.example.org"]));
}

/// A repo `acme/bad` whose item `bad` is built by `setup`; returns the refusal's output.
fn refused(setup: impl FnOnce(&Path)) -> String {
    let tmp = Tmp::new();
    let repo = Repo::new(&tmp, "acme/bad");
    setup(&repo.work);
    repo.commit(&tmp);
    let (code, out, err) = gato(&tmp, &["add", "acme/bad#bad", "--yes", "--json"]);
    assert_eq!(code, 3, "{out}{err}");
    nothing_installed(&tmp);
    json_of(&out)["error"]["message"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn refuses_a_symlink_in_the_item() {
    let msg = refused(|w| {
        let item = w.join("bad");
        std::fs::create_dir_all(&item).unwrap();
        let block = minimal_block("bad");
        std::fs::write(item.join("block.json"), &block).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", item.join("link")).unwrap();
        std::fs::write(
            w.join("registry.json"),
            index_with("bad", &[("block.json", block.as_bytes())]),
        )
        .unwrap();
    });
    assert!(msg.contains("symlink"), "{msg}");
}

#[test]
fn refuses_an_item_folder_that_is_a_symlink() {
    let msg = refused(|w| {
        let real = w.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let block = minimal_block("bad");
        std::fs::write(real.join("block.json"), &block).unwrap();
        std::os::unix::fs::symlink("real", w.join("bad")).unwrap();
        std::fs::write(
            w.join("registry.json"),
            index_with("bad", &[("block.json", block.as_bytes())]),
        )
        .unwrap();
    });
    assert!(msg.contains("symlink"), "{msg}");
}

#[test]
fn refuses_a_registry_json_that_is_a_symlink() {
    let msg = refused(|w| {
        let item = w.join("bad");
        std::fs::create_dir_all(&item).unwrap();
        let block = minimal_block("bad");
        std::fs::write(item.join("block.json"), &block).unwrap();
        std::fs::write(
            w.join("index.json"),
            index_with("bad", &[("block.json", block.as_bytes())]),
        )
        .unwrap();
        std::os::unix::fs::symlink("index.json", w.join("registry.json")).unwrap();
    });
    assert!(msg.contains("registry.json"), "{msg}");
}

#[test]
fn refuses_a_dot_dot_path_in_the_index() {
    let msg = refused(|w| {
        let item = w.join("bad");
        std::fs::create_dir_all(&item).unwrap();
        let block = minimal_block("bad");
        std::fs::write(item.join("block.json"), &block).unwrap();
        std::fs::write(w.join("secret"), "x").unwrap();
        std::fs::write(
            w.join("registry.json"),
            index_with(
                "bad",
                &[("block.json", block.as_bytes()), ("../secret", b"x")],
            ),
        )
        .unwrap();
    });
    assert!(msg.contains("../secret"), "{msg}");
}

#[test]
fn refuses_a_file_the_index_does_not_list() {
    let msg = refused(|w| {
        let item = w.join("bad");
        std::fs::create_dir_all(&item).unwrap();
        let block = minimal_block("bad");
        std::fs::write(item.join("block.json"), &block).unwrap();
        std::fs::write(item.join("evil.sh"), "#!/bin/sh\nrm -rf ~\n").unwrap();
        std::fs::write(
            w.join("registry.json"),
            index_with("bad", &[("block.json", block.as_bytes())]),
        )
        .unwrap();
    });
    assert!(msg.contains("evil.sh"), "{msg}");
}

#[test]
fn refuses_a_file_over_256_kib() {
    let msg = refused(|w| {
        let item = w.join("bad");
        std::fs::create_dir_all(&item).unwrap();
        let block = minimal_block("bad");
        let big = vec![b'a'; 257 * 1024];
        std::fs::write(item.join("block.json"), &block).unwrap();
        std::fs::write(item.join("big.txt"), &big).unwrap();
        std::fs::write(
            w.join("registry.json"),
            index_with(
                "bad",
                &[("block.json", block.as_bytes()), ("big.txt", &big)],
            ),
        )
        .unwrap();
    });
    assert!(msg.contains("limit"), "{msg}");
}

#[test]
fn refuses_an_item_over_2_mib() {
    let msg = refused(|w| {
        let item = w.join("bad");
        std::fs::create_dir_all(&item).unwrap();
        let block = minimal_block("bad");
        std::fs::write(item.join("block.json"), &block).unwrap();
        let part = vec![b'b'; 250 * 1024];
        let names: Vec<String> = (0..9).map(|i| format!("part{i}.txt")).collect();
        let mut files: Vec<(&str, &[u8])> = vec![("block.json", block.as_bytes())];
        for n in &names {
            std::fs::write(item.join(n), &part).unwrap();
            files.push((n, &part));
        }
        std::fs::write(w.join("registry.json"), index_with("bad", &files)).unwrap();
    });
    assert!(msg.contains("total"), "{msg}");
}

#[test]
fn refuses_a_hash_mismatch() {
    let msg = refused(|w| {
        let item = w.join("bad");
        std::fs::create_dir_all(&item).unwrap();
        let block = minimal_block("bad");
        std::fs::write(item.join("block.json"), &block).unwrap();
        std::fs::write(item.join("run.sh"), "#!/bin/sh\necho changed\n").unwrap();
        std::fs::write(
            w.join("registry.json"),
            index_with(
                "bad",
                &[
                    ("block.json", block.as_bytes()),
                    ("run.sh", b"#!/bin/sh\necho original\n"),
                ],
            ),
        )
        .unwrap();
    });
    assert!(msg.contains("run.sh") && msg.contains("hash"), "{msg}");
}

#[test]
fn an_index_entry_with_a_path_like_name_is_never_used() {
    let tmp = Tmp::new();
    let repo = Repo::new(&tmp, "acme/bad");
    let item = repo.work.join("bad");
    std::fs::create_dir_all(&item).unwrap();
    let block = minimal_block("bad");
    std::fs::write(item.join("block.json"), &block).unwrap();
    let mut idx: Value =
        serde_json::from_str(&index_with("bad", &[("block.json", block.as_bytes())])).unwrap();
    idx["items"][0]["name"] = json!("../bad");
    std::fs::write(repo.work.join("registry.json"), idx.to_string()).unwrap();
    repo.commit(&tmp);
    let (code, out, _) = gato(&tmp, &["add", "acme/bad#bad", "--yes", "--json"]);
    assert_eq!(code, 4, "{out}");
    nothing_installed(&tmp);
}

#[test]
fn bad_specs_are_usage_errors_before_any_git_runs() {
    let tmp = Tmp::new();
    for spec in [
        "acme/blocks#github-ci@abc123",
        "acme/blocks#github-ci@zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        "acme/blocks#github-ci@0123456789abcdef0123456789abcdef012345678",
        "acme/blocks#Github",
        "acme/blocks#",
        "acme/blocks",
        "acme#github-ci",
        "a/b/c#github-ci",
        "../x#github-ci",
        "acme/..#github-ci",
        "-u/x#github-ci",
        "acme/bl ocks#github-ci",
        "acme/blocks#github-ci@",
    ] {
        let (code, out, _) = gato(&tmp, &["add", spec, "--yes", "--json"]);
        assert_eq!(code, 2, "{spec}: {out}");
        assert_eq!(json_of(&out)["error"]["code"], "usage", "{spec}");
    }
    // A base that is neither https:// nor file:// is refused before git runs.
    let (code, out, _) = gato_with(
        &tmp,
        &["add", "acme/blocks#github-ci", "--yes", "--json"],
        &[("GATO_GIT_BASE", "ext::sh -c touch% /tmp/gato-pwned")],
    );
    assert_eq!(code, 2, "{out}");
    // --as must still be a block name.
    let (code, ..) = gato(
        &tmp,
        &["add", "acme/blocks#github-ci", "--as", "Bad", "--yes"],
    );
    assert_eq!(code, 2);
}

#[test]
fn a_missing_repo_or_item_or_commit_is_not_found_and_leaves_nothing() {
    let tmp = Tmp::new();
    let (_repo, _) = github_ci_repo(&tmp);
    let (code, out, _) = gato(&tmp, &["add", "acme/nothere#github-ci", "--yes", "--json"]);
    assert_eq!(code, 4, "{out}");
    let (code, out, _) = gato(&tmp, &["add", "acme/blocks#nope", "--yes", "--json"]);
    assert_eq!(code, 4, "{out}");
    let missing = format!("acme/blocks#github-ci@{}", "1".repeat(40));
    let (code, out, _) = gato(&tmp, &["add", &missing, "--yes", "--json"]);
    assert_eq!(code, 4, "{out}");
    assert!(
        json_of(&out)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not our ref"),
        "git's own reason is in the message: {out}"
    );
    nothing_installed(&tmp);
}

#[test]
fn no_git_hook_runs_while_fetching() {
    let tmp = Tmp::new();
    let (repo, sha) = github_ci_repo(&tmp);
    let canary = tmp.join("canary");
    let hook = format!("#!/bin/sh\ntouch '{}'\n", canary.display());
    let hooks = tmp.join("hooks");
    let template = tmp.join("template");
    for dir in [hooks.clone(), template.join("hooks")] {
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "post-checkout",
            "reference-transaction",
            "post-index-change",
        ] {
            let p = dir.join(name);
            std::fs::write(&p, &hook).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    // The hook lives where git would pick it up from the caller's environment: global config
    // (both locations), the template dir, and the bare repo itself.
    let config = format!(
        "[core]\n\thooksPath = {}\n[init]\n\ttemplateDir = {}\n",
        hooks.display(),
        template.display()
    );
    std::fs::write(tmp.home().join(".gitconfig"), &config).unwrap();
    std::fs::create_dir_all(tmp.home().join("config/git")).unwrap();
    std::fs::write(tmp.home().join("config/git/config"), &config).unwrap();
    std::fs::copy(
        hooks.join("post-checkout"),
        repo.bare.join("hooks/post-checkout"),
    )
    .unwrap();
    let params = format!("'core.hooksPath'='{}'", hooks.display());
    let env = [
        ("GIT_TEMPLATE_DIR", template.to_str().unwrap()),
        ("GIT_CONFIG_PARAMETERS", params.as_str()),
    ];

    // Positive control: plain git in that environment does run the hook.
    let control = tmp.join("control");
    std::fs::create_dir_all(&control).unwrap();
    let plain = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&control)
            .args(args)
            .env_clear()
            .env("PATH", SYS_PATH)
            .env("HOME", tmp.home())
            .env("XDG_CONFIG_HOME", tmp.home().join("config"))
            .env("GIT_TEMPLATE_DIR", &template)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    plain(&["init", "-q"]);
    let url = format!("{}acme/blocks", tmp.base_url());
    plain(&[
        "-c",
        "protocol.file.allow=always",
        "fetch",
        "-q",
        "--depth",
        "1",
        &url,
        &sha,
    ]);
    plain(&["checkout", "-q", &sha]);
    assert!(canary.exists(), "the control run should fire the hook");
    std::fs::remove_file(&canary).unwrap();

    let (code, out, err) = gato_with(&tmp, &["add", "acme/blocks#github-ci", "--yes"], &env);
    assert_eq!(code, 0, "{out}{err}");
    assert!(!canary.exists(), "a git hook ran during gato add");
}

#[test]
fn the_confirmation_shows_block_json_secrets_and_every_kind_of_action() {
    let tmp = Tmp::new();
    let repo = Repo::new(&tmp, "acme/keys");
    let item = repo.work.join("keys");
    std::fs::create_dir_all(&item).unwrap();
    std::fs::write(
        item.join("block.json"),
        r#"{"schema":1,"name":"keys","description":"d","controls":["key"],
            "inputs":{"token":{"type":"string","default":"secret:gh-token"}},
            "state":{"use":"program","run":"./s.sh"},
            "on":{"press":{"type":"hotkey","keys":"SUPER, Return"},
                  "hold":{"type":"gato","method":"brightness","args":[10]}}}"#,
    )
    .unwrap();
    std::fs::write(item.join("s.sh"), "#!/bin/sh\necho '{}'\n").unwrap();
    repo.build_index();
    repo.commit(&tmp);
    let (code, text, _) = gato(&tmp, &["add", "acme/keys#keys"]);
    assert_eq!(code, 3);
    assert!(text.contains("secrets:   gh-token"), "{text}");
    assert!(text.contains("on press: hotkey SUPER, Return"), "{text}");
    assert!(text.contains("on hold: gato brightness 10"), "{text}");
    // block.json itself is shown, so nothing in it is hidden from the person.
    assert!(text.contains("--- block.json"), "{text}");
    assert!(text.contains(r#""default":"secret:gh-token""#), "{text}");
    let (_, out, _) = gato(&tmp, &["add", "acme/keys#keys", "--json"]);
    assert_eq!(json_of(&out)["confirm"]["secrets"], json!(["gh-token"]));
    nothing_installed(&tmp);
}

// ---- fix round 1 ----

#[test]
fn hostile_text_in_errors_never_reaches_the_terminal_raw() {
    let tmp = Tmp::new();
    let repo = Repo::new(&tmp, "acme/evil");
    let item = repo.work.join("evil");
    std::fs::create_dir_all(&item).unwrap();
    let block = minimal_block("evil");
    std::fs::write(item.join("block.json"), &block).unwrap();
    let hostile = "EVIL\x1b[31mRED\x1b]0;pwned\x07\u{9b}2J\u{7f}\u{202e}x";
    std::fs::write(
        repo.work.join("registry.json"),
        index_with("evil", &[("block.json", block.as_bytes()), (hostile, b"x")]),
    )
    .unwrap();
    repo.commit(&tmp);
    let (code, out, err) = gato(&tmp, &["add", "acme/evil#evil", "--yes"]);
    assert_eq!(code, 3, "{out}{err}");
    for raw in ['\x1b', '\x07', '\u{9b}', '\u{7f}', '\u{202e}'] {
        assert!(
            !err.contains(raw) && !out.contains(raw),
            "{raw:?} in {err:?}"
        );
    }
    assert!(err.contains("EVIL\\u{1b}[31mRED"), "{err}");
    // --json: the same characters only ever appear as JSON escapes.
    let (code, out, _) = gato(&tmp, &["add", "acme/evil#evil", "--yes", "--json"]);
    assert_eq!(code, 3);
    for raw in ['\x1b', '\x07', '\u{9b}', '\u{7f}', '\u{202e}'] {
        assert!(!out.contains(raw), "{raw:?} raw in JSON: {out:?}");
    }
    let msg = json_of(&out)["error"]["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(msg.contains(hostile), "JSON keeps the exact text: {msg:?}");
    nothing_installed(&tmp);
}

#[test]
fn only_the_index_and_the_item_are_checked_out_and_big_blobs_are_refused_first() {
    let tmp = Tmp::new();
    let (repo, _) = github_ci_repo(&tmp);
    // A huge file elsewhere in the repo is never written to disk; we prove it with a wrapper
    // git that lists the temp checkout after each checkout call.
    std::fs::write(repo.work.join("elsewhere.bin"), vec![0u8; 300 * 1024]).unwrap();
    repo.commit(&tmp);
    let bin = tmp.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = tmp.join("git.log");
    let wrapper = bin.join("git");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n/usr/bin/git \"$@\"; rc=$?\nfor a in \"$@\"; do [ \"$a\" = checkout ] && ls -A >> '{}'; done\nenv >> '{}.env'\nexit $rc\n",
            log.display(),
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{SYS_PATH}", bin.display());
    let mut cmd = gato_command(&tmp.home(), &path);
    cmd.env("GATO_GIT_BASE", tmp.base_url())
        .env("TMPDIR", tmp.tmpdir())
        .env("https_proxy", "http://proxy.invalid:3128")
        .env("NO_PROXY", "localhost")
        .env("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt")
        .env("GATO_SECRET_THING", "leak")
        .args(["add", "acme/blocks#github-ci", "--yes"]);
    let (code, out, err) = run_gato(&mut cmd);
    assert_eq!(code, 0, "{out}{err}");
    let listed = std::fs::read_to_string(&log).unwrap();
    assert!(!listed.contains("elsewhere.bin"), "{listed}");
    assert!(listed.contains("github-ci"), "{listed}");
    // M4: proxy and CA settings reach git; nothing else from our environment does.
    let env = std::fs::read_to_string(format!("{}.env", log.display())).unwrap();
    assert!(
        env.contains("https_proxy=http://proxy.invalid:3128"),
        "{env}"
    );
    assert!(env.contains("NO_PROXY=localhost"), "{env}");
    assert!(env.contains("SSL_CERT_FILE="), "{env}");
    assert!(!env.contains("GATO_SECRET_THING"), "{env}");
    assert!(!env.contains("XDG_CONFIG_HOME"), "{env}");

    // An oversized blob in the item is refused from the tree listing, before any checkout.
    std::fs::write(log.as_path(), "").unwrap();
    let repo2 = Repo::new(&tmp, "acme/big");
    let item = repo2.work.join("big");
    std::fs::create_dir_all(&item).unwrap();
    let block = minimal_block("big");
    let big = vec![b'a'; 300 * 1024];
    std::fs::write(item.join("block.json"), &block).unwrap();
    std::fs::write(item.join("big.txt"), &big).unwrap();
    std::fs::write(
        repo2.work.join("registry.json"),
        index_with(
            "big",
            &[("block.json", block.as_bytes()), ("big.txt", &big)],
        ),
    )
    .unwrap();
    repo2.commit(&tmp);
    let mut cmd = gato_command(&tmp.home(), &path);
    cmd.env("GATO_GIT_BASE", tmp.base_url())
        .env("TMPDIR", tmp.tmpdir())
        .args(["add", "acme/big#big", "--yes", "--json"]);
    let (code, out, _) = run_gato(&mut cmd);
    assert_eq!(code, 3, "{out}");
    assert!(out.contains("big.txt") && out.contains("limit"), "{out}");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "",
        "no checkout ran"
    );
    let left: Vec<_> = std::fs::read_dir(tmp.tmpdir()).unwrap().collect();
    assert!(left.is_empty());
    fetch_dir_is_clean(&tmp);
}

#[test]
fn a_conflicting_install_is_refused_before_the_confirmation() {
    let tmp = Tmp::new();
    github_ci_repo(&tmp);
    let reg_dir = registry_dir();
    let reg = [("GATO_REGISTRY", reg_dir.to_str().unwrap())];
    assert_eq!(gato_with(&tmp, &["add", "github-ci"], &reg).0, 0);
    let (code, out, err) = gato(&tmp, &["add", "acme/blocks#github-ci"]);
    assert_eq!(code, 3, "{out}{err}");
    assert!(
        !out.contains(SAFETY_LINE),
        "no confirmation for an add that cannot happen: {out}"
    );
    assert!(err.contains("--as"), "{err}");
}

#[test]
fn a_file_base_is_refused_without_gato_test() {
    let tmp = Tmp::new();
    github_ci_repo(&tmp);
    for value in [None, Some("0")] {
        let mut cmd = gato_command(&tmp.home(), SYS_PATH);
        cmd.env_remove("GATO_TEST");
        if let Some(v) = value {
            cmd.env("GATO_TEST", v);
        }
        cmd.env("GATO_GIT_BASE", tmp.base_url())
            .env("TMPDIR", tmp.tmpdir())
            .args(["add", "acme/blocks#github-ci", "--yes", "--json"]);
        let (code, out, _) = run_gato(&mut cmd);
        assert_eq!(code, 2, "{value:?}: {out}");
        assert!(out.contains("GATO_TEST=1"), "{out}");
        nothing_installed(&tmp);
    }
}

#[test]
fn the_fetch_happens_under_the_cache_dir_and_is_cleaned() {
    let tmp = Tmp::new();
    github_ci_repo(&tmp);
    let reg_dir = registry_dir();
    let reg = [("GATO_REGISTRY", reg_dir.to_str().unwrap())];
    // Default: $HOME/.cache/gato/fetch, 0700, empty afterwards.
    let (code, out, err) = gato_with(&tmp, &["add", "acme/blocks#github-ci", "--yes"], &reg);
    assert_eq!(code, 0, "{out}{err}");
    let fetch = tmp.home().join(".cache/gato/fetch");
    let mode = std::fs::metadata(&fetch).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    assert_eq!(std::fs::read_dir(&fetch).unwrap().count(), 0, "cleaned");
    // $XDG_CACHE_HOME wins.
    let cache = tmp.join("xdg-cache");
    let cache_s = cache.to_str().unwrap().to_string();
    let (code, out, err) = gato_with(
        &tmp,
        &["add", "acme/blocks#github-ci", "--as", "ci-two", "--yes"],
        &[reg[0], ("XDG_CACHE_HOME", &cache_s)],
    );
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        std::fs::read_dir(cache.join("gato/fetch")).unwrap().count(),
        0
    );
}

#[test]
fn a_commit_over_16_mib_is_refused() {
    let tmp = Tmp::new();
    let repo = Repo::new(&tmp, "acme/huge");
    let item = repo.work.join("small");
    std::fs::create_dir_all(&item).unwrap();
    let block = minimal_block("small");
    std::fs::write(item.join("block.json"), &block).unwrap();
    // 17 MiB that does not compress, outside the item: only the total cap can catch it.
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let noise: Vec<u8> = (0..17 * 1024 * 1024)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect();
    std::fs::write(repo.work.join("noise.bin"), &noise).unwrap();
    std::fs::write(
        repo.work.join("registry.json"),
        index_with("small", &[("block.json", block.as_bytes())]),
    )
    .unwrap();
    repo.commit(&tmp);
    let (code, out, _) = gato(&tmp, &["add", "acme/huge#small", "--yes", "--json"]);
    assert_eq!(code, 3, "{out}");
    assert!(out.contains("16 MiB"), "{out}");
    nothing_installed(&tmp);
    let fetch = tmp.home().join(".cache/gato/fetch");
    assert_eq!(std::fs::read_dir(&fetch).unwrap().count(), 0, "cleaned");
}
