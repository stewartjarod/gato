//! The block registry: an index (`registry.json`) over a folder of block folders, built from the
//! folders so it cannot drift, plus lookup. `gato registry build`, `search`, `info` and `add`
//! all go through here. Hashes in the index prove a fetched file is the one the index lists; they
//! say nothing about whether the block is safe.

use super::out::CliError;
use crate::block::{self, BlockDef};
use crate::paths;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Largest single file in an item.
pub const MAX_FILE: u64 = 256 * 1024;
/// Largest item (all files together).
pub const MAX_ITEM: u64 = 2 * 1024 * 1024;
/// The index file name, at the root of a registry folder.
pub const INDEX_FILE: &str = "registry.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub description: String,
    pub controls: Vec<String>,
    pub tags: Vec<String>,
    /// The state behavior (`state.use`), derived.
    pub behaviors: Vec<String>,
    pub hosts: Vec<String>,
    /// File paths the block reads (its `file` behavior and `file:` icons), as written; derived.
    pub paths: Vec<String>,
    pub requires: Vec<String>,
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Index {
    pub schema: u32,
    pub items: Vec<Item>,
}

impl Index {
    pub fn find(&self, name: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.name == name)
    }

    /// The text written to `registry.json`: pretty JSON and a trailing newline.
    pub fn to_text(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_default();
        text.push('\n');
        text
    }
}

/// The first-party registry folder: `--registry`-less default, `$GATO_REGISTRY` else the folder in
/// the installed plugin.
pub fn first_party_dir() -> PathBuf {
    match std::env::var_os("GATO_REGISTRY") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => paths::config_home()
            .join("omarchy")
            .join("plugins")
            .join("stewartjarod.gato")
            .join("registry"),
    }
}

/// Lowercase hex sha256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Every regular file under `dir`, as `/`-separated relative paths, sorted. Refuses symlinks and
/// anything that is neither a file nor a folder.
pub fn list_files(dir: &Path) -> Result<Vec<String>, CliError> {
    fn walk(root: &Path, rel: &str, out: &mut Vec<String>) -> Result<(), CliError> {
        let here = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(rel)
        };
        let entries = std::fs::read_dir(&here).map_err(|e| {
            CliError::refused(format!("cannot read: {e}")).at(here.display().to_string())
        })?;
        for entry in entries {
            let entry = entry.map_err(|e| CliError::refused(format!("cannot read: {e}")))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel_path = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            let ty = entry
                .file_type()
                .map_err(|e| CliError::refused(format!("cannot read: {e}")))?;
            if ty.is_symlink() {
                return Err(CliError::refused("symlinks are not allowed in a block")
                    .at(root.join(&rel_path).display().to_string()));
            } else if ty.is_dir() {
                walk(root, &rel_path, out)?;
            } else if ty.is_file() {
                out.push(rel_path);
            } else {
                return Err(CliError::refused("not a regular file")
                    .at(root.join(&rel_path).display().to_string()));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out)?;
    out.sort();
    Ok(out)
}

/// Hash every file of an item folder (refusing symlinks and files or totals over the limits).
pub fn hash_dir(dir: &Path) -> Result<Vec<FileEntry>, CliError> {
    let mut total = 0u64;
    let mut files = Vec::new();
    for rel in list_files(dir)? {
        let path = dir.join(&rel);
        let cannot = |e: std::io::Error| {
            CliError::refused(format!("cannot read: {e}")).at(path.display().to_string())
        };
        // Sized before reading, and read with a cap, so an oversized file is never loaded.
        let len = std::fs::symlink_metadata(&path).map_err(cannot)?.len();
        if len > MAX_FILE {
            return Err(
                CliError::refused(format!("file is {len} bytes; the limit is {MAX_FILE}"))
                    .at(path.display().to_string()),
            );
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&path)
            .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut bytes))
            .map_err(cannot)?;
        if bytes.len() as u64 > MAX_FILE {
            return Err(CliError::refused(format!(
                "file is {} bytes; the limit is {MAX_FILE}",
                bytes.len()
            ))
            .at(path.display().to_string()));
        }
        total += bytes.len() as u64;
        if total > MAX_ITEM {
            return Err(
                CliError::refused(format!("item is over {MAX_ITEM} bytes in total"))
                    .at(dir.display().to_string()),
            );
        }
        files.push(FileEntry {
            path: rel,
            sha256: sha256_hex(&bytes),
        });
    }
    Ok(files)
}

