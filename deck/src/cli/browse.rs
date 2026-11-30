//! `gato search` and `gato info`: find blocks (installed and in the first-party registry) and
//! tell an agent everything it needs to use one.

use super::args::Args;
use super::out::{clean, CliError};

/// `println!` for text that may come from a block someone else wrote: the whole line goes through
/// [`clean`], so nothing in a name, description, tag, input or file name reaches the terminal raw.
macro_rules! say {
    ($($t:tt)*) => {
        println!("{}", clean(&format!($($t)*)))
    };
}
use super::registry::{self, Index};
use super::{emit_json, Ctx};
use crate::block::{BlockDef, BlockStore, ControlKind, InputKind, InputSpec};
use crate::paths;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

/// The programs in `requires` that are not on `PATH`.
pub fn missing_programs(requires: &[String]) -> Vec<String> {
    requires
        .iter()
        .filter(|p| paths::find_in_path(p).is_none())
        .cloned()
        .collect()
}

/// A ready-to-run `gato set` line: the first control kind the block fits, a value hint per
/// required input.
pub fn example(name: &str, def: &BlockDef) -> String {
    let control = if def.controls.contains(&ControlKind::Key) {
        "<key>".to_string()
    } else {
        format!("{}:<n>", def.controls.first().map_or("key", |c| c.word()))
    };
    let mut line = format!("gato set {control} {name}");
    for (k, spec) in def.inputs.iter().filter(|(_, s)| s.required) {
        line.push_str(&format!(" --with {k}={}", value_hint(k, spec)));
    }
    line
}

fn value_hint(key: &str, spec: &InputSpec) -> String {
    if spec.kind == InputKind::Enum {
        if let Some(v) = spec.values.first() {
            return v.clone();
        }
    }
    match &spec.description {
        Some(d) if d.len() <= 24 && !d.contains(char::is_whitespace) => format!("<{d}>"),
        _ => format!("<{key}>"),
    }
}

fn registry_dir(reg: Option<String>) -> PathBuf {
    reg.map_or_else(registry::first_party_dir, PathBuf::from)
}

