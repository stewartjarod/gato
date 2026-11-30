//! Block definitions (`block.json`) and the store that loads a folder of them.
//!
//! A block is a reusable control definition: inputs it takes, an optional state source, how it
//! renders and what its inputs do. Parsing is explicit validation in the style of
//! `config::validate`, so errors read as a reason a person can act on. A bad block never takes
//! the others down: the store keeps its parse error and `get` hands it back.

use crate::config::{check_block_action, Action};
use crate::template::{parse_slot, Slot};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Top-level `block.json` keys. Anything else is an error (catches typos). Extend here.
const KNOWN_KEYS: &[&str] = &[
    "schema",
    "name",
    "description",
    "controls",
    "inputs",
    "state",
    "render",
    "on",
    "hosts",
    "act",
    "tags",
    "requires",
];

/// The native state behaviors; their params are validated by the sources module.
const BEHAVIORS: &[&str] = &[
    "program", "pipewire", "mpris", "hyprland", "file", "http", "clock", "gato", "var", "obs",
];

const RENDER_SLOTS: &[&str] = &[
    "icon",
    "title",
    "value",
    "caption",
    "band",
    "bandColor",
    "color",
    "progress",
];

const ON_KEYS: &[&str] = &[
    "press",
    "release",
    "hold",
    "double",
    "cw",
    "ccw",
    "tap",
    "swipe-left",
    "swipe-right",
];

/// The `on` inputs each control kind fires (keys through gestures; a strip segment's `tap` and
/// swipes fall back to its dial's press and a page change when it has none).
const KEY_INPUTS: &[&str] = &["press", "release", "hold", "double"];
const DIAL_INPUTS: &[&str] = &["cw", "ccw", "press", "release"];
const STRIP_INPUTS: &[&str] = &["tap", "swipe-left", "swipe-right"];
const PEDAL_INPUTS: &[&str] = &["press", "release"];

/// Keys allowed in one `inputs.<name>` spec.
const INPUT_KEYS: &[&str] = &["type", "required", "default", "values", "description"];

