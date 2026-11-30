//! `gato add owner/repo#item[@sha]`: install a block from a git repository, pinned to one commit.
//!
//! This is the only `gato` command that reaches the network (the daemon in the same binary does
//! too: `http` sources and cover art, each under its own rules), and what it installs runs later
//! when a key is pressed, so everything fetched is treated as hostile:
//! - git runs from an argv (never a shell) with a cleared environment, no user or system config,
//!   hooks pointed at `/dev/null`, only the one transport the base URL uses, and a timeout;
//! - the tree is checked for symlinks and submodules before checkout and again on disk, and the
//!   item must match the repo's `registry.json` exactly, within the size limits;
//! - the person sees every file (with its hash), host, path, program and command, and the text of
//!   every text file, before anything is written. Control characters in that text are shown, not
//!   sent to the terminal.

use super::blockcopy::{self, check_index_entry, install_as, verify_source, Provenance};
use super::out::{clean, CliError};
use super::registry::{self, Item, INDEX_FILE, MAX_FILE, MAX_ITEM};
use super::Ctx;
use crate::paths;
use serde_json::{json, Map, Value};
use std::ffi::OsString;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The line every confirmation ends with.
pub const NOTICE: &str =
    "Hashes prove these files match the repo's registry.json, not that they are safe.";
/// Where `owner/repo` is looked up unless `GATO_GIT_BASE` says otherwise.
pub const DEFAULT_BASE: &str = "https://github.com/";
/// The longest any one git call may take.
const GIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Proxy and CA settings passed through to git when set; nothing else of the caller's environment.
const PASS_ENV: &[&str] = &[
    "https_proxy",
    "HTTPS_PROXY",
    "http_proxy",
    "HTTP_PROXY",
    "no_proxy",
    "NO_PROXY",
    "all_proxy",
    "ALL_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];
/// Lines of each file's text shown in the confirmation.
const PREVIEW_LINES: usize = 200;
/// Most of git's stderr quoted in an error.
const STDERR_CAP: usize = 1500;
/// Most of git's stdout read back (a tree listing of a large repo stays well under this).
const STDOUT_CAP: u64 = 16 * 1024 * 1024;

/// A parsed `owner/repo#item[@sha]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// `owner/repo`.
    pub repo: String,
    pub item: String,
    /// A full 40-hex commit, lowercase.
    pub sha: Option<String>,
}

impl Spec {
    /// What `.gato-source.json` records as the source.
    pub fn source(&self) -> String {
        format!("{}#{}", self.repo, self.item)
    }
}

fn repo_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Parse `owner/repo#item[@sha]`; anything else is a usage error (2).
pub fn parse_spec(text: &str) -> Result<Spec, CliError> {
    let bad = |why: &str| {
        CliError::usage(format!(
            "'{}' is not owner/repo#item[@sha]: {why}",
            clean(text)
        ))
    };
    let (repo, rest) = text.split_once('#').ok_or_else(|| bad("missing #item"))?;
    let (item, sha) = match rest.split_once('@') {
        Some((i, s)) => (i, Some(s)),
        None => (rest, None),
    };
    let ok_repo = matches!(repo.split('/').collect::<Vec<_>>().as_slice(),
        [owner, name] if repo_segment(owner) && repo_segment(name));
    if !ok_repo {
        return Err(bad("owner/repo may use A-Z, a-z, 0-9, _ . and -"));
    }
    if !crate::block::valid_name(item) {
        return Err(bad("the item is a block name (a-z, 0-9 and -)"));
    }
    let sha = match sha {
        None => None,
        Some(s) if is_full_sha(s) => Some(s.to_ascii_lowercase()),
        Some(_) => return Err(bad("@sha must be a full 40-character commit hash")),
    };
    Ok(Spec {
        repo: repo.to_string(),
        item: item.to_string(),
        sha,
    })
}

/// The base URL and the one transport git may use with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    pub url: String,
    pub scheme: &'static str,
}

impl Base {
    /// `$GATO_GIT_BASE` (default `https://github.com/`). Only `https://` is allowed, and
    /// `file://` with `GATO_TEST=1` (the test suite's local repositories).
    pub fn from_env() -> Result<Base, CliError> {
        let raw = match std::env::var("GATO_GIT_BASE") {
            Ok(v) if !v.is_empty() => v,
            _ => DEFAULT_BASE.to_string(),
        };
        Base::parse(&raw, super::test_mode())
    }

    /// `allow_file`: accept a `file://` base (tests only).
    pub fn parse(raw: &str, allow_file: bool) -> Result<Base, CliError> {
        let scheme = if raw.starts_with("https://") {
            "https"
        } else if raw.starts_with("file://") {
            if !allow_file {
                return Err(CliError::usage(
                    "GATO_GIT_BASE: file:// is a test hook and needs GATO_TEST=1",
                ));
            }
            "file"
        } else {
            let allowed = if allow_file {
                "https:// or file://"
            } else {
                "https://"
            };
            return Err(CliError::usage(format!(
                "GATO_GIT_BASE must start with {allowed} (it is '{}')",
                clean(raw)
            )));
        };
        if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(CliError::usage(
                "GATO_GIT_BASE must not contain spaces or control characters",
            ));
        }
        let mut url = raw.to_string();
        if !url.ends_with('/') {
            url.push('/');
        }
        Ok(Base { url, scheme })
    }

    /// The clone URL of `owner/repo` (GitHub's gets `.git`).
    pub fn repo_url(&self, repo: &str) -> String {
        if self.url == DEFAULT_BASE {
            format!("{}{repo}.git", self.url)
        } else {
            format!("{}{repo}", self.url)
        }
    }
}

