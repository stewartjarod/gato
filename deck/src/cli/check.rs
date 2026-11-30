//! `gato check [deck.json | block-dir]`: the daemon's own validation, offline.

use super::args::Args;
use super::out::{clean, CliError};
use super::{emit_json, Ctx};
use crate::block::BlockStore;
use crate::{config, paths};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// One thing checked: its path, kind, the error (if any) and warnings. `missing` lists the
/// programs a block `requires` that are not on PATH (each also has a warning).
pub(crate) struct Item {
    pub(crate) path: PathBuf,
    kind: &'static str,
    pub(crate) error: Option<String>,
    pub(crate) warnings: Vec<String>,
    pub(crate) missing: Vec<String>,
}

impl Item {
    fn to_json(&self) -> Value {
        let mut o = json!({
            "path": self.path.display().to_string(),
            "kind": self.kind,
            "ok": self.error.is_none(),
            "warnings": self.warnings,
        });
        if let Some(e) = &self.error {
            o["error"] = json!(e);
        }
        o
    }
}

pub fn run(ctx: &Ctx, args: Args) -> Result<(), CliError> {
    let rest = args.finish()?;
    if rest.len() > 1 {
        return Err(CliError::usage("check takes at most one path"));
    }
    let items = match rest.first() {
        Some(target) => {
            let target = PathBuf::from(target);
            if target.is_dir() {
                check_block_dir(&target)?
            } else if target.is_file() {
                vec![check_deck(&target, &ctx.blocks)]
            } else {
                return Err(
                    CliError::not_found("no such file or folder").at(target.display().to_string())
                );
            }
        }
        None => {
            let mut items = Vec::new();
            if ctx.config.is_file() {
                items.push(check_deck(&ctx.config, &ctx.blocks));
            }
            items.extend(check_blocks(&ctx.blocks));
            if items.is_empty() {
                return Err(
                    CliError::not_found("no deck.json and no installed blocks to check")
                        .at(ctx.config.display().to_string()),
                );
            }
            items
        }
    };
    report(ctx, &items)
}

fn report(ctx: &Ctx, items: &[Item]) -> Result<(), CliError> {
    let failed: Vec<&Item> = items.iter().filter(|i| i.error.is_some()).collect();
    if !failed.is_empty() {
        let message = failed
            .iter()
            .map(|i| i.error.clone().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        let err = CliError::invalid_lines(message).at(failed[0].path.display().to_string());
        if !ctx.json {
            for i in items.iter().filter(|i| i.error.is_none()) {
                println!("ok    {}", clean(&i.path.display().to_string()));
            }
            for i in items {
                for w in &i.warnings {
                    println!(
                        "warn  {}: {}",
                        clean(&i.path.display().to_string()),
                        clean(w)
                    );
                }
            }
        }
        return Err(err);
    }
    let listing =
        json!({"ok": true, "checked": items.iter().map(Item::to_json).collect::<Vec<_>>()});
    if !emit_json(ctx, &listing) {
        for i in items {
            println!("ok    {}", clean(&i.path.display().to_string()));
            for w in &i.warnings {
                println!(
                    "warn  {}: {}",
                    clean(&i.path.display().to_string()),
                    clean(w)
                );
            }
        }
    }
    Ok(())
}

/// Validate a deck.json with the daemon's parser. A control whose block is not
/// installed is a warning (the daemon shows `!` and carries on); one that does not resolve against an
/// installed block (bad `with`, wrong control kind) is an error.
pub(crate) fn check_deck(path: &Path, blocks: &Path) -> Item {
    let mut item = Item {
        path: path.to_path_buf(),
        kind: "deck",
        error: None,
        warnings: Vec::new(),
        missing: Vec::new(),
    };
    let text = match config::read_deck_json(path) {
        Ok(t) => t,
        Err(e) => {
            item.error = Some(config::read_error_text("cannot read", &e));
            return item;
        }
    };
    match config::parse(&text) {
        Ok(file) => {
            let p = super::show::unresolved(&file, &BlockStore::load(blocks));
            item.warnings = p.warnings;
            if let Ok(doc) = serde_json::from_str::<Value>(&text) {
                item.warnings.extend(config::hotkey_warnings_in(&doc));
            }
            item.error = (!p.errors.is_empty()).then(|| {
                p.errors
                    .iter()
                    .map(|e| clean(e))
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        Err(e) => item.error = Some(clean(&e)),
    }
    item
}

/// Validate one block folder on its own (through a store of its parent, so the name and folder
/// rules are the daemon's).
fn check_block_dir(dir: &Path) -> Result<Vec<Item>, CliError> {
    let dir = dir
        .canonicalize()
        .map_err(|e| CliError::not_found(e.to_string()).at(dir.display().to_string()))?;
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
        return Err(CliError::usage("not a block folder").at(dir.display().to_string()));
    };
    let store = BlockStore::load(parent);
    Ok(vec![check_block(&store, &name.to_string_lossy(), &dir)])
}

pub(crate) fn check_blocks(blocks: &Path) -> Vec<Item> {
    let store = BlockStore::load(blocks);
    store
        .names()
        .iter()
        .map(|n| check_block(&store, n, &blocks.join(n)))
        .collect()
}

fn check_block(store: &BlockStore, name: &str, dir: &Path) -> Item {
    let mut item = Item {
        path: dir.to_path_buf(),
        kind: "block",
        error: None,
        warnings: Vec::new(),
        missing: Vec::new(),
    };
    match store.get(name) {
        Ok(def) => {
            let doc = std::fs::read_to_string(dir.join("block.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok());
            if let Some(doc) = doc {
                item.warnings.extend(
                    config::hotkey_warnings_in(&doc)
                        .into_iter()
                        .map(|w| format!("block.json{w}")),
                );
            }
            for prog in &def.requires {
                if paths::find_in_path(prog).is_none() {
                    item.warnings.push(format!(
                        "block '{name}' requires '{prog}', which is not on PATH"
                    ));
                    item.missing.push(prog.clone());
                }
            }
        }
        Err(e) => item.error = Some(clean(&e)),
    }
    item
}