/// Theme words accepted for a `color` input.
const THEME_WORDS: &[&str] = &["accent", "muted", "urgent", "foreground", "background"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind {
    Key,
    Dial,
    Strip,
    Pedal,
}

impl ControlKind {
    /// The word used in `controls` and in messages.
    pub fn word(self) -> &'static str {
        match self {
            ControlKind::Key => "key",
            ControlKind::Dial => "dial",
            ControlKind::Strip => "strip",
            ControlKind::Pedal => "pedal",
        }
    }

    /// The `on` inputs this kind of control fires.
    pub fn inputs(self) -> &'static [&'static str] {
        match self {
            ControlKind::Key => KEY_INPUTS,
            ControlKind::Dial => DIAL_INPUTS,
            ControlKind::Strip => STRIP_INPUTS,
            ControlKind::Pedal => PEDAL_INPUTS,
        }
    }

    /// Error unless `event` is one of [`ControlKind::inputs`].
    pub fn check_input(self, event: &str) -> Result<(), String> {
        if self.inputs().contains(&event) {
            Ok(())
        } else {
            Err(format!(
                "on '{event}' is not an input of a {} (use {})",
                self.word(),
                self.inputs().join(", ")
            ))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    String,
    Number,
    Bool,
    Enum,
    Color,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InputSpec {
    pub kind: InputKind,
    pub required: bool,
    pub default: Option<Value>,
    /// Allowed values for an `enum`.
    pub values: Vec<String>,
    pub description: Option<String>,
}

/// The block's single state source: `use` names the behavior, everything else is a param.
#[derive(Debug, Clone, PartialEq)]
pub struct StateSpec {
    pub behavior: String,
    pub params: Map<String, Value>,
    /// `background: true`: the source keeps running while the block is on any page of a
    /// connected deck, not only the shown one (at most [`crate::controls::MAX_BACKGROUND`]).
    pub background: bool,
}

#[derive(Debug, Clone)]
pub struct BlockDef {
    pub name: String,
    pub description: String,
    pub controls: Vec<ControlKind>,
    pub inputs: BTreeMap<String, InputSpec>,
    pub state: Option<StateSpec>,
    pub render: BTreeMap<String, Slot>,
    pub on: BTreeMap<String, Action>,
    pub hosts: Vec<String>,
    /// The script a `block` action runs, relative to the folder (`"act": "./x.sh"`).
    pub act: Option<String>,
    /// Free-form labels for finding the block (`"tags": ["github", "ci"]`).
    pub tags: Vec<String>,
    /// Programs the block needs on PATH (`"requires": ["gh"]`); bare names, no slash.
    pub requires: Vec<String>,
    /// The block's folder (scripts and assets resolve against it).
    pub dir: PathBuf,
}

/// Parse and validate a `block.json`. `dir` is the block's folder; its name must equal `name`.
pub fn parse_block(text: &str, dir: &Path) -> Result<BlockDef, String> {
    let root: Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    let obj = root.as_object().ok_or("block.json must be an object")?;
    for key in obj.keys() {
        if !KNOWN_KEYS.contains(&key.as_str()) {
            return Err(format!("unknown key '{key}'"));
        }
    }

    match obj.get("schema").and_then(Value::as_u64) {
        Some(1) => {}
        _ => return Err("'schema' must be 1".into()),
    }

    let name = str_field(obj, "name")?;
    let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name != folder {
        return Err(format!("'name' is '{name}' but the folder is '{folder}'"));
    }
    if !valid_name(&name) {
        return Err(format!("block name '{name}' must match [a-z0-9-]+"));
    }
    let description = str_field(obj, "description")?;

    let controls = parse_controls(obj.get("controls"))?;
    let inputs = parse_inputs(obj.get("inputs"))?;
    let state = parse_state(obj.get("state"))?;
    let render = parse_render(obj.get("render"))?;
    let on = parse_on(obj.get("on"))?;
    for event in on.keys() {
        if !controls
            .iter()
            .any(|c| c.inputs().contains(&event.as_str()))
        {
            let takes: Vec<String> = controls
                .iter()
                .map(|c| format!("{} takes {}", c.word(), c.inputs().join(", ")))
                .collect();
            return Err(format!(
                "input '{event}' in 'on' fits none of its controls ({})",
                takes.join("; ")
            ));
        }
    }
    let hosts = match obj.get("hosts") {
        None => Vec::new(),
        Some(v) => string_list(v, "hosts")?,
    };
    check_hosts(&hosts, &inputs)?;
    let act = parse_act(obj.get("act"))?;
    let tags = match obj.get("tags") {
        None => Vec::new(),
        Some(v) => string_list(v, "tags")?,
    };
    let requires = parse_requires(obj.get("requires"))?;

    Ok(BlockDef {
        name,
        description,
        controls,
        inputs,
        state,
        render,
        on,
        hosts,
        act,
        tags,
        requires,
        dir: dir.to_path_buf(),
    })
}

/// `hosts` entries: a literal host as before, or exactly `{input.<name>}` for a declared string
/// input (the control's value must then be a host on the user's network, see
/// [`crate::lan::check_host_value`]). A placeholder anywhere else is refused, so no input can
/// pick part of a public host name.
fn check_hosts(hosts: &[String], inputs: &BTreeMap<String, InputSpec>) -> Result<(), String> {
    for h in hosts {
        if !h.contains(['{', '}']) {
            continue;
        }
        let Some(name) = crate::lan::host_placeholder(h) else {
            return Err(format!(
                "hosts: '{h}' must be a host name or exactly {{input.<name>}}"
            ));
        };
        match inputs.get(name) {
            None => return Err(format!("hosts: '{h}' names no input")),
            Some(spec) if spec.kind != InputKind::String => {
                return Err(format!("hosts: '{h}' must name a string input"))
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// `act`: a script path inside the block folder, written literally (no placeholders).
fn parse_act(v: Option<&Value>) -> Result<Option<String>, String> {
    let Some(v) = v else { return Ok(None) };
    let act = match v.as_str() {
        Some(s) if !s.trim().is_empty() => s,
        _ => return Err("'act' must be a non-empty string".into()),
    };
    if act.starts_with('/') || act.split('/').any(|seg| seg == "..") {
        return Err("'act' must be a path inside the block folder (relative, no '..')".into());
    }
    if act.contains('{') || act.contains('}') {
        return Err("'act' must be a plain path, without placeholders".into());
    }
    Ok(Some(act.to_string()))
}

/// `requires`: program names (`[A-Za-z0-9._+-]+`), never paths.
fn parse_requires(v: Option<&Value>) -> Result<Vec<String>, String> {
    let Some(v) = v else { return Ok(Vec::new()) };
    let list = string_list(v, "requires")?;
    for name in &list {
        let ok = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'));
        if !ok {
            return Err(format!(
                "'requires' entry '{name}' must be a program name matching [A-Za-z0-9._+-]+"
            ));
        }
    }
    Ok(list)
}

fn str_field(obj: &Map<String, Value>, key: &str) -> Result<String, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("'{key}' must be a string"))
}

fn string_list(v: &Value, what: &str) -> Result<Vec<String>, String> {
    v.as_array()
        .ok_or_else(|| format!("'{what}' must be a list of strings"))?
        .iter()
        .map(|x| {
            x.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("'{what}' must be a list of strings"))
        })
        .collect()
}

fn parse_controls(v: Option<&Value>) -> Result<Vec<ControlKind>, String> {
    let list = string_list(v.ok_or("'controls' is required")?, "controls")?;
    if list.is_empty() {
        return Err("'controls' must not be empty".into());
    }
    list.iter()
        .map(|c| match c.as_str() {
            "key" => Ok(ControlKind::Key),
            "dial" => Ok(ControlKind::Dial),
            "strip" => Ok(ControlKind::Strip),
            "pedal" => Ok(ControlKind::Pedal),
            other => Err(format!(
                "unknown control '{other}' (use key, dial, strip or pedal)"
            )),
        })
        .collect()
}

fn parse_inputs(v: Option<&Value>) -> Result<BTreeMap<String, InputSpec>, String> {
    let mut out = BTreeMap::new();
    let Some(v) = v else { return Ok(out) };
    let map = v.as_object().ok_or("'inputs' must be an object")?;
    for (name, spec) in map {
        let ctx = |e: String| format!("input '{name}': {e}");
        let s = spec
            .as_object()
            .ok_or_else(|| ctx("must be an object".into()))?;
        for key in s.keys() {
            if !INPUT_KEYS.contains(&key.as_str()) {
                return Err(ctx(format!("unknown key '{key}'")));
            }
        }
        let kind = match s.get("type").and_then(Value::as_str) {
            Some("string") => InputKind::String,
            Some("number") => InputKind::Number,
            Some("bool") => InputKind::Bool,
            Some("enum") => InputKind::Enum,
            Some("color") => InputKind::Color,
            Some(other) => {
                return Err(ctx(format!(
                    "unknown type '{other}' (use string, number, bool, enum or color)"
                )))
            }
            None => return Err(ctx("needs a 'type'".into())),
        };
        let values = match s.get("values") {
            None => Vec::new(),
            Some(v) => string_list(v, "values").map_err(ctx)?,
        };
        if kind == InputKind::Enum && values.is_empty() {
            return Err(ctx("an enum needs a non-empty 'values'".into()));
        }
        if kind != InputKind::Enum && !values.is_empty() {
            return Err(ctx("'values' is only for enum inputs".into()));
        }
        let required = match s.get("required") {
            None => false,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| ctx("'required' must be true or false".into()))?,
        };
        let description = match s.get("description") {
            None => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| ctx("'description' must be a string".into()))?
                    .to_string(),
            ),
        };
        let spec = InputSpec {
            kind,
            required,
            default: s.get("default").cloned(),
            values,
            description,
        };
        if let Some(d) = &spec.default {
            check_value(&spec, d).map_err(|e| ctx(format!("default: {e}")))?;
        }
        out.insert(name.clone(), spec);
    }
    Ok(out)
}

