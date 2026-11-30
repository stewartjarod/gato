//! Safe writes of deck.json for `gato`: one `flock` shared with the shell's writer, the file
//! edited as untyped JSON (key order kept, unknown keys such as `handBack` kept), the whole
//! result validated before anything is written, and a temp file renamed over the real file
//! (through a symlink to its target), mode 0600. deck.json is read like the daemon reads it
//! ([`config::read_deck_json`]: a regular file, at most 4 MiB), and a result over 4 MiB is never
//! written.
//!
//! Edits are closures over the document. [`Locked::plan`] re-reads the file under the lock and
//! applies the edit to what is there now, so a change made by a writer that does not take the
//! lock (an older editor) since [`Locked::open`] is kept and the edit lands on top of it.

use super::out::{clean, CliError};
use super::show;
use crate::block::BlockStore;
use crate::config;
use serde_json::{json, Map, Value};
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// How long `gato` waits for another writer to release the lock.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);

/// The message printed when a v1 file must become v2 for an edit.
pub const UPGRADE_MESSAGE: &str = "upgrading deck.json to version 2";

/// Control maps of a page, as named in deck.json.
pub const SECTIONS: &[&str] = &["keys", "dials", "strip", "pedals"];

/// An edit of the whole document.
pub type Edit<'a> = dyn Fn(&mut Value) -> Result<(), CliError> + 'a;

/// deck.json opened for editing: the lock is held until this is dropped.
pub struct Locked {
    path: PathBuf,
    _lock: File,
    text: Option<String>,
    doc: Value,
}

/// What an edit would write: the new document and text, how it differs, and notes.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The file as read under the lock just before the edit (`None`: there was no file).
    pub before_text: Option<String>,
    pub after: Value,
    pub text: String,
    /// The real file written (the symlink's target when deck.json is a link).
    pub target: PathBuf,
    /// False when the edit changes nothing (nothing is written).
    pub changed: bool,
    /// The file was v1 and the edit needs v2.
    pub upgraded: bool,
    /// v1 strings whose `{` were doubled by the upgrade so they mean the same in v2.
    pub escaped: usize,
    pub changes: Vec<Change>,
    /// Controls whose block is not installed (the daemon shows `!` and carries on).
    pub warnings: Vec<String>,
}

/// One changed node, at the level of a control (or a page field, or the version).
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    /// JSON pointer, e.g. `/decks/S1/pages/0/keys/5`.
    pub path: String,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

impl Change {
    pub fn to_json(&self) -> Value {
        json!({"path": self.path, "before": self.before, "after": self.after})
    }
}

impl Plan {
    pub fn version(&self) -> u64 {
        self.after["version"].as_u64().unwrap_or(0)
    }
}

impl Locked {
    /// Take the lock (waiting up to [`LOCK_WAIT`]) and read the file. A missing file reads as
    /// an empty v1 document.
    pub fn open(path: &Path) -> Result<Locked, CliError> {
        Locked::open_with_wait(path, LOCK_WAIT)
    }

