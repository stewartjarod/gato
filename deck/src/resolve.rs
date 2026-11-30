//! Resolve a configured control (inline v1 fields or a `use` block) into one shape, so the
//! rest of the daemon draws and acts on a single `ResolvedControl`. A block that is missing,
//! broken, for another control kind or given bad inputs is an `Err` for that control only; the
//! caller shows `!` and reports `block-error`.
//!
//! Block state params are kept as written: `{input.*}` substitution and secret lookup happen
//! when the source runs, not here.

use crate::block::{check_inputs, BlockDef, BlockStore, ControlKind, StateSpec};
use crate::config::{Action, DialCfg, KeyCfg, PedalCfg, StripCfg};
use crate::template::Slot;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone)]
pub struct ResolvedControl {
    /// The block name, when the control uses one.
    pub block: Option<String>,
    /// The block's inputs after defaults and type checks.
    pub inputs: BTreeMap<String, Value>,
    pub state: Option<StateSpec>,
    pub render: BTreeMap<String, Slot>,
    pub on: BTreeMap<String, Action>,
    pub dir: Option<PathBuf>,
    pub hosts: Vec<String>,
    /// The script a `block` action runs (absolute, inside `dir`): the block's `act`, else its
    /// program state's relative `run` (Ruling R4).
    pub act: Option<PathBuf>,
    /// The v1 key as configured (keys with no `use` only), so it can be drawn by the v1 renderer.
    pub inline: Option<KeyCfg>,
    /// The `icon` slot is the deck.json `icon` (a path the user typed), not the block's: its
    /// `file:` paths are not scoped to the block (see [`crate::render::control_visual`]).
    pub deck_icon: bool,
}

/// Per-control error text on failure.
pub type Resolved = Result<ResolvedControl, String>;

fn empty() -> ResolvedControl {
    ResolvedControl {
        block: None,
        inputs: BTreeMap::new(),
        state: None,
        render: BTreeMap::new(),
        on: BTreeMap::new(),
        dir: None,
        hosts: Vec::new(),
        act: None,
        inline: None,
        deck_icon: false,
    }
}

/// Add a control's own (deck.json) `on` entries: each must be an input of `kind`. They win over
/// the block's and the v1 fields.
fn add_on(
    r: &mut ResolvedControl,
    kind: ControlKind,
    on: &BTreeMap<String, Action>,
) -> Result<(), String> {
    for (name, a) in on {
        kind.check_input(name)?;
        r.on.insert(name.clone(), deck_written(a.clone()));
    }
    Ok(())
}

fn kind_word(kind: ControlKind) -> &'static str {
    match kind {
        ControlKind::Key => "keys",
        ControlKind::Dial => "dials",
        ControlKind::Strip => "strips",
        ControlKind::Pedal => "pedals",
    }
}

fn gato_state(key: &str) -> StateSpec {
    let mut params = Map::new();
    params.insert("key".into(), json!(key));
    StateSpec {
        behavior: "gato".into(),
        params,
        background: false,
    }
}

fn fixed(map: &mut BTreeMap<String, Slot>, slot: &str, v: &Option<String>) {
    if let Some(s) = v {
        map.insert(slot.into(), Slot::Fixed(json!(s)));
    }
}

fn put_on(on: &mut BTreeMap<String, Action>, name: &str, a: &Option<Action>) {
    if let Some(a) = a {
        on.insert(name.into(), deck_written(a.clone()));
    }
}

/// Mark the `http` actions inside an action written in deck.json: their url is literal (checked
/// at load), so it is not held to a block's `hosts` (see [`crate::config::HttpAction`]).
fn deck_written(a: Action) -> Action {
    match a {
        Action::Http(mut h) => {
            h.from_deck = true;
            Action::Http(h)
        }
        Action::Toggle { r#if, then, r#else } => Action::Toggle {
            r#if,
            then: Box::new(deck_written(*then)),
            r#else: Box::new(deck_written(*r#else)),
        },
        Action::Sequence { steps } => Action::Sequence {
            steps: steps.into_iter().map(deck_written).collect(),
        },
        other => other,
    }
}