/// Parse an item folder's `block.json` (name must equal the folder).
pub fn parse_item_block(dir: &Path) -> Result<(BlockDef, Value), CliError> {
    let path = dir.join("block.json");
    let shown = path.display().to_string();
    let text = std::fs::read_to_string(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CliError::not_found("no block.json").at(&shown)
        } else {
            CliError::invalid(format!("cannot read: {e}")).at(&shown)
        }
    })?;
    let def = block::parse_block(&text, dir).map_err(|e| CliError::invalid(e).at(&shown))?;
    let raw =
        serde_json::from_str(&text).map_err(|e| CliError::invalid(e.to_string()).at(&shown))?;
    Ok((def, raw))
}

/// The file paths a block reads: its `file` behavior's `path` and every `file:` icon candidate,
/// as written (a template stays a template).
fn read_paths(raw: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let state = &raw["state"];
    if state["use"] == "file" {
        if let Some(p) = state["path"].as_str() {
            out.push(p.to_string());
        }
    }
    fn icons(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => {
                for cand in s.split('|') {
                    if let Some(p) = cand.trim().strip_prefix("file:") {
                        out.push(p.to_string());
                    }
                }
            }
            Value::Object(m) => m.values().for_each(|v| icons(v, out)),
            Value::Array(a) => a.iter().for_each(|v| icons(v, out)),
            _ => {}
        }
    }
    icons(&raw["render"]["icon"], &mut out);
    out.sort();
    out.dedup();
    out
}

/// Describe one item folder: parse it and hash its files.
pub fn item_for_dir(dir: &Path) -> Result<Item, CliError> {
    let (def, raw) = parse_item_block(dir)?;
    Ok(Item {
        name: def.name.clone(),
        description: def.description.clone(),
        controls: def.controls.iter().map(|c| c.word().to_string()).collect(),
        tags: def.tags.clone(),
        behaviors: def.state.iter().map(|s| s.behavior.clone()).collect(),
        hosts: def.hosts.clone(),
        paths: read_paths(&raw),
        requires: def.requires.clone(),
        files: hash_dir(dir)?,
    })
}

/// Build the index of a registry folder: every sub-folder with a `block.json`, by name.
pub fn build(dir: &Path) -> Result<Index, CliError> {
    let shown = dir.display().to_string();
    let entries = std::fs::read_dir(dir).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CliError::not_found("no such registry folder").at(&shown)
        } else {
            CliError::refused(format!("cannot read: {e}")).at(&shown)
        }
    })?;
    let mut folders = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !entry.path().is_dir() {
            continue;
        }
        if entry.path().join("block.json").exists() {
            folders.push(name);
        }
    }
    folders.sort();
    let items = folders
        .iter()
        .map(|n| item_for_dir(&dir.join(n)))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Index { schema: 1, items })
}

/// Read `<dir>/registry.json`.
pub fn load(dir: &Path) -> Result<Index, CliError> {
    let path = dir.join(INDEX_FILE);
    let shown = path.display().to_string();
    let text = std::fs::read_to_string(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CliError::not_found(format!("no registry here (no {INDEX_FILE})")).at(&shown)
        } else {
            CliError::refused(format!("cannot read: {e}")).at(&shown)
        }
    })?;
    parse_index(&text, &shown)
}

/// Parse the text of a `registry.json` (`shown` names it in errors).
pub fn parse_index(text: &str, shown: &str) -> Result<Index, CliError> {
    let index: Index = serde_json::from_str(text)
        .map_err(|e| CliError::invalid(format!("{INDEX_FILE}: {e}")).at(shown))?;
    if index.schema != 1 {
        return Err(CliError::invalid("registry schema must be 1").at(shown));
    }
    Ok(index)
}

/// Where a block connects, for people: its `hosts` (an input-bound one said as such), then its
/// OBS websocket: `obs_state` is the params of an `obs` state; without one, an `obs` action
/// (`obs_action`) goes to the default 127.0.0.1:4455.
pub fn hosts_described(
    hosts: &[String],
    obs_state: Option<&serde_json::Map<String, serde_json::Value>>,
    obs_action: bool,
) -> Vec<String> {
    let mut out: Vec<String> = hosts.iter().map(|h| crate::lan::describe_host(h)).collect();
    match obs_state {
        Some(st) => out.push(crate::obs::describe(st)),
        None if obs_action => out.push(crate::obs::describe(&serde_json::Map::new())),
        None => {}
    }
    out
}

