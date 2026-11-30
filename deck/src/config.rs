//! `deck.json` (schema v1 and v2, written by the Gato editor, read-only for the daemon).
//! See docs/SPEC.md "deck.json (schema v1)"; v2 adds block use (`use`/`with`/`on`), page `apps`
//! and the `toggle`, `sequence`, `wait`, `back` and `block` actions. Parsing and validation happen together so
//! that a config either loads completely or is rejected as a whole.

use crate::block::ControlKind;
use crate::protocol::PageTarget;
use crate::render::Rgb;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Newest schema version this daemon understands.
pub const SCHEMA_VERSION: u64 = 2;
/// Oldest schema version this daemon still loads.
pub const MIN_SCHEMA_VERSION: u64 = 1;
/// Longest total `wait` time inside one `sequence`, in milliseconds.
pub const MAX_SEQUENCE_WAIT_MS: u64 = 10_000;
/// Deepest nesting of `sequence` actions.
pub const MAX_SEQUENCE_DEPTH: usize = 2;

/// Top-level document.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeckFile {
    pub version: u64,
    #[serde(default)]
    pub decks: BTreeMap<String, DeckCfg>,
}

/// One deck, keyed by serial in `decks`.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeckCfg {
    pub name: Option<String>,
    pub brightness: Option<u64>,
    pub sleep_after_min: Option<u64>,
    #[serde(default)]
    pub pages: Vec<PageCfg>,
}

/// One page. Maps are keyed by the control index as a string (`"0"`, `"1"`, ...).
#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PageCfg {
    pub name: Option<String>,
    /// v2: window classes this page is shown for.
    #[serde(default)]
    pub apps: Vec<String>,
    #[serde(default)]
    pub keys: BTreeMap<String, KeyCfg>,
    #[serde(default)]
    pub dials: BTreeMap<String, DialCfg>,
    #[serde(default)]
    pub strip: BTreeMap<String, StripCfg>,
    #[serde(default)]
    pub pedals: BTreeMap<String, PedalCfg>,
}

/// One LCD key.
#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct KeyCfg {
    pub icon: Option<String>,
    pub label: Option<String>,
    pub color: Option<String>,
    pub action: Option<Action>,
    pub state_from: Option<String>,
    pub source: Option<LiveSource>,
    /// v2: name of the block this control instantiates.
    #[serde(rename = "use")]
    pub use_block: Option<String>,
    /// v2: block inputs.
    #[serde(default)]
    pub with: BTreeMap<String, Value>,
    /// v2: event overrides (`press`, `hold`, ...).
    #[serde(default)]
    pub on: BTreeMap<String, Action>,
    /// The first hotkey `window` problem in this control's own actions (set by [`parse`]): it
    /// makes the control an error (`!`), never the whole file (ruling F11).
    #[serde(skip)]
    pub window_error: Option<String>,
}

/// One dial (Plus / Plus XL).
#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct DialCfg {
    pub label: Option<String>,
    pub cw: Option<Action>,
    pub ccw: Option<Action>,
    pub press: Option<Action>,
    pub release: Option<Action>,
    pub value_from: Option<String>,
    /// v2: name of the block this control instantiates.
    #[serde(rename = "use")]
    pub use_block: Option<String>,
    /// v2: block inputs.
    #[serde(default)]
    pub with: BTreeMap<String, Value>,
    /// v2: event overrides (`press`, `hold`, ...).
    #[serde(default)]
    pub on: BTreeMap<String, Action>,
    /// The first hotkey `window` problem in this control's own actions (set by [`parse`]): it
    /// makes the control an error (`!`), never the whole file (ruling F11).
    #[serde(skip)]
    pub window_error: Option<String>,
}

/// One touch-strip segment. Segment `i` belongs to dial `i`.
#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct StripCfg {
    pub label: Option<String>,
    pub value_from: Option<String>,
    /// v2: name of the block this control instantiates.
    #[serde(rename = "use")]
    pub use_block: Option<String>,
    /// v2: block inputs.
    #[serde(default)]
    pub with: BTreeMap<String, Value>,
    /// v2: event overrides (`press`, `hold`, ...).
    #[serde(default)]
    pub on: BTreeMap<String, Action>,
    /// The first hotkey `window` problem in this control's own actions (set by [`parse`]): it
    /// makes the control an error (`!`), never the whole file (ruling F11).
    #[serde(skip)]
    pub window_error: Option<String>,
}

/// One foot pedal.
#[derive(Debug, Clone, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PedalCfg {
    pub press: Option<Action>,
    pub release: Option<Action>,
    /// v2: name of the block this control instantiates.
    #[serde(rename = "use")]
    pub use_block: Option<String>,
    /// v2: block inputs.
    #[serde(default)]
    pub with: BTreeMap<String, Value>,
    /// v2: event overrides (`press`, `hold`, ...).
    #[serde(default)]
    pub on: BTreeMap<String, Action>,
    /// The first hotkey `window` problem in this control's own actions (set by [`parse`]): it
    /// makes the control an error (`!`), never the whole file (ruling F11).
    #[serde(skip)]
    pub window_error: Option<String>,
}

/// What a control does. `to` for page is `N`, `"next"` or `"prev"`. `toggle`, `sequence`,
/// `wait`, `back` and `block` need schema v2; `wait` is only valid as a `sequence` step.
///
/// `set`, `add` and the variable form of `toggle` (`{"type":"toggle","var"}`) change daemon
/// variables ([`crate::vars`]); they are read by hand (see the `Deserialize` impl) because two
/// `toggle` shapes share one tag.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase", remote = "Self")]
pub enum Action {
    Command {
        run: String,
    },
    Page {
        to: Value,
    },
    Gato {
        method: String,
        #[serde(default)]
        args: Vec<Value>,
    },
    /// Send `keys` to the focused window, or with `window` to the window of that class focused
    /// most recently (a template of `{input.…}` values, checked once rendered).
    /// `window_not_text`: `window` was there but not text (or null), so the action is refused
    /// ([`check_action`]); it never falls back to the focused window.
    Hotkey {
        keys: String,
        #[serde(default)]
        window: Option<String>,
        #[serde(skip)]
        window_not_text: bool,
    },
    /// Run `then` when the `when` expression `if` is true, otherwise `else`.
    Toggle {
        r#if: String,
        then: Box<Action>,
        r#else: Box<Action>,
    },
    /// Run `steps` in order; the whole sequence is capped at 10 s.
    Sequence {
        steps: Vec<Action>,
    },
    /// Pause a sequence for `ms` milliseconds.
    Wait {
        ms: u64,
    },
    /// Go back to the previously shown page.
    Back,
    /// Run the block's own action, optionally with an `input` argument.
    Block {
        #[serde(default)]
        input: Option<String>,
    },
    /// Set a variable (`var` may use `{input.*}`).
    #[serde(skip)]
    Set {
        var: String,
        value: Value,
    },
    /// Flip a `true`/`false` variable; an absent one becomes `true`.
    #[serde(skip)]
    ToggleVar {
        var: String,
    },
    /// Add `by` to a number variable; an absent one starts from 0.
    #[serde(skip)]
    Add {
        var: String,
        by: serde_json::Number,
    },
    /// Send one http request and keep only its status (see [`HttpAction`]).
    #[serde(skip)]
    Http(Box<HttpAction>),
    /// Send one allowlisted request to OBS (see [`ObsAction`]).
    #[serde(skip)]
    Obs(Box<ObsAction>),
}

/// The `obs` action: `{"type":"obs","request":…,"data":{…}}`, one request from
/// [`crate::obs::REQUESTS`]. `data` strings are templates of `{input.…}` values (never secret
/// ones). It goes to the OBS the control's `obs` state connects to, or `127.0.0.1:4455` without
/// a password when the control has none.
#[derive(Debug, Clone, PartialEq)]
pub struct ObsAction {
    pub request: &'static str,
    pub data: serde_json::Map<String, Value>,
}

/// The keys an `obs` action may have.
const OBS_KEYS: &[&str] = &["type", "request", "data"];

/// Read an `obs` action's shape (checked further by [`check_obs`]).
fn obs_action(obj: &serde_json::Map<String, Value>) -> Result<Action, String> {
    if let Some(k) = obj.keys().find(|k| !OBS_KEYS.contains(&k.as_str())) {
        return Err(format!("obs: unknown key '{k}'"));
    }
    let request = obj
        .get("request")
        .and_then(Value::as_str)
        .and_then(|r| crate::obs::REQUESTS.iter().find(|(name, _)| *name == r))
        .map(|(name, _)| *name)
        .ok_or_else(|| {
            let names: Vec<&str> = crate::obs::REQUESTS.iter().map(|(n, _)| *n).collect();
            format!("obs 'request' must be one of {}", names.join(", "))
        })?;
    let data = match obj.get("data") {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(d)) => d.clone(),
        Some(_) => return Err("obs 'data' must be an object".into()),
    };
    Ok(Action::Obs(Box::new(ObsAction { request, data })))
}