    pub fn open_with_wait(path: &Path, wait: Duration) -> Result<Locked, CliError> {
        let shown = path.display().to_string();
        let dir = match path.parent() {
            Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
            _ => PathBuf::from("."),
        };
        if !dir.exists() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .map_err(|e| CliError::refused(format!("cannot create {}: {e}", dir.display())))?;
        }
        let lock_path = lock_path(path);
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|e| {
                CliError::refused(format!("cannot open the lock: {e}"))
                    .at(lock_path.display().to_string())
            })?;
        let deadline = Instant::now() + wait;
        loop {
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Err(CliError::refused(format!("cannot lock: {err}")).at(shown));
            }
            if Instant::now() >= deadline {
                return Err(CliError::refused(format!(
                    "deck.json is locked (another writer held {} for {} s); nothing written",
                    lock_path.display(),
                    wait.as_secs()
                ))
                .at(shown));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let (_, text, doc) = load(path)?;
        Ok(Locked {
            path: path.to_path_buf(),
            _lock: lock,
            text,
            doc,
        })
    }

    /// The document as read by `open`.
    pub fn doc(&self) -> &Value {
        &self.doc
    }

    /// True when deck.json existed at `open`.
    pub fn exists(&self) -> bool {
        self.text.is_some()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Re-read the file, apply `edit`, upgrade to v2 if the result needs it, and validate it
    /// (`config::parse` of the new text plus the per-control resolution `gato check` does).
    /// Writes nothing.
    pub fn plan(&self, edit: &Edit, blocks: &Path) -> Result<Plan, CliError> {
        let shown = self.path.display().to_string();
        let (target, before_text, fresh) = load(&self.path)?;
        let mut after = fresh.clone();
        edit(&mut after)?;
        let mut upgraded = false;
        let mut escaped = 0;
        if after != fresh && version(&fresh) < 2 && needs_v2(&after) {
            // Escape the file's own v1 strings, then apply the edit, so new content is verbatim.
            let mut up = fresh.clone();
            escaped = escape_v1(&mut up);
            set_key(obj_mut(&mut up)?, "version", json!(2));
            edit(&mut up)?;
            after = up;
            upgraded = true;
        }
        let text = to_text(&after);
        let changed = after != fresh;
        if changed {
            refuse_oversized(&text).map_err(|e| e.at(shown.clone()))?;
        }
        let mut warnings = Vec::new();
        if changed {
            let before_ok = before_text
                .as_deref()
                .map_or(Ok(()), |t| self::validate(t, blocks).map(|_| ()));
            let refuse = |e: String| {
                let msg = match &before_ok {
                    Err(_) => format!(
                        "deck.json is not valid before this edit; nothing written (see gato check):\n{e}"
                    ),
                    Ok(()) => format!("the edit would make deck.json invalid; nothing written:\n{e}"),
                };
                CliError::invalid_lines(msg).at(shown.clone())
            };
            warnings = self::validate(&text, blocks).map_err(refuse)?;
        }
        Ok(Plan {
            changes: diff(&fresh, &after),
            before_text,
            after,
            text,
            target,
            changed,
            upgraded,
            escaped,
            warnings,
        })
    }

    /// Write a plan: compare-and-swap against the text it was planned from, keep the first
    /// backup of this process, then temp file + rename in the target's folder, mode 0600.
    pub fn write(&self, plan: &Plan) -> Result<(), CliError> {
        if !plan.changed {
            return Ok(());
        }
        let shown = self.path.display().to_string();
        refuse_oversized(&plan.text).map_err(|e| e.at(shown.clone()))?;
        let (target, now, _) = load(&self.path)?;
        if now != plan.before_text || target != plan.target {
            return Err(CliError::refused(
                "deck.json changed while gato was writing it; nothing written, run the command again",
            )
            .at(shown));
        }
        if let Some(old) = &plan.before_text {
            static BACKED_UP: AtomicBool = AtomicBool::new(false);
            if !BACKED_UP.swap(true, Ordering::SeqCst) {
                let bak = sibling(&self.path, ".bak-gato");
                replace_file(&bak, old).map_err(|e| {
                    CliError::refused(format!("cannot keep a backup: {e}; nothing written"))
                        .at(bak.display().to_string())
                })?;
            }
        }
        replace_file(&plan.target, &plan.text)
            .map_err(|e| CliError::refused(format!("cannot write: {e}")).at(shown))
    }

    /// [`Locked::plan`], then [`Locked::write`] unless `dry_run`. The lock is released after.
    pub fn commit(self, edit: &Edit, dry_run: bool, blocks: &Path) -> Result<Plan, CliError> {
        let plan = self.plan(edit, blocks)?;
        if !dry_run {
            self.write(&plan)?;
        }
        Ok(plan)
    }
}

/// deck.json for a command that only reads it (`show`, `render`, `check`, `ctl`), through the
/// daemon's reader. A missing file is `not_found` ("no deck.json yet"); anything else is exit 1.
pub fn read_text(path: &Path) -> Result<String, CliError> {
    let shown = path.display().to_string();
    config::read_deck_json(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CliError::not_found("no deck.json yet").at(&shown)
        } else {
            CliError::invalid(config::read_error_text("cannot read", &e)).at(&shown)
        }
    })
}

/// A document the readers would refuse is never written (exit 1).
fn refuse_oversized(text: &str) -> Result<(), CliError> {
    if text.len() as u64 > config::MAX_DECK_JSON {
        return Err(CliError::invalid(
            "the edit would make deck.json larger than 4 MiB; nothing written",
        ));
    }
    Ok(())
}

