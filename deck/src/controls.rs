//! Every configured control of a deck file, resolved once per config or blocks change, with what
//! the loop needs on each draw worked out up front: the source each control wants (and its
//! [`SourceKey`], whose canonical JSON is too costly to build per draw), the pushed state key of a
//! `gato` control (Ruling R3) and the per-control errors to report as `block-error`.
//!
//! In a v2 document an inline `source.run` is rendered here with an empty input scope, so `{{`
//! becomes `{` (Ruling R1); a v1 document runs it verbatim.

use crate::block::BlockStore;
use crate::config::DeckFile;
use crate::resolve::{self, Resolved};
use crate::secrets::secret_name;
use crate::sources::{SourceKey, SourceSpec};
use crate::template::{render_str, shell_line, Scope};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Most sources kept running off-page for `background: true` blocks (distinct sources: one
/// shared by several controls counts once; `var` and `gato` state are not sources).
pub const MAX_BACKGROUND: usize = 8;

/// One control: (serial, page, control kind, index). Kinds are `key`, `dial`, `strip`, `pedal`.
pub type ControlId = (String, usize, &'static str, u8);

/// `GATO_CONTROL` for a control: `<serial>:<page-index>:<kind>:<index>` (page and index from 0).
/// The serial keeps only `[A-Za-z0-9._-]` (anything else becomes `_`), so the value is safe in a
/// file name. Stable while the deck layout is unchanged; reordering pages renumbers it.
pub fn control_env(id: &ControlId) -> String {
    let serial: String =
        id.0.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
    format!("{serial}:{}:{}:{}", id.1, id.2, id.3)
}

/// A failed control: the block it uses (if any) and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlError {
    pub block: Option<String>,
    pub message: String,
}

#[derive(Default)]
pub struct Controls {
    pub resolved: HashMap<ControlId, Resolved>,
    /// The source each control needs; `gato` and stateless controls have none.
    pub sources: HashMap<ControlId, SourceKey>,
    pub specs: HashMap<SourceKey, SourceSpec>,
    /// What to call a source in logs: its block, or the first control using it. Never the
    /// command, which is the user's own shell line.
    pub labels: HashMap<SourceKey, String>,
    /// Controls whose state is the shell's pushed `states[key]`.
    pub gato: HashMap<ControlId, String>,
    /// Controls whose state is the daemon variable of this name (`var` behavior, name rendered).
    pub vars: HashMap<ControlId, String>,
    /// Controls whose source is `background: true` (sorted: the cap keeps the first ones).
    pub background: BTreeSet<ControlId>,
    pub errors: BTreeMap<ControlId, ControlError>,
}

/// Inputs as templates may see them: secrets are blanked, so their values only ever reach a
/// child's environment.
pub fn visible_inputs(inputs: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    inputs
        .iter()
        .map(|(k, v)| {
            let v = if secret_name(v).is_some() {
                Value::Null
            } else {
                v.clone()
            };
            (k.clone(), v)
        })
        .collect()
}

/// Resolve every control of every page of every deck in `file`.
pub fn resolve_file(file: Option<&DeckFile>, store: &BlockStore) -> Controls {
    let mut out = Controls::default();
    let Some(file) = file else {
        return out;
    };
    let v2 = file.version >= 2;
    for (serial, deck) in &file.decks {
        for (pi, page) in deck.pages.iter().enumerate() {
            let mut add =
                |kind: &'static str, idx: &str, use_block: &Option<String>, r: Resolved| {
                    let Ok(i) = idx.parse::<u8>() else { return };
                    out.add((serial.clone(), pi, kind, i), use_block, r, v2);
                };
            for (k, c) in &page.keys {
                add("key", k, &c.use_block, resolve::resolve_key(c, store));
            }
            for (k, c) in &page.dials {
                add("dial", k, &c.use_block, resolve::resolve_dial(c, store));
            }
            for (k, c) in &page.strip {
                add("strip", k, &c.use_block, resolve::resolve_strip(c, store));
            }
            for (k, c) in &page.pedals {
                add("pedal", k, &c.use_block, resolve::resolve_pedal(c, store));
            }
        }
    }
    out
}

/// The sources to run now: `sources` maps each to the decks that show it (empty for a source
/// kept running only for `background`), `over_cap` lists background sources past
/// [`MAX_BACKGROUND`], which run only while shown.
#[derive(Debug, Default, PartialEq)]
pub struct Wanted {
    pub sources: HashMap<SourceKey, BTreeSet<String>>,
    pub over_cap: BTreeSet<SourceKey>,
}