/// The most a fetch may put on disk (the commit's objects; the item itself is capped at
/// [`MAX_ITEM`]). Checked while git runs and after it; over it, git is stopped and nothing is
/// installed.
const MAX_FETCH: u64 = 16 * 1024 * 1024;
/// A leftover fetch folder (a killed run) older than this is removed by the next `gato add`.
const STALE_FETCH: Duration = Duration::from_secs(24 * 60 * 60);

/// Where fetches happen: `$XDG_CACHE_HOME/gato/fetch` (0700), on disk rather than in a tmpfs
/// `/tmp` (RAM). Not a symlink.
fn fetch_root() -> Result<PathBuf, CliError> {
    let root = paths::cache_home().join("gato").join("fetch");
    let at = |e: String| CliError::refused(e).at(root.display().to_string());
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .map_err(|e| at(format!("cannot make the fetch folder: {e}")))?;
    let meta = std::fs::symlink_metadata(&root)
        .map_err(|e| at(format!("cannot read the fetch folder: {e}")))?;
    if !meta.is_dir() {
        return Err(at("the fetch folder is not a folder".into()));
    }
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| at(format!("cannot make the fetch folder private: {e}")))?;
    // Clean what a killed run left behind (never a folder a running `gato add` could still use).
    if let Ok(entries) = std::fs::read_dir(&root) {
        for e in entries.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > STALE_FETCH);
            if old && e.file_name().to_string_lossy().starts_with("gato-add-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    Ok(root)
}

/// Bytes of the regular files under `dir` (symlinks are not followed). Stops counting past `max`.
fn dir_size(dir: &Path, max: u64) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let Ok(m) = std::fs::symlink_metadata(e.path()) else {
                continue;
            };
            if m.is_dir() {
                stack.push(e.path());
            } else if m.is_file() {
                total = total.saturating_add(m.len());
                if total > max {
                    return total;
                }
            }
        }
    }
    total
}

/// A private fetch folder under [`fetch_root`], removed on drop (every exit path, including
/// errors and timeouts).
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<TempDir, CliError> {
        let base = fetch_root()?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        for n in 0..100u32 {
            let dir = base.join(format!("gato-add-{}-{nanos}-{n}", std::process::id()));
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(TempDir(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(CliError::refused(format!("cannot make a temp folder: {e}"))
                        .at(base.display().to_string()))
                }
            }
        }
        Err(CliError::refused("cannot make a temp folder").at(base.display().to_string()))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// How git is run: argv only, cleared environment, no config but ours, no hooks, one transport.
struct Git<'a> {
    tmp: &'a Path,
    scheme: &'static str,
    path_env: OsString,
}

#[derive(Debug)]
enum GitError {
    /// git is not installed.
    Missing,
    /// It ran too long and was killed with its process group.
    TimedOut,
    /// It put more than [`MAX_FETCH`] on disk and was killed with its process group.
    TooLarge,
    /// It exited non-zero; its stderr (cleaned, truncated).
    Failed(String),
    /// Something on our side (temp files).
    Io(String),
}

impl<'a> Git<'a> {
    fn new(tmp: &'a Path, scheme: &'static str) -> Git<'a> {
        Git {
            tmp,
            scheme,
            path_env: std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        }
    }

    /// Run `git <hardening> <args>` in `cwd`; returns stdout.
    fn run(&self, cwd: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
        self.run_watched(cwd, args, None)
    }

    /// [`Git::run`], and while it runs (and once after) `watch` (a folder) must stay within its
    /// byte limit; over it, git is killed and [`GitError::TooLarge`] returned.
    fn run_watched(
        &self,
        cwd: &Path,
        args: &[&str],
        watch: Option<(&Path, u64)>,
    ) -> Result<Vec<u8>, GitError> {
        let io = |e: std::io::Error| GitError::Io(e.to_string());
        let home = self.tmp.join("home");
        std::fs::create_dir_all(&home).map_err(io)?;
        let out_path = self.tmp.join("git.out");
        let err_path = self.tmp.join("git.err");
        let out = std::fs::File::create(&out_path).map_err(io)?;
        let err = std::fs::File::create(&err_path).map_err(io)?;
        let allow = format!("protocol.{}.allow=always", self.scheme);
        let mut cmd = Command::new("git");
        cmd.current_dir(cwd)
            .env_clear()
            .env("PATH", &self.path_env)
            .env("HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .envs(
                PASS_ENV
                    .iter()
                    .filter_map(|k| std::env::var_os(k).map(|v| (*k, v))),
            )
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "protocol.allow=never",
                "-c",
                &allow,
                "-c",
                "credential.helper=",
                "-c",
                "submodule.recurse=false",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .process_group(0);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(GitError::Missing),
            Err(e) => return Err(io(e)),
        };
        let pid = child.id() as i32;
        let started = Instant::now();
        let over = || watch.is_some_and(|(dir, max)| dir_size(dir, max) > max);
        let mut polls = 0u32;
        let status = loop {
            polls = polls.wrapping_add(1);
            let state = child.try_wait().map_err(io)?;
            let failed = match state {
                Some(_) => None,
                None if started.elapsed() >= GIT_TIMEOUT => Some(GitError::TimedOut),
                // Every ~100 ms: walk the watched folder.
                None if polls % 10 == 0 && over() => Some(GitError::TooLarge),
                None => {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
            };
            match (state, failed) {
                (Some(s), _) => break s,
                (None, Some(e)) => {
                    // SAFETY: kill(2) on the child's own process group (still unreaped).
                    unsafe { libc::kill(-pid, libc::SIGKILL) };
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e);
                }
                (None, None) => unreachable!(),
            }
        };
        if over() {
            return Err(GitError::TooLarge);
        }
        if !status.success() {
            let mut text = String::new();
            if let Ok(f) = std::fs::File::open(&err_path) {
                let mut buf = Vec::new();
                let _ = f.take(STDERR_CAP as u64 * 4).read_to_end(&mut buf);
                text = String::from_utf8_lossy(&buf).trim().to_string();
            }
            let mut text = clean(&text.replace('\n', " | "));
            if text.len() > STDERR_CAP {
                let mut cut = STDERR_CAP;
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
                text.push_str("...");
            }
            return Err(GitError::Failed(text));
        }
        let meta = std::fs::metadata(&out_path).map_err(io)?;
        if meta.len() > STDOUT_CAP {
            return Err(GitError::Failed(
                "git printed more than gato will read".into(),
            ));
        }
        std::fs::read(&out_path).map_err(io)
    }
}