/// `deck.json.lock` next to the configured path (the link, not its target: the shell's writer
/// locks the same name).
pub fn lock_path(path: &Path) -> PathBuf {
    sibling(path, ".lock")
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "deck.json".into());
    name.push(suffix);
    path.with_file_name(name)
}

/// Resolve the real file behind `path` and read it: `(target, text, document)`.
fn load(path: &Path) -> Result<(PathBuf, Option<String>, Value), CliError> {
    let shown = path.display().to_string();
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((path.to_path_buf(), None, json!({"version": 1, "decks": {}})))
        }
        Err(e) => return Err(CliError::refused(format!("cannot read: {e}")).at(shown)),
    };
    let target = if meta.file_type().is_symlink() {
        path.canonicalize().map_err(|e| {
            CliError::refused(format!("deck.json is a symlink to a missing file ({e})")).at(&shown)
        })?
    } else {
        path.to_path_buf()
    };
    // The daemon's reader: O_NONBLOCK, a regular file, at most 4 MiB.
    let text = config::read_deck_json(&target).map_err(|e| {
        CliError::refused(config::read_error_text("cannot read deck.json", &e)).at(&shown)
    })?;
    let doc: Value = serde_json::from_str(&text).map_err(|e| {
        CliError::invalid(format!("deck.json is not valid JSON: {e}; nothing written")).at(&shown)
    })?;
    if !doc.is_object() {
        return Err(CliError::invalid("deck.json is not a JSON object; nothing written").at(shown));
    }
    Ok((target, Some(text), doc))
}

