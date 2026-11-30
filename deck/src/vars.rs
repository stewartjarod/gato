//! Daemon-held variables: the `var` behavior's state and what `set` / `toggle` / `add` actions and
//! the socket `var` op change. Global to the daemon, keyed by name (`[a-z0-9_.-]{1,64}`); values
//! are `true`/`false`, a number or text of at most 256 bytes. At most [`MAX_VARS`] variables and
//! [`MAX_TOTAL_BYTES`] of serialized JSON in all: a change past either cap is refused and nothing
//! is stored.
//!
//! Persisted to `$XDG_STATE_HOME/gato/vars.json` (folder 0700, file 0600), written atomically (a
//! temp file renamed over it) at most once per [`WRITE_EVERY`], and read at start through the
//! capped regular-file reader. A file that cannot be read as variables is renamed to
//! `vars.json.bad` (logged) and the store starts empty.

use serde_json::{Map, Number, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Most variables the daemon holds.
pub const MAX_VARS: usize = 256;
/// Most bytes of the variables serialized as one compact JSON object (what `vars.json` holds).
pub const MAX_TOTAL_BYTES: usize = 64 * 1024;
/// Longest text value, in UTF-8 bytes.
pub const MAX_VALUE_BYTES: usize = 256;
/// Longest variable name.
pub const MAX_NAME: usize = 64;
/// Largest `vars.json` read at start: the cap plus room for a hand-edited, indented file.
const MAX_FILE_BYTES: u64 = MAX_TOTAL_BYTES as u64 + 16 * 1024;
/// `vars.json` is written at most this often.
pub const WRITE_EVERY: Duration = Duration::from_secs(1);

/// Why `name` is not a variable name, if it is not one.
pub fn check_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        });
    if ok {
        Ok(())
    } else {
        Err(format!("var name '{name}' must match [a-z0-9_.-]{{1,64}}"))
    }
}

/// Why a variable name template (an action's `var`, a `var` behavior's `name`) is refused: it
/// may only use `{input.…}` placeholders, and without one it must already be a name.
pub fn check_name_template(tpl: &str) -> Result<(), String> {
    let paths = crate::template::placeholder_paths(tpl)?;
    if paths.is_empty() {
        return check_name(tpl);
    }
    if paths.iter().any(|p| !p.starts_with("input.")) {
        return Err(format!("var name '{tpl}' may only use {{input.…}} values"));
    }
    Ok(())
}

/// Render a variable name template with a control's inputs as written. Refused: a placeholder
/// other than `{input.…}`, a secret input, a placeholder that renders empty (so `count.{input.x}`
/// never collapses into one shared `count.`), and a result that is not a name.
pub fn render_name(tpl: &str, inputs: &BTreeMap<String, Value>) -> Result<String, String> {
    check_name_template(tpl)?;
    let visible = crate::controls::visible_inputs(inputs);
    let empty = Value::Object(Map::new());
    let scope = crate::template::Scope {
        state: &empty,
        input: &visible,
    };
    let mut name = String::new();
    for (path, text) in crate::template::render_parts(tpl, &scope)? {
        if let Some(path) = path {
            let input = path.strip_prefix("input.").unwrap_or(&path);
            let top = input.split('.').next().unwrap_or(input);
            if inputs
                .get(top)
                .is_some_and(|v| crate::secrets::secret_name(v).is_some())
            {
                return Err(format!(
                    "var name '{tpl}' cannot use the secret input '{top}'"
                ));
            }
            if text.is_empty() {
                return Err(format!(
                    "var name '{tpl}' has an empty value for {{{path}}}"
                ));
            }
        }
        name.push_str(&text);
    }
    check_name(&name)?;
    Ok(name)
}

/// Why `v` is not a variable value, if it is not one.
pub fn check_value(v: &Value) -> Result<(), String> {
    match v {
        Value::Bool(_) | Value::Number(_) => Ok(()),
        Value::String(s) if s.len() <= MAX_VALUE_BYTES => Ok(()),
        Value::String(_) => Err(format!("var value is longer than {MAX_VALUE_BYTES} bytes")),
        _ => Err("var value must be true, false, a number or text".into()),
    }
}

/// One change to a variable (from an action or the socket).
#[derive(Debug, Clone, PartialEq)]
pub enum VarOp {
    Set {
        name: String,
        value: Value,
    },
    /// Flip a `true`/`false` variable; an absent one becomes `true`.
    Toggle {
        name: String,
    },
    /// Add to a number; an absent one starts from 0.
    Add {
        name: String,
        by: Number,
    },
}