/// Check an `obs` action (after its shape): version 2 and the request's data.
fn check_obs(o: &ObsAction, v2: bool) -> Result<(), String> {
    if !v2 {
        return Err("obs action needs version 2".into());
    }
    let fields = crate::obs::request_fields(o.request);
    if let Some(k) = o.data.keys().find(|k| !fields.iter().any(|(f, _)| f == k)) {
        return Err(format!("obs {}: unknown 'data.{k}'", o.request));
    }
    for (name, kind) in fields {
        let what = format!("obs 'data.{name}'");
        let Some(v) = o.data.get(*name) else {
            return Err(format!("obs {} needs 'data.{name}'", o.request));
        };
        let tpl = match (kind, v) {
            (crate::obs::Field::Text, Value::String(s)) if !s.trim().is_empty() => s,
            (crate::obs::Field::Text, _) => return Err(format!("{what} must be non-empty text")),
            (crate::obs::Field::Bool, Value::Bool(_)) => continue,
            (crate::obs::Field::Bool, Value::String(s)) if s.contains('{') => s,
            (crate::obs::Field::Bool, _) => {
                return Err(format!(
                    "{what} must be true, false or an {{input.…}} value"
                ))
            }
        };
        let paths = crate::template::placeholder_paths(tpl).map_err(|e| format!("{what}: {e}"))?;
        if paths.iter().any(|p| !p.starts_with("input.")) {
            return Err(format!("{what} may only use {{input.…}} values"));
        }
        if tpl.len() > crate::obs::MAX_DATA_TEXT {
            return Err(format!(
                "{what} is longer than {} bytes",
                crate::obs::MAX_DATA_TEXT
            ));
        }
    }
    Ok(())
}

/// The `http` action: `{"type":"http","method":"POST"|"PUT","url":…,"headers":{…},"body":…}`.
/// `url`, header values and the body's strings are templates of `{input.…}` values; a header
/// value may be `"secret:<name>"`, and only headers may use secret inputs.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpAction {
    /// `POST` or `PUT`.
    pub method: &'static str,
    pub url: String,
    /// Name and template, in the order written.
    pub headers: Vec<(String, String)>,
    pub body: Option<HttpBody>,
    /// Written in deck.json (set by [`crate::resolve`]): the url is literal (checked at load)
    /// and may reach any https host, or a LAN host over http. Otherwise (block.json) its host
    /// must be in the block's `hosts`.
    pub from_deck: bool,
}

/// An `http` action body: JSON (sent as `application/json`) or text (`text/plain`), unless a
/// header sets `Content-Type`.
#[derive(Debug, Clone, PartialEq)]
pub enum HttpBody {
    Json(Value),
    Text(String),
}

/// The keys a `hotkey` action may have.
const HOTKEY_KEYS: &[&str] = &["type", "keys", "window"];

/// Warnings for the keys of a `hotkey` action object (`v`, as written) that the daemon ignores,
/// in their written order: 0.3.0 accepted any extra key, so they never refuse the file or the
/// control. A key within edit distance 2 of `window` gets a hint. Empty for anything else.
pub fn hotkey_warnings(v: &Value) -> Vec<String> {
    let Some(obj) = v.as_object() else {
        return Vec::new();
    };
    if obj.get("type").and_then(Value::as_str) != Some("hotkey") {
        return Vec::new();
    }
    obj.keys()
        .filter(|k| !HOTKEY_KEYS.contains(&k.as_str()))
        .map(|k| {
            if edit_distance(k, "window") <= 2 {
                format!("hotkey: unknown key '{k}' (ignored — did you mean 'window'?)")
            } else {
                format!("hotkey: unknown key '{k}' (ignored)")
            }
        })
        .collect()
}

/// The warning for a `toggle` with both shapes: it is a classic toggle and `var` is ignored.
const TOGGLE_STRAY_VAR: &str =
    "toggle: 'var' next to 'if', 'then' and 'else' is ignored (a classic toggle)";

/// Warnings for an action object (`v`, as written) about keys the daemon ignores: a hotkey's
/// unknown keys ([`hotkey_warnings`]) and a classic toggle's stray `var`. Never errors.
pub fn action_warnings(v: &Value) -> Vec<String> {
    let mut out = hotkey_warnings(v);
    if let Some(obj) = v.as_object() {
        if obj.get("type").and_then(Value::as_str) == Some("toggle")
            && obj.get("var").is_some_and(|v| !v.is_null())
            && ["if", "then", "else"].iter().any(|k| obj.contains_key(*k))
        {
            out.push(TOGGLE_STRAY_VAR.into());
        }
    }
    out
}

/// [`action_warnings`] for every action anywhere in a deck.json or block.json document, each
/// prefixed with its JSON pointer (`/decks/S/pages/0/keys/3/action: …`).
pub fn action_warnings_in(doc: &Value) -> Vec<String> {
    fn walk(v: &Value, at: &str, out: &mut Vec<String>) {
        for w in action_warnings(v) {
            out.push(format!("{at}: {w}"));
        }
        match v {
            Value::Object(m) => {
                for (k, child) in m {
                    let k = k.replace('~', "~0").replace('/', "~1");
                    walk(child, &format!("{at}/{k}"), out);
                }
            }
            Value::Array(a) => {
                for (i, child) in a.iter().enumerate() {
                    walk(child, &format!("{at}/{i}"), out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(doc, "", &mut out);
    out
}

/// Why a v1 deck ignores a key of an inline `source` (0.3.0 did; v2 refuses it).
const V1_SOURCE_IGNORED: &[(&str, &str)] = &[
    (
        "per_control",
        "live source: 'per_control' is ignored in version 1 (it only works in a block's program state)",
    ),
    (
        "background",
        "live source: 'background' is ignored in version 1 (it only works in a block's state)",
    ),
];

/// Everything `gato check` and the editor warn about in a deck.json document, with JSON
/// pointers: [`action_warnings_in`], then (version 1) inline-source keys 0.3.0 ignored.
pub fn deck_warnings(doc: &Value) -> Vec<String> {
    let mut out = action_warnings_in(doc);
    if doc["version"].as_u64().is_some_and(|v| v >= 2) {
        return out;
    }
    let Some(decks) = doc["decks"].as_object() else {
        return out;
    };
    let esc = |k: &str| k.replace('~', "~0").replace('/', "~1");
    for (serial, deck) in decks {
        let Some(pages) = deck["pages"].as_array() else {
            continue;
        };
        for (pi, page) in pages.iter().enumerate() {
            let Some(keys) = page["keys"].as_object() else {
                continue;
            };
            for (idx, key) in keys {
                let Some(src) = key["source"].as_object() else {
                    continue;
                };
                for (field, why) in V1_SOURCE_IGNORED {
                    if src.get(*field).is_some_and(|v| !v.is_null()) {
                        out.push(format!(
                            "/decks/{}/pages/{pi}/keys/{}/source: {why}",
                            esc(serial),
                            esc(idx)
                        ));
                    }
                }
            }
        }
    }
    out
}

/// Levenshtein distance over chars.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}
/// The keys an `http` action may have.
const HTTP_KEYS: &[&str] = &["type", "method", "url", "headers", "body"];
/// Headers an `http` action may not set: they would change where or how the request is framed.
const HTTP_RESERVED_HEADERS: &[&str] = &["Host", "Content-Length", "Transfer-Encoding"];
/// Why an `http` action's headers are refused.
const HTTP_HEADERS: &str = "http 'headers' must be an object of text values";

/// Read an `http` action's shape (checked further by [`check_action`]).
fn http_action(obj: &serde_json::Map<String, Value>) -> Result<Action, String> {
    if let Some(k) = obj.keys().find(|k| !HTTP_KEYS.contains(&k.as_str())) {
        return Err(format!("http: unknown key '{k}'"));
    }
    let method = match obj.get("method").and_then(Value::as_str) {
        Some("POST") => "POST",
        Some("PUT") => "PUT",
        _ => return Err("http 'method' must be POST or PUT".into()),
    };
    let url = match obj.get("url") {
        Some(Value::String(u)) => u.clone(),
        _ => return Err("http needs a text 'url'".into()),
    };
    let headers = match obj.get("headers") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Object(h)) => h
            .iter()
            .map(|(k, v)| match v {
                Value::String(s) => Ok((k.clone(), s.clone())),
                _ => Err(HTTP_HEADERS.to_string()),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(HTTP_HEADERS.into()),
    };
    let body = match obj.get("body") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(HttpBody::Text(s.clone())),
        Some(v) => Some(HttpBody::Json(v.clone())),
    };
    Ok(Action::Http(Box::new(HttpAction {
        method,
        url,
        headers,
        body,
        from_deck: false,
    })))
}

/// A template in an `http` action: valid, and `{input.…}` values only.
fn check_http_template(what: &str, tpl: &str) -> Result<(), String> {
    let paths = crate::template::placeholder_paths(tpl).map_err(|e| format!("{what}: {e}"))?;
    if paths.iter().any(|p| !p.starts_with("input.")) {
        return Err(format!("{what} may only use {{input.…}} values"));
    }
    Ok(())
}

/// Every string inside a JSON body (keys stay as written).
fn body_strings<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|x| body_strings(x, out)),
        Value::Object(m) => m.values().for_each(|x| body_strings(x, out)),
        _ => {}
    }
}

impl HttpBody {
    /// The body's text as written (JSON compact), for the size check.
    pub fn written(&self) -> String {
        match self {
            HttpBody::Json(v) => v.to_string(),
            HttpBody::Text(s) => s.clone(),
        }
    }

    /// The strings that are templates.
    pub fn templates(&self) -> Vec<&str> {
        let mut out = Vec::new();
        match self {
            HttpBody::Json(v) => body_strings(v, &mut out),
            HttpBody::Text(s) => out.push(s),
        }
        out
    }
}

/// Check an `http` action (after its shape): version 2, the url, headers and body. `deck`: written
/// in deck.json, where the url must have no placeholder.
fn check_http(h: &HttpAction, v2: bool, deck: bool) -> Result<(), String> {
    if !v2 {
        return Err("http action needs version 2".into());
    }
    if !crate::sources::http::single_line(&h.url) {
        return Err("http 'url' must be one line".into());
    }
    let paths =
        crate::template::placeholder_paths(&h.url).map_err(|e| format!("http 'url': {e}"))?;
    if deck && !paths.is_empty() {
        return Err("http 'url' in deck.json must be written out in full (no placeholders)".into());
    }
    check_http_template("http 'url'", &h.url)?;
    let lower = h.url.trim_start().to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err("http 'url' must start with https:// or http://".into());
    }
    if deck && paths.is_empty() {
        // A literal url is checked like the request will be, so the editor catches it too.
        let url = crate::template::shell_line(&h.url).unwrap_or_else(|_| h.url.clone());
        crate::scope::parse_url(&url)
            .map_err(|e| format!("http 'url': {}", crate::sources::http::url_reason(&url, e)))?;
    }
    for (name, value) in &h.headers {
        if !crate::sources::http::header_name_ok(name) {
            return Err(format!("http: bad header name '{name}'"));
        }
        if HTTP_RESERVED_HEADERS
            .iter()
            .any(|r| r.eq_ignore_ascii_case(name))
        {
            return Err(format!(
                "http: header '{name}' is set by the request itself"
            ));
        }
        if !crate::sources::http::single_line(value) {
            return Err(format!("http: header '{name}' must be one line"));
        }
        check_http_template(&format!("http header '{name}'"), value)?;
    }
    if let Some(body) = &h.body {
        for tpl in body.templates() {
            check_http_template("http 'body'", tpl)?;
        }
        if body.written().len() > crate::sources::http::MAX_REQUEST_BODY {
            return Err(format!(
                "http 'body' is over {}",
                crate::actions::size_text(crate::sources::http::MAX_REQUEST_BODY)
            ));
        }
    }
    Ok(())
}