/// Write `text` to `path` through a fresh temp file in the same folder, fsync, rename.
fn replace_file(path: &Path, text: &str) -> std::io::Result<()> {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(
        ".{name}.gato-{}-{}.tmp",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Validate a whole document as the daemon and `gato check` would. Ok carries the warnings
/// (controls whose block is not installed).
fn validate(text: &str, blocks: &Path) -> Result<Vec<String>, String> {
    let file = config::parse(text).map_err(|e| clean(&e))?;
    let p = show::unresolved(&file, &BlockStore::load(blocks));
    if p.errors.is_empty() {
        Ok(p.warnings)
    } else {
        Err(p
            .errors
            .iter()
            .map(|e| clean(e))
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

/// The editor's format: `JSON.stringify(doc, null, 2)` plus a newline.
pub fn to_text(doc: &Value) -> String {
    let mut s = serde_json::to_string_pretty(doc).unwrap_or_default();
    s.push('\n');
    s
}

fn version(doc: &Value) -> u64 {
    doc["version"].as_u64().unwrap_or(0)
}

pub(crate) fn obj_mut(v: &mut Value) -> Result<&mut Map<String, Value>, CliError> {
    v.as_object_mut()
        .ok_or_else(|| CliError::invalid("deck.json has a non-object where an object belongs"))
}

/// A JavaScript array index (`"0"` .. `"4294967294"`, no leading zeros). JS objects list these
/// keys first, in numeric order, whatever order they were added in.
fn is_index_key(k: &str) -> bool {
    !k.is_empty()
        && k.bytes().all(|b| b.is_ascii_digit())
        && (k == "0" || !k.starts_with('0'))
        && k.parse::<u64>().is_ok_and(|n| n < u32::MAX as u64)
}

/// Set `key` in `map`: an existing key keeps its place; a new one goes where JavaScript would
/// put it (index-like keys in numeric order before the rest), so the editor's next load and
/// save of the file produces no reordering diff.
pub fn set_key(map: &mut Map<String, Value>, key: &str, value: Value) {
    if let Some(slot) = map.get_mut(key) {
        *slot = value;
        return;
    }
    map.insert(key.to_string(), value);
    if is_index_key(key) {
        let entries: Vec<(String, Value)> = std::mem::take(map).into_iter().collect();
        let (mut idx, rest): (Vec<_>, Vec<_>) =
            entries.into_iter().partition(|(k, _)| is_index_key(k));
        idx.sort_by_key(|(k, _)| k.parse::<u64>().unwrap_or(u64::MAX));
        map.extend(idx);
        map.extend(rest);
    }
}

const V2_ACTIONS: &[&str] = &[
    "toggle", "sequence", "wait", "back", "block", "set", "add", "http", "obs",
];

fn action_needs_v2(a: &Value) -> bool {
    if !a.is_object() {
        return false;
    }
    a["type"].as_str().is_some_and(|t| V2_ACTIONS.contains(&t))
        // A hotkey sent to a window class.
        || (a["type"] == "hotkey" && a["window"].is_string())
        || ["then", "else"].iter().any(|f| action_needs_v2(&a[*f]))
        || a["steps"]
            .as_array()
            .is_some_and(|s| s.iter().any(action_needs_v2))
}

fn non_empty(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Object(m) => !m.is_empty(),
        Value::Array(a) => !a.is_empty(),
        _ => true,
    }
}

/// Pages of every deck, mutable.
fn pages_mut(doc: &mut Value) -> impl Iterator<Item = &mut Value> {
    doc.get_mut("decks")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(|decks| decks.values_mut())
        .filter_map(|d| d.get_mut("pages").and_then(Value::as_array_mut))
        .flat_map(|p| p.iter_mut())
}

fn pages(doc: &Value) -> impl Iterator<Item = &Value> {
    doc["decks"]
        .as_object()
        .into_iter()
        .flat_map(|decks| decks.values())
        .filter_map(|d| d["pages"].as_array())
        .flatten()
}

/// True when the document uses anything only schema v2 allows: a block (`use`/`with`), an `on`
/// map, page `apps`, or a v2-only action.
pub fn needs_v2(doc: &Value) -> bool {
    pages(doc).any(|page| {
        non_empty(&page["apps"])
            || SECTIONS.iter().any(|s| {
                page[*s].as_object().is_some_and(|m| {
                    m.values().any(|node| {
                        !node["use"].is_null()
                            || non_empty(&node["with"])
                            || non_empty(&node["on"])
                            || ["action", "cw", "ccw", "press", "release"]
                                .iter()
                                .any(|f| action_needs_v2(&node[*f]))
                    })
                })
            })
    })
}

fn escape_str(v: &mut Value) -> usize {
    match v {
        Value::String(s) if s.contains('{') => {
            *s = s.replace('{', "{{");
            1
        }
        _ => 0,
    }
}

fn escape_action(a: &mut Value) -> usize {
    let Some(o) = a.as_object_mut() else { return 0 };
    let mut n = 0;
    match o.get("type").and_then(Value::as_str) {
        Some("command") => n += o.get_mut("run").map_or(0, escape_str),
        Some("hotkey") => n += o.get_mut("keys").map_or(0, escape_str),
        _ => {}
    }
    for f in ["then", "else"] {
        n += o.get_mut(f).map_or(0, escape_action);
    }
    if let Some(steps) = o.get_mut("steps").and_then(Value::as_array_mut) {
        n += steps.iter_mut().map(escape_action).sum::<usize>();
    }
    n
}

/// What the editor's `documentForSave` does to a v1 file it saves as v2: in v1 a command's
/// `run`, a hotkey's `keys` and a live source's `run` are verbatim; in v2 `{` opens a
/// placeholder, so every `{` becomes `{{`. Keys' `action` and `source`, dials' and pedals'
/// `cw`/`ccw`/`press`/`release`. A live source's `per_control` and `background`, which a v1
/// file ignores and a v2 one refuses on an inline source, are dropped. Returns how many strings
/// changed.
pub fn escape_v1(doc: &mut Value) -> usize {
    let mut n = 0;
    for page in pages_mut(doc) {
        if let Some(keys) = page.get_mut("keys").and_then(Value::as_object_mut) {
            for k in keys.values_mut() {
                n += k.get_mut("action").map_or(0, escape_action);
                if let Some(src) = k.get_mut("source").and_then(Value::as_object_mut) {
                    src.remove("per_control");
                    src.remove("background");
                    n += src.get_mut("run").map_or(0, escape_str);
                }
            }
        }
        for section in ["dials", "pedals"] {
            if let Some(m) = page.get_mut(section).and_then(Value::as_object_mut) {
                for slot in m.values_mut() {
                    for f in ["cw", "ccw", "press", "release"] {
                        n += slot.get_mut(f).map_or(0, escape_action);
                    }
                }
            }
        }
    }
    n
}

fn pointer(path: &[String]) -> String {
    path.iter()
        .map(|p| format!("/{}", p.replace('~', "~0").replace('/', "~1")))
        .collect()
}

/// A control node (`/decks/<s>/pages/<i>/<section>/<idx>`): changes inside it are shown whole.
fn is_control(path: &[String]) -> bool {
    path.len() == 6 && path[0] == "decks" && path[2] == "pages" && SECTIONS.contains(&&*path[4])
}

/// The changed nodes between two documents, at control level.
pub fn diff(before: &Value, after: &Value) -> Vec<Change> {
    let mut out = Vec::new();
    walk(Some(before), Some(after), &mut Vec::new(), &mut out);
    out
}

fn walk(a: Option<&Value>, b: Option<&Value>, path: &mut Vec<String>, out: &mut Vec<Change>) {
    if a == b {
        return;
    }
    let mut push = |a: Option<&Value>, b: Option<&Value>, path: &[String]| {
        out.push(Change {
            path: pointer(path),
            before: a.cloned(),
            after: b.cloned(),
        })
    };
    if is_control(path) {
        return push(a, b, path);
    }
    match (a, b) {
        (Some(Value::Object(x)), Some(Value::Object(y))) => {
            let keys: Vec<&String> = x
                .keys()
                .chain(y.keys().filter(|k| !x.contains_key(*k)))
                .collect();
            for k in keys {
                path.push(k.clone());
                walk(x.get(k), y.get(k), path, out);
                path.pop();
            }
        }
        (Some(Value::Array(x)), Some(Value::Array(y))) if x.len() == y.len() => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                path.push(i.to_string());
                walk(Some(p), Some(q), path, out);
                path.pop();
            }
        }
        (Some(Value::Array(x)), Some(Value::Array(y))) if x.len().abs_diff(y.len()) == 1 => {
            // One element added or removed: pair the rest up where they match best.
            let (long, short, removed) = if x.len() > y.len() {
                (x, y, true)
            } else {
                (y, x, false)
            };
            let cost = |gap: usize| {
                (0..short.len())
                    .filter(|&i| short[i] != long[if i < gap { i } else { i + 1 }])
                    .count()
            };
            let gap = (0..long.len()).min_by_key(|&g| cost(g)).unwrap_or(0);
            path.push(gap.to_string());
            if removed {
                push(Some(&long[gap]), None, path);
            } else {
                push(None, Some(&long[gap]), path);
            }
            path.pop();
            for (i, s) in short.iter().enumerate() {
                let l = &long[if i < gap { i } else { i + 1 }];
                // Paths in the new document's numbering.
                path.push(
                    if removed {
                        i
                    } else {
                        i + usize::from(i >= gap)
                    }
                    .to_string(),
                );
                if removed {
                    walk(Some(l), Some(s), path, out);
                } else {
                    walk(Some(s), Some(l), path, out);
                }
                path.pop();
            }
        }
        _ => push(a, b, path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deck() -> Value {
        json!({"version": 1, "decks": {"S": {"pages": [{"name": "P", "keys": {
            "0": {"label": "a"}, "2": {"label": "c"}, "10": {"label": "k"}
        }}]}}, "handBack": "x"})
    }

    fn setup(doc: &Value) -> (PathBuf, PathBuf, PathBuf) {
        let dir = crate::testutil::unit_tmp("deckfile");
        let path = dir.join("cfg").join("deck.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, to_text(doc)).unwrap();
        (dir.clone(), path, dir.join("blocks"))
    }

    fn set_label(
        idx: &'static str,
        label: &'static str,
    ) -> impl Fn(&mut Value) -> Result<(), CliError> {
        move |d: &mut Value| {
            let keys = obj_mut(&mut d["decks"]["S"]["pages"][0]["keys"])?;
            set_key(keys, idx, json!({"label": label}));
            Ok(())
        }
    }

    #[test]
    fn cas_detects_outside_change() {
        let (dir, path, blocks) = setup(&deck());
        let locked = Locked::open(&path).unwrap();
        // An older editor writes without the lock after gato read the file.
        let mut outside = deck();
        outside["decks"]["S"]["pages"][0]["keys"]["2"]["label"] = json!("changed outside");
        std::fs::write(&path, to_text(&outside)).unwrap();
        let plan = locked
            .commit(&set_label("1", "gato"), false, &blocks)
            .unwrap();
        assert!(plan.changed);
        let now: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let keys = &now["decks"]["S"]["pages"][0]["keys"];
        assert_eq!(
            keys["2"]["label"], "changed outside",
            "the outside change is kept"
        );
        assert_eq!(keys["1"]["label"], "gato", "the edit applies on top");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_refuses_when_the_file_changed_after_the_plan() {
        let (dir, path, blocks) = setup(&deck());
        let locked = Locked::open(&path).unwrap();
        let plan = locked.plan(&set_label("1", "gato"), &blocks).unwrap();
        std::fs::write(&path, "{\"version\": 1, \"decks\": {}}\n").unwrap();
        let e = locked.write(&plan).unwrap_err();
        assert_eq!(e.exit, 3);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"version\": 1, \"decks\": {}}\n"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lock_wait_times_out_as_a_conflict() {
        let (dir, path, _) = setup(&deck());
        let held = Locked::open(&path).unwrap();
        let e = Locked::open_with_wait(&path, Duration::from_millis(200))
            .err()
            .unwrap();
        assert_eq!(e.exit, 3);
        assert!(e.message.contains("deck.json is locked"), "{}", e.message);
        drop(held);
        assert!(Locked::open_with_wait(&path, Duration::from_millis(200)).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn new_index_keys_go_where_javascript_puts_them() {
        let mut m: Map<String, Value> =
            serde_json::from_str(r#"{"0":0,"5":5,"x":1,"10":10}"#).unwrap();
        set_key(&mut m, "3", json!(3));
        set_key(&mut m, "y", json!(2));
        set_key(&mut m, "5", json!(55));
        let keys: Vec<&str> = m.keys().map(String::as_str).collect();
        assert_eq!(keys, ["0", "3", "5", "10", "x", "y"]);
        assert_eq!(m["5"], 55);
        assert!(!is_index_key("01"));
        assert!(!is_index_key("4294967295"));
        assert!(is_index_key("4294967294"));
    }

    #[test]
    fn needs_v2_spots_v2_only_content() {
        let page = |p: Value| json!({"version": 1, "decks": {"S": {"pages": [p]}}});
        assert!(!needs_v2(&deck()));
        assert!(!needs_v2(&page(json!({"apps": []}))));
        assert!(needs_v2(&page(json!({"apps": ["firefox"]}))));
        assert!(needs_v2(&page(json!({"keys": {"0": {"use": "clock"}}}))));
        assert!(needs_v2(&page(
            json!({"keys": {"0": {"on": {"hold": {"type": "back"}}}}})
        )));
        assert!(!needs_v2(&page(
            json!({"keys": {"0": {"on": {}, "with": {}}}})
        )));
        assert!(needs_v2(&page(
            json!({"dials": {"0": {"press": {"type": "back"}}}})
        )));
        assert!(needs_v2(&page(
            json!({"keys": {"0": {"action": {"type": "sequence", "steps": []}}}})
        )));
        assert!(!needs_v2(&page(
            json!({"keys": {"0": {"action": {"type": "command", "run": "x"}}}})
        )));
        assert!(needs_v2(&page(
            json!({"keys": {"0": {"action": {"type": "http", "method": "POST", "url": "https://x.org/"}}}})
        )));
        assert!(!needs_v2(&page(
            json!({"keys": {"0": {"action": {"type": "hotkey", "keys": "F5", "window": null}}}})
        )));
        for a in [
            json!({"type": "hotkey", "keys": "CTRL SHIFT, M", "window": "discord"}),
            json!({"type": "set", "var": "a", "value": 1}),
            json!({"type": "add", "var": "a", "by": 1}),
            json!({"type": "toggle", "var": "a"}),
        ] {
            assert!(needs_v2(&page(json!({"keys": {"0": {"action": a}}}))));
        }
    }

    #[test]
    fn escape_v1_matches_the_editor() {
        let mut d = json!({"version": 1, "decks": {"S": {"pages": [{
            "keys": {"0": {"icon": "glyph:{", "action": {"type": "command", "run": "awk '{print $1}'"},
                           "source": {"run": "echo {x}", "every": 5, "per_control": true,
                                      "background": null}},
                     "1": {"action": {"type": "hotkey", "keys": "SUPER, M"}}},
            "dials": {"0": {"cw": {"type": "command", "run": "echo {a}"}}},
            "strip": {"0": {"label": "{s}"}}
        }]}}});
        assert_eq!(escape_v1(&mut d), 3);
        let p = &d["decks"]["S"]["pages"][0];
        assert_eq!(p["keys"]["0"]["action"]["run"], "awk '{{print $1}'");
        assert_eq!(
            p["keys"]["0"]["source"],
            json!({"run": "echo {{x}", "every": 5}),
            "keys a v1 file ignored are dropped"
        );
        assert_eq!(p["keys"]["0"]["icon"], "glyph:{", "icons are not templates");
        assert_eq!(p["dials"]["0"]["cw"]["run"], "echo {{a}");
        assert_eq!(p["strip"]["0"]["label"], "{s}");
    }

    #[test]
    fn diff_reports_controls_and_page_insertions() {
        let a = deck();
        let mut b = deck();
        b["decks"]["S"]["pages"][0]["keys"]["2"]["label"] = json!("C");
        b["version"] = json!(2);
        let d = diff(&a, &b);
        assert_eq!(
            d.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(),
            ["/version", "/decks/S/pages/0/keys/2"]
        );
        assert_eq!(d[1].after, Some(json!({"label": "C"})));
        let mut c = deck();
        c["decks"]["S"]["pages"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({"name": "new"}));
        let d = diff(&a, &c);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].path, "/decks/S/pages/0");
        assert_eq!(d[0].before, None);
    }

    #[test]
    fn to_text_is_the_editor_format() {
        assert_eq!(
            to_text(&json!({"a": {}, "b": [], "c": [1]})),
            "{\n  \"a\": {},\n  \"b\": [],\n  \"c\": [\n    1\n  ]\n}\n"
        );
    }

    /// `Locked::open` on its own thread, so a blocking read fails the test instead of hanging.
    fn open_within(path: &Path) -> Result<(), CliError> {
        let path = path.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(Locked::open(&path).map(|_| ()));
        });
        rx.recv_timeout(Duration::from_secs(5))
            .expect("Locked::open blocked")
    }

    #[test]
    fn a_fifo_is_refused_without_blocking() {
        let dir = crate::testutil::unit_tmp("deckfile-fifo");
        let path = dir.join("deck.json");
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let e = open_within(&path).unwrap_err();
        assert_eq!(e.exit, 3);
        assert!(e.message.contains("not a regular file"), "{}", e.message);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_over_4_mib_is_refused_and_a_symlink_is_followed() {
        let (dir, path, blocks) = setup(&deck());
        let mut big = to_text(&deck());
        big.push_str(&" ".repeat(config::MAX_DECK_JSON as usize));
        let real = dir.join("real.json");
        std::fs::write(&real, &big).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        let e = open_within(&path).unwrap_err();
        assert_eq!(e.exit, 3);
        assert!(e.message.contains("larger than 4 MiB"), "{}", e.message);

        // The same symlink to a normal-sized file is edited through to its target.
        std::fs::write(&real, to_text(&deck())).unwrap();
        Locked::open(&path)
            .unwrap()
            .commit(&set_label("0", "z"), false, &blocks)
            .unwrap();
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        let now: Value = serde_json::from_str(&std::fs::read_to_string(&real).unwrap()).unwrap();
        assert_eq!(now["decks"]["S"]["pages"][0]["keys"]["0"]["label"], "z");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_edit_that_makes_the_file_over_4_mib_writes_nothing() {
        let (dir, path, blocks) = setup(&deck());
        let before = std::fs::read_to_string(&path).unwrap();
        let huge = "x".repeat(config::MAX_DECK_JSON as usize);
        let edit = move |d: &mut Value| {
            let keys = obj_mut(&mut d["decks"]["S"]["pages"][0]["keys"])?;
            set_key(keys, "1", json!({"label": huge.clone()}));
            Ok(())
        };
        let Err(e) = Locked::open(&path).unwrap().commit(&edit, false, &blocks) else {
            panic!("an edit over 4 MiB was accepted");
        };
        assert_eq!(e.exit, 1);
        assert!(e.message.contains("larger than 4 MiB"), "{}", e.message);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        std::fs::remove_dir_all(&dir).ok();
    }
}
