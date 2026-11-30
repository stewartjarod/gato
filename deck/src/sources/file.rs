//! The `file` state behavior: a file's parsed contents, re-read whenever it changes.
//!
//! - `path` (template) must pass [`scope::check_file_for`], again on every read; the file is
//!   opened with `O_NOFOLLOW | O_NONBLOCK` and must be a regular file of at most 64 KiB.
//! - `format`: `json` (default; a non-object becomes `{"value": …}`), `kv` (`key=value` lines,
//!   Omarchy style: `#` comments, optional `export ` and quotes) or `text` (`{"text": …}`).
//!   Dotted keys (`"prompter.screenOff"`, Gato's state file) are also nested, so templates can
//!   reach them as `{state.prompter.screenOff}`.
//!
//! All file sources share one notify watcher, on the files' parent folders (so an atomic
//! replace by rename is seen); it exists only while some file source does.

use super::shared::{self, Emit, OnDrop, Subscribers};
use super::SourceSpec;
use crate::actions::size_text;
use crate::render::LiveOutcome;
use crate::scope;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

/// Largest file.
pub const FILE_CAP: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
    Kv,
    Text,
}

impl Format {
    fn parse(s: Option<&str>) -> Result<Format, String> {
        match s {
            None | Some("json") => Ok(Format::Json),
            Some("kv") => Ok(Format::Kv),
            Some("text") => Ok(Format::Text),
            Some(other) => Err(format!(
                "file: 'format' must be json, kv or text, not '{other}'"
            )),
        }
    }
}

pub fn validate(params: &Map<String, Value>) -> Result<(), String> {
    super::known_params("file", params, &["path", "format"])?;
    match params.get("path") {
        Some(Value::String(s)) if !s.trim().is_empty() => {}
        _ => return Err("file needs a non-empty string 'path'".into()),
    }
    match params.get("format") {
        None => Ok(()),
        Some(Value::String(f)) => Format::parse(Some(f)).map(|_| ()),
        Some(_) => Err("file: 'format' must be a string".into()),
    }
}

/// Parse file contents into a state object.
pub fn parse(text: &str, format: Format) -> Result<Value, String> {
    match format {
        Format::Text => Ok(Value::Object(Map::from_iter([(
            "text".to_string(),
            Value::String(text.strip_suffix('\n').unwrap_or(text).to_string()),
        )]))),
        Format::Json => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(m)) => Ok(Value::Object(nest_dotted(m))),
            Ok(other) => Ok(Value::Object(Map::from_iter([(
                "value".to_string(),
                other,
            )]))),
            Err(e) => Err(format!("bad JSON: {e}")),
        },
        Format::Kv => {
            let mut m = Map::new();
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let line = line.strip_prefix("export ").unwrap_or(line);
                let Some((k, v)) = line.split_once('=') else {
                    continue;
                };
                let v = v.trim();
                let v = [('"', '"'), ('\'', '\'')]
                    .iter()
                    .find_map(|(a, b)| {
                        v.strip_prefix(*a)
                            .and_then(|r| r.strip_suffix(*b))
                            .filter(|_| v.len() >= 2)
                    })
                    .unwrap_or(v);
                m.insert(k.trim().to_string(), Value::String(v.to_string()));
            }
            Ok(Value::Object(nest_dotted(m)))
        }
    }
}

/// Add a nested copy of every dotted key (`"a.b": 1` also gives `"a": {"b": 1}`), unless that
/// would overwrite a value that is not an object. The flat keys stay.
fn nest_dotted(mut m: Map<String, Value>) -> Map<String, Value> {
    let dotted: Vec<(String, Value)> = m
        .iter()
        .filter(|(k, _)| k.contains('.'))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (k, v) in dotted {
        let parts: Vec<&str> = k.split('.').collect();
        if parts.iter().any(|p| p.is_empty()) {
            continue;
        }
        insert_path(&mut m, &parts, v);
    }
    m
}

fn insert_path(m: &mut Map<String, Value>, parts: &[&str], v: Value) {
    let [first, rest @ ..] = parts else { return };
    if rest.is_empty() {
        m.entry(first.to_string()).or_insert(v);
        return;
    }
    if let Value::Object(inner) = m
        .entry(first.to_string())
        .or_insert_with(|| Value::Object(Map::new()))
    {
        insert_path(inner, rest, v);
    }
}