/// Why a `toggle` has neither shape.
const TOGGLE_NEEDS: &str = "toggle needs 'if' with 'then' and 'else', or 'var'";

impl<'de> Deserialize<'de> for Action {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Action, D::Error> {
        use serde::de::Error;
        let v = Value::deserialize(d)?;
        match hand_action(&v) {
            Some(r) => r.map_err(D::Error::custom),
            // The derived reader (`remote = "Self"` makes it an inherent function).
            None => Action::deserialize(v).map_err(D::Error::custom),
        }
    }
}

/// An action read by hand from `v`: a variable action (`set`, `add`, `toggle` with `var`),
/// `http`, `obs`, or a refused hotkey (a `window` that is not text); `None` for any other.
fn hand_action(v: &Value) -> Option<Result<Action, String>> {
    let obj = v.as_object()?;
    match obj.get("type").and_then(Value::as_str) {
        Some("http") => return Some(http_action(obj)),
        Some("obs") => return Some(obs_action(obj)),
        Some("hotkey") => {
            // Unknown keys are ignored, as in 0.3.0 ([`hotkey_warnings`] reports them).
            // `"window": null` counts as absent; the derived reader takes the rest. A window
            // that is not text is kept as refused (the control, not the file: ruling F11).
            if obj
                .get("window")
                .is_some_and(|w| !w.is_null() && !w.is_string())
            {
                let mut rest = obj.clone();
                rest.remove("window");
                return Some(
                    Action::deserialize(Value::Object(rest))
                        .map(|a| match a {
                            Action::Hotkey { keys, .. } => Action::Hotkey {
                                keys,
                                window: None,
                                window_not_text: true,
                            },
                            other => other,
                        })
                        .map_err(|e| e.to_string()),
                );
            }
            return None;
        }
        _ => {}
    }
    let var = || obj.get("var").and_then(Value::as_str).map(str::to_string);
    Some(match obj.get("type")?.as_str()? {
        "set" => match (var(), obj.get("value")) {
            (None, _) => Err("set needs a text 'var'".into()),
            (_, None) => Err("set needs a 'value'".into()),
            (Some(var), Some(value)) => Ok(Action::Set {
                var,
                value: value.clone(),
            }),
        },
        "add" => match (var(), obj.get("by").and_then(Value::as_number)) {
            (None, _) => Err("add needs a text 'var'".into()),
            (_, None) => Err("add 'by' must be a number".into()),
            (Some(var), Some(by)) => Ok(Action::Add {
                var,
                by: by.clone(),
            }),
        },
        // `"var": null` counts as absent (a classic toggle), and so does a `var` next to
        // `if`/`then`/`else` (ignored, with a warning: see [`action_warnings`]).
        "toggle"
            if obj.get("var").is_some_and(|v| !v.is_null())
                && !["if", "then", "else"].iter().any(|k| obj.contains_key(*k)) =>
        {
            var()
                .map(|var| Action::ToggleVar { var })
                .ok_or_else(|| "toggle 'var' must be text".into())
        }
        "toggle" if !obj.contains_key("if") => Err(TOGGLE_NEEDS.into()),
        _ => return None,
    })
}

/// A variable action's `var`: a template of `{input.…}` values only; without a placeholder it
/// must already be a name.
fn check_var_target(kind: &str, var: &str) -> Result<(), String> {
    crate::vars::check_name_template(var).map_err(|e| format!("{kind} 'var': {e}"))
}

/// A live-source script: prints `{"text","icon","color","state"}` JSON every `every` seconds.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LiveSource {
    pub run: String,
    #[serde(default = "default_every")]
    pub every: u64,
    /// Refused by validation: only a block's `program` state may run per control.
    #[serde(default, rename = "per_control")]
    pub per_control: Option<Value>,
    /// Refused by validation: only a block's `state` may run in the background.
    #[serde(default)]
    pub background: Option<Value>,
}

fn default_every() -> u64 {
    60
}

/// Parse and validate a document. Errors name the field so the editor can show them.
pub fn parse(text: &str) -> Result<DeckFile, String> {
    let mut file: DeckFile = serde_json::from_str(text).map_err(|e| format!("deck.json: {e}"))?;
    validate(&file)?;
    mark_window_errors(&mut file);
    Ok(file)
}