impl Controls {
    /// The sources wanted with these decks connected (serial → shown page): those of controls
    /// on a shown page, plus, for `background` controls on any page of a connected deck, the
    /// first [`MAX_BACKGROUND`] distinct sources in control order.
    pub fn wanted(&self, decks: &BTreeMap<String, usize>) -> Wanted {
        let mut out = Wanted::default();
        for (id, key) in &self.sources {
            if decks.get(&id.0) == Some(&id.1) {
                out.sources
                    .entry(key.clone())
                    .or_default()
                    .insert(id.0.clone());
            }
        }
        let mut kept: HashSet<&SourceKey> = HashSet::new();
        for id in self
            .background
            .iter()
            .filter(|id| decks.contains_key(&id.0))
        {
            let Some(key) = self.sources.get(id) else {
                continue;
            };
            if kept.contains(key) || kept.len() < MAX_BACKGROUND {
                kept.insert(key);
                out.sources.entry(key.clone()).or_default();
            } else {
                out.over_cap.insert(key.clone());
            }
        }
        out
    }

    fn add(&mut self, id: ControlId, use_block: &Option<String>, r: Resolved, v2: bool) {
        let r = if v2 {
            r.and_then(unescape_inline_source)
        } else {
            r
        };
        // A `var` control's name, rendered with its inputs, must be a variable name.
        let mut var_name = None;
        let r = r.and_then(|rc| {
            if let Some(state) = rc.state.as_ref().filter(|s| s.behavior == "var") {
                let name = state.params.get("name").and_then(Value::as_str);
                let name = crate::vars::render_name(name.unwrap_or_default(), &rc.inputs)
                    .map_err(|e| format!("state: {e}"))?;
                var_name = Some(name);
            }
            Ok(rc)
        });
        if let Some(name) = var_name {
            self.vars.insert(id.clone(), name);
        }
        match &r {
            Ok(rc) => {
                if let Some(state) = &rc.state {
                    if state.behavior == "gato" {
                        if let Some(key) = state.params.get("key").and_then(Value::as_str) {
                            self.gato.insert(id.clone(), render_param(key, rc));
                        }
                    }
                }
                if let Some(spec) = SourceSpec::for_control(rc, &control_env(&id)) {
                    let key = spec.key();
                    self.labels
                        .entry(key.clone())
                        .or_insert_with(|| match &rc.block {
                            Some(b) => format!("block {b}"),
                            None => format!("deck {} page {} {} {}", id.0, id.1 + 1, id.2, id.3),
                        });
                    self.specs.entry(key.clone()).or_insert(spec);
                    self.sources.insert(id.clone(), key);
                    if rc.state.as_ref().is_some_and(|s| s.background) {
                        self.background.insert(id.clone());
                    }
                }
            }
            Err(message) => {
                self.errors.insert(
                    id.clone(),
                    ControlError {
                        block: use_block.clone(),
                        message: message.clone(),
                    },
                );
            }
        }
        self.resolved.insert(id, r);
    }
}

/// A block's state param rendered with the control's inputs (secrets blank, no state); a
/// control without a block keeps it as written.
fn render_param(tpl: &str, rc: &resolve::ResolvedControl) -> String {
    if rc.block.is_none() {
        return tpl.to_string();
    }
    let empty = Value::Object(Default::default());
    let input = visible_inputs(&rc.inputs);
    render_str(
        tpl,
        &Scope {
            state: &empty,
            input: &input,
        },
    )
}