/// An `http` action's url and body never carry a secret input (they are not secret on the
/// wire, in logs or in a server's access log); only headers may. Refused for the control.
/// Nor does an `obs` action's data (it goes to OBS as is).
fn check_http_secrets(a: &Action, inputs: &BTreeMap<String, Value>) -> Result<(), String> {
    let secret_in = |what: &str, tpl: &str| -> Result<(), String> {
        let paths = crate::template::placeholder_paths(tpl).unwrap_or_default();
        for p in paths {
            let name = p.strip_prefix("input.").unwrap_or(&p);
            let name = name.split(['|', '.']).next().unwrap_or(name);
            if inputs
                .get(name)
                .is_some_and(|v| crate::secrets::secret_name(v).is_some())
            {
                return Err(match what.strip_prefix("obs ") {
                    Some(field) => {
                        format!("obs '{field}' may not use the secret input '{name}'")
                    }
                    None => format!(
                        "http '{what}' may not use the secret input '{name}' (secrets go in headers)"
                    ),
                });
            }
        }
        Ok(())
    };
    match a {
        Action::Http(h) => {
            secret_in("url", &h.url)?;
            for tpl in h.body.iter().flat_map(|b| b.templates()) {
                secret_in("body", tpl)?;
            }
            Ok(())
        }
        Action::Obs(o) => o.data.iter().try_for_each(|(k, v)| match v {
            Value::String(tpl) => secret_in(&format!("obs data.{k}"), tpl),
            _ => Ok(()),
        }),
        Action::Toggle { then, r#else, .. } => {
            check_http_secrets(then, inputs)?;
            check_http_secrets(r#else, inputs)
        }
        Action::Sequence { steps } => steps.iter().try_for_each(|s| check_http_secrets(s, inputs)),
        _ => Ok(()),
    }
}

/// Instantiate a block for a control: validate kind and inputs, copy its parts.
fn from_block(
    name: &str,
    kind: ControlKind,
    with: &BTreeMap<String, Value>,
    store: &BlockStore,
) -> Resolved {
    let def: &BlockDef = store.get(name)?;
    if !def.controls.contains(&kind) {
        return Err(format!("block {name} is not for {}", kind_word(kind)));
    }
    let mut inputs = check_inputs(def, with).map_err(|e| format!("block {name}: {e}"))?;
    // An input that names a host is trimmed once here, so the url renders the same host.
    for h in &def.hosts {
        if let Some(input) = crate::lan::host_placeholder(h) {
            if let Some(Value::String(s)) = inputs.get_mut(input) {
                *s = s.trim().to_string();
            }
        }
    }
    let hosts = control_hosts(&def.hosts, &inputs).map_err(|e| format!("block {name}: {e}"))?;
    // A block for several kinds lists inputs for each; keep the ones this control fires.
    let on = def
        .on
        .iter()
        .filter(|(event, _)| kind.inputs().contains(&event.as_str()))
        .map(|(e, a)| (e.clone(), a.clone()))
        .collect();
    Ok(ResolvedControl {
        block: Some(name.to_string()),
        inputs,
        state: def.state.clone(),
        render: def.render.clone(),
        on,
        dir: Some(def.dir.clone()),
        hosts,
        act: act_script(def),
        inline: None,
        deck_icon: false,
    })
}

/// A control's hosts: literal entries as written, and each `{input.<name>}` entry replaced by the
/// control's value, which must be a host on the user's network (lower-cased).
fn control_hosts(
    hosts: &[String],
    inputs: &BTreeMap<String, Value>,
) -> Result<Vec<String>, String> {
    hosts
        .iter()
        .map(|h| {
            let Some(input) = crate::lan::host_placeholder(h) else {
                return Ok(h.clone());
            };
            let at = |e: String| format!("host input '{input}': {e}");
            let value = match inputs.get(input) {
                Some(v) if crate::secrets::secret_name(v).is_some() => {
                    return Err(at("cannot be a secret".into()))
                }
                Some(Value::String(s)) => s.clone(),
                _ => return Err(at("is not set".into())),
            };
            crate::lan::check_host_value(&value).map_err(at)
        })
        .collect()
}

/// The script a `block` action runs: `act`, else a program state's literal relative `run`
/// (`./x.sh`, not a bare name looked up on PATH, a shell line or a template).
fn act_script(def: &BlockDef) -> Option<PathBuf> {
    // `./x.sh` and `x.sh` name the same file; keep the path free of `.` parts.
    let inside = |rel: &str| -> PathBuf {
        let rel: PathBuf = Path::new(rel)
            .components()
            .filter(|c| *c != Component::CurDir)
            .collect();
        def.dir.join(rel)
    };
    if let Some(act) = &def.act {
        return Some(inside(act));
    }
    let state = def.state.as_ref().filter(|s| s.behavior == "program")?;
    if state.params.get("shell").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let run = state.params.get("run")?.as_str()?;
    let literal = !run.contains('{') && !run.contains('}');
    let relative = run.contains('/') && !run.starts_with('/');
    let contained = !run.split('/').any(|seg| seg == "..");
    (literal && relative && contained).then(|| inside(run))
}

fn has_block_action(a: &Action) -> bool {
    match a {
        Action::Block { .. } => true,
        Action::Toggle { then, r#else, .. } => has_block_action(then) || has_block_action(r#else),
        Action::Sequence { steps } => steps.iter().any(has_block_action),
        _ => false,
    }
}

/// A `block` action needs a script to run (Ruling R4); without one the control is an error.
fn check_block_actions(r: ResolvedControl) -> Resolved {
    for (event, a) in &r.on {
        check_http_secrets(a, &r.inputs).map_err(|e| match &r.block {
            Some(name) => format!("block {name}: on '{event}': {e}"),
            None => format!("on '{event}': {e}"),
        })?;
    }
    if r.act.is_none() && r.on.values().any(has_block_action) {
        return Err(match &r.block {
            Some(name) => format!(
                "block {name} has a block action but no script: add \"act\" to its block.json"
            ),
            None => "a block action needs a control that uses a block".into(),
        });
    }
    Ok(r)
}

/// A control whose deck.json actions have a hotkey `window` problem
/// ([`KeyCfg::window_error`]) is an error, whatever block it uses.
pub fn resolve_key(k: &KeyCfg, store: &BlockStore) -> Resolved {
    if let Some(e) = &k.window_error {
        return Err(e.clone());
    }
    let mut r = match &k.use_block {
        Some(name) => from_block(name, ControlKind::Key, &k.with, store)?,
        None => {
            let mut r = empty();
            r.inline = Some(k.clone());
            r.state = match (&k.source, &k.state_from) {
                (Some(s), _) => {
                    let mut params = Map::new();
                    params.insert("run".into(), json!(s.run));
                    params.insert("every".into(), json!(s.every));
                    params.insert("mode".into(), json!("poll"));
                    params.insert("shell".into(), json!(true));
                    Some(StateSpec {
                        behavior: "program".into(),
                        params,
                        background: false,
                    })
                }
                (None, Some(key)) => Some(gato_state(key)),
                (None, None) => None,
            };
            r
        }
    };
    fixed(&mut r.render, "icon", &k.icon);
    r.deck_icon = k.icon.is_some();
    fixed(&mut r.render, "title", &k.label);
    fixed(&mut r.render, "color", &k.color);
    put_on(&mut r.on, "press", &k.action);
    // v2 `on` entries win over the v1 `action`.
    add_on(&mut r, ControlKind::Key, &k.on)?;
    check_block_actions(r)
}

pub fn resolve_dial(d: &DialCfg, store: &BlockStore) -> Resolved {
    if let Some(e) = &d.window_error {
        return Err(e.clone());
    }
    let mut r = match &d.use_block {
        Some(name) => from_block(name, ControlKind::Dial, &d.with, store)?,
        None => {
            let mut r = empty();
            r.state = d.value_from.as_deref().map(gato_state);
            r
        }
    };
    fixed(&mut r.render, "title", &d.label);
    put_on(&mut r.on, "cw", &d.cw);
    put_on(&mut r.on, "ccw", &d.ccw);
    put_on(&mut r.on, "press", &d.press);
    put_on(&mut r.on, "release", &d.release);
    add_on(&mut r, ControlKind::Dial, &d.on)?;
    check_block_actions(r)
}

pub fn resolve_strip(s: &StripCfg, store: &BlockStore) -> Resolved {
    if let Some(e) = &s.window_error {
        return Err(e.clone());
    }
    let mut r = match &s.use_block {
        Some(name) => from_block(name, ControlKind::Strip, &s.with, store)?,
        None => {
            let mut r = empty();
            r.state = s.value_from.as_deref().map(gato_state);
            r
        }
    };
    fixed(&mut r.render, "title", &s.label);
    add_on(&mut r, ControlKind::Strip, &s.on)?;
    check_block_actions(r)
}

pub fn resolve_pedal(p: &PedalCfg, store: &BlockStore) -> Resolved {
    if let Some(e) = &p.window_error {
        return Err(e.clone());
    }
    let mut r = match &p.use_block {
        Some(name) => from_block(name, ControlKind::Pedal, &p.with, store)?,
        None => empty(),
    };
    put_on(&mut r.on, "press", &p.press);
    put_on(&mut r.on, "release", &p.release);
    add_on(&mut r, ControlKind::Pedal, &p.on)?;
    check_block_actions(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn store() -> BlockStore {
        BlockStore::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/blocks"))
    }

    /// A store holding one block written from `block` (a JSON object without schema/name).
    fn one_block(tag: &str, block: Value) -> (BlockStore, PathBuf) {
        let root = crate::testutil::unit_tmp(&format!("resolve-{tag}"));
        let dir = root.join("lan");
        std::fs::create_dir_all(&dir).unwrap();
        let mut doc = json!({"schema": 1, "name": "lan", "description": "d", "controls": ["key"]});
        for (k, v) in block.as_object().unwrap() {
            doc[k] = v.clone();
        }
        std::fs::write(dir.join("block.json"), doc.to_string()).unwrap();
        (BlockStore::load(&root), root)
    }

    fn lan_key(host: Value) -> KeyCfg {
        KeyCfg {
            use_block: Some("lan".into()),
            with: [("host".to_string(), host)].into(),
            ..Default::default()
        }
    }

    #[test]
    fn input_bound_hosts_take_the_controls_lan_host() {
        let (store, root) = one_block(
            "hosts",
            json!({"inputs": {"host": {"type": "string", "required": true}},
                   "hosts": ["{input.host}", "api.example.org"]}),
        );
        let r = resolve_key(&lan_key(json!(" HA.local ")), &store).unwrap();
        assert_eq!(r.hosts, vec!["ha.local", "api.example.org"]);
        assert_eq!(
            r.inputs["host"],
            json!("HA.local"),
            "trimmed for the url too"
        );
        let r = resolve_key(&lan_key(json!("192.168.1.5")), &store).unwrap();
        assert_eq!(r.hosts, vec!["192.168.1.5", "api.example.org"]);
        for bad in ["8.8.8.8", "example.com", "ha.local:8123", "secret:ha"] {
            let e = resolve_key(&lan_key(json!(bad)), &store).unwrap_err();
            assert!(
                e.starts_with("block lan: host input 'host': "),
                "{bad}: {e}"
            );
        }
        let e = resolve_key(&lan_key(json!("secret:ha")), &store).unwrap_err();
        assert!(e.contains("cannot be a secret"), "{e}");
        let _ = std::fs::remove_dir_all(root);
    }

    fn http(v: Value) -> Action {
        serde_json::from_value(v).unwrap()
    }

    fn from_deck(a: &Action) -> Option<bool> {
        match a {
            Action::Http(h) => Some(h.from_deck),
            Action::Sequence { steps } => from_deck(&steps[0]),
            _ => None,
        }
    }

    #[test]
    fn http_actions_know_where_they_were_written() {
        let (store, root) = one_block(
            "http-origin",
            json!({"inputs": {"host": {"type": "string", "required": true},
                              "token": {"type": "string"}},
                   "hosts": ["{input.host}"],
                   "on": {"press": {"type": "http", "method": "POST",
                                    "url": "http://{input.host}/x",
                                    "headers": {"Authorization": "Bearer {input.token}"}}}}),
        );
        let inline = KeyCfg {
            action: Some(http(json!({"type": "sequence", "steps": [
                {"type": "http", "method": "POST", "url": "https://hooks.example.org/x"}]}))),
            ..Default::default()
        };
        assert_eq!(
            from_deck(&resolve_key(&inline, &store).unwrap().on["press"]),
            Some(true)
        );
        let mut k = lan_key(json!("ha.local"));
        k.with.insert("token".into(), json!("secret:ha"));
        let r = resolve_key(&k, &store).unwrap();
        assert_eq!(
            from_deck(&r.on["press"]),
            Some(false),
            "a secret in a header is fine"
        );
        k.on.insert(
            "hold".into(),
            http(json!({"type": "http", "method": "PUT", "url": "https://hooks.example.org/y"})),
        );
        let r = resolve_key(&k, &store).unwrap();
        assert_eq!(from_deck(&r.on["hold"]), Some(true));
        assert_eq!(from_deck(&r.on["press"]), Some(false));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn http_urls_and_bodies_may_not_use_secret_inputs() {
        let (store, root) = one_block(
            "http-secret",
            json!({"inputs": {"host": {"type": "string", "required": true},
                              "token": {"type": "string"}},
                   "hosts": ["{input.host}"],
                   "on": {"press": {"type": "http", "method": "POST",
                                    "url": "http://{input.host}/x?t={input.token}"},
                          "hold": {"type": "http", "method": "POST", "url": "http://{input.host}/x",
                                   "body": {"t": "{input.token}"}}}}),
        );
        let mut k = lan_key(json!("ha.local"));
        assert!(resolve_key(&k, &store).is_ok(), "a plain token is fine");
        k.with.insert("token".into(), json!("secret:ha"));
        assert_eq!(
            resolve_key(&k, &store).unwrap_err(),
            "block lan: on 'hold': http 'body' may not use the secret input 'token' (secrets go in headers)"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn obs_data_may_not_use_secret_inputs() {
        let (store, root) = one_block(
            "obs-secret",
            json!({"inputs": {"host": {"type": "string", "required": true},
                              "mic": {"type": "string"}},
                   "on": {"press": {"type": "obs", "request": "ToggleInputMute",
                                    "data": {"inputName": "{input.mic}"}}}}),
        );
        let mut k = lan_key(json!("ha.local"));
        k.with.insert("mic".into(), json!("Mic/Aux"));
        assert!(resolve_key(&k, &store).is_ok(), "a plain input is fine");
        k.with.insert("mic".into(), json!("secret:mic"));
        assert_eq!(
            resolve_key(&k, &store).unwrap_err(),
            "block lan: on 'press': obs 'data.inputName' may not use the secret input 'mic'"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    fn cmd(run: &str) -> Action {
        Action::Command { run: run.into() }
    }

    #[test]
    fn inline_v1_key_maps_to_program_and_press() {
        let k = KeyCfg {
            icon: Some("mdi:x".into()),
            label: Some("Hi".into()),
            color: Some("#ff0000".into()),
            action: Some(cmd("true")),
            source: Some(crate::config::LiveSource {
                per_control: None,
                background: None,
                run: "echo {}".into(),
                every: 30,
            }),
            ..Default::default()
        };
        let r = resolve_key(&k, &store()).unwrap();
        assert_eq!(r.block, None);
        assert_eq!(r.render["icon"], Slot::Fixed(json!("mdi:x")));
        assert_eq!(r.render["title"], Slot::Fixed(json!("Hi")));
        assert_eq!(r.render["color"], Slot::Fixed(json!("#ff0000")));
        assert_eq!(r.on["press"], cmd("true"));
        let st = r.state.unwrap();
        assert_eq!(st.behavior, "program");
        assert_eq!(
            Value::Object(st.params),
            json!({"run": "echo {}", "every": 30, "mode": "poll", "shell": true})
        );
        assert_eq!(r.inline, Some(k));
    }

    #[test]
    fn block_and_non_key_controls_have_no_inline() {
        let k = KeyCfg {
            use_block: Some("volume".into()),
            ..Default::default()
        };
        assert!(resolve_key(&k, &store()).unwrap().inline.is_none());
        assert!(resolve_dial(&DialCfg::default(), &store())
            .unwrap()
            .inline
            .is_none());
    }

    #[test]
    fn state_from_maps_to_gato_state() {
        let k = KeyCfg {
            state_from: Some("mic".into()),
            ..Default::default()
        };
        let st = resolve_key(&k, &store()).unwrap().state.unwrap();
        assert_eq!(st.behavior, "gato");
        assert_eq!(Value::Object(st.params), json!({"key": "mic"}));

        let d = DialCfg {
            value_from: Some("vol".into()),
            cw: Some(cmd("up")),
            ..Default::default()
        };
        let r = resolve_dial(&d, &store()).unwrap();
        assert_eq!(r.state.unwrap().params["key"], json!("vol"));
        assert_eq!(r.on["cw"], cmd("up"));
        let s = StripCfg {
            value_from: Some("vol".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_strip(&s, &store()).unwrap().state.unwrap().behavior,
            "gato"
        );
    }

    #[test]
    fn use_with_fills_defaults_and_overrides_label() {
        let k = KeyCfg {
            use_block: Some("volume".into()),
            label: Some("Mic".into()),
            with: [("target".to_string(), json!("source"))].into(),
            on: [("press".to_string(), cmd("mine"))].into(),
            ..Default::default()
        };
        let r = resolve_key(&k, &store()).unwrap();
        assert_eq!(r.block.as_deref(), Some("volume"));
        assert_eq!(r.inputs["target"], json!("source"));
        assert_eq!(r.inputs["step"], json!(5));
        assert_eq!(r.render["title"], Slot::Fixed(json!("Mic")));
        assert!(r.render.contains_key("value"));
        assert_eq!(r.on["press"], cmd("mine"));
        // {input.*} stays unsubstituted until run time.
        assert_eq!(r.state.unwrap().params["target"], json!("{input.target}"));
        assert!(r.dir.is_some());
    }

    #[test]
    fn v2_on_press_wins_over_action() {
        let k = KeyCfg {
            action: Some(cmd("old")),
            on: [("press".to_string(), cmd("new"))].into(),
            ..Default::default()
        };
        assert_eq!(resolve_key(&k, &store()).unwrap().on["press"], cmd("new"));
    }

    #[test]
    fn on_inputs_are_checked_against_the_control_kind() {
        let k = KeyCfg {
            on: [("cw".to_string(), cmd("x"))].into(),
            ..Default::default()
        };
        assert_eq!(
            resolve_key(&k, &store()).unwrap_err(),
            "on 'cw' is not an input of a key (use press, release, hold, double)"
        );
        let s = StripCfg {
            on: [("press".to_string(), cmd("x"))].into(),
            ..Default::default()
        };
        assert!(resolve_strip(&s, &store()).unwrap_err().contains("strip"));
        // A block's inputs for its other controls are left out, not an error.
        let k = KeyCfg {
            use_block: Some("volume".into()),
            ..Default::default()
        };
        let r = resolve_key(&k, &store()).unwrap();
        assert!(!r.on.contains_key("cw"));
        let d = DialCfg {
            use_block: Some("volume".into()),
            ..Default::default()
        };
        assert!(resolve_dial(&d, &store()).unwrap().on.contains_key("cw"));
    }

    #[test]
    fn missing_block_is_a_per_control_error() {
        let k = KeyCfg {
            use_block: Some("nope".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_key(&k, &store()).unwrap_err(),
            "no block named nope"
        );
    }

    #[test]
    fn wrong_control_kind_is_an_error() {
        let d = DialCfg {
            use_block: Some("github-ci".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_dial(&d, &store()).unwrap_err(),
            "block github-ci is not for dials"
        );
        let p = PedalCfg {
            use_block: Some("volume".into()),
            ..Default::default()
        };
        assert!(resolve_pedal(&p, &store()).is_err());
    }

    #[test]
    fn block_actions_need_a_script() {
        let block = Action::Block { input: None };
        // github-ci has no `act`; its program state's `./ci.sh` is used.
        let k = KeyCfg {
            use_block: Some("github-ci".into()),
            with: [("repo".to_string(), json!("a/b"))].into(),
            on: [("press".to_string(), block.clone())].into(),
            ..Default::default()
        };
        let r = resolve_key(&k, &store()).unwrap();
        assert_eq!(r.act, Some(r.dir.clone().unwrap().join("ci.sh")));
        // volume's state is native: no script, so a block action is an error, even nested.
        let seq = Action::Sequence {
            steps: vec![block.clone()],
        };
        let k = KeyCfg {
            use_block: Some("volume".into()),
            on: [("hold".to_string(), seq)].into(),
            ..Default::default()
        };
        assert!(resolve_key(&k, &store()).unwrap_err().contains("act"));
        let k = KeyCfg {
            action: Some(block),
            ..Default::default()
        };
        assert!(resolve_key(&k, &store()).is_err());
    }

    #[test]
    fn bad_inputs_are_an_error() {
        let k = KeyCfg {
            use_block: Some("github-ci".into()),
            ..Default::default()
        };
        assert!(resolve_key(&k, &store()).is_err());
    }
}