fn validate(file: &DeckFile) -> Result<(), String> {
    if !(MIN_SCHEMA_VERSION..=SCHEMA_VERSION).contains(&file.version) {
        return Err(format!(
            "deck.json: unsupported version {} (expected {MIN_SCHEMA_VERSION} to {SCHEMA_VERSION})",
            file.version
        ));
    }
    let v2 = file.version >= 2;
    for (serial, deck) in &file.decks {
        if serial.is_empty() {
            return Err("deck.json: empty deck serial".into());
        }
        check_name(deck.name.as_deref()).map_err(|e| format!("deck.json: {serial}: {e}"))?;
        if let Some(b) = deck.brightness {
            if b > 100 {
                return Err(format!("deck.json: {serial}: brightness {b} is above 100"));
            }
        }
        for (pi, page) in deck.pages.iter().enumerate() {
            let here =
                |what: &str, idx: &str| format!("deck.json: {serial}: page {pi}: {what} '{idx}'");
            check_name(page.name.as_deref())
                .map_err(|e| format!("deck.json: {serial}: page {pi}: {e}"))?;
            if !v2 && !page.apps.is_empty() {
                return Err(format!(
                    "deck.json: {serial}: page {pi}: 'apps' needs version 2"
                ));
            }
            for (idx, key) in &page.keys {
                check_index(idx).map_err(|_| here("key", idx))?;
                check_block_use(v2, ControlKind::Key, &key.use_block, &key.with, &key.on)
                    .map_err(|e| format!("{}: {e}", here("key", idx)))?;
                if let Some(c) = &key.color {
                    Rgb::parse(c).ok_or_else(|| {
                        format!("{}: colour '{c}' is not #rgb or #rrggbb", here("key", idx))
                    })?;
                }
                if let Some(icon) = &key.icon {
                    check_icon(icon, v2, key.use_block.is_some())
                        .map_err(|e| format!("{}: {e}", here("key", idx)))?;
                }
                if let Some(a) = &key.action {
                    check_deck_action(a, v2).map_err(|e| format!("{}: {e}", here("key", idx)))?;
                }
                if let Some(src) = &key.source {
                    // A v1 deck ignores them, as 0.3.0 did ([`deck_warnings`] says so).
                    if v2 && src.per_control.is_some() {
                        return Err(format!(
                            "{}: live source: 'per_control' only works in a block's program state",
                            here("key", idx)
                        ));
                    }
                    if v2 && src.background.is_some() {
                        return Err(format!(
                            "{}: live source: 'background' only works in a block's state",
                            here("key", idx)
                        ));
                    }
                    if src.run.trim().is_empty() {
                        return Err(format!(
                            "{}: live source has an empty 'run'",
                            here("key", idx)
                        ));
                    }
                    if v2 {
                        crate::template::check_shell_line(&src.run)
                            .map_err(|e| format!("{}: source 'run': {e}", here("key", idx)))?;
                    }
                    if src.every == 0 {
                        return Err(format!(
                            "{}: live source 'every' must be at least 1",
                            here("key", idx)
                        ));
                    }
                }
            }
            for (idx, dial) in &page.dials {
                check_index(idx).map_err(|_| here("dial", idx))?;
                check_block_use(v2, ControlKind::Dial, &dial.use_block, &dial.with, &dial.on)
                    .map_err(|e| format!("{}: {e}", here("dial", idx)))?;
                for a in [&dial.cw, &dial.ccw, &dial.press, &dial.release]
                    .into_iter()
                    .flatten()
                {
                    check_deck_action(a, v2).map_err(|e| format!("{}: {e}", here("dial", idx)))?;
                }
            }
            for (idx, strip) in &page.strip {
                check_index(idx).map_err(|_| here("strip", idx))?;
                check_block_use(
                    v2,
                    ControlKind::Strip,
                    &strip.use_block,
                    &strip.with,
                    &strip.on,
                )
                .map_err(|e| format!("{}: {e}", here("strip", idx)))?;
            }
            for (idx, pedal) in &page.pedals {
                check_index(idx).map_err(|_| here("pedal", idx))?;
                check_block_use(
                    v2,
                    ControlKind::Pedal,
                    &pedal.use_block,
                    &pedal.with,
                    &pedal.on,
                )
                .map_err(|e| format!("{}: {e}", here("pedal", idx)))?;
                for a in [&pedal.press, &pedal.release].into_iter().flatten() {
                    check_deck_action(a, v2).map_err(|e| format!("{}: {e}", here("pedal", idx)))?;
                }
            }
        }
    }
    Ok(())
}

/// The most characters a deck or page name may have (the editor's name fields hold 64 too). Keeps
/// what the daemon echoes about a deck small.
pub const MAX_NAME_CHARS: usize = 64;

/// A deck or page name: at most [`MAX_NAME_CHARS`] characters. DeckModel.js says the same.
fn check_name(name: Option<&str>) -> Result<(), String> {
    match name {
        Some(n) if n.chars().count() > MAX_NAME_CHARS => {
            Err(format!("name is over {MAX_NAME_CHARS} characters"))
        }
        _ => Ok(()),
    }
}

fn check_index(idx: &str) -> Result<u8, ()> {
    idx.parse::<u8>().map_err(|_| ())
}

/// `glyph:` and `file:` candidates; v2 adds `asset:` (a file in the key's block folder) and
/// `url:` (an https image through the art cache), so only a key that uses a block (`in_block`)
/// may name one. A `deck.json` icon is a fixed string (never templated), so a `url:` must be an
/// `https://` address.
fn check_icon(spec: &str, v2: bool, in_block: bool) -> Result<(), String> {
    for candidate in spec.split('|') {
        let c = candidate.trim();
        let asset = v2 && c.starts_with("asset:");
        let url = v2 && c.starts_with("url:");
        if asset && !in_block {
            return Err("asset: icons only work in blocks".into());
        }
        if url && !in_block {
            return Err("url: icons only work in blocks".into());
        }
        if url {
            let rest = c["url:".len()..].trim();
            if !rest.starts_with("https://") {
                return Err(format!("url: icon '{c}' must be an https:// address"));
            }
        }
        if !(c.starts_with("glyph:") || c.starts_with("file:") || asset || url) {
            return Err(if v2 {
                format!("icon candidate '{c}' must start with glyph:, file:, asset: or url:")
            } else {
                format!("icon candidate '{c}' must start with glyph: or file:")
            });
        }
    }
    Ok(())
}

/// Validate a control's v2 block fields: they need version 2, the block name must be
/// `[a-z0-9-]+`, every `on` event must be an input of `kind` and every `on` action valid.
fn check_block_use(
    v2: bool,
    kind: ControlKind,
    use_block: &Option<String>,
    with: &BTreeMap<String, Value>,
    on: &BTreeMap<String, Action>,
) -> Result<(), String> {
    if !v2 {
        for (field, present) in [
            ("use", use_block.is_some()),
            ("with", !with.is_empty()),
            ("on", !on.is_empty()),
        ] {
            if present {
                return Err(format!("'{field}' needs version 2"));
            }
        }
        return Ok(());
    }
    if let Some(name) = use_block {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(format!("block name '{name}' must match [a-z0-9-]+"));
        }
    }
    for (event, action) in on {
        kind.check_input(event)?;
        check_deck_action(action, v2).map_err(|e| format!("on '{event}': {e}"))?;
    }
    Ok(())
}

/// Check an action written in deck.json: every problem, including a hotkey `window` one.
pub(crate) fn check_action(action: &Action, v2: bool) -> Result<(), String> {
    check_action_in(action, v2, 0, false, true, false)
}

/// Check an action written in deck.json as part of the whole file: a hotkey `window` problem
/// is left out, since it refuses only its control (see [`window_error`]).
fn check_deck_action(action: &Action, v2: bool) -> Result<(), String> {
    check_action_in(action, v2, 0, false, true, true)
}

/// Check an action written in a block.json `on` (always schema v2 rules).
pub(crate) fn check_block_action(action: &Action) -> Result<(), String> {
    check_action_in(action, true, 0, false, false, false)
}

/// The first hotkey `window` problem in a control's actions written in deck.json, as
/// `<field>: <problem>` (`action`, `cw`, `on 'hold'`, …), once the file passed
/// [`check_deck_action`]: the strict check can then only fail on a window.
fn window_error<'a>(
    fields: impl IntoIterator<Item = (String, &'a Action)>,
    v2: bool,
) -> Option<String> {
    fields
        .into_iter()
        .find_map(|(field, a)| check_action(a, v2).err().map(|e| format!("{field}: {e}")))
}