fn parse_state(v: Option<&Value>) -> Result<Option<StateSpec>, String> {
    let Some(v) = v else { return Ok(None) };
    let map = v.as_object().ok_or("'state' must be an object")?;
    let behavior = map
        .get("use")
        .and_then(Value::as_str)
        .ok_or("state needs a string 'use'")?;
    if !BEHAVIORS.contains(&behavior) {
        return Err(format!(
            "unknown state behavior '{behavior}' (use {})",
            BEHAVIORS.join(", ")
        ));
    }
    let mut params = map.clone();
    params.remove("use");
    let background = match params.remove("background") {
        None => false,
        Some(Value::Bool(b)) => b,
        Some(_) => return Err("state: 'background' must be true or false".into()),
    };
    crate::sources::validate_params(behavior, &params).map_err(|e| format!("state: {e}"))?;
    Ok(Some(StateSpec {
        behavior: behavior.to_string(),
        params,
        background,
    }))
}

fn parse_render(v: Option<&Value>) -> Result<BTreeMap<String, Slot>, String> {
    let mut out = BTreeMap::new();
    let Some(v) = v else { return Ok(out) };
    let map = v.as_object().ok_or("'render' must be an object")?;
    for (slot, value) in map {
        if !RENDER_SLOTS.contains(&slot.as_str()) {
            return Err(format!(
                "unknown render slot '{slot}' (use {})",
                RENDER_SLOTS.join(", ")
            ));
        }
        let parsed = parse_slot(value).map_err(|e| format!("render '{slot}': {e}"))?;
        out.insert(slot.clone(), parsed);
    }
    Ok(out)
}