impl VarOp {
    pub fn name(&self) -> &str {
        match self {
            VarOp::Set { name, .. } | VarOp::Toggle { name } | VarOp::Add { name, .. } => name,
        }
    }
}

/// `a + b`: exact while both are integers that do not overflow, else a float; `None` when the
/// result is not finite.
fn add_numbers(a: &Number, b: &Number) -> Option<Number> {
    if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64()) {
        if let Some(s) = x.checked_add(y) {
            return Some(s.into());
        }
    }
    Number::from_f64(a.as_f64()? + b.as_f64()?)
}

/// `a * b` (dial ticks times an `add`'s `by`), like [`add_numbers`].
pub fn mul_number(a: &Number, b: &Number) -> Option<Number> {
    if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64()) {
        if let Some(p) = x.checked_mul(y) {
            return Some(p.into());
        }
    }
    Number::from_f64(a.as_f64()? * b.as_f64()?)
}

/// Bytes one entry adds to the serialized object: `"name":value` plus a separating comma.
fn entry_bytes(name: &str, v: &Value) -> usize {
    Value::String(name.to_string()).to_string().len() + 1 + v.to_string().len() + 1
}

#[derive(Debug)]
pub struct Vars {
    map: BTreeMap<String, Value>,
    /// Sum of [`entry_bytes`] over `map`.
    entries: usize,
    /// `vars.json`; `None` keeps the variables in memory only.
    path: Option<PathBuf>,
    /// Changed since the last write.
    dirty: bool,
    last_write: Option<Instant>,
    /// The last write error, logged once until it changes.
    write_error: Option<String>,
}

impl Vars {
    /// A store that is never written (tests, `gato render`).
    pub fn in_memory() -> Vars {
        Vars {
            map: BTreeMap::new(),
            entries: 0,
            path: None,
            dirty: false,
            last_write: None,
            write_error: None,
        }
    }