/// Set every control's [`KeyCfg::window_error`] (and the other kinds') after [`validate`].
fn mark_window_errors(file: &mut DeckFile) {
    let v2 = file.version >= 2;
    fn on(map: &BTreeMap<String, Action>) -> impl Iterator<Item = (String, &Action)> {
        map.iter().map(|(e, a)| (format!("on '{e}'"), a))
    }
    fn named<'a>(
        fields: &[(&str, &'a Option<Action>)],
    ) -> impl Iterator<Item = (String, &'a Action)> {
        fields
            .iter()
            .filter_map(|(n, a)| a.as_ref().map(|a| (n.to_string(), a)))
            .collect::<Vec<_>>()
            .into_iter()
    }
    for deck in file.decks.values_mut() {
        for page in &mut deck.pages {
            for k in page.keys.values_mut() {
                k.window_error = window_error(named(&[("action", &k.action)]).chain(on(&k.on)), v2);
            }
            for d in page.dials.values_mut() {
                let fields = [
                    ("cw", &d.cw),
                    ("ccw", &d.ccw),
                    ("press", &d.press),
                    ("release", &d.release),
                ];
                d.window_error = window_error(named(&fields).chain(on(&d.on)), v2);
            }
            for st in page.strip.values_mut() {
                st.window_error = window_error(on(&st.on), v2);
            }
            for p in page.pedals.values_mut() {
                let fields = [("press", &p.press), ("release", &p.release)];
                p.window_error = window_error(named(&fields).chain(on(&p.on)), v2);
            }
        }
    }
}

/// `seq_depth` counts the enclosing `sequence`s; `step` is true for a direct `sequence` step;
/// `deck` is true for deck.json (an `http` url must then be literal); `skip_window` leaves a
/// hotkey's `window` unchecked ([`check_deck_action`]).
fn check_action_in(
    action: &Action,
    v2: bool,
    seq_depth: usize,
    step: bool,
    deck: bool,
    skip_window: bool,
) -> Result<(), String> {
    let needs_v2 = |name: &str| {
        if v2 {
            Ok(())
        } else {
            Err(format!("{name} action needs version 2"))
        }
    };
    let needs_v2_field = |name: &str| {
        if v2 {
            Ok(())
        } else {
            Err(format!("{name} needs version 2"))
        }
    };
    match action {
        Action::Command { run } if run.trim().is_empty() => {
            Err("command action has an empty 'run'".into())
        }
        Action::Command { run } => {
            if v2 {
                crate::template::check_command(run).map_err(|e| format!("command 'run': {e}"))?;
            }
            Ok(())
        }
        Action::Page { to } => PageTarget::from_json(to)
            .map(|_| ())
            .ok_or_else(|| format!("page action 'to' must be N, \"next\" or \"prev\", got {to}")),
        Action::Gato { method, .. } => {
            if !method.is_empty()
                && method
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                Ok(())
            } else {
                Err(format!("gato method '{method}' must be a plain identifier"))
            }
        }
        Action::Hotkey {
            keys,
            window,
            window_not_text,
        } => {
            if *window_not_text && !skip_window {
                return Err("hotkey 'window' must be text".into());
            }
            check_hotkey_keys(keys, v2)?;
            let Some(window) = window.as_ref().filter(|_| !skip_window) else {
                return Ok(());
            };
            needs_v2_field("hotkey 'window'")?;
            let paths = crate::template::placeholder_paths(window)
                .map_err(|e| format!("hotkey 'window': {e}"))?;
            if deck && !paths.is_empty() {
                return Err("hotkey 'window' in deck.json must be written out".into());
            }
            if paths.iter().any(|p| !p.starts_with("input.")) {
                return Err("hotkey 'window' may only use {input.…} values".into());
            }
            // A templated class is checked once rendered.
            if paths.is_empty() {
                crate::actions::check_window_class(window)?;
            }
            Ok(())
        }
        Action::Toggle { r#if, then, r#else } => {
            needs_v2("toggle")?;
            crate::template::parse_expr(r#if).map_err(|e| format!("toggle 'if': {e}"))?;
            check_action_in(then, v2, seq_depth, false, deck, skip_window)
                .map_err(|e| format!("toggle 'then': {e}"))?;
            check_action_in(r#else, v2, seq_depth, false, deck, skip_window)
                .map_err(|e| format!("toggle 'else': {e}"))
        }
        Action::Sequence { steps } => {
            needs_v2("sequence")?;
            if seq_depth + 1 > MAX_SEQUENCE_DEPTH {
                return Err(format!("sequences nest at most {MAX_SEQUENCE_DEPTH} deep"));
            }
            for step in steps {
                check_action_in(step, v2, seq_depth + 1, true, deck, skip_window)?;
            }
            if seq_depth == 0 {
                let total = total_wait(action);
                if total > MAX_SEQUENCE_WAIT_MS {
                    return Err(format!(
                        "sequence waits {total} ms in total, above {MAX_SEQUENCE_WAIT_MS}"
                    ));
                }
            }
            Ok(())
        }
        Action::Wait { .. } => {
            needs_v2("wait")?;
            if step {
                Ok(())
            } else {
                Err("wait is only valid inside a sequence's steps".into())
            }
        }
        Action::Back => needs_v2("back"),
        Action::Block { .. } => needs_v2("block"),
        Action::Set { var, value } => {
            needs_v2("set")?;
            check_var_target("set", var)?;
            crate::vars::check_value(value).map_err(|e| format!("set 'value': {e}"))
        }
        Action::ToggleVar { var } => {
            needs_v2("toggle")?;
            check_var_target("toggle", var)
        }
        Action::Add { var, .. } => {
            needs_v2("add")?;
            check_var_target("add", var)
        }
        Action::Http(h) => check_http(h, v2, deck),
        Action::Obs(o) => check_obs(o, v2),
    }
}

/// A hotkey's `keys`: in v2 a template (a templated spec is validated once rendered),
/// otherwise a spec for [`crate::actions::hotkey_lua`].
fn check_hotkey_keys(keys: &str, v2: bool) -> Result<(), String> {
    if v2 {
        crate::template::check_template(keys).map_err(|e| format!("hotkey 'keys': {e}"))?;
        if keys.contains('{') {
            return Ok(());
        }
    }
    crate::actions::hotkey_lua(keys).map(|_| ())
}

/// Sum of every `wait` below `action` (conservatively counting both toggle branches).
fn total_wait(action: &Action) -> u64 {
    match action {
        Action::Wait { ms } => *ms,
        Action::Sequence { steps } => steps.iter().map(total_wait).sum(),
        Action::Toggle { then, r#else, .. } => total_wait(then) + total_wait(r#else),
        _ => 0,
    }
}

/// Holds the last good config and reloads it from disk.
#[derive(Debug)]
pub struct ConfigStore {
    path: PathBuf,
    current: Option<DeckFile>,
    error: Option<String>,
    stamp: Option<(SystemTime, u64)>,
}

/// Largest deck.json the daemon and `gato` read or `gato` writes (the shell store uses the same
/// limit).
pub const MAX_DECK_JSON: u64 = 4 * 1024 * 1024;

/// Read deck.json as the daemon and every `gato` command do, through [`read_regular_capped`].
pub fn read_deck_json(path: &Path) -> std::io::Result<String> {
    read_regular_capped(path, MAX_DECK_JSON, "deck.json", "4 MiB")
}

/// Read a small config file safely: opened with `O_NONBLOCK` (a FIFO cannot block the reader),
/// symlinks followed (dotfile-managed files), the open file must `fstat` as a regular file, and
/// at most `max` bytes are read (`take(max + 1)`; one more byte means the file is refused, never
/// truncated). Open and read errors keep their kind (`NotFound` stays `NotFound`); the refusals
/// are `InvalidData` with a whole sentence naming `name` (see [`read_error_text`]).
pub fn read_regular_capped(
    path: &Path,
    max: u64,
    name: &str,
    max_text: &str,
) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind};
    let bytes = read_regular_capped_bytes(path, max, name, max_text)?;
    String::from_utf8(bytes)
        .map_err(|_| Error::new(ErrorKind::InvalidData, format!("{name} is not valid UTF-8")))
}

/// [`read_regular_capped`] that does not follow a symlink at the end of `path` (the open fails
/// instead): for files the daemon itself owns, such as `vars.json`.
pub fn read_regular_capped_nofollow(
    path: &Path,
    max: u64,
    name: &str,
    max_text: &str,
) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind};
    let bytes = read_capped(path, max, name, max_text, libc::O_NOFOLLOW)?;
    String::from_utf8(bytes)
        .map_err(|_| Error::new(ErrorKind::InvalidData, format!("{name} is not valid UTF-8")))
}

/// [`read_regular_capped`] for a binary file (a font): the same checks, the bytes as they are.
pub fn read_regular_capped_bytes(
    path: &Path,
    max: u64,
    name: &str,
    max_text: &str,
) -> std::io::Result<Vec<u8>> {
    read_capped(path, max, name, max_text, 0)
}

fn read_capped(
    path: &Path,
    max: u64,
    name: &str,
    max_text: &str,
    extra_flags: i32,
) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind, Read};
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | extra_flags)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!("{name} is not a regular file"),
        ));
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!("{name} is larger than {max_text}"),
        ));
    }
    Ok(bytes)
}

/// One line for a [`read_regular_capped`] error: refusals as they are, other errors after
/// `name: `.
pub fn read_error_text(name: &str, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::InvalidData {
        e.to_string()
    } else {
        format!("{name}: {e}")
    }
}

