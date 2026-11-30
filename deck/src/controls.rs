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
use std::collections::{BTreeMap, HashMap};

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

impl Controls {
    fn add(&mut self, id: ControlId, use_block: &Option<String>, r: Resolved, v2: bool) {
        let r = if v2 {
            r.and_then(unescape_inline_source)
        } else {
            r
        };
        match &r {
            Ok(rc) => {
                if let Some(state) = &rc.state {
                    if state.behavior == "gato" {
                        if let Some(key) = state.params.get("key").and_then(Value::as_str) {
                            let key = if rc.block.is_some() {
                                let empty = Value::Object(Default::default());
                                let input = visible_inputs(&rc.inputs);
                                render_str(
                                    key,
                                    &Scope {
                                        state: &empty,
                                        input: &input,
                                    },
                                )
                            } else {
                                key.to_string()
                            };
                            self.gato.insert(id.clone(), key);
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