fn parse_on(v: Option<&Value>) -> Result<BTreeMap<String, Action>, String> {
    let mut out = BTreeMap::new();
    let Some(v) = v else { return Ok(out) };
    let map = v.as_object().ok_or("'on' must be an object")?;
    for (event, value) in map {
        if !ON_KEYS.contains(&event.as_str()) {
            return Err(format!(
                "unknown input '{event}' in 'on' (use {})",
                ON_KEYS.join(", ")
            ));
        }
        let action: Action =
            serde_json::from_value(value.clone()).map_err(|e| format!("on '{event}': {e}"))?;
        check_block_action(&action).map_err(|e| format!("on '{event}': {e}"))?;
        out.insert(event.clone(), action);
    }
    Ok(out)
}

/// Check one value against an input spec.
fn check_value(spec: &InputSpec, v: &Value) -> Result<(), String> {
    // Secrets are looked up at run time.
    if let Some(s) = v.as_str() {
        if s.starts_with("secret:") && spec.kind == InputKind::String {
            return Ok(());
        }
    }
    match spec.kind {
        InputKind::String if v.is_string() => Ok(()),
        InputKind::String => Err(format!("expected a string, got {v}")),
        InputKind::Number if v.is_number() => Ok(()),
        InputKind::Number => Err(format!("expected a number, got {v}")),
        InputKind::Bool if v.is_boolean() => Ok(()),
        InputKind::Bool => Err(format!("expected true or false, got {v}")),
        InputKind::Enum => match v.as_str() {
            Some(s) if spec.values.iter().any(|x| x == s) => Ok(()),
            _ => Err(format!(
                "expected one of {}, got {v}",
                spec.values.join(", ")
            )),
        },
        InputKind::Color => match v.as_str() {
            Some(s) if THEME_WORDS.contains(&s) || is_hex_color(s) => Ok(()),
            _ => Err(format!(
                "expected a #rrggbb colour or a theme word ({}), got {v}",
                THEME_WORDS.join(", ")
            )),
        },
    }
}