impl ConfigStore {
    /// Create a store for `path`. Nothing is read until [`ConfigStore::reload`].
    pub fn new(path: PathBuf) -> ConfigStore {
        ConfigStore {
            path,
            current: None,
            error: None,
            stamp: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The last successfully loaded config, if any.
    pub fn current(&self) -> Option<&DeckFile> {
        self.current.as_ref()
    }

    /// Message of the last failed reload, cleared by the next success.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Re-read the file. A missing file means "no decks configured" (not an error). An invalid
    /// file keeps the last good config and records the error. Returns the new error, if any.
    pub fn reload(&mut self) -> Result<(), String> {
        self.stamp = file_stamp(&self.path);
        if self.stamp.is_none() {
            self.current = None;
            self.error = None;
            return Ok(());
        }
        let result = read_deck_json(&self.path)
            .map_err(|e| read_error_text("deck.json", &e))
            .and_then(|text| parse(&text));
        match result {
            Ok(file) => {
                self.current = Some(file);
                self.error = None;
                Ok(())
            }
            Err(msg) => {
                self.error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    /// True when the file changed since the last reload (used when inotify is unavailable).
    pub fn changed_on_disk(&self) -> bool {
        file_stamp(&self.path) != self.stamp
    }
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example from docs/SPEC.md, with the placeholder `…` icon replaced by a real glyph.
    pub const SPEC_EXAMPLE: &str = r#"{
      "version": 1,
      "decks": { "AAAA0001": { "name": "Desk", "brightness": 70, "sleepAfterMin": 10,
        "pages": [ { "name": "Home",
          "keys":   { "0": { "icon": "glyph:\uf0e0|file:~/x.png|file:~/x.gif", "label": "Lights",
                             "color": null, "action": {"type":"gato","method":"lightsToggle"},
                             "stateFrom": "lights.on", "source": null } },
          "dials":  { "0": { "label": "Bright", "cw": {"type":"gato","method":"lightsBrighter"},
                             "ccw": {"type":"gato","method":"lightsDimmer"},
                             "press": {"type":"command","run":"true"}, "valueFrom": "lights.brightness" } },
          "strip":  { "0": { "label": "Bright", "valueFrom": "lights.brightness" } },
          "pedals": { "0": { "press": {"type":"hotkey","keys":"SUPER, Return"}, "release": null } } } ] } } }"#;

    #[test]
    fn parses_the_spec_example() {
        let file = parse(SPEC_EXAMPLE).expect("SPEC example must parse");
        let deck = &file.decks["AAAA0001"];
        assert_eq!(deck.sleep_after_min, Some(10));
        assert_eq!(deck.brightness, Some(70));
        let page = &deck.pages[0];
        let key = &page.keys["0"];
        assert_eq!(key.state_from.as_deref(), Some("lights.on"));
        assert_eq!(
            key.action,
            Some(Action::Gato {
                method: "lightsToggle".into(),
                args: vec![]
            })
        );
        assert!(key.source.is_none());
        assert_eq!(
            page.dials["0"].value_from.as_deref(),
            Some("lights.brightness")
        );
        assert_eq!(
            page.pedals["0"].press,
            Some(Action::Hotkey {
                keys: "SUPER, Return".into(),
                window: None,
                window_not_text: false,
            })
        );
    }

    fn fixture(rel: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures")
            .join(rel);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    #[test]
    fn v1_user_like_deck_parses_unchanged() {
        let file = parse(&fixture("deck-v1/user-like.json")).expect("v1 deck must parse");
        assert_eq!(file.version, 1);
        let deck = &file.decks["FAKE0001"];
        assert_eq!(deck.pages.len(), 3);
        for page in &deck.pages {
            assert_eq!(page.keys.len(), 15, "page {:?}", page.name);
            assert!(page.apps.is_empty());
            assert!(page
                .keys
                .values()
                .all(|k| k.use_block.is_none() && k.with.is_empty() && k.on.is_empty()));
        }
        assert_eq!(deck.pages[1].name.as_deref(), Some("Markets"));
        let src = deck.pages[1].keys["0"].source.as_ref().unwrap();
        assert_eq!(src.run, "gato-src-quote 'SPY'");
        assert_eq!(src.every, 60);
    }

    #[test]
    fn v1_strings_are_not_template_checked() {
        let doc = r#"{"version":1,"decks":{"S":{"pages":[{"keys":{"0":{"action":
            {"type":"command","run":"awk '{print $1}' \"{x}\""}}}}]}}}"#;
        assert!(parse(doc).is_ok());
        let doc = r#"{"version":1,"decks":{"S":{"pages":[{"keys":{"0":{"source":
            {"run":"awk '{print $1}' \"{x}\""}}}}]}}}"#;
        assert!(parse(doc).is_ok());
        assert!(parse(&doc.replace("\"version\":1", "\"version\":2")).is_err());
    }

    #[test]
    fn v2_fixture_parses_with_use_with_on_apps() {
        let file = parse(&fixture("deck-v2/valid.json")).expect("v2 deck must parse");
        assert_eq!(file.version, 2);
        let page = &file.decks["FAKE0001"].pages[0];
        assert_eq!(page.apps, vec!["firefox", "org.gnome.Nautilus"]);
        let k = &page.keys["0"];
        assert_eq!(k.use_block.as_deref(), Some("clock"));
        assert_eq!(k.with["zone"], serde_json::json!("UTC"));
        assert_eq!(
            k.on["press"],
            Action::Block {
                input: Some("x".into())
            }
        );
        match &k.on["hold"] {
            Action::Sequence { steps } => {
                assert_eq!(steps.len(), 3);
                assert_eq!(steps[1], Action::Wait { ms: 500 });
                assert_eq!(steps[2], Action::Back);
            }
            other => panic!("expected sequence, got {other:?}"),
        }
        assert!(matches!(page.keys["1"].action, Some(Action::Toggle { .. })));
        assert_eq!(page.dials["0"].use_block.as_deref(), Some("volume"));
        assert_eq!(page.strip["0"].use_block.as_deref(), Some("volume"));
        assert!(page.pedals["0"].on.contains_key("press"));
    }

    #[test]
    fn invalid_v2_fixtures_fail_with_their_expected_reason() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/deck-v2/invalid");
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            let expect = serde_json::from_str::<Value>(&text).unwrap()["_expect"]
                .as_str()
                .unwrap_or_else(|| panic!("{}: missing _expect", path.display()))
                .to_string();
            let err = parse(&text).expect_err(&format!("{} must be rejected", path.display()));
            assert!(
                err.contains(&expect),
                "{}: error '{err}' does not contain '{expect}'",
                path.display()
            );
            seen += 1;
        }
        assert!(seen >= 8, "only {seen} invalid fixtures found");
    }

    /// The shared argv verdict table (also run by the editor): a v2 `command.run` gets the same
    /// verdict as a key action, a toggle branch, a sequence step and an `on` event.
    #[test]
    fn templated_commands_follow_the_shared_argv_table() {
        let table: Value = serde_json::from_str(&fixture("deck-v2/argv-cases.json")).unwrap();
        let cases = table["cases"].as_array().unwrap();
        assert!(cases.len() > 100, "the probe rows are there");
        for case in cases {
            let cmd = serde_json::json!({"type": "command", "run": case["run"]});
            let toggle = serde_json::json!({"type": "toggle", "if": "state.on", "then": cmd,
                "else": {"type": "back"}});
            let sequence = serde_json::json!({"type": "sequence", "steps": [cmd]});
            for action in [&cmd, &toggle, &sequence] {
                for slot in [
                    serde_json::json!({"action": action}),
                    serde_json::json!({"on": {"press": action}}),
                ] {
                    let doc = serde_json::json!({"version": 2,
                        "decks": {"S": {"pages": [{"keys": {"0": slot}}]}}})
                    .to_string();
                    match case["expect"].as_str() {
                        None => assert!(parse(&doc).is_ok(), "{doc}: {:?}", parse(&doc).err()),
                        Some(want) => {
                            let err = parse(&doc).expect_err(&doc);
                            assert!(err.contains(want), "{doc}: '{err}' lacks '{want}'");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn v2_inline_sources_are_shell_lines_without_placeholders() {
        let doc = |run: &str| {
            serde_json::json!({"version": 2, "decks": {"S": {"pages": [{"keys": {"0":
                {"source": {"run": run, "every": 5}}}}]}}})
            .to_string()
        };
        assert!(parse(&doc("awk '{{print $1}' /proc/loadavg | head -1")).is_ok());
        for run in ["echo {input.x}", "printf '%s' {state.v}"] {
            let err = parse(&doc(run)).unwrap_err();
            assert!(
                err.contains("source 'run': a line run by a shell cannot use {…} values"),
                "{run}: {err}"
            );
        }
    }

    /// The shared icon verdicts (tests/fixtures/deck-v2/icon-cases.json, also run by
    /// tests/deck.test.js against DeckModel.js).
    #[test]
    fn icon_verdicts_match_the_shared_table() {
        let table: Value = serde_json::from_str(&fixture("deck-v2/icon-cases.json")).unwrap();
        for c in table["cases"].as_array().unwrap() {
            let icon = c["icon"].as_str().unwrap();
            let got = check_icon(
                icon,
                c["v2"].as_bool().unwrap(),
                c["inBlock"].as_bool().unwrap(),
            )
            .err();
            assert_eq!(got.as_deref(), c["expect"].as_str(), "{icon}");
        }
    }

    /// The shared variable action verdicts (tests/fixtures/deck-v2/action-cases.json, also run
    /// by tests/deck.test.js against DeckModel.js).
    #[test]
    fn var_action_verdicts_match_the_shared_table() {
        let table: Value = serde_json::from_str(&fixture("deck-v2/action-cases.json")).unwrap();
        for c in table["cases"].as_array().unwrap() {
            let got = serde_json::from_value::<Action>(c["action"].clone())
                .map_err(|e| e.to_string())
                .and_then(|a| check_action(&a, c["v2"].as_bool().unwrap()))
                .err();
            assert_eq!(got.as_deref(), c["expect"].as_str(), "{}", c["action"]);
            let warnings: Vec<String> = c
                .get("warnings")
                .map(|w| serde_json::from_value(w.clone()).unwrap())
                .unwrap_or_default();
            assert_eq!(action_warnings(&c["action"]), warnings, "{}", c["action"]);
        }
    }

    /// Keys 0.3.0 ignored never refuse the whole deck.json (ruling F11), shared with
    /// tests/deck.test.js (tests/fixtures/deck-v2/lenient-cases.json): v1 inline-source keys and
    /// a toggle's stray `var` are warnings, and a hotkey `window` problem refuses that control.
    #[test]
    fn lenient_slots_match_the_shared_table() {
        let table: Value = serde_json::from_str(&fixture("deck-v2/lenient-cases.json")).unwrap();
        let store = crate::block::BlockStore::load(&crate::testutil::unit_tmp("lenient-blocks"));
        for c in table["cases"].as_array().unwrap() {
            let control = c["control"].as_str().unwrap();
            let doc = serde_json::json!({
                "version": if c["v2"].as_bool().unwrap() { 2 } else { 1 },
                "decks": {"S": {"pages": [{control: {"3": c["slot"].clone()}}]}}
            });
            let what = c["slot"].to_string();
            let warnings: Vec<String> = serde_json::from_value(c["warnings"].clone()).unwrap();
            assert_eq!(deck_warnings(&doc), warnings, "{what}");
            match (parse(&doc.to_string()), c["error"].as_str()) {
                (Err(e), Some(want)) => assert!(e.contains(want), "{what}: {e}"),
                (Err(e), None) => panic!("{what}: refused the file: {e}"),
                (Ok(_), Some(want)) => panic!("{what}: loaded, expected {want}"),
                (Ok(file), None) => {
                    let kind = match control {
                        "keys" => "key",
                        "dials" => "dial",
                        "strip" => "strip",
                        _ => "pedal",
                    };
                    let controls = crate::controls::resolve_file(Some(&file), &store);
                    let got = controls.resolved[&("S".to_string(), 0, kind, 3)]
                        .as_ref()
                        .err()
                        .cloned();
                    assert_eq!(got.as_deref(), c["control_error"].as_str(), "{what}");
                }
            }
        }
    }

    /// The shared hotkey verdicts (tests/fixtures/deck-v2/hotkey-cases.json, also run by
    /// tests/deck.test.js against DeckModel.js): the optional `window` class.
    #[test]
    fn hotkey_verdicts_match_the_shared_table() {
        let table: Value = serde_json::from_str(&fixture("deck-v2/hotkey-cases.json")).unwrap();
        for c in table["cases"].as_array().unwrap() {
            let got = serde_json::from_value::<Action>(c["action"].clone())
                .map_err(|e| e.to_string())
                .and_then(|a| check_action(&a, c["v2"].as_bool().unwrap()))
                .err();
            assert_eq!(got.as_deref(), c["expect"].as_str(), "{}", c["action"]);
            let warnings: Vec<String> = c
                .get("warnings")
                .map(|w| serde_json::from_value(w.clone()).unwrap())
                .unwrap_or_default();
            assert_eq!(hotkey_warnings(&c["action"]), warnings, "{}", c["action"]);
        }
    }

    #[test]
    fn hotkey_warnings_carry_their_place_in_the_document() {
        let doc = serde_json::json!({"version": 1, "decks": {"S": {"pages": [{"keys": {"3": {
            "action": {"type": "hotkey", "keys": "F5", "label": "x"}}}}]}}});
        assert_eq!(
            action_warnings_in(&doc),
            ["/decks/S/pages/0/keys/3/action: hotkey: unknown key 'label' (ignored)"]
        );
        assert!(
            parse(&doc.to_string()).is_ok(),
            "a 0.3.0 deck keeps loading"
        );
        assert_eq!(edit_distance("windw", "window"), 1);
        assert_eq!(edit_distance("wind", "window"), 2);
        assert_eq!(edit_distance("win", "window"), 3);
    }

    #[test]
    fn hotkey_window_in_blocks_takes_inputs_only() {
        use serde_json::json;
        let a = |v: Value| serde_json::from_value::<Action>(v).unwrap();
        assert!(check_block_action(&a(
            json!({"type": "hotkey", "keys": "CTRL SHIFT, M", "window": "{input.app}"})
        ))
        .is_ok());
        assert_eq!(
            check_block_action(&a(
                json!({"type": "hotkey", "keys": "CTRL SHIFT, M", "window": "{state.app}"})
            ))
            .unwrap_err(),
            "hotkey 'window' may only use {input.…} values"
        );
    }

    /// The shared http action verdicts (tests/fixtures/deck-v2/http-action-cases.json, also run
    /// by tests/deck.test.js against DeckModel.js).
    #[test]
    fn http_action_verdicts_match_the_shared_table() {
        let table: Value =
            serde_json::from_str(&fixture("deck-v2/http-action-cases.json")).unwrap();
        for c in table["cases"].as_array().unwrap() {
            let got = serde_json::from_value::<Action>(c["action"].clone())
                .map_err(|e| e.to_string())
                .and_then(|a| check_action(&a, c["v2"].as_bool().unwrap()))
                .err();
            assert_eq!(got.as_deref(), c["expect"].as_str(), "{}", c["action"]);
        }
    }

    /// The shared obs verdicts (tests/fixtures/deck-v2/obs-cases.json, also run by
    /// tests/deck.test.js against DeckModel.js): deck.json actions and block.json state params.
    #[test]
    fn obs_verdicts_match_the_shared_table() {
        let table: Value = serde_json::from_str(&fixture("deck-v2/obs-cases.json")).unwrap();
        for c in table["actions"].as_array().unwrap() {
            let got = serde_json::from_value::<Action>(c["action"].clone())
                .map_err(|e| e.to_string())
                .and_then(|a| check_action(&a, c["v2"].as_bool().unwrap()))
                .err();
            assert_eq!(got.as_deref(), c["expect"].as_str(), "{}", c["action"]);
        }
        for c in table["params"].as_array().unwrap() {
            let params = c["params"].as_object().unwrap();
            let got = crate::sources::validate_params("obs", params).err();
            assert_eq!(got.as_deref(), c["expect"].as_str(), "{}", c["params"]);
        }
    }

    #[test]
    fn obs_actions_in_blocks_take_inputs_only() {
        use serde_json::json;
        let a = |v: Value| serde_json::from_value::<Action>(v).unwrap();
        assert!(
            check_block_action(&a(json!({"type": "obs", "request": "ToggleInputMute",
                                             "data": {"inputName": "{input.mic}"}})))
            .is_ok()
        );
        assert_eq!(
            check_block_action(&a(json!({"type": "obs", "request": "ToggleInputMute",
                                         "data": {"inputName": "{state.mic}"}})))
            .unwrap_err(),
            "obs 'data.inputName' may only use {input.…} values"
        );
    }

    #[test]
    fn http_action_rules_for_blocks_and_body_size() {
        use serde_json::json;
        let a = |v: Value| serde_json::from_value::<Action>(v).unwrap();
        // A block may template the url from its inputs; deck.json may not.
        let templated =
            a(json!({"type": "http", "method": "POST", "url": "http://{input.host}:8123/x"}));
        assert!(check_block_action(&templated).is_ok());
        assert!(check_action(&templated, true).is_err());
        assert_eq!(
            check_block_action(&a(
                json!({"type": "http", "method": "POST", "url": "https://x.org/{state.id}"})
            ))
            .unwrap_err(),
            "http 'url' may only use {input.…} values"
        );
        let big = "a".repeat(64 * 1024 + 1);
        assert_eq!(
            check_action(
                &a(json!({"type": "http", "method": "POST", "url": "https://x.org/", "body": big})),
                true
            )
            .unwrap_err(),
            "http 'body' is over 64 KiB"
        );
        let fits = "a".repeat(64 * 1024 - 2);
        assert!(check_action(
            &a(json!({"type": "http", "method": "POST", "url": "https://x.org/", "body": [fits]})),
            true
        )
        .is_err(), "a JSON body is measured as written, quotes and brackets included");
    }

    #[test]
    fn per_control_is_refused_on_inline_sources() {
        for v in [2] {
            let doc = format!(
                r#"{{"version":{v},"decks":{{"S":{{"pages":[{{"keys":{{"0":{{"source":{{"run":"date","per_control":true}}}}}}}}]}}}}}}"#
            );
            let err = parse(&doc).unwrap_err();
            assert!(
                err.ends_with("live source: 'per_control' only works in a block's program state"),
                "{err}"
            );
        }
    }

    #[test]
    fn background_is_refused_on_inline_sources() {
        for v in [2] {
            let doc = format!(
                r#"{{"version":{v},"decks":{{"S":{{"pages":[{{"keys":{{"0":{{"source":{{"run":"date","background":true}}}}}}}}]}}}}}}"#
            );
            let err = parse(&doc).unwrap_err();
            assert!(
                err.ends_with("live source: 'background' only works in a block's state"),
                "{err}"
            );
        }
    }

    #[test]
    fn asset_icons_need_version_2() {
        let doc = |v: u8| {
            format!(
                r#"{{"version":{v},"decks":{{"S":{{"pages":[{{"keys":{{"0":{{"icon":"asset:on.png|glyph:A"}}}}}}]}}}}}}"#
            )
        };
        assert!(parse(&doc(1)).unwrap_err().contains("glyph: or file:"));
        // An inline key has no block folder, so an asset could never show.
        assert!(parse(&doc(2))
            .unwrap_err()
            .contains("asset: icons only work in blocks"));
        let in_block = doc(2).replace(r#"{"icon""#, r#"{"use":"clock","icon""#);
        assert!(parse(&in_block).is_ok(), "{in_block}");
    }

    /// `"use": ""` is one error (a bad block name), not also an asset complaint; the editor agrees.
    #[test]
    fn an_empty_use_reports_only_the_block_name() {
        let doc = r#"{"version":2,"decks":{"S":{"pages":[{"keys":{"0":{"use":"","icon":"asset:on.png"}}}]}}}"#;
        let err = parse(doc).unwrap_err();
        assert!(
            err.ends_with("block name '' must match [a-z0-9-]+"),
            "{err}"
        );
        assert!(!err.contains("asset:"), "{err}");
    }

    #[test]
    fn v1_with_v2_fields_is_rejected() {
        let wrap =
            |key: &str| format!(r#"{{"version":1,"decks":{{"S":{{"pages":[{{{key}}}]}}}}}}"#);
        for doc in [
            wrap(r#""apps":["firefox"]"#),
            wrap(r#""keys":{"0":{"use":"clock"}}"#),
            wrap(r#""keys":{"0":{"with":{"a":1}}}"#),
            wrap(r#""keys":{"0":{"on":{"press":{"type":"command","run":"true"}}}}"#),
            wrap(r#""dials":{"0":{"use":"volume"}}"#),
            wrap(r#""keys":{"0":{"action":{"type":"back"}}}"#),
            wrap(r#""keys":{"0":{"action":{"type":"block"}}}"#),
            wrap(r#""keys":{"0":{"action":{"type":"sequence","steps":[]}}}"#),
            wrap(
                r#""keys":{"0":{"action":{"type":"toggle","if":"a","then":{"type":"back"},"else":{"type":"back"}}}}"#,
            ),
        ] {
            let err = parse(&doc).expect_err(&doc);
            assert!(err.contains("needs version 2"), "{doc}: {err}");
        }
    }

    #[test]
    fn deck_and_page_names_are_at_most_64_characters() {
        let ok = "é".repeat(64);
        let long = "é".repeat(65);
        let deck = |n: &str| format!(r#"{{"version":2,"decks":{{"S":{{"name":"{n}"}}}}}}"#);
        let page =
            |n: &str| format!(r#"{{"version":2,"decks":{{"S":{{"pages":[{{"name":"{n}"}}]}}}}}}"#);
        assert!(parse(&deck(&ok)).is_ok());
        assert!(parse(&page(&ok)).is_ok());
        assert_eq!(
            parse(&deck(&long)).unwrap_err(),
            "deck.json: S: name is over 64 characters"
        );
        assert_eq!(
            parse(&page(&long)).unwrap_err(),
            "deck.json: S: page 0: name is over 64 characters"
        );
    }

    #[test]
    fn rejects_bad_documents_with_a_reason() {
        assert!(parse(r#"{"version":3,"decks":{}}"#)
            .unwrap_err()
            .contains("unsupported version"));
        assert!(parse(r#"{"decks":{}}"#).is_err());
        let bad_colour =
            r#"{"version":1,"decks":{"S":{"pages":[{"keys":{"0":{"color":"red"}}}]}}}"#;
        assert!(parse(bad_colour).unwrap_err().contains("colour"));
        let bad_action =
            r#"{"version":1,"decks":{"S":{"pages":[{"keys":{"0":{"action":{"type":"shell"}}}}]}}}"#;
        assert!(parse(bad_action).is_err());
        let bad_hotkey = r#"{"version":1,"decks":{"S":{"pages":[{"keys":{"0":{"action":{"type":"hotkey","keys":"SUPER; os.exit()"}}}}]}}}"#;
        assert!(parse(bad_hotkey).is_err());
        let bad_index = r#"{"version":1,"decks":{"S":{"pages":[{"keys":{"x":{}}}]}}}"#;
        assert!(parse(bad_index).unwrap_err().contains("key"));
        let bad_icon = r#"{"version":1,"decks":{"S":{"pages":[{"keys":{"0":{"icon":"bogus"}}}]}}}"#;
        assert!(parse(bad_icon).is_err());
        let bad_page = r#"{"version":1,"decks":{"S":{"pages":[{"keys":{"0":{"action":{"type":"page","to":"sideways"}}}}]}}}"#;
        assert!(parse(bad_page).is_err());
    }

    #[test]
    fn reload_keeps_last_good_config_on_error() {
        let dir = crate::testutil::unit_tmp("cfg");
        let path = dir.join("deck.json");
        let mut store = ConfigStore::new(path.clone());
        assert!(store.reload().is_ok());
        assert!(
            store.current().is_none(),
            "missing file means no decks, not an error"
        );

        std::fs::write(&path, SPEC_EXAMPLE).unwrap();
        store.reload().unwrap();
        assert!(store.current().unwrap().decks.contains_key("AAAA0001"));

        std::fs::write(&path, "{ broken").unwrap();
        assert!(store.reload().is_err());
        assert!(store.error().is_some());
        assert!(
            store.current().unwrap().decks.contains_key("AAAA0001"),
            "last good config is kept"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    fn mkfifo(path: &Path) {
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    /// Reload on its own thread: a reader that blocks fails the test instead of hanging it.
    fn reload_within(path: &Path, secs: u64) -> Result<(), String> {
        let path = path.to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut store = ConfigStore::new(path);
            let _ = tx.send(store.reload());
        });
        rx.recv_timeout(std::time::Duration::from_secs(secs))
            .expect("reload blocked")
    }

    #[test]
    fn reload_refuses_a_fifo_without_blocking() {
        let dir = crate::testutil::unit_tmp("cfg-fifo");
        let fifo = dir.join("deck.json");
        mkfifo(&fifo);
        let err = reload_within(&fifo, 3).unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
        // A symlink to the FIFO is no different.
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        let err = reload_within(&link, 3).unwrap_err();
        assert!(err.contains("not a regular file"), "{err}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reload_refuses_a_file_over_4_mib_and_follows_symlinks() {
        let dir = crate::testutil::unit_tmp("cfg-big");
        let big = dir.join("big.json");
        let mut text = SPEC_EXAMPLE.to_string();
        text.push_str(&" ".repeat(MAX_DECK_JSON as usize));
        std::fs::write(&big, &text).unwrap();
        let err = reload_within(&big, 10).unwrap_err();
        assert!(err.contains("larger than 4 MiB"), "{err}");

        // Exactly at the cap is fine.
        let mut text = SPEC_EXAMPLE.to_string();
        text.push_str(&" ".repeat(MAX_DECK_JSON as usize - SPEC_EXAMPLE.len()));
        std::fs::write(&big, &text).unwrap();
        assert_eq!(reload_within(&big, 10), Ok(()));

        // A dotfiles-style symlink to a regular file still loads.
        let real = dir.join("real.json");
        std::fs::write(&real, SPEC_EXAMPLE).unwrap();
        let link = dir.join("deck.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut store = ConfigStore::new(link);
        store.reload().unwrap();
        assert!(store.current().unwrap().decks.contains_key("AAAA0001"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
