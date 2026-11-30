//! `gato show`: the deck as the daemon sees it.

use super::args::Args;
use super::out::{clean, CliError};
use super::{emit_json, Ctx};
use crate::block::{BlockStore, ControlKind};
use crate::config::{self, DeckFile, PageCfg};
use crate::resolve::{self, Resolved};
use serde_json::{json, Map, Value};

const SECTIONS: &[(&str, ControlKind)] = &[
    ("keys", ControlKind::Key),
    ("dials", ControlKind::Dial),
    ("strip", ControlKind::Strip),
    ("pedals", ControlKind::Pedal),
];

pub fn run(ctx: &Ctx, args: Args) -> Result<(), CliError> {
    if !args.finish()?.is_empty() {
        return Err(CliError::usage("show takes no arguments"));
    }
    let path = ctx.config.display().to_string();
    let text = super::deckfile::read_text(&ctx.config)?;
    let file = config::parse(&text).map_err(|e| CliError::invalid(clean(&e)).at(&path))?;
    let raw: Value = serde_json::from_str(&text).map_err(|e| CliError::invalid(e.to_string()))?;
    let store = BlockStore::load(&ctx.blocks);
    let doc = describe(&file, &raw, &store);
    if !emit_json(ctx, &doc) {
        print_human(&doc);
    }
    Ok(())
}

/// Controls that do not resolve against the installed blocks, split by cause: a block that is
/// not installed is a warning (the daemon shows `!` and carries on; the block may be added
/// later), anything else (bad or missing `with` inputs, a block for another control kind, a
/// block that is installed but broken, a block action with no script) is an error.
#[derive(Debug, Default)]
pub struct Problems {
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

pub fn unresolved(file: &DeckFile, store: &BlockStore) -> Problems {
    let installed = store.names();
    let mut out = Problems::default();
    for (serial, deck) in &file.decks {
        for (pi, page) in deck.pages.iter().enumerate() {
            for (cref, block, r) in resolve_page(page, store) {
                let Err(e) = r else { continue };
                let line = clean(&format!("deck {serial} page {pi} {cref}: {e}"));
                match block {
                    Some(b) if !installed.contains(&b) => out.warnings.push(line),
                    _ => out.errors.push(line),
                }
            }
        }
    }
    out
}

/// Resolve every control of a page, in display order, as `(ref, block used, result)`.
fn resolve_page(page: &PageCfg, store: &BlockStore) -> Vec<(String, Option<String>, Resolved)> {
    let mut out = Vec::new();
    for (i, k) in sorted(&page.keys) {
        let r = resolve::resolve_key(k, store);
        out.push((format!("key:{i}"), k.use_block.clone(), r));
    }
    for (i, d) in sorted(&page.dials) {
        let r = resolve::resolve_dial(d, store);
        out.push((format!("dial:{i}"), d.use_block.clone(), r));
    }
    for (i, s) in sorted(&page.strip) {
        let r = resolve::resolve_strip(s, store);
        out.push((format!("strip:{i}"), s.use_block.clone(), r));
    }
    for (i, p) in sorted(&page.pedals) {
        let r = resolve::resolve_pedal(p, store);
        out.push((format!("pedal:{i}"), p.use_block.clone(), r));
    }
    out
}

/// Map entries ordered by numeric index (keys are strings in the file).
fn sorted<T>(m: &std::collections::BTreeMap<String, T>) -> Vec<(&String, &T)> {
    let mut v: Vec<_> = m.iter().collect();
    v.sort_by_key(|(k, _)| (k.parse::<u32>().unwrap_or(u32::MAX), (*k).clone()));
    v
}

/// The document `--json` prints: `{"decks": [{serial, name, pages: [{index, name, apps,
/// controls: [{ref, block, with, label, action, on?, error?}]}]}]}`. Content comes from the
/// file as written (so nothing the daemon's types drop is lost); `error` comes from resolving
/// the control against the installed blocks.
fn describe(file: &DeckFile, raw: &Value, store: &BlockStore) -> Value {
    let mut decks = Vec::new();
    for (serial, deck) in &file.decks {
        let raw_deck = &raw["decks"][serial];
        let mut pages = Vec::new();
        for (pi, page) in deck.pages.iter().enumerate() {
            let raw_page = &raw_deck["pages"][pi];
            let mut results: std::collections::HashMap<String, Resolved> =
                resolve_page(page, store)
                    .into_iter()
                    .map(|(c, _, r)| (c, r))
                    .collect();
            let mut controls = Vec::new();
            for (section, kind) in SECTIONS {
                let Some(map) = raw_page.get(*section).and_then(Value::as_object) else {
                    continue;
                };
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                entries.sort_by_key(|(k, _)| (k.parse::<u32>().unwrap_or(u32::MAX), (*k).clone()));
                for (idx, node) in entries {
                    let cref = format!("{}:{idx}", kind.word());
                    controls.push(control_json(&cref, *kind, node, results.remove(&cref)));
                }
            }
            pages.push(json!({
                "index": pi,
                "name": page.name,
                "apps": page.apps,
                "controls": controls,
            }));
        }
        decks.push(json!({"serial": serial, "name": deck.name, "pages": pages}));
    }
    json!({"decks": decks})
}

fn control_json(cref: &str, kind: ControlKind, node: &Value, resolved: Option<Resolved>) -> Value {
    let mut o = Map::new();
    o.insert("ref".into(), json!(cref));
    o.insert(
        "block".into(),
        node.get("use").cloned().unwrap_or(Value::Null),
    );
    o.insert(
        "with".into(),
        node.get("with").cloned().unwrap_or_else(|| json!({})),
    );
    o.insert(
        "label".into(),
        node.get("label").cloned().unwrap_or(Value::Null),
    );
    o.insert("action".into(), inline_action(kind, node));
    if let Some(on) = node
        .get("on")
        .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()))
    {
        o.insert("on".into(), on.clone());
    }
    if let Some(Err(e)) = resolved {
        o.insert("error".into(), json!(e));
    }
    Value::Object(o)
}