fn is_hex_color(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// Apply defaults and type-check the `with` values of a control against the block's inputs.
/// Rejects unknown inputs and missing required ones; `secret:<name>` strings pass through.
pub fn check_inputs(
    def: &BlockDef,
    with: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>, String> {
    for key in with.keys() {
        if !def.inputs.contains_key(key) {
            return Err(format!("block '{}' has no input '{key}'", def.name));
        }
    }
    let mut out = BTreeMap::new();
    for (name, spec) in &def.inputs {
        match with.get(name).or(spec.default.as_ref()) {
            Some(v) => {
                check_value(spec, v)
                    .map_err(|e| format!("block '{}' input '{name}': {e}", def.name))?;
                out.insert(name.clone(), v.clone());
            }
            None if spec.required => {
                return Err(format!("block '{}' needs input '{name}'", def.name))
            }
            None => {}
        }
    }
    Ok(out)
}

/// Largest `block.json` we will read.
const MAX_BLOCK_JSON: u64 = 256 * 1024;

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Read a block.json through [`crate::config::read_regular_capped`]: `O_NONBLOCK`, symlinks
/// followed, a regular file, at most `MAX_BLOCK_JSON` bytes.
fn read_block_json(path: &Path) -> Result<String, String> {
    crate::config::read_regular_capped(path, MAX_BLOCK_JSON, "block.json", "256 KiB")
        .map_err(|e| crate::config::read_error_text("block.json", &e))
}

/// Every block found in a blocks folder. A block that fails to parse is kept as its error so
/// the controls using it can show `!` while the rest of the deck carries on.
#[derive(Debug)]
pub struct BlockStore {
    dir: PathBuf,
    blocks: BTreeMap<String, Result<BlockDef, String>>,
    stamp: (Option<SystemTime>, u64),
}

impl BlockStore {
    /// Load every `<dir>/<name>/block.json`. A missing folder is an empty store.
    pub fn load(dir: &Path) -> BlockStore {
        let mut blocks = BTreeMap::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let result = if !valid_name(&name) {
                    Err("folder name must match [a-z0-9-]+".to_string())
                } else {
                    read_block_json(&path.join("block.json"))
                        .and_then(|text| parse_block(&text, &path))
                }
                .map_err(|e| format!("block '{name}': {e}"));
                blocks.insert(name, result);
            }
        }
        BlockStore {
            dir: dir.to_path_buf(),
            blocks,
            stamp: dir_stamp(dir),
        }
    }

    pub fn get(&self, name: &str) -> Result<&BlockDef, String> {
        match self.blocks.get(name) {
            Some(Ok(def)) => Ok(def),
            Some(Err(e)) => Err(e.clone()),
            None => Err(format!("no block named {name}")),
        }
    }

    /// Names of every block folder found, good or bad, sorted.
    pub fn names(&self) -> Vec<String> {
        self.blocks.keys().cloned().collect()
    }

    /// True when anything under the blocks folder changed since `load` (for when inotify is
    /// unavailable).
    pub fn changed_on_disk(&self) -> bool {
        dir_stamp(&self.dir) != self.stamp
    }
}