/// A v2 inline control's `source.run` with `{{` turned into `{` (empty input scope).
fn unescape_inline_source(mut rc: resolve::ResolvedControl) -> Resolved {
    if rc.block.is_some() {
        return Ok(rc);
    }
    if let Some(state) = rc.state.as_mut().filter(|s| s.behavior == "program") {
        if let Some(Value::String(run)) = state.params.get("run") {
            let run = shell_line(run).map_err(|e| format!("source: {e}"))?;
            state.params.insert("run".into(), Value::String(run));
        }
    }
    Ok(rc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;
    use serde_json::json;
    use std::path::Path;

    fn store() -> BlockStore {
        BlockStore::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/blocks"))
    }

    fn file(version: u64, keys: Value) -> DeckFile {
        parse(
            &json!({"version": version, "decks": {"S1": {"pages": [{"keys": keys}]}}}).to_string(),
        )
        .unwrap()
    }

    fn run_of(c: &Controls, idx: u8) -> String {
        let key = &c.sources[&("S1".to_string(), 0, "key", idx)];
        c.specs[key].params["run"].as_str().unwrap().to_string()
    }

    #[test]
    fn inline_source_is_verbatim_in_v1_and_unescaped_in_v2() {
        let keys = json!({"0": {"source": {"run": "printf '{{\"a\":1}'", "every": 5}}});
        let v1 = resolve_file(Some(&file(1, keys.clone())), &store());
        assert_eq!(run_of(&v1, 0), "printf '{{\"a\":1}'");
        let v2 = resolve_file(Some(&file(2, keys)), &store());
        assert_eq!(run_of(&v2, 0), "printf '{\"a\":1}'");
    }

    #[test]
    fn identical_inline_sources_share_one_spec() {
        let src = json!({"run": "date", "every": 5});
        let c = resolve_file(
            Some(&file(
                1,
                json!({"0": {"source": src}, "1": {"source": src}}),
            )),
            &store(),
        );
        assert_eq!(c.sources.len(), 2);
        assert_eq!(c.specs.len(), 1);
    }

    #[test]
    fn errors_name_the_block_and_gato_keys_are_collected() {
        let c = resolve_file(
            Some(&file(
                2,
                json!({"0": {"use": "nope"}, "1": {"stateFrom": "lights.on"}, "2": {"label": "x"}}),
            )),
            &store(),
        );
        let id = |i| ("S1".to_string(), 0, "key", i);
        assert_eq!(
            c.errors[&id(0)],
            ControlError {
                block: Some("nope".into()),
                message: "no block named nope".into()
            }
        );
        assert_eq!(c.errors.len(), 1);
        assert_eq!(c.gato[&id(1)], "lights.on");
        assert!(c.resolved[&id(2)].is_ok());
        assert!(c.sources.is_empty());
    }

    #[test]
    fn per_control_program_sources_get_their_own_source_and_gato_control() {
        let keys = json!({
            "0": {"use": "per-control"}, "1": {"use": "per-control"},
            "2": {"use": "github-ci", "with": {"repo": "a/b"}},
            "3": {"use": "github-ci", "with": {"repo": "a/b"}}
        });
        let f = parse(
            &json!({"version": 2, "decks": {"S1": {"pages": [{"keys": {}}, {"keys": keys}]}}})
                .to_string(),
        )
        .unwrap();
        let c = resolve_file(Some(&f), &store());
        let env = |i: u8| {
            let key = &c.sources[&("S1".to_string(), 1, "key", i)];
            c.specs[key].env.clone()
        };
        assert_eq!(
            env(0),
            vec![("GATO_CONTROL".to_string(), "S1:1:key:0".to_string())]
        );
        assert_eq!(
            env(1),
            vec![("GATO_CONTROL".to_string(), "S1:1:key:1".to_string())]
        );
        // Without the opt-in, identical controls still share one source and get no id.
        assert_eq!(env(2), vec![]);
        assert_eq!(
            c.sources[&("S1".to_string(), 1, "key", 2)],
            c.sources[&("S1".to_string(), 1, "key", 3)]
        );
        assert_eq!(c.specs.len(), 3);
        assert_eq!(
            control_env(&("S9".to_string(), 0, "dial", 3)),
            "S9:0:dial:3"
        );
        assert_eq!(
            control_env(&("A b:c/$(x)\n.é-1_".to_string(), 2, "key", 0)),
            "A_b_c___x__._-1_:2:key:0"
        );
    }

    #[test]
    fn var_controls_name_their_variable_from_inputs() {
        let keys = json!({
            "0": {"use": "counter-var"},
            "1": {"use": "counter-var", "with": {"name": "b"}},
            "2": {"use": "counter-var", "with": {"name": "Bad Name"}},
            "3": {"use": "counter-var", "with": {"name": ""}},
            "4": {"use": "counter-var", "with": {"name": "secret:tok"}}
        });
        let c = resolve_file(Some(&file(2, keys)), &store());
        let id = |i| ("S1".to_string(), 0, "key", i);
        assert_eq!(c.vars[&id(0)], "count.count");
        assert_eq!(c.vars[&id(1)], "count.b");
        assert!(!c.vars.contains_key(&id(2)));
        assert_eq!(
            c.errors[&id(2)].message,
            "state: var name 'count.Bad Name' must match [a-z0-9_.-]{1,64}"
        );
        // Never collapsed into one shared `count.` variable.
        assert_eq!(
            c.errors[&id(3)].message,
            "state: var name 'count.{input.name}' has an empty value for {input.name}"
        );
        assert_eq!(
            c.errors[&id(4)].message,
            "state: var name 'count.{input.name}' cannot use the secret input 'name'"
        );
        assert_eq!(c.vars.len(), 2);
        // A variable is not a running source.
        assert!(c.sources.is_empty());
    }

    fn page_keys(pages: Vec<Value>) -> DeckFile {
        let pages: Vec<Value> = pages.into_iter().map(|k| json!({ "keys": k })).collect();
        parse(&json!({"version": 2, "decks": {"S1": {"pages": pages}}}).to_string()).unwrap()
    }

    fn decks(page: usize) -> BTreeMap<String, usize> {
        [("S1".to_string(), page)].into()
    }

    #[test]
    fn without_background_blocks_only_shown_sources_are_wanted() {
        let f = page_keys(vec![
            json!({"0": {"use": "github-ci", "with": {"repo": "a/b"}}, "1": {"source": {"run": "date"}}}),
            json!({"0": {"use": "github-ci", "with": {"repo": "c/d"}}}),
        ]);
        let c = resolve_file(Some(&f), &store());
        assert!(c.background.is_empty());
        let w = c.wanted(&decks(0));
        let shown: BTreeSet<SourceKey> = c
            .sources
            .iter()
            .filter(|(id, _)| id.1 == 0)
            .map(|(_, k)| k.clone())
            .collect();
        assert_eq!(w.sources.keys().cloned().collect::<BTreeSet<_>>(), shown);
        assert!(w
            .sources
            .values()
            .all(|s| s == &BTreeSet::from(["S1".to_string()])));
        assert!(w.over_cap.is_empty());
        // No deck connected: nothing runs.
        assert_eq!(c.wanted(&BTreeMap::new()), Wanted::default());
    }

    #[test]
    fn background_sources_run_off_page_up_to_the_cap() {
        let ticker =
            |tag: usize| json!({"use": "bg-ticker", "with": {"out": "/x", "tag": tag.to_string()}});
        // Page 0: a plain source. Page 1: ten background tickers, two of them identical.
        let mut p1 = serde_json::Map::new();
        for i in 0..10 {
            p1.insert(i.to_string(), ticker(i.min(8)));
        }
        let f = page_keys(vec![
            json!({"0": {"use": "github-ci", "with": {"repo": "a/b"}}}),
            Value::Object(p1),
        ]);
        let c = resolve_file(Some(&f), &store());
        assert_eq!(c.background.len(), 10);
        let w = c.wanted(&decks(0));
        // The page-0 source (shown) and the first 8 distinct tickers (keys 0..=7); keys 8 and 9
        // share one source, the ninth, which is over the cap.
        assert_eq!(w.sources.len(), 1 + MAX_BACKGROUND);
        assert_eq!(w.over_cap.len(), 1);
        let key = |i: u8| c.sources[&("S1".to_string(), 1, "key", i)].clone();
        assert!(w.over_cap.contains(&key(8)));
        assert_eq!(key(8), key(9));
        assert!(w.sources[&key(0)].is_empty(), "running, but not shown");
        // On page 1 every ticker is shown, so all run; the cap list is the same.
        let w1 = c.wanted(&decks(1));
        assert_eq!(w1.sources[&key(8)], BTreeSet::from(["S1".to_string()]));
        assert_eq!(w1.over_cap.len(), 1);
        // Disconnected: background sources stop too.
        assert!(c.wanted(&BTreeMap::new()).sources.is_empty());
    }

    #[test]
    fn secrets_are_blanked_for_templates() {
        let inputs: BTreeMap<String, Value> = [
            ("t".to_string(), json!("secret:gh")),
            ("r".to_string(), json!("a/b")),
        ]
        .into();
        let v = visible_inputs(&inputs);
        assert_eq!(v["t"], Value::Null);
        assert_eq!(v["r"], json!("a/b"));
    }
}