pub fn run_search(ctx: &Ctx, mut args: Args) -> Result<(), CliError> {
    let reg = registry_dir(args.value("--registry")?);
    let words: Vec<String> = args.finish()?.iter().map(|w| w.to_lowercase()).collect();
    let mut warnings = Vec::new();
    let index = match registry::load(&reg) {
        Ok(i) => i,
        Err(e) => {
            warnings.push(format!("registry unavailable: {}", e.message));
            Index {
                schema: 1,
                items: Vec::new(),
            }
        }
    };
    let store = BlockStore::load(&ctx.blocks);
    let mut rows: std::collections::BTreeMap<String, Value> = Default::default();
    for item in &index.items {
        rows.insert(
            item.name.clone(),
            json!({
                "name": item.name, "description": item.description, "controls": item.controls,
                "tags": item.tags, "installed": false, "in_registry": true,
            }),
        );
    }
    for name in store.names() {
        let Ok(def) = store.get(&name) else { continue };
        let row = rows.entry(name.clone()).or_insert_with(|| {
            json!({
                "name": name, "description": def.description,
                "controls": def.controls.iter().map(|c| c.word()).collect::<Vec<_>>(),
                "tags": def.tags, "installed": true, "in_registry": false,
            })
        });
        row["installed"] = json!(true);
    }
    let results: Vec<Value> = rows
        .into_values()
        .filter(|r| matches_all(r, &words))
        .collect();
    if !emit_json(ctx, &json!({"results": results, "warnings": warnings})) {
        if results.is_empty() {
            say!("nothing matches");
        }
        for r in &results {
            let tags = r["tags"]
                .as_array()
                .map(|t| {
                    t.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            let state = match (r["installed"].as_bool(), r["in_registry"].as_bool()) {
                (Some(true), _) => "installed",
                _ => "registry ",
            };
            say!(
                "{:<16} {state}  {}{}",
                r["name"].as_str().unwrap_or(""),
                r["description"].as_str().unwrap_or(""),
                if tags.is_empty() {
                    String::new()
                } else {
                    format!("  [{tags}]")
                }
            );
        }
        for w in &warnings {
            eprintln!("gato: {}", clean(w));
        }
    }
    Ok(())
}

/// Every word is a substring of the name, description or a tag.
fn matches_all(row: &Value, words: &[String]) -> bool {
    let mut hay = format!(
        "{} {}",
        row["name"].as_str().unwrap_or(""),
        row["description"].as_str().unwrap_or("")
    );
    for t in row["tags"].as_array().into_iter().flatten() {
        hay.push(' ');
        hay.push_str(t.as_str().unwrap_or(""));
    }
    let hay = hay.to_lowercase();
    words.iter().all(|w| hay.contains(w))
}

fn inputs_json(def: &BlockDef) -> Value {
    let mut out = Map::new();
    for (k, s) in &def.inputs {
        let kind = match s.kind {
            InputKind::String => "string",
            InputKind::Number => "number",
            InputKind::Bool => "bool",
            InputKind::Enum => "enum",
            InputKind::Color => "color",
        };
        let mut o = json!({"type": kind, "required": s.required});
        if let Some(d) = &s.default {
            o["default"] = d.clone();
        }
        if s.kind == InputKind::Enum {
            o["values"] = json!(s.values);
        }
        if let Some(d) = &s.description {
            o["description"] = json!(d);
        }
        out.insert(k.clone(), o);
    }
    Value::Object(out)
}

pub fn run_info(ctx: &Ctx, mut args: Args) -> Result<(), CliError> {
    let reg = registry_dir(args.value("--registry")?);
    let rest = args.finish()?;
    let [name] = rest.as_slice() else {
        return Err(CliError::usage("usage: gato info <item>"));
    };
    let installed_dir = ctx.blocks.join(name);
    let installed = installed_dir.join("block.json").is_file();
    // The registry's entry wins (it carries the hashes of what `add` would install); an installed
    // block that is not in the registry is described from its own folder.
    let from_registry = registry::load(&reg)
        .ok()
        .and_then(|i| i.find(name).cloned().map(|item| (i, item)));
    let (item, dir, source) = match from_registry {
        Some((_, item)) => {
            let dir = reg.join(&item.name);
            (item, dir, "registry")
        }
        None if installed => (
            registry::item_for_dir(&installed_dir)?,
            installed_dir,
            "installed",
        ),
        None => {
            return Err(CliError::not_found(format!(
                "no item '{name}' in the registry and no such block installed (try gato search)"
            )))
        }
    };
    let (def, _) = registry::parse_item_block(&dir)?;
    let missing = missing_programs(&item.requires);
    let doc = json!({
        "name": item.name,
        "description": item.description,
        "controls": item.controls,
        "tags": item.tags,
        "inputs": inputs_json(&def),
        "behaviors": item.behaviors,
        "hosts": item.hosts,
        "hosts_described": registry::hosts_described(
            &item.hosts,
            def.state.as_ref().filter(|s| s.behavior == "obs").map(|s| &s.params),
            def.on.values().any(registry::has_obs_action),
        ),
        "paths": item.paths,
        "paths_described": item.paths.iter().map(|p| registry::describe_path(p, &item.behaviors)).collect::<Vec<_>>(),
        "requires": item.requires,
        "missing_programs": missing,
        "files": item.files.iter().map(|f| json!({"path": f.path, "sha256": f.sha256})).collect::<Vec<_>>(),
        "installed": installed,
        "source": source,
        "example": example(&item.name, &def),
    });
    if !emit_json(ctx, &doc) {
        print_info(&doc);
    }
    Ok(())
}

fn list(v: &Value) -> String {
    let items: Vec<&str> = v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if items.is_empty() {
        "none".into()
    } else {
        items.join(", ")
    }
}

fn print_info(doc: &Value) {
    say!(
        "{}  {}",
        doc["name"].as_str().unwrap_or(""),
        doc["description"].as_str().unwrap_or("")
    );
    say!("  controls:  {}", list(&doc["controls"]));
    say!("  tags:      {}", list(&doc["tags"]));
    say!("  behaviors: {}", list(&doc["behaviors"]));
    say!("  hosts:     {}", list(&doc["hosts_described"]));
    say!("  paths:     {}", list(&doc["paths_described"]));
    say!(
        "  requires:  {}{}",
        list(&doc["requires"]),
        if doc["missing_programs"]
            .as_array()
            .is_some_and(|m| !m.is_empty())
        {
            format!("  (missing: {})", list(&doc["missing_programs"]))
        } else {
            String::new()
        }
    );
    say!("  inputs:");
    match doc["inputs"].as_object() {
        Some(m) if !m.is_empty() => {
            for (k, s) in m {
                let mut line = format!("    {k} ({})", s["type"].as_str().unwrap_or(""));
                if s["required"] == json!(true) {
                    line.push_str(" required");
                }
                if let Some(d) = s.get("default") {
                    line.push_str(&format!(" default {d}"));
                }
                if let Some(d) = s["description"].as_str() {
                    line.push_str(&format!(": {d}"));
                }
                say!("{line}");
            }
        }
        _ => say!("    none"),
    }
    say!("  files:");
    for f in doc["files"].as_array().into_iter().flatten() {
        say!(
            "    {}  {}",
            f["sha256"].as_str().unwrap_or("").get(..12).unwrap_or(""),
            f["path"].as_str().unwrap_or("")
        );
    }
    say!(
        "  installed: {}   source: {}",
        if doc["installed"] == json!(true) {
            "yes"
        } else {
            "no"
        },
        doc["source"].as_str().unwrap_or("")
    );
    say!("  example:   {}", doc["example"].as_str().unwrap_or(""));
}