/// Read a file for a block: scope check, no symlink at the end, regular file only, 64 KiB cap.
pub fn read(path: &Path, own_block: Option<&Path>) -> Result<String, String> {
    let resolved = scope::check_file_for(path, own_block)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&resolved)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    let mut buf = Vec::new();
    file.take(FILE_CAP as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if buf.len() > FILE_CAP {
        return Err(format!("{}: over {}", path.display(), size_text(FILE_CAP)));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub struct FileSub {
    /// Resolved at subscribe time; events are matched against it.
    path: PathBuf,
    format: Format,
    own_block: Option<PathBuf>,
}

impl FileSub {
    fn outcome(&self) -> LiveOutcome {
        match read(&self.path, self.own_block.as_deref()).and_then(|t| parse(&t, self.format)) {
            Ok(v) => shared::state(v),
            Err(e) => LiveOutcome::Failed(e),
        }
    }
}

/// The shared watcher and its subscribers.
#[derive(Default)]
pub struct Watch {
    subs: Arc<Subscribers<FileSub>>,
    /// The watcher (while any file source exists) and how many sources use each folder.
    watcher: Mutex<Option<(RecommendedWatcher, HashMap<PathBuf, usize>)>>,
}

/// Re-read the subscribers whose file an event touched. Runs on notify's thread.
fn on_event(subs: &Weak<Subscribers<FileSub>>, ev: Event) {
    if matches!(ev.kind, EventKind::Access(_)) {
        return;
    }
    let Some(subs) = subs.upgrade() else { return };
    subs.with(|m| {
        for sub in m.values_mut() {
            if ev.paths.iter().any(|p| p == &sub.param.path) {
                let outcome = sub.param.outcome();
                sub.send(outcome);
            }
        }
    });
}

/// Start a file source. Never holds the subscriber lock while calling into notify (its event
/// thread takes that lock in [`on_event`]).
pub fn subscribe(watch: &Arc<Watch>, spec: &SourceSpec, emit: Emit) -> Result<OnDrop, String> {
    let path = spec
        .param_text("path")
        .filter(|p| !p.is_empty())
        .ok_or("file needs a 'path'")?;
    let format = Format::parse(spec.params.get("format").and_then(Value::as_str))?;
    let own_block = spec.dir.clone();
    let resolved = scope::check_file_for(Path::new(&path), own_block.as_deref())?;
    let folder = resolved
        .parent()
        .ok_or_else(|| format!("{path}: no parent folder"))?
        .to_path_buf();
    {
        let mut w = watch.watcher.lock().unwrap();
        if w.is_none() {
            let subs = Arc::downgrade(&watch.subs);
            let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
                if let Ok(ev) = res {
                    on_event(&subs, ev);
                }
            })
            .map_err(|e| format!("file watcher: {e}"))?;
            *w = Some((watcher, HashMap::new()));
        }
        let (watcher, folders) = w.as_mut().expect("just set");
        if !folders.contains_key(&folder) {
            if let Err(e) = watcher.watch(&folder, RecursiveMode::NonRecursive) {
                // A watcher this call created, with nothing to watch, must not linger.
                if folders.is_empty() {
                    *w = None;
                }
                return Err(format!("{}: cannot watch: {e}", folder.display()));
            }
        }
        *folders.entry(folder.clone()).or_insert(0) += 1;
    }
    let sub = FileSub {
        path: resolved,
        format,
        own_block,
    };
    let first = sub.outcome();
    let (id, _) = watch.subs.add(sub, emit);
    watch.subs.with(|m| {
        if let Some(s) = m.get_mut(&id) {
            s.send(first);
        }
    });
    let watch = watch.clone();
    Ok(OnDrop::new(move || {
        let (_, none_left) = watch.subs.remove(id);
        let mut w = watch.watcher.lock().unwrap();
        if let Some((watcher, folders)) = w.as_mut() {
            if let Some(n) = folders.get_mut(&folder) {
                *n -= 1;
                if *n == 0 {
                    folders.remove(&folder);
                    let _ = watcher.unwatch(&folder);
                }
            }
        }
        if none_left {
            *w = None;
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn file_kv_and_json_parse() {
        // Omarchy-style key=value.
        let kv = "# theme\nNAME=\"Tokyo Night\"\nexport MODE='dark'\n  blank_ok = 1 \nnoequals\n";
        assert_eq!(
            parse(kv, Format::Kv).unwrap(),
            json!({"NAME": "Tokyo Night", "MODE": "dark", "blank_ok": "1"})
        );
        // Gato's state file: flat dotted keys, also reachable nested.
        let gato = r#"{"prompter.screenOff": true, "camera.migrated": 1, "lastTab": "deck"}"#;
        let v = parse(gato, Format::Json).unwrap();
        assert_eq!(v["prompter.screenOff"], true);
        assert_eq!(v["prompter"]["screenOff"], true);
        assert_eq!(v["camera"]["migrated"], 1);
        assert_eq!(v["lastTab"], "deck");
        // A dotted key never clobbers a plain value.
        let clash = parse(r#"{"a": 1, "a.b": 2}"#, Format::Json).unwrap();
        assert_eq!(clash["a"], 1);
        assert_eq!(
            parse("[1,2]", Format::Json).unwrap(),
            json!({"value": [1, 2]})
        );
        assert!(parse("{nope", Format::Json).is_err());
        assert_eq!(parse("hi\n", Format::Text).unwrap(), json!({"text": "hi"}));
    }

    #[test]
    fn reads_refuse_fifos_and_big_files() {
        let dir = crate::testutil::scoped_tmp("file-read");
        let ok = dir.join("ok.txt");
        std::fs::write(&ok, "x").unwrap();
        assert_eq!(read(&ok, None).unwrap(), "x");
        let fifo = dir.join("fifo");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: plain libc call with a valid C string.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(read(&fifo, None).unwrap_err().contains("regular"));
        let big = dir.join("big");
        std::fs::write(&big, vec![b'a'; FILE_CAP + 1]).unwrap();
        assert!(read(&big, None).unwrap_err().contains("64 KiB"));
        // A watch that fails on a fresh watcher leaves no watcher behind. Needs a folder the
        // watcher cannot read, which root (a CI container) can always read: skipped there.
        // SAFETY: plain libc call.
        if unsafe { libc::geteuid() } == 0 {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let locked = dir.join("locked");
        std::fs::create_dir(&locked).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o100)).unwrap();
        let watch = Arc::new(Watch::default());
        let spec = SourceSpec {
            behavior: "file".into(),
            params: json!({"path": locked.join("x").to_str().unwrap()})
                .as_object()
                .unwrap()
                .clone(),
            dir: None,
            env: Vec::new(),
            hosts: Vec::new(),
            inputs: Default::default(),
        };
        let res = subscribe(&watch, &spec, Arc::new(|_| {}));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(res.err().is_some_and(|e| e.contains("cannot watch")));
        assert!(watch.watcher.lock().unwrap().is_none());
        // No FIFO left behind for the plugin validator to trip on.
        let _ = std::fs::remove_dir_all(&dir);
    }
}