/// Latest mtime and total size over every file in the folder, two levels deep.
fn dir_stamp(dir: &Path) -> (Option<SystemTime>, u64) {
    let mut latest: Option<SystemTime> = None;
    let mut total = 0u64;
    fn walk(dir: &Path, depth: usize, latest: &mut Option<SystemTime>, total: &mut u64) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if let Ok(m) = meta.modified() {
                if latest.map_or(true, |l| m > l) {
                    *latest = Some(m);
                }
            }
            if meta.is_dir() {
                if depth < 2 {
                    walk(&entry.path(), depth + 1, latest, total);
                }
            } else {
                *total += meta.len();
            }
        }
    }
    walk(dir, 1, &mut latest, &mut total);
    (latest, total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn blocks_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/blocks")
    }

    fn with(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    /// A minimal valid block document with `extra` merged over it.
    fn doc(extra: Value) -> String {
        let mut base = json!({
            "schema": 1, "name": "demo", "description": "d", "controls": ["key"]
        });
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        base.to_string()
    }

    fn parse_demo(extra: Value) -> Result<BlockDef, String> {
        parse_block(&doc(extra), Path::new("/x/demo"))
    }

    #[test]
    fn var_state_and_background_are_read() {
        let st = |state: Value| parse_demo(json!({ "state": state })).map(|d| d.state.unwrap());
        let s = st(json!({"use": "var", "name": "count.{input.name}"})).unwrap();
        assert_eq!(s.behavior, "var");
        assert!(!s.background);
        assert!(st(json!({"use": "var", "name": "mode"})).is_ok());
        assert_eq!(
            st(json!({"use": "var", "name": "Mode"})).unwrap_err(),
            "state: var 'name': var name 'Mode' must match [a-z0-9_.-]{1,64}"
        );
        assert_eq!(
            st(json!({"use": "var"})).unwrap_err(),
            "state: var needs a non-empty string 'name'"
        );
        assert!(st(json!({"use": "var", "name": "a", "key": "b"})).is_err());
        assert_eq!(
            st(json!({"use": "var", "name": "count.{state.id}"})).unwrap_err(),
            "state: var 'name': var name 'count.{state.id}' may only use {input.…} values"
        );
        // `background` comes off the params (so it is not part of the source key).
        let s =
            st(json!({"use": "program", "run": "./t.sh", "mode": "stream", "background": true}))
                .unwrap();
        assert!(s.background);
        assert!(!s.params.contains_key("background"));
        assert_eq!(
            st(json!({"use": "clock", "background": "yes"})).unwrap_err(),
            "state: 'background' must be true or false"
        );
    }

    #[test]
    fn input_bound_hosts_parse() {
        let inputs = json!({"host": {"type": "string"}, "n": {"type": "number"}});
        let def =
            parse_demo(json!({"inputs": inputs, "hosts": ["{input.host}", "api.example.org"]}))
                .unwrap();
        assert_eq!(def.hosts, vec!["{input.host}", "api.example.org"]);
        for (hosts, err) in [
            (
                json!(["{input.nope}"]),
                "hosts: '{input.nope}' names no input",
            ),
            (
                json!(["{input.host}.example.com"]),
                "hosts: '{input.host}.example.com' must be a host name or exactly {input.<name>}",
            ),
            (
                json!(["x.{state.host}"]),
                "hosts: 'x.{state.host}' must be a host name or exactly {input.<name>}",
            ),
            (
                json!(["{input.n}"]),
                "hosts: '{input.n}' must name a string input",
            ),
        ] {
            assert_eq!(
                parse_demo(json!({"inputs": inputs, "hosts": hosts})).unwrap_err(),
                err
            );
        }
    }

    #[test]
    fn parses_the_github_ci_fixture() {
        let dir = blocks_dir().join("github-ci");
        let text = std::fs::read_to_string(dir.join("block.json")).unwrap();
        let def = parse_block(&text, &dir).unwrap();
        assert_eq!(def.name, "github-ci");
        assert_eq!(def.controls, vec![ControlKind::Key]);
        assert!(def.inputs["repo"].required);
        assert_eq!(def.inputs["branch"].default, Some(json!("main")));
        let state = def.state.unwrap();
        assert_eq!(state.behavior, "program");
        assert_eq!(state.params["run"], json!("./ci.sh"));
        assert!(!state.params.contains_key("use"));
        assert!(def.render.contains_key("color") && def.render.contains_key("title"));
        assert!(matches!(def.on["press"], Action::Command { .. }));
        assert_eq!(def.hosts, vec!["api.github.com"]);
        assert_eq!(def.dir, dir);
    }

    #[test]
    fn block_tags_and_requires_parse() {
        let def = parse_demo(json!({"tags": ["github", "ci"], "requires": ["gh"]})).unwrap();
        assert_eq!(def.tags, vec!["github", "ci"]);
        assert_eq!(def.requires, vec!["gh"]);
        let plain = parse_demo(json!({})).unwrap();
        assert!(plain.tags.is_empty() && plain.requires.is_empty());
    }

    #[test]
    fn block_tags_must_be_strings() {
        let err = parse_demo(json!({"tags": [1]})).unwrap_err();
        assert!(err.contains("tags"), "{err}");
    }

    #[test]
    fn block_requires_names_are_programs() {
        for bad in ["../x", "a/b", "", "a b", "x;y"] {
            let err = parse_demo(json!({"requires": [bad]})).unwrap_err();
            assert!(err.contains("requires"), "{bad}: {err}");
        }
        let err = parse_demo(json!({"requires": [3]})).unwrap_err();
        assert!(err.contains("requires"), "{err}");
        assert!(parse_demo(json!({"requires": ["g++", "python3.12", "a_b-c+d"]})).is_ok());
    }

    #[test]
    fn name_must_match_folder() {
        let err = parse_block(&doc(json!({})), Path::new("/x/other")).unwrap_err();
        assert!(err.contains("'demo'") && err.contains("'other'"), "{err}");
    }

    #[test]
    fn unknown_render_slot_and_input_are_errors() {
        let err = parse_demo(json!({"render": {"bogus": "x"}})).unwrap_err();
        assert!(err.contains("bogus"), "{err}");
        let err = parse_demo(json!({"on": {"squeeze": {"type": "back"}}})).unwrap_err();
        assert!(err.contains("squeeze"), "{err}");
        let err = parse_demo(json!({"typo": 1})).unwrap_err();
        assert!(err.contains("typo"), "{err}");
        let err = parse_demo(json!({"state": {"use": "telepathy"}})).unwrap_err();
        assert!(err.contains("telepathy"), "{err}");
    }

    #[test]
    fn structural_rules() {
        assert!(parse_demo(json!({"controls": []}))
            .unwrap_err()
            .contains("empty"));
        assert!(parse_demo(json!({"controls": ["knob"]})).is_err());
        assert!(parse_demo(json!({"schema": 2})).is_err());
        // Shell templates are checked in `on`.
        assert!(
            parse_demo(json!({"on": {"press": {"type": "command", "run": "echo {input.x"}}}))
                .is_err()
        );
        assert!(
            parse_demo(json!({"on": {"press": {"type": "toggle", "if": "state.a",
            "then": {"type": "back"}, "else": {"type": "back"}}}}))
            .is_ok()
        );
        assert!(parse_demo(json!({"inputs": {"a": {"type": "enum"}}})).is_err());
        assert!(parse_demo(json!({"inputs": {"n": {"type": "number", "default": "x"}}})).is_err());
    }

    #[test]
    fn state_params_are_checked_as_templates() {
        let err =
            parse_demo(json!({"state": {"use": "file", "path": "~/x/{HOME}.json"}})).unwrap_err();
        assert!(err.contains("literal brace"), "{err}");
        let err = parse_demo(json!({"state": {"use": "program", "run": "./x.sh",
            "args": ["{input.a|nope}"]}}))
        .unwrap_err();
        assert!(err.contains("unknown filter 'nope'"), "{err}");
        assert!(
            parse_demo(json!({"state": {"use": "file", "path": "~/x/{input.a}.json"}})).is_ok()
        );
    }

    #[test]
    fn on_inputs_must_fit_a_declared_control() {
        let err = parse_demo(json!({"on": {"cw": {"type": "back"}}})).unwrap_err();
        assert!(
            err.contains("'cw'") && err.contains("key takes press, release, hold, double"),
            "{err}"
        );
        let err =
            parse_demo(json!({"controls": ["dial", "pedal"], "on": {"tap": {"type": "back"}}}))
                .unwrap_err();
        assert!(err.contains("'tap'"), "{err}");
        assert!(parse_demo(json!({"controls": ["key", "dial"],
            "on": {"hold": {"type": "back"}, "cw": {"type": "back"}}}))
        .is_ok());
        assert!(parse_demo(json!({"controls": ["strip"],
            "on": {"tap": {"type": "back"}, "swipe-left": {"type": "back"}}}))
        .is_ok());
    }

    #[test]
    fn act_is_a_plain_path_inside_the_folder() {
        assert_eq!(
            parse_demo(json!({"act": "./act.sh"}))
                .unwrap()
                .act
                .as_deref(),
            Some("./act.sh")
        );
        assert_eq!(parse_demo(json!({})).unwrap().act, None);
        for bad in [
            json!(""),
            json!(3),
            json!("/bin/sh"),
            json!("../x.sh"),
            json!("a/../../x"),
            json!("./{input.x}.sh"),
        ] {
            assert!(parse_demo(json!({ "act": bad })).is_err(), "{bad}");
        }
    }

    #[test]
    fn inputs_get_defaults_and_types_checked() {
        let dir = blocks_dir().join("github-ci");
        let text = std::fs::read_to_string(dir.join("block.json")).unwrap();
        let def = parse_block(&text, &dir).unwrap();

        let ok = check_inputs(&def, &with(&[("repo", json!("o/n"))])).unwrap();
        assert_eq!(ok["branch"], json!("main"));
        assert_eq!(ok["repo"], json!("o/n"));
        // A secret passes for a string input.
        assert!(check_inputs(&def, &with(&[("repo", json!("secret:gh"))])).is_ok());
        assert!(check_inputs(&def, &with(&[])).unwrap_err().contains("repo"));
        assert!(
            check_inputs(&def, &with(&[("repo", json!("a")), ("nope", json!(1))]))
                .unwrap_err()
                .contains("nope")
        );

        let vol_dir = blocks_dir().join("volume");
        let text = std::fs::read_to_string(vol_dir.join("block.json")).unwrap();
        let vol = parse_block(&text, &vol_dir).unwrap();
        let err = check_inputs(&vol, &with(&[("step", json!("5"))])).unwrap_err();
        assert!(err.contains("step"), "{err}");
        let err = check_inputs(&vol, &with(&[("target", json!("monitor"))])).unwrap_err();
        assert!(err.contains("target"), "{err}");
        let ok = check_inputs(&vol, &with(&[])).unwrap();
        assert_eq!(ok["target"], json!("sink"));
        assert_eq!(ok["step"], json!(5));
    }

    #[test]
    fn color_and_bool_inputs() {
        let def = parse_demo(json!({"inputs": {
            "c": {"type": "color"}, "b": {"type": "bool"}}}))
        .unwrap();
        assert!(check_inputs(&def, &with(&[("c", json!("#a1B2c3"))])).is_ok());
        assert!(check_inputs(&def, &with(&[("c", json!("urgent"))])).is_ok());
        assert!(check_inputs(&def, &with(&[("c", json!("red"))])).is_err());
        assert!(check_inputs(&def, &with(&[("b", json!(true))])).is_ok());
        assert!(check_inputs(&def, &with(&[("b", json!("true"))])).is_err());
    }

    #[test]
    fn store_keeps_good_blocks_when_one_is_bad() {
        let store = BlockStore::load(&blocks_dir());
        assert!(store.get("volume").is_ok());
        assert!(store.get("github-ci").is_ok());
        let err = store.get("bad-input").unwrap_err();
        assert!(
            err.contains("bad-input") && err.contains("integer"),
            "{err}"
        );
        assert_eq!(store.get("nope").unwrap_err(), "no block named nope");
        for native in ["clock", "mic-toggle", "now-playing", "http-json"] {
            assert!(
                store.get(native).is_ok(),
                "{native}: {:?}",
                store.get(native).err()
            );
        }
        assert_eq!(
            store.names(),
            vec![
                "bad-input",
                "bg-ticker",
                "clock",
                "counter-var",
                "github-ci",
                "http-json",
                "mic-toggle",
                "now-playing",
                "per-control",
                "volume"
            ]
        );
        assert!(!store.changed_on_disk());
    }

    #[test]
    fn changed_on_disk_sees_edits_and_new_files() {
        let tmp = crate::testutil::unit_tmp("blocks");
        std::fs::create_dir(tmp.join("demo")).unwrap();
        std::fs::write(tmp.join("demo/block.json"), doc(json!({}))).unwrap();
        let store = BlockStore::load(&tmp);
        assert!(store.get("demo").is_ok());
        assert!(!store.changed_on_disk());
        std::fs::write(tmp.join("demo/extra.sh"), "x").unwrap();
        assert!(store.changed_on_disk());
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(BlockStore::load(&tmp).names().is_empty());
    }

    #[test]
    fn unreadable_block_json_only_breaks_its_own_block() {
        let tmp = crate::testutil::unit_tmp("blocks-bad");
        for n in ["big", "fifo", "dirjson", "good", "Bad_Name", "link"] {
            std::fs::create_dir_all(tmp.join(n)).unwrap();
        }
        let good = |n: &str| doc(json!({})).replace("demo", n);
        std::fs::write(tmp.join("good/block.json"), good("good")).unwrap();
        let mut big = good("big");
        big.push_str(&" ".repeat(256 * 1024));
        std::fs::write(tmp.join("big/block.json"), big).unwrap();
        let fifo = std::ffi::CString::new(tmp.join("fifo/block.json").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        std::fs::create_dir(tmp.join("dirjson/block.json")).unwrap();
        // A symlink to a regular file is followed (dotfile-managed blocks).
        std::fs::write(tmp.join("link.json"), good("link")).unwrap();
        std::os::unix::fs::symlink(tmp.join("link.json"), tmp.join("link/block.json")).unwrap();

        let store = BlockStore::load(&tmp);
        assert!(store.get("good").is_ok());
        assert!(store
            .get("big")
            .unwrap_err()
            .contains("larger than 256 KiB"));
        assert!(store
            .get("fifo")
            .unwrap_err()
            .contains("not a regular file"));
        assert!(store
            .get("dirjson")
            .unwrap_err()
            .contains("not a regular file"));
        assert!(store.get("Bad_Name").unwrap_err().contains("[a-z0-9-]+"));
        assert!(store.get("link").is_ok(), "{:?}", store.get("link").err());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