fn git_error(what: &str, e: GitError, not_found: bool) -> CliError {
    match e {
        GitError::Missing => CliError::not_found("git is not installed (not on PATH)"),
        GitError::TimedOut => CliError::refused(format!(
            "{what}: git took longer than {} s and was stopped",
            GIT_TIMEOUT.as_secs()
        )),
        GitError::TooLarge => CliError::refused(format!(
            "{what}: the commit is over {} MiB; gato add does not fetch repositories that large",
            MAX_FETCH / (1024 * 1024)
        )),
        GitError::Io(m) => CliError::refused(format!("{what}: {m}")),
        GitError::Failed(m) if not_found => CliError::not_found(format!("{what}: {m}")),
        GitError::Failed(m) => CliError::refused(format!("{what}: {m}")),
    }
}

/// A fetched commit checked out in a temp folder.
struct Checkout {
    scheme: &'static str,
    repo: PathBuf,
    sha: String,
    url: String,
    /// The commit has a `<item>/` folder.
    item_present: bool,
    _tmp: TempDir,
}

/// Resolve the commit, fetch only it, refuse symlinks, submodules and oversized files in the item
/// and the index (from the tree listing, before anything is written), and check out the index.
/// Nothing from the repo is executed.
fn fetch(spec: &Spec, base: &Base) -> Result<Checkout, CliError> {
    let url = base.repo_url(&spec.repo);
    let tmp = TempDir::new()?;
    let git = Git::new(&tmp.0, base.scheme);
    let sha = match &spec.sha {
        Some(s) => s.clone(),
        None => {
            let out = git
                .run(&tmp.0, &["ls-remote", "--", &url, "HEAD"])
                .map_err(|e| git_error(&format!("cannot read {}", clean(&url)), e, true))?;
            let text = String::from_utf8_lossy(&out);
            let head = text
                .lines()
                .find_map(|l| l.strip_suffix("\tHEAD"))
                .filter(|s| is_full_sha(s))
                .ok_or_else(|| {
                    CliError::not_found(format!(
                        "{} has no default branch to install from",
                        clean(&url)
                    ))
                })?;
            head.to_ascii_lowercase()
        }
    };
    let repo = tmp.0.join("repo");
    git.run(&tmp.0, &["init", "-q", "--template=", "repo"])
        .map_err(|e| git_error("cannot set up a temp repository", e, false))?;
    // No `--filter=blob:limit=...`: the size check below lists the tree with `ls-tree -l`, which
    // would make git fetch every filtered-out blob lazily (or fail). The fetch is bounded by
    // MAX_FETCH on disk and GIT_TIMEOUT instead.
    git.run_watched(
        &repo,
        &[
            "fetch",
            "-q",
            "--depth",
            "1",
            "--no-tags",
            "--no-recurse-submodules",
            "--",
            &url,
            &sha,
        ],
        Some((&repo, MAX_FETCH)),
    )
    .map_err(|e| {
        git_error(
            &format!("cannot get commit {sha} from {}", clean(&url)),
            e,
            true,
        )
    })?;
    let listing = git
        .run(&repo, &["ls-tree", "-r", "-l", "-z", "--full-tree", &sha])
        .map_err(|e| git_error("cannot list the commit", e, false))?;
    let item_present = check_tree(&listing, &spec.item)?;
    let co = Checkout {
        scheme: base.scheme,
        repo,
        sha,
        url,
        item_present,
        _tmp: tmp,
    };
    co.checkout(INDEX_FILE)?;
    Ok(co)
}