/// The raw `block.json` state when it uses `obs`.
pub fn raw_obs_state(
    raw: &serde_json::Value,
) -> Option<&serde_json::Map<String, serde_json::Value>> {
    raw["state"]
        .as_object()
        .filter(|s| s.get("use").and_then(serde_json::Value::as_str) == Some("obs"))
}

/// Whether any action under the raw `block.json`'s `on` (through toggles and sequences) is `obs`.
pub fn raw_has_obs_action(raw: &serde_json::Value) -> bool {
    fn walk(a: &serde_json::Value) -> bool {
        a["type"].as_str() == Some("obs")
            || walk_opt(&a["then"])
            || walk_opt(&a["else"])
            || a["steps"].as_array().is_some_and(|s| s.iter().any(walk))
    }
    fn walk_opt(a: &serde_json::Value) -> bool {
        a.is_object() && walk(a)
    }
    raw["on"]
        .as_object()
        .is_some_and(|on| on.values().any(walk_opt))
}

/// Whether a parsed action is (or contains) an `obs` action.
pub fn has_obs_action(a: &crate::config::Action) -> bool {
    use crate::config::Action;
    match a {
        Action::Obs(_) => true,
        Action::Toggle { then, r#else, .. } => has_obs_action(then) || has_obs_action(r#else),
        Action::Sequence { steps } => steps.iter().any(has_obs_action),
        _ => false,
    }
}

/// A `paths` entry for people: a literal path as is; a template says what fills it in, so it is
/// never mistaken for a real path (`{state.art}` → `a file path set by the mpris state
/// ({state.art})`).
pub fn describe_path(path: &str, behaviors: &[String]) -> String {
    if !path.contains('{') {
        return path.to_string();
    }
    if path.contains("{state.") {
        match behaviors.first() {
            Some(b) => format!("a file path set by the {b} state ({path})"),
            None => format!("a file path set by the block's state ({path})"),
        }
    } else {
        format!("a file path set by the block's inputs ({path})")
    }
}

/// `gato registry build <dir>`.
pub fn run(ctx: &super::Ctx, args: super::args::Args) -> Result<(), CliError> {
    let rest = args.finish()?;
    let [sub, dir] = rest.as_slice() else {
        return Err(CliError::usage("usage: gato registry build <dir>"));
    };
    if sub != "build" {
        return Err(CliError::usage(format!(
            "unknown registry command '{sub}' (use build)"
        )));
    }
    let dir = PathBuf::from(dir);
    let index = build(&dir)?;
    let path = dir.join(INDEX_FILE);
    std::fs::write(&path, index.to_text()).map_err(|e| {
        CliError::refused(format!("cannot write: {e}")).at(path.display().to_string())
    })?;
    if !super::emit_json(
        ctx,
        &serde_json::json!({"ok": true, "path": path.display().to_string(), "items": index.items.len()}),
    ) {
        println!("wrote {} ({} items)", path.display(), index.items.len());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sha256_of_known_text() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn read_paths_finds_file_state_and_icon_candidates() {
        let raw = json!({
            "state": {"use": "file", "path": "~/x.json"},
            "render": {"icon": {"when": [{"if": "a", "then": "file:/b.png|glyph:x"}], "else": "glyph:y"}}
        });
        assert_eq!(read_paths(&raw), ["/b.png", "~/x.json"]);
        assert!(read_paths(&json!({"state": {"use": "clock"}})).is_empty());
    }

    #[test]
    fn describe_path_names_what_fills_a_template() {
        let mpris = ["mpris".to_string()];
        assert_eq!(describe_path("~/x.json", &mpris), "~/x.json");
        assert_eq!(
            describe_path("{state.art}", &mpris),
            "a file path set by the mpris state ({state.art})"
        );
        assert_eq!(
            describe_path("{state.art}", &[]),
            "a file path set by the block's state ({state.art})"
        );
        assert_eq!(
            describe_path("~/{input.name}.png", &mpris),
            "a file path set by the block's inputs (~/{input.name}.png)"
        );
    }
}