/// The v1 inline action(s) of a control: a key's `action`, or the `cw`/`ccw`/`press`/`release`
/// actions of a dial or pedal, as one object keyed by event. Null when there are none.
fn inline_action(kind: ControlKind, node: &Value) -> Value {
    match kind {
        ControlKind::Key => node.get("action").cloned().unwrap_or(Value::Null),
        ControlKind::Strip => Value::Null,
        ControlKind::Dial | ControlKind::Pedal => {
            let mut m = Map::new();
            for ev in ["cw", "ccw", "press", "release"] {
                if let Some(a) = node.get(ev) {
                    m.insert(ev.into(), a.clone());
                }
            }
            if m.is_empty() {
                Value::Null
            } else {
                Value::Object(m)
            }
        }
    }
}

/// One-line description of an action object.
fn action_text(a: &Value) -> String {
    match a.get("type").and_then(Value::as_str) {
        Some("command") => format!("run {}", a["run"].as_str().unwrap_or("")),
        Some("hotkey") => match a["window"].as_str() {
            Some(window) => format!(
                "hotkey {} to window {window}",
                a["keys"].as_str().unwrap_or("")
            ),
            None => format!("hotkey {}", a["keys"].as_str().unwrap_or("")),
        },
        Some("page") => format!("page {}", a["to"]),
        Some(other) => other.to_string(),
        None => a.to_string(),
    }
}

fn events_text(m: &Map<String, Value>) -> String {
    m.iter()
        .map(|(ev, a)| format!("{ev}: {}", action_text(a)))
        .collect::<Vec<_>>()
        .join("; ")
}

fn print_human(doc: &Value) {
    let decks = doc["decks"].as_array().cloned().unwrap_or_default();
    if decks.is_empty() {
        println!("no decks configured");
    }
    for d in &decks {
        let serial = d["serial"].as_str().unwrap_or("");
        match d["name"].as_str() {
            Some(n) => println!("deck {} ({})", clean(serial), clean(n)),
            None => println!("deck {}", clean(serial)),
        }
        for p in d["pages"].as_array().into_iter().flatten() {
            let name = p["name"]
                .as_str()
                .map(|n| format!(" \"{}\"", clean(n)))
                .unwrap_or_default();
            let apps: Vec<&str> = p["apps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let apps = if apps.is_empty() {
                String::new()
            } else {
                format!("  apps: {}", clean(&apps.join(", ")))
            };
            println!("  page {}{name}{apps}", clean(&p["index"].to_string()));
            for c in p["controls"].as_array().into_iter().flatten() {
                println!("    {}", clean(&control_line(c)));
            }
        }
    }
}

fn control_line(c: &Value) -> String {
    let mut parts = vec![format!("{:<8}", c["ref"].as_str().unwrap_or(""))];
    if let Some(b) = c["block"].as_str() {
        parts.push(b.to_string());
        let with: Vec<String> = c["with"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| {
                format!(
                    "{k}={}",
                    v.as_str().map_or_else(|| v.to_string(), String::from)
                )
            })
            .collect();
        parts.extend(with);
    }
    if let Some(l) = c["label"].as_str() {
        parts.push(format!("\"{l}\""));
    }
    match &c["action"] {
        Value::Null => {}
        a if a.get("type").is_some() => parts.push(action_text(a)),
        Value::Object(m) => parts.push(events_text(m)),
        _ => {}
    }
    if let Some(on) = c["on"].as_object() {
        parts.push(format!("on {{{}}}", events_text(on)));
    }
    if let Some(e) = c["error"].as_str() {
        parts.push(format!("! {e}"));
    }
    parts.join("  ")
}