impl Checkout {
    /// Write one path of the commit (a file or a folder) into the temp repo; nothing else of the
    /// commit is ever written. The path is literal (no pathspec magic or globs).
    fn checkout(&self, path: &str) -> Result<(), CliError> {
        let git = Git::new(&self._tmp.0, self.scheme);
        git.run(
            &self.repo,
            &[
                "--literal-pathspecs",
                "checkout",
                "-q",
                "--no-recurse-submodules",
                &self.sha,
                "--",
                path,
            ],
        )
        .map(|_| ())
        .map_err(|e| git_error(&format!("cannot check out {}", clean(path)), e, false))
    }
}

/// `git ls-tree -r -l -z` output: the index and every file of the item must be plain files (no
/// symlink, no submodule) within the size limits, and the index must exist. Returns whether the
/// commit has an `<item>/` folder.
fn check_tree(listing: &[u8], item: &str) -> Result<bool, CliError> {
    let prefix = format!("{item}/");
    let mut has_index = false;
    let mut item_present = false;
    let mut total = 0u64;
    for rec in listing.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let rec = String::from_utf8_lossy(rec);
        let Some((meta, path)) = rec.split_once('\t') else {
            continue;
        };
        let fields: Vec<&str> = meta.split_whitespace().collect();
        let mode = fields.first().copied().unwrap_or("");
        let ours = path == INDEX_FILE || path == item || path.starts_with(&prefix);
        if !ours {
            continue;
        }
        match mode {
            "100644" | "100755" => {}
            "120000" => {
                return Err(CliError::refused(format!(
                    "'{}' is a symlink; symlinks are not allowed in a block or its index",
                    clean(path)
                )))
            }
            "160000" => {
                return Err(CliError::refused(format!(
                    "'{}' is a submodule; submodules are not allowed in a block",
                    clean(path)
                )))
            }
            other => {
                return Err(CliError::refused(format!(
                    "'{}' has an unexpected file mode {}",
                    clean(path),
                    clean(other)
                )))
            }
        }
        let size: u64 = fields
            .get(3)
            .and_then(|s| s.parse().ok())
            .unwrap_or(u64::MAX);
        if path == INDEX_FILE {
            has_index = true;
            if size > MAX_ITEM {
                return Err(CliError::refused(format!(
                    "{INDEX_FILE} is {size} bytes; the limit is {MAX_ITEM}"
                )));
            }
            continue;
        }
        item_present = true;
        if size > MAX_FILE {
            return Err(CliError::refused(format!(
                "'{}' is {size} bytes; the limit is {MAX_FILE}",
                clean(path)
            )));
        }
        total += size;
        if total > MAX_ITEM {
            return Err(CliError::refused(format!(
                "item '{}' is over {MAX_ITEM} bytes in total",
                clean(item)
            )));
        }
    }
    if !has_index {
        return Err(CliError::not_found(format!(
            "the repository has no {INDEX_FILE} at its root (make one with gato registry build .)"
        )));
    }
    Ok(item_present)
}

/// Read the checked-out index: a regular file (not a symlink), at most [`MAX_ITEM`] bytes.
fn read_index(repo: &Path) -> Result<registry::Index, CliError> {
    let path = repo.join(INDEX_FILE);
    let shown = INDEX_FILE;
    let meta = std::fs::symlink_metadata(&path)
        .map_err(|e| CliError::not_found(format!("cannot read {INDEX_FILE}: {e}")))?;
    if !meta.is_file() {
        return Err(CliError::refused(format!(
            "{INDEX_FILE} is not a regular file (symlinks are not allowed)"
        )));
    }
    if meta.len() > MAX_ITEM {
        return Err(CliError::refused(format!(
            "{INDEX_FILE} is over {MAX_ITEM} bytes"
        )));
    }
    let mut text = String::new();
    std::fs::File::open(&path)
        .and_then(|f| f.take(MAX_ITEM + 1).read_to_string(&mut text))
        .map_err(|e| CliError::refused(format!("cannot read {INDEX_FILE}: {e}")))?;
    registry::parse_index(&text, shown)
}