    /// Read `path` (missing: start empty). A file that is not valid variables within the caps
    /// is renamed to `vars.json.bad` and the store starts empty; it is written again only once
    /// something changes.
    pub fn load(path: PathBuf) -> Vars {
        let mut out = Vars::in_memory();
        match crate::config::read_regular_capped_nofollow(
            &path,
            MAX_FILE_BYTES,
            "vars.json",
            "80 KiB",
        ) {
            Ok(text) => match parse_file(&text) {
                Ok(map) => {
                    for (k, v) in map {
                        out.entries += entry_bytes(&k, &v);
                        out.map.insert(k, v);
                    }
                }
                Err(e) => keep_bad(&path, &e),
            },
            // Missing (or a parent is not a folder yet): nothing saved so far.
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(libc::ENOTDIR) => {}
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                keep_bad(&path, &e.to_string())
            }
            // Unreadable (permissions, I/O, a symlink): never write over it this run.
            Err(e) => {
                log::warn!(
                    "{}: {e}; starting with no variables and not saving them this run",
                    path.display()
                );
                return out;
            }
        }
        out.path = Some(path);
        out
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.map.get(name)
    }

    pub fn all(&self) -> &BTreeMap<String, Value> {
        &self.map
    }

    /// Size of the variables as one compact JSON object.
    pub fn total_bytes(&self) -> usize {
        (1 + self.entries).max(2)
    }

    /// Apply a change. `Ok(true)` when a value changed, `Ok(false)` when it already had that
    /// value; an error stores nothing.
    pub fn apply(&mut self, op: &VarOp) -> Result<bool, String> {
        let name = op.name();
        check_name(name)?;
        let value = match op {
            VarOp::Set { value, .. } => value.clone(),
            VarOp::Toggle { .. } => match self.map.get(name) {
                None => Value::Bool(true),
                Some(Value::Bool(b)) => Value::Bool(!b),
                Some(_) => return Err(format!("var '{name}' is not true or false")),
            },
            VarOp::Add { by, .. } => {
                let zero = Number::from(0);
                let current = match self.map.get(name) {
                    None => &zero,
                    Some(Value::Number(n)) => n,
                    Some(_) => return Err(format!("var '{name}' is not a number")),
                };
                Value::Number(
                    add_numbers(current, by)
                        .ok_or_else(|| format!("var '{name}' would not be a finite number"))?,
                )
            }
        };
        self.put(name, value)
    }

    fn put(&mut self, name: &str, value: Value) -> Result<bool, String> {
        check_value(&value)?;
        let old = self.map.get(name);
        if old == Some(&value) {
            return Ok(false);
        }
        if old.is_none() && self.map.len() >= MAX_VARS {
            return Err(format!("var: at most {MAX_VARS} variables"));
        }
        let old_bytes = old.map_or(0, |v| entry_bytes(name, v));
        let entries = self.entries - old_bytes + entry_bytes(name, &value);
        if (1 + entries).max(2) > MAX_TOTAL_BYTES {
            return Err("var: over 64 KiB in all".into());
        }
        self.entries = entries;
        self.map.insert(name.to_string(), value);
        self.dirty = true;
        Ok(true)
    }

    /// Remove a variable. `Ok(false)` when there was none.
    pub fn unset(&mut self, name: &str) -> Result<bool, String> {
        check_name(name)?;
        match self.map.remove(name) {
            Some(v) => {
                self.entries -= entry_bytes(name, &v);
                self.dirty = true;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Write `vars.json` if something changed and the last write was at least [`WRITE_EVERY`]
    /// ago. True when it wrote (or tried to).
    pub fn flush_due(&mut self, now: Instant) -> bool {
        if !self.dirty
            || self
                .last_write
                .is_some_and(|t| now.saturating_duration_since(t) < WRITE_EVERY)
        {
            return false;
        }
        self.last_write = Some(now);
        self.write();
        true
    }

    /// Write `vars.json` now if something changed (at shutdown).
    pub fn flush(&mut self) {
        if self.dirty {
            self.last_write = Some(Instant::now());
            self.write();
        }
    }

    fn write(&mut self) {
        self.dirty = false;
        let Some(path) = self.path.clone() else {
            return;
        };
        let text = serde_json::to_string(&self.map).unwrap_or_else(|_| "{}".into());
        match write_private(&path, text.as_bytes()) {
            Ok(()) => self.write_error = None,
            Err(e) => {
                let msg = format!("cannot write {}: {e}", path.display());
                if self.write_error.as_deref() != Some(msg.as_str()) {
                    log::warn!("{msg}");
                }
                self.write_error = Some(msg);
                // Try again on the next due flush (at most once a second).
                self.dirty = true;
            }
        }
    }
}

/// Parse a `vars.json`: an object of valid names and values within the caps.
fn parse_file(text: &str) -> Result<BTreeMap<String, Value>, String> {
    let root: Map<String, Value> =
        serde_json::from_str(text).map_err(|e| format!("not a JSON object: {e}"))?;
    if root.len() > MAX_VARS {
        return Err(format!("more than {MAX_VARS} variables"));
    }
    let mut entries = 0;
    let mut out = BTreeMap::new();
    for (k, v) in root {
        check_name(&k)?;
        check_value(&v)?;
        entries += entry_bytes(&k, &v);
        out.insert(k, v);
    }
    if (1 + entries).max(2) > MAX_TOTAL_BYTES {
        return Err("over 64 KiB in all".into());
    }
    Ok(out)
}

/// Move a broken `vars.json` aside as `vars.json.bad`, so the next write does not lose it.
fn keep_bad(path: &Path, why: &str) {
    let mut bad = path.as_os_str().to_owned();
    bad.push(".bad");
    let bad = PathBuf::from(bad);
    let replaced = bad.exists();
    match std::fs::rename(path, &bad) {
        Ok(()) => log::warn!(
            "vars.json: {why}; kept it as {}{} and started with no variables",
            bad.display(),
            if replaced {
                " (replacing an older one)"
            } else {
                ""
            }
        ),
        Err(e) => log::warn!(
            "vars.json: {why}; could not move it aside ({e}); starting with no variables"
        ),
    }
}

/// Write `bytes` to `path` atomically. Missing parents of its folder are made with the default
/// mode; the folder itself (`gato`) is made 0700, and an existing one must be a real folder, not
/// a symlink, before it is set to 0700. A temp file next to `path` (0600, never through a
/// symlink) is synced and renamed over `path`, then the folder is synced.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("no parent folder"))?;
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(std::io::Error::other(format!(
            "{} is not a real folder",
            dir.display()
        )));
    }
    if meta.permissions().mode() & 0o777 != 0o700 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        std::fs::File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn tmp() -> PathBuf {
        crate::testutil::unit_tmp("vars")
    }

    fn set(v: &mut Vars, name: &str, value: Value) -> Result<bool, String> {
        v.apply(&VarOp::Set {
            name: name.into(),
            value,
        })
    }

    #[test]
    fn names_and_values_are_checked() {
        assert!(check_name("a").is_ok());
        assert!(check_name("timer.0_a-b").is_ok());
        assert!(check_name(&"a".repeat(64)).is_ok());
        assert_eq!(
            check_name(&"a".repeat(65)).unwrap_err(),
            format!(
                "var name '{}' must match [a-z0-9_.-]{{1,64}}",
                "a".repeat(65)
            )
        );
        for bad in ["", "A", "a b", "a/b", "é", "{input.x}"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert!(check_value(&json!(true)).is_ok());
        assert!(check_value(&json!(-3.5)).is_ok());
        assert!(check_value(&json!("x".repeat(256))).is_ok());
        assert_eq!(
            check_value(&json!("x".repeat(257))).unwrap_err(),
            "var value is longer than 256 bytes"
        );
        // Bytes, not characters.
        assert!(check_value(&json!("é".repeat(129))).is_err());
        for bad in [json!(null), json!([1]), json!({"a": 1})] {
            assert_eq!(
                check_value(&bad).unwrap_err(),
                "var value must be true, false, a number or text"
            );
        }
    }

    #[test]
    fn set_toggle_add_and_unset() {
        let mut v = Vars::in_memory();
        assert_eq!(set(&mut v, "a", json!(1)), Ok(true));
        assert_eq!(
            set(&mut v, "a", json!(1)),
            Ok(false),
            "same value: no change"
        );
        assert_eq!(v.get("a"), Some(&json!(1)));
        let toggle = |n: &str| VarOp::Toggle { name: n.into() };
        let add = |n: &str, by: Value| VarOp::Add {
            name: n.into(),
            by: by.as_number().unwrap().clone(),
        };
        // Absent: toggle gives true, add starts from 0.
        assert_eq!(v.apply(&toggle("t")), Ok(true));
        assert_eq!(v.get("t"), Some(&json!(true)));
        v.apply(&toggle("t")).unwrap();
        assert_eq!(v.get("t"), Some(&json!(false)));
        v.apply(&add("n", json!(5))).unwrap();
        v.apply(&add("n", json!(-2))).unwrap();
        assert_eq!(v.get("n"), Some(&json!(3)));
        v.apply(&add("n", json!(0.5))).unwrap();
        assert_eq!(v.get("n"), Some(&json!(3.5)));
        // i64 overflow falls back to a float; a result that is not finite is refused.
        set(&mut v, "big", json!(i64::MAX)).unwrap();
        v.apply(&add("big", json!(1))).unwrap();
        assert!(v.get("big").unwrap().as_f64().unwrap() > 9.2e18);
        set(&mut v, "huge", json!(f64::MAX)).unwrap();
        assert_eq!(
            v.apply(&add("huge", json!(f64::MAX))).unwrap_err(),
            "var 'huge' would not be a finite number"
        );
        assert_eq!(v.get("huge"), Some(&json!(f64::MAX)));
        // Wrong types are refused and nothing changes.
        assert_eq!(
            v.apply(&toggle("n")).unwrap_err(),
            "var 'n' is not true or false"
        );
        assert_eq!(
            v.apply(&add("t", json!(1))).unwrap_err(),
            "var 't' is not a number"
        );
        assert_eq!(v.unset("n"), Ok(true));
        assert_eq!(v.unset("n"), Ok(false));
        assert!(v.unset("N").is_err());
        assert!(set(&mut v, "B", json!(1)).is_err());
        assert!(set(&mut v, "b", json!(null)).is_err());
    }

    #[test]
    fn caps_refuse_and_store_nothing() {
        let mut v = Vars::in_memory();
        for i in 0..MAX_VARS {
            set(&mut v, &format!("v{i}"), json!(i)).unwrap();
        }
        assert_eq!(
            set(&mut v, "one-more", json!(1)).unwrap_err(),
            "var: at most 256 variables"
        );
        assert_eq!(
            v.apply(&VarOp::Toggle {
                name: "one-more".into()
            })
            .unwrap_err(),
            "var: at most 256 variables"
        );
        assert!(v.get("one-more").is_none());
        // Changing an existing one is still fine.
        assert_eq!(set(&mut v, "v0", json!("x")), Ok(true));
        assert_eq!(v.all().len(), MAX_VARS);

        // Bytes: 64 KiB of serialized JSON in all.
        let mut v = Vars::in_memory();
        let long = "x".repeat(MAX_VALUE_BYTES);
        let mut stored = 0;
        let err = loop {
            match set(&mut v, &format!("k{stored:03}"), json!(long)) {
                Ok(_) => stored += 1,
                Err(e) => break e,
            }
        };
        assert_eq!(err, "var: over 64 KiB in all");
        assert!(stored < MAX_VARS);
        assert!(v.total_bytes() <= MAX_TOTAL_BYTES);
        assert_eq!(
            v.total_bytes(),
            serde_json::to_string(v.all()).unwrap().len()
        );
        assert!(v.get(&format!("k{stored:03}")).is_none());
        // Growing an existing value past the cap is refused too; shrinking is fine.
        set(&mut v, "k000", json!(1)).unwrap();
        assert_eq!(
            v.total_bytes(),
            serde_json::to_string(v.all()).unwrap().len()
        );
    }

    #[test]
    fn a_set_storm_writes_at_most_once_a_second() {
        let dir = tmp();
        let path = dir.join("state/gato/vars.json");
        let mut v = Vars::load(path.clone());
        let t0 = Instant::now();
        let mut writes = 0;
        // 10 000 changes over 3.5 simulated seconds, flushing after each as the loop does.
        for i in 0..10_000u64 {
            let now = t0 + Duration::from_micros(i * 350);
            set(&mut v, &format!("n{}", i % 300), json!(i)).ok();
            if v.flush_due(now) {
                writes += 1;
            }
        }
        assert!(writes <= 4, "{writes} writes");
        assert!(writes >= 3, "{writes} writes");
        assert!(v.all().len() <= MAX_VARS);
        v.flush();
        let back = Vars::load(path.clone());
        assert_eq!(back.all(), v.all());
        // Nothing changed: no write.
        assert!(!v.flush_due(t0 + Duration::from_secs(60)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_file_is_private_and_round_trips_at_full_caps() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp();
        let path = dir.join("state/gato/vars.json");
        let mut v = Vars::load(path.clone());
        assert!(v.all().is_empty());
        assert!(!path.exists(), "nothing written until something changes");
        // Fill to the byte cap with as many variables as fit.
        let mut i = 0;
        while set(&mut v, &format!("{i:0>60}"), json!("é".repeat(128))).is_ok() {
            i += 1;
        }
        let mut j = 0;
        while v.all().len() < MAX_VARS && set(&mut v, &format!("s{j}"), json!(j)).is_ok() {
            j += 1;
        }
        assert!(
            v.total_bytes() > MAX_TOTAL_BYTES - 400,
            "{}",
            v.total_bytes()
        );
        v.flush();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(Vars::load(path.clone()).all(), v.all());
        // No temp file left behind.
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("vars.json")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_broken_file_is_kept_as_bad_and_the_store_starts_empty() {
        let dir = tmp();
        let path = dir.join("vars.json");
        let bad = dir.join("vars.json.bad");
        let cases: Vec<String> = vec![
            "{not json".into(),
            "[1, 2]".into(),
            r#"{"Bad Name": 1}"#.into(),
            r#"{"a": null}"#.into(),
            format!(r#"{{"a": "{}"}}"#, "x".repeat(300)),
            format!(
                "{{{}}}",
                (0..300)
                    .map(|i| format!("\"v{i}\":1"))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            format!(r#"{{"a": "{}"}}"#, " ".repeat(80 * 1024)),
        ];
        for text in cases {
            std::fs::write(&path, &text).unwrap();
            let mut v = Vars::load(path.clone());
            assert!(v.all().is_empty(), "{text:.40}");
            assert!(!path.exists(), "{text:.40}");
            assert_eq!(std::fs::read_to_string(&bad).unwrap(), text);
            // Not written again until something changes.
            assert!(!v.flush_due(Instant::now()));
            assert!(!path.exists());
            std::fs::remove_file(&bad).unwrap();
        }
        // A good file loads.
        std::fs::write(&path, r#"{"a": 1, "b": "x", "c.d": true}"#).unwrap();
        let v = Vars::load(path.clone());
        assert_eq!(v.get("a"), Some(&json!(1)));
        assert_eq!(v.get("c.d"), Some(&json!(true)));
        assert!(!bad.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn templated_names_use_only_inputs_and_never_render_empty() {
        let ok = check_name_template;
        assert!(ok("count.{input.name}").is_ok());
        assert!(ok("plain").is_ok());
        assert_eq!(
            ok("count.{state.id}").unwrap_err(),
            "var name 'count.{state.id}' may only use {input.…} values"
        );
        assert!(ok("{state}").is_err());
        assert!(ok("a.{input.x}.{state.y}").is_err());
        assert!(ok("x{input.a").is_err());
        let inputs: BTreeMap<String, Value> = [
            ("name".to_string(), json!("a")),
            ("empty".to_string(), json!("")),
            ("key".to_string(), json!("secret:tok")),
            ("n".to_string(), json!(3)),
        ]
        .into();
        assert_eq!(
            render_name("count.{input.name}", &inputs).unwrap(),
            "count.a"
        );
        assert_eq!(render_name("c.{input.n}", &inputs).unwrap(), "c.3");
        assert_eq!(render_name("mode", &inputs).unwrap(), "mode");
        for (tpl, why) in [
            (
                "count.{input.empty}",
                "var name 'count.{input.empty}' has an empty value for {input.empty}",
            ),
            (
                "count.{input.missing}",
                "var name 'count.{input.missing}' has an empty value for {input.missing}",
            ),
            (
                "count.{input.key}",
                "var name 'count.{input.key}' cannot use the secret input 'key'",
            ),
            (
                "count.{state.id}",
                "var name 'count.{state.id}' may only use {input.…} values",
            ),
        ] {
            assert_eq!(render_name(tpl, &inputs).unwrap_err(), why, "{tpl}");
        }
        // A rendered value can still make a bad name.
        let upper: BTreeMap<String, Value> = [("name".to_string(), json!("A B"))].into();
        assert!(render_name("count.{input.name}", &upper).is_err());
    }

    #[test]
    fn a_failed_write_is_retried_on_the_next_due_flush() {
        let dir = tmp();
        // The state folder's parent is a file: writes fail until it is a folder.
        std::fs::write(dir.join("state"), "x").unwrap();
        let path = dir.join("state/gato/vars.json");
        let mut v = Vars::load(path.clone());
        set(&mut v, "a", json!(1)).unwrap();
        let t0 = Instant::now();
        assert!(v.flush_due(t0));
        assert!(!path.exists());
        assert!(
            !v.flush_due(t0 + Duration::from_millis(500)),
            "rate-limited"
        );
        std::fs::remove_file(dir.join("state")).unwrap();
        assert!(v.flush_due(t0 + Duration::from_secs(1)), "retried");
        assert_eq!(Vars::load(path).get("a"), Some(&json!(1)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_unreadable_file_is_never_overwritten() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp();
        let path = dir.join("vars.json");
        std::fs::write(&path, r#"{"a": 1}"#).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&path).is_ok() {
            // Running as root: permissions do not stop the read; nothing to test.
            std::fs::remove_dir_all(&dir).unwrap();
            return;
        }
        let mut v = Vars::load(path.clone());
        set(&mut v, "b", json!(2)).unwrap();
        v.flush();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"a": 1}"#);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_symlinked_state_folder_or_file_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp();
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir(dir.join("state")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join("state/gato")).unwrap();
        let mut v = Vars::load(dir.join("state/gato/vars.json"));
        set(&mut v, "a", json!(1)).unwrap();
        v.flush();
        assert!(!elsewhere.join("vars.json").exists());
        let mode = std::fs::metadata(&elsewhere).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "no chmod through the link");

        // A symlinked vars.json is not read (and so not written over).
        let real = dir.join("real.json");
        std::fs::write(&real, r#"{"a": 1}"#).unwrap();
        std::fs::create_dir(dir.join("s2")).unwrap();
        std::os::unix::fs::symlink(&real, dir.join("s2/vars.json")).unwrap();
        let mut v = Vars::load(dir.join("s2/vars.json"));
        assert!(v.get("a").is_none());
        set(&mut v, "b", json!(2)).unwrap();
        v.flush();
        assert_eq!(std::fs::read_to_string(&real).unwrap(), r#"{"a": 1}"#);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn existing_parents_keep_their_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp();
        let state = dir.join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut v = Vars::load(state.join("gato/vars.json"));
        set(&mut v, "a", json!(1)).unwrap();
        v.flush();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&state), 0o755);
        assert_eq!(mode(&state.join("gato")), 0o700);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_fifo_never_blocks_the_load() {
        let dir = tmp();
        let path = dir.join("vars.json");
        let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let v = Vars::load(path.clone());
        assert!(v.all().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