/// What a block can run, from its raw `block.json`: the `program` state's command line, every
/// `command`, `hotkey`, `gato`, `http` and `obs` action under `on` (through toggles and
/// sequences; an `http` action as `http <METHOD> <url as written>`, an `obs` one as
/// `obs <request> <data>`, a hotkey with a `window` as `hotkey <keys> to window <class>`) and
/// the `act` script.
fn commands(raw: &Value) -> Vec<Value> {
    fn walk(action: &Value, from: &str, out: &mut Vec<Value>) {
        match action["type"].as_str() {
            Some("command") => {
                if let Some(run) = action["run"].as_str() {
                    out.push(json!({"from": from, "run": run}));
                }
            }
            Some("toggle") => {
                walk(&action["then"], &format!("{from} (then)"), out);
                walk(&action["else"], &format!("{from} (else)"), out);
            }
            Some("sequence") => {
                for (i, step) in action["steps"].as_array().into_iter().flatten().enumerate() {
                    walk(step, &format!("{from} (step {})", i + 1), out);
                }
            }
            Some("hotkey") => {
                if let Some(keys) = action["keys"].as_str() {
                    let run = match action["window"].as_str() {
                        Some(window) => format!("hotkey {keys} to window {window}"),
                        None => format!("hotkey {keys}"),
                    };
                    out.push(json!({"from": from, "run": run}));
                }
            }
            Some("http") => {
                let method = action["method"].as_str().unwrap_or("?");
                let url = action["url"].as_str().unwrap_or("?");
                out.push(json!({"from": from, "run": format!("http {method} {url}")}));
            }
            Some("obs") => {
                let request = action["request"].as_str().unwrap_or("?");
                let line = match action.get("data").filter(|d| !d.is_null()) {
                    Some(d) => format!("obs {request} {d}"),
                    None => format!("obs {request}"),
                };
                out.push(json!({"from": from, "run": line}));
            }
            Some("gato") => {
                let method = action["method"].as_str().unwrap_or("");
                let mut line = format!("gato {method}");
                for a in action["args"].as_array().into_iter().flatten() {
                    line.push(' ');
                    line.push_str(&a.to_string());
                }
                out.push(json!({"from": from, "run": line}));
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    let state = &raw["state"];
    if state["use"] == "program" {
        if let Some(run) = state["run"].as_str() {
            let mut line = run.to_string();
            for a in state["args"].as_array().into_iter().flatten() {
                line.push(' ');
                match a.as_str() {
                    Some(s) => line.push_str(s),
                    None => line.push_str(&a.to_string()),
                }
            }
            out.push(json!({"from": "state (program)", "run": line}));
        }
    }
    if let Some(on) = raw["on"].as_object() {
        for (event, action) in on {
            walk(action, &format!("on {event}"), &mut out);
        }
    }
    if let Some(act) = raw["act"].as_str() {
        out.push(json!({"from": "act", "run": act}));
    }
    out
}

/// Every keyring secret the block names (`"secret:<name>"` anywhere in block.json, such as an
/// input default or a header), sorted.
fn secrets(raw: &Value) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(_) => {
                if let Some(name) = crate::secrets::secret_name(v) {
                    out.push(name.to_string());
                }
            }
            Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
            Value::Object(m) => m.values().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(raw, &mut out);
    out.sort();
    out.dedup();
    out
}

/// Each file of the item for the confirmation: hash, size, executable flag and, for text
/// (block.json included), the first [`PREVIEW_LINES`] lines and the line count.
fn file_entries(dir: &Path, item: &Item) -> Result<Vec<Value>, CliError> {
    let mut out = Vec::new();
    for f in &item.files {
        let path = dir.join(&f.path);
        let shown = path.display().to_string();
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| CliError::refused(format!("cannot read: {e}")).at(&shown))?;
        let bytes = std::fs::read(&path)
            .map_err(|e| CliError::refused(format!("cannot read: {e}")).at(&shown))?;
        let mut entry = json!({
            "path": f.path,
            "sha256": f.sha256,
            "bytes": bytes.len(),
            "executable": meta.permissions().mode() & 0o111 != 0,
        });
        match std::str::from_utf8(&bytes) {
            Ok(text) if !text.contains('\0') => {
                let lines: Vec<&str> = text.lines().collect();
                entry["lines"] = json!(lines.len());
                let mut shown_text = lines[..lines.len().min(PREVIEW_LINES)].join("\n");
                if !shown_text.is_empty() {
                    shown_text.push('\n');
                }
                entry["text"] = json!(shown_text);
            }
            _ => entry["binary"] = json!(true),
        }
        out.push(entry);
    }
    Ok(out)
}

/// The structured confirmation: what `--json` hands an agent to show the person.
#[allow(clippy::too_many_arguments)]
fn confirmation(
    spec: &Spec,
    co: &Checkout,
    name: &str,
    into: &Path,
    index_item: &Item,
    derived: &Item,
    raw: &Value,
    item_dir: &Path,
) -> Result<Value, CliError> {
    let mut c = Map::new();
    c.insert("source".into(), json!(spec.repo));
    c.insert("item".into(), json!(spec.item));
    c.insert("sha".into(), json!(co.sha));
    c.insert("url".into(), json!(co.url));
    c.insert("name".into(), json!(name));
    c.insert("into".into(), json!(into.display().to_string()));
    c.insert("description".into(), json!(derived.description));
    c.insert(
        "files".into(),
        Value::Array(file_entries(item_dir, index_item)?),
    );
    c.insert("hosts".into(), json!(derived.hosts));
    c.insert(
        "hosts_described".into(),
        json!(registry::hosts_described(
            &derived.hosts,
            registry::raw_obs_state(raw),
            registry::raw_has_obs_action(raw),
        )),
    );
    c.insert("paths".into(), json!(derived.paths));
    c.insert(
        "paths_described".into(),
        json!(derived
            .paths
            .iter()
            .map(|p| registry::describe_path(p, &derived.behaviors))
            .collect::<Vec<_>>()),
    );
    c.insert("behaviors".into(), json!(derived.behaviors));
    c.insert("requires".into(), json!(derived.requires));
    c.insert(
        "missing_programs".into(),
        json!(super::browse::missing_programs(&derived.requires)),
    );
    c.insert("commands".into(), Value::Array(commands(raw)));
    c.insert("secrets".into(), json!(secrets(raw)));
    c.insert("notice".into(), json!(NOTICE));
    Ok(Value::Object(c))
}

fn list_or_none(v: &Value) -> String {
    let items: Vec<String> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(clean)
        .collect();
    if items.is_empty() {
        "none".into()
    } else {
        items.join(", ")
    }
}

/// The confirmation for a person; every value from the repo goes through [`clean`].
pub fn confirmation_text(c: &Value) -> String {
    let s = |k: &str| clean(c[k].as_str().unwrap_or(""));
    let mut t = String::new();
    t.push_str(&format!(
        "Install {} from {}#{}\n",
        s("name"),
        s("source"),
        s("item")
    ));
    t.push_str(&format!("  commit:    {}\n", s("sha")));
    t.push_str(&format!("  from:      {}\n", s("url")));
    t.push_str(&format!("  into:      {}\n", s("into")));
    t.push_str(&format!("  about:     {}\n", s("description")));
    t.push_str("  files:\n");
    for f in c["files"].as_array().into_iter().flatten() {
        let mut notes = vec![format!("{} bytes", f["bytes"])];
        if f["executable"] == json!(true) {
            notes.push("executable".into());
        }
        if f["binary"] == json!(true) {
            notes.push("binary".into());
        }
        t.push_str(&format!(
            "    {}  {}  ({})\n",
            clean(f["sha256"].as_str().unwrap_or("")),
            clean(f["path"].as_str().unwrap_or("")),
            notes.join(", ")
        ));
    }
    t.push_str(&format!(
        "  hosts:     {}\n",
        list_or_none(&c["hosts_described"])
    ));
    t.push_str(&format!(
        "  paths:     {}\n",
        list_or_none(&c["paths_described"])
    ));
    let missing = list_or_none(&c["missing_programs"]);
    t.push_str(&format!(
        "  requires:  {}{}\n",
        list_or_none(&c["requires"]),
        if missing == "none" {
            String::new()
        } else {
            format!("  (missing: {missing})")
        }
    ));
    t.push_str(&format!("  secrets:   {}\n", list_or_none(&c["secrets"])));
    t.push_str("  commands it can run:\n");
    let cmds = c["commands"].as_array().cloned().unwrap_or_default();
    if cmds.is_empty() {
        t.push_str("    none\n");
    }
    for cmd in &cmds {
        t.push_str(&format!(
            "    {}: {}\n",
            clean(cmd["from"].as_str().unwrap_or("")),
            clean(cmd["run"].as_str().unwrap_or(""))
        ));
    }
    for f in c["files"].as_array().into_iter().flatten() {
        let Some(text) = f["text"].as_str() else {
            continue;
        };
        let path = clean(f["path"].as_str().unwrap_or(""));
        let lines = f["lines"].as_u64().unwrap_or(0);
        t.push_str(&format!("  --- {path} ({lines} lines) ---\n"));
        for line in text.lines() {
            t.push_str(&format!("  | {}\n", clean(line)));
        }
        if lines as usize > PREVIEW_LINES {
            t.push_str(&format!(
                "  --- {path}: first {PREVIEW_LINES} of {lines} lines shown ---\n"
            ));
        } else {
            t.push_str(&format!("  --- end of {path} ---\n"));
        }
    }
    t.push_str(NOTICE);
    t.push('\n');
    t
}

/// Ask on the terminal; true only for `y` or `yes`.
fn ask(name: &str, repo: &str, sha: &str) -> bool {
    eprint!(
        "Install {} from {}@{}? [y/N] ",
        clean(name),
        clean(repo),
        &sha[..7]
    );
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// `gato add owner/repo#item[@sha] [--as name] [--force] [--yes]`.
pub fn add(
    ctx: &Ctx,
    text: &str,
    as_name: Option<&str>,
    force: bool,
    yes: bool,
) -> Result<(), CliError> {
    let spec = parse_spec(text)?;
    let base = Base::from_env()?;
    if paths::find_in_path("git").is_none() {
        return Err(CliError::not_found("git is not installed (not on PATH)"));
    }
    let co = fetch(&spec, &base)?;
    let index = read_index(&co.repo)?;
    let Some(index_item) = index.find(&spec.item) else {
        return Err(CliError::not_found(format!(
            "{} at {} has no item '{}' in its {INDEX_FILE}",
            spec.repo,
            &co.sha[..7],
            spec.item
        )));
    };
    // Nothing from the entry is joined onto a path until it has been checked.
    check_index_entry(index_item)?;
    if !co.item_present {
        return Err(CliError::not_found(format!(
            "{INDEX_FILE} lists '{}' but the commit has no {}/ folder",
            spec.item, spec.item
        )));
    }
    co.checkout(&index_item.name)?;
    let item_dir = co.repo.join(&index_item.name);
    verify_source(&item_dir, index_item)?;
    // What the person sees comes from the files themselves, not from what the index claims.
    let derived = registry::item_for_dir(&item_dir)?;
    let (def, raw) = registry::parse_item_block(&item_dir)?;
    let name = as_name.unwrap_or(&index_item.name);
    let into = ctx.blocks.join(name);
    let provenance = Provenance {
        source: spec.source(),
        sha: Some(co.sha.clone()),
    };
    // An add that would be refused anyway is refused before the person is asked.
    blockcopy::check_replace(&into, &provenance, force)?;
    let confirm = confirmation(
        &spec, &co, name, &into, index_item, &derived, &raw, &item_dir,
    )?;
    if !ctx.json {
        print!("{}", confirmation_text(&confirm));
        let _ = std::io::stdout().flush();
    }
    if !yes {
        if ctx.json {
            return Err(CliError::refused(
                "not installed: show the person `confirm` (every file, hash, host, path, program and command), then re-run with --yes if they agree",
            )
            .with("confirm", confirm));
        }
        if !std::io::stdin().is_terminal() {
            return Err(CliError::refused(
                "not installed: stdin is not a terminal; review the above and re-run with --yes to install",
            ));
        }
        if !ask(name, &spec.repo, &co.sha) {
            return Err(CliError::refused("not installed"));
        }
    }
    // `derived` lists the same files and hashes (verified above), with the requirements read
    // from block.json rather than taken from the index.
    let report = install_as(&item_dir, &derived, &ctx.blocks, provenance, force, as_name)?;
    let mut extra = Map::new();
    extra.insert("source".into(), json!(spec.source()));
    extra.insert("sha".into(), json!(co.sha));
    extra.insert("confirm".into(), confirm);
    blockcopy::emit_report(ctx, &report, &def, extra);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_spec_accepts_only_the_documented_shape() {
        let s = parse_spec("acme/blocks#github-ci").unwrap();
        assert_eq!(
            (s.repo.as_str(), s.item.as_str(), s.sha),
            ("acme/blocks", "github-ci", None)
        );
        let sha = "ABCDEF0123456789abcdef0123456789abcdef01";
        let s = parse_spec(&format!("o/.github#x@{sha}")).unwrap();
        assert_eq!(s.sha.as_deref(), Some(sha.to_ascii_lowercase().as_str()));
        assert_eq!(s.source(), "o/.github#x");
        for bad in [
            "o/r", "o#x", "o/r/x#y", "../r#x", "o/..#x", "-o/r#x", "o/r#X", "o/r#x@1", "o/r#",
            "o/r#x@", "o r/x#y", "o/r#x#y",
        ] {
            assert_eq!(parse_spec(bad).unwrap_err().exit, 2, "{bad}");
        }
    }

    #[test]
    fn base_allows_https_and_file_only() {
        let b = Base::parse("https://github.com/", false).unwrap();
        assert_eq!(b.repo_url("o/r"), "https://github.com/o/r.git");
        // file:// is a test hook: only with GATO_TEST=1 (allow_file).
        let e = Base::parse("file:///srv/git", false).unwrap_err();
        assert_eq!(e.exit, 2);
        assert!(e.message.contains("GATO_TEST=1"), "{}", e.message);
        let b = Base::parse("file:///srv/git", true).unwrap();
        assert_eq!(
            (b.scheme, b.repo_url("o/r").as_str()),
            ("file", "file:///srv/git/o/r")
        );
        let e = Base::parse("ssh://h/", false).unwrap_err();
        assert!(e.message.contains("start with https:// ("), "{}", e.message);
        assert!(!e.message.contains("file://"), "{}", e.message);
        let e = Base::parse("ssh://h/", true).unwrap_err();
        assert!(e.message.contains("https:// or file://"), "{}", e.message);
        let b = Base::parse("https://example.org/git/", false).unwrap();
        assert_eq!(b.repo_url("o/r"), "https://example.org/git/o/r");
        for bad in [
            "ext::sh -c x",
            "ssh://h/",
            "http://h/",
            "git://h/",
            "/srv/git",
            "file:///a b/",
        ] {
            assert_eq!(Base::parse(bad, true).unwrap_err().exit, 2, "{bad}");
        }
    }

    #[test]
    fn check_tree_refuses_symlinks_submodules_and_oversized_files_in_the_item_or_index() {
        let rec = |mode: &str, path: &str| format!("{mode} blob 0000     12\t{path}\0");
        let ok = [
            rec("100644", "registry.json"),
            rec("100755", "x/run.sh"),
            rec("120000", "other/link"),
        ]
        .concat();
        assert!(check_tree(ok.as_bytes(), "x").unwrap());
        let no_item = rec("100644", "registry.json");
        assert!(!check_tree(no_item.as_bytes(), "x").unwrap());
        // Sizes come from the listing: one file over 256 KiB, or an item over 2 MiB in total.
        let sized = |size: u64, path: &str| format!("100644 blob 0000 {size}\t{path}\0");
        let big = [no_item.clone(), sized(256 * 1024 + 1, "x/big")].concat();
        assert_eq!(check_tree(big.as_bytes(), "x").unwrap_err().exit, 3);
        let many: String = (0..9)
            .map(|i| sized(250 * 1024, &format!("x/p{i}")))
            .collect();
        let many = [no_item.clone(), many].concat();
        assert!(check_tree(many.as_bytes(), "x")
            .unwrap_err()
            .message
            .contains("total"));
        let huge_index = sized(3 * 1024 * 1024, "registry.json");
        assert_eq!(check_tree(huge_index.as_bytes(), "x").unwrap_err().exit, 3);
        for bad in [
            rec("120000", "x/link"),
            rec("120000", "x"),
            rec("160000", "x/sub"),
            rec("120000", "registry.json"),
        ] {
            let listing = [rec("100644", "registry.json"), bad.clone()].concat();
            assert_eq!(
                check_tree(listing.as_bytes(), "x").unwrap_err().exit,
                3,
                "{bad}"
            );
        }
        assert_eq!(
            check_tree(rec("100644", "x/a").as_bytes(), "x")
                .unwrap_err()
                .exit,
            4
        );
    }

    #[test]
    fn secrets_lists_every_named_secret_once() {
        let raw = json!({
            "inputs": {"t": {"type": "string", "default": "secret:gh"}},
            "state": {"use": "http", "headers": {"A": "secret:api", "B": "secret:gh"}},
            "render": {"title": "no secret here"}
        });
        assert_eq!(secrets(&raw), ["api", "gh"]);
    }

    #[test]
    fn commands_cover_state_on_toggles_sequences_and_act() {
        let raw = json!({
            "state": {"use": "program", "run": "./s.sh", "args": ["{input.a}", 3]},
            "on": {
                "press": {"type": "toggle", "if": "x", "then": {"type": "command", "run": "a"},
                          "else": {"type": "sequence", "steps": [{"type": "wait", "ms": 1}, {"type": "command", "run": "b"}]}},
                "release": {"type": "block"},
                "double": {"type": "sequence", "steps": [{"type": "hotkey", "keys": "SUPER+Q"}, {"type": "gato", "method": "brightness", "args": [50]}]},
                "hold": {"type": "hotkey", "keys": "CTRL SHIFT, M", "window": "{input.app}"}
            },
            "act": "./act.sh"
        });
        let runs: Vec<(String, String)> = commands(&raw)
            .iter()
            .map(|c| {
                (
                    c["from"].as_str().unwrap().into(),
                    c["run"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(
            runs,
            [
                (
                    "state (program)".to_string(),
                    "./s.sh {input.a} 3".to_string()
                ),
                ("on press (then)".into(), "a".into()),
                ("on press (else) (step 2)".into(), "b".into()),
                ("on double (step 1)".into(), "hotkey SUPER+Q".into()),
                ("on double (step 2)".into(), "gato brightness 50".into()),
                (
                    "on hold".into(),
                    "hotkey CTRL SHIFT, M to window {input.app}".into()
                ),
                ("act".into(), "./act.sh".into()),
            ]
        );
    }

    #[test]
    fn commands_list_http_actions_with_the_url_as_written() {
        let raw = json!({
            "on": {
                "press": {"type": "http", "method": "POST", "url": "http://{input.host}:8123/api/x",
                          "headers": {"Authorization": "secret:ha"}, "body": {"a": 1}},
                "hold": {"type": "sequence", "steps": [
                    {"type": "http", "method": "PUT", "url": "https://hooks.example.org/y"}]}
            }
        });
        let runs: Vec<(String, String)> = commands(&raw)
            .iter()
            .map(|c| {
                (
                    c["from"].as_str().unwrap().into(),
                    c["run"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(
            runs,
            [
                (
                    "on press".to_string(),
                    "http POST http://{input.host}:8123/api/x".to_string()
                ),
                (
                    "on hold (step 1)".into(),
                    "http PUT https://hooks.example.org/y".into()
                ),
            ]
        );
    }

    #[test]
    fn obs_actions_and_the_obs_connection_are_shown() {
        let raw = json!({
            "state": {"use": "obs", "host": "{input.host}", "password": "{input.password}"},
            "on": {
                "press": {"type": "obs", "request": "SetCurrentProgramScene",
                          "data": {"sceneName": "{input.scene}"}},
                "hold": {"type": "toggle", "if": "state.recording",
                         "then": {"type": "obs", "request": "StopRecord"},
                         "else": {"type": "obs", "request": "StartRecord"}}
            }
        });
        let runs: Vec<String> = commands(&raw)
            .iter()
            .map(|c| {
                format!(
                    "{}: {}",
                    c["from"].as_str().unwrap(),
                    c["run"].as_str().unwrap()
                )
            })
            .collect();
        assert_eq!(
            runs,
            [
                r#"on press: obs SetCurrentProgramScene {"sceneName":"{input.scene}"}"#,
                "on hold (then): obs StopRecord",
                "on hold (else): obs StartRecord",
            ]
        );
        assert_eq!(
            registry::hosts_described(
                &["api.example.org".into()],
                registry::raw_obs_state(&raw),
                registry::raw_has_obs_action(&raw)
            ),
            [
                "api.example.org",
                "OBS websocket (ws://) at a host you choose on your network (input `host`), port 4455"
            ]
        );
        // A state without `use: obs` is not an OBS connection; an obs action alone goes to the
        // default OBS.
        let not_obs = json!({"state": {"url": "https://x.org/"}});
        assert_eq!(registry::raw_obs_state(&not_obs), None);
        assert!(!registry::raw_has_obs_action(&not_obs));
        assert!(
            registry::hosts_described(&[], registry::raw_obs_state(&not_obs), false).is_empty()
        );
        let action_only = json!({"state": {"use": "http"}, "on": {"hold": {"type": "sequence",
            "steps": [{"type": "wait", "ms": 1}, {"type": "obs", "request": "ToggleStream"}]}}});
        assert!(registry::raw_has_obs_action(&action_only));
        assert_eq!(
            registry::hosts_described(
                &[],
                registry::raw_obs_state(&action_only),
                registry::raw_has_obs_action(&action_only)
            ),
            ["OBS websocket (ws://) at 127.0.0.1, port 4455"]
        );
    }
}
