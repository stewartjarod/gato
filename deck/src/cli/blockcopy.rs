//! Installing a registry item into the blocks folder, and removing one. The source is an item
//! folder plus its index entry, whoever fetched it (the first-party registry, or a git tree
//! another command checked out), so the same checks and provenance apply to every origin.
//! (Named for what it does, copying a block in, so it does not read as a setup script.)

use super::args::Args;
use super::browse;
use super::out::{clean, CliError};
use super::registry::{self, FileEntry, Item};
use super::{deckfile, emit_json, remote, Ctx};
use crate::block;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};

/// Where an installed block came from; written to `<block>/.gato-source.json` with the hashes of
/// the files as installed, so a later `add` can tell a local edit from an untouched copy.
pub const SOURCE_FILE: &str = ".gato-source.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    /// `first-party`, or `owner/repo#item` for a fetched one.
    pub source: String,
    /// The commit a fetched item came from.
    pub sha: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SourceRecord {
    source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha: Option<String>,
    files: Vec<FileEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    /// `added`, `changed` or `removed`.
    pub change: &'static str,
}

#[derive(Debug, Clone)]
pub struct InstallReport {
    pub name: String,
    pub dir: PathBuf,
    /// An installed copy was replaced.
    pub replaced: bool,
    /// What changed on disk (every file, for a fresh install).
    pub changes: Vec<FileChange>,
    pub files: Vec<FileEntry>,
    pub requires: Vec<String>,
    /// The files were already identical, but the recorded source or commit was rewritten.
    pub source_updated: bool,
}

/// [`install_as`] under the item's own name.
pub fn install_from_dir(
    item_dir: &Path,
    item: &Item,
    blocks: &Path,
    source: Provenance,
    force: bool,
) -> Result<InstallReport, CliError> {
    install_as(item_dir, item, blocks, source, force, None)
}

/// Install `item` (its files are in `item_dir`) as `blocks/<as_name or item.name>`. The files on
/// disk must be exactly the ones the index lists, with the listed hashes. Without `force` it
/// refuses (3) to replace a copy the user edited, one that did not come from this source, or one
/// gato did not install.
pub fn install_as(
    item_dir: &Path,
    item: &Item,
    blocks: &Path,
    source: Provenance,
    force: bool,
    as_name: Option<&str>,
) -> Result<InstallReport, CliError> {
    let name = as_name.unwrap_or(&item.name);
    if !block::valid_name(name) {
        return Err(CliError::usage(format!(
            "'{name}' is not a block name (use a-z, 0-9 and -)"
        )));
    }
    verify_source(item_dir, item)?;
    let target = blocks.join(name);

    // block.json, renamed when installed under another name, must pass the daemon's parser.
    let src_json = std::fs::read_to_string(item_dir.join("block.json"))
        .map_err(|e| CliError::invalid(format!("cannot read block.json: {e}")))?;
    let block_json = if name == item.name {
        src_json
    } else {
        let mut doc: Value = serde_json::from_str(&src_json)
            .map_err(|e| CliError::invalid(format!("block.json: {e}")))?;
        doc["name"] = json!(name);
        let mut text = serde_json::to_string_pretty(&doc).unwrap_or_default();
        text.push('\n');
        text
    };
    block::parse_block(&block_json, &target)
        .map_err(|e| CliError::invalid(e).at(item_dir.join("block.json").display().to_string()))?;

    let existing = existing_files(&target, &source, force)?;
    let old = existing.as_ref().map(|(files, _)| files.clone());
    let same_source = existing
        .as_ref()
        .and_then(|(_, rec)| rec.as_ref())
        .is_some_and(|rec| rec.source == source.source && rec.sha == source.sha);

    let stage = blocks.join(format!(".{name}.new-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    let staged = stage_files(
        item_dir,
        item,
        &stage,
        &block_json,
        name != item.name,
        &source,
        private_root(blocks),
    );
    let files = match staged {
        Ok(f) => f,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(e);
        }
    };

    let changes = diff_files(old.as_deref().unwrap_or(&[]), &files);
    // Skip the swap only when nothing at all would change, provenance included.
    let unchanged = old.is_some() && changes.is_empty() && same_source;
    let source_updated = old.is_some() && changes.is_empty() && !same_source;
    if unchanged {
        let _ = std::fs::remove_dir_all(&stage);
    } else {
        swap(&stage, &target, name, old.is_some()).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&stage);
        })?;
    }
    Ok(InstallReport {
        name: name.to_string(),
        dir: target,
        replaced: old.is_some(),
        changes,
        files,
        requires: item.requires.clone(),
        source_updated,
    })
}

/// Check an index entry before any of it is used to build a path: the name is a block name and
/// every listed file is a plain relative path inside the item folder, listed once, with a
/// block.json among them. Refuses (3); an index can come from anyone.
pub fn check_index_entry(item: &Item) -> Result<(), CliError> {
    if !block::valid_name(&item.name) {
        return Err(CliError::refused(format!(
            "the index names an item '{}', which is not a block name",
            item.name
        )));
    }
    for (i, f) in item.files.iter().enumerate() {
        let p = Path::new(&f.path);
        let plain = !f.path.is_empty()
            && p.components().all(|c| matches!(c, Component::Normal(_)))
            && !f.path.contains('\\')
            && !f.path.contains("//")
            && !f.path.ends_with('/')
            && !f.path.chars().any(super::out::unsafe_char);
        if !plain || f.path == SOURCE_FILE {
            return Err(CliError::refused(format!(
                "'{}' is not a plain relative file path",
                f.path
            )));
        }
        if item.files[..i].iter().any(|g| g.path == f.path) {
            return Err(CliError::refused(format!(
                "'{}' is listed twice in the index",
                f.path
            )));
        }
    }
    if !item.files.iter().any(|f| f.path == "block.json") {
        return Err(CliError::refused("the item does not list a block.json"));
    }
    Ok(())
}

/// The item folder holds exactly the listed files with the listed hashes (after
/// [`check_index_entry`]), within the size limits and without symlinks.
pub fn verify_source(dir: &Path, item: &Item) -> Result<(), CliError> {
    check_index_entry(item)?;
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(CliError::refused(
                "the item folder is not a folder (symlinks are not allowed in a block)",
            )
            .at(dir.display().to_string()))
        }
        Err(e) => {
            return Err(CliError::refused(format!("cannot read: {e}")).at(dir.display().to_string()))
        }
    }
    let on_disk = registry::hash_dir(dir)?;
    for d in &on_disk {
        match item.files.iter().find(|f| f.path == d.path) {
            None => {
                return Err(CliError::refused(format!(
                    "'{}' is in the item folder but not listed in the index",
                    d.path
                )))
            }
            Some(f) if f.sha256 != d.sha256 => {
                return Err(CliError::refused(format!(
                    "'{}' does not match the hash in the index",
                    d.path
                )))
            }
            Some(_) => {}
        }
    }
    for f in &item.files {
        if !on_disk.iter().any(|d| d.path == f.path) {
            return Err(CliError::refused(format!(
                "'{}' is listed in the index but missing",
                f.path
            )));
        }
    }
    Ok(())
}

/// An installed copy: its files and its provenance record, if it has one.
type Existing = (Vec<FileEntry>, Option<SourceRecord>);

/// Whether a copy of `source` may be put at `target` (refuses (3) an edited or foreign copy
/// unless `force`), without writing anything. `gato add` from a repository asks this before it
/// shows the confirmation.
pub fn check_replace(target: &Path, source: &Provenance, force: bool) -> Result<(), CliError> {
    existing_files(target, source, force).map(|_| ())
}

/// The files of the copy already at `target` and its provenance record (`None` when there is no
/// copy), after the checks that decide whether it may be replaced.
fn existing_files(
    target: &Path,
    source: &Provenance,
    force: bool,
) -> Result<Option<Existing>, CliError> {
    let shown = target.display().to_string();
    let meta = match std::fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CliError::refused(format!("cannot read: {e}")).at(shown)),
    };
    if !meta.is_dir() {
        return Err(
            CliError::refused("exists and is not a folder (a symlink or a file)").at(shown),
        );
    }
    let current = current_files(target)?;
    let record = std::fs::read_to_string(target.join(SOURCE_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<SourceRecord>(&t).ok());
    if !force {
        let Some(rec) = &record else {
            return Err(CliError::refused(
                "a block with this name is installed but was not installed by gato add; \
                 use --as <name> to keep both, or --force to replace it",
            )
            .at(shown));
        };
        let edited: Vec<String> = diff_files(&rec.files, &current)
            .into_iter()
            .map(|c| format!("{} ({})", c.path, c.change))
            .collect();
        if !edited.is_empty() {
            return Err(CliError::refused(format!(
                "the installed copy was edited since it was installed: {}; use --as <name> to keep both, or --force to replace it",
                edited.join(", ")
            ))
            .at(shown));
        }
        if rec.source != source.source {
            return Err(CliError::refused(format!(
                "a block with this name is installed from '{}'; use --as <name> to keep both, or --force to replace it",
                rec.source
            ))
            .at(shown));
        }
    }
    Ok(Some((current, record)))
}

/// Hashes of the installed copy's files, without the provenance file.
fn current_files(dir: &Path) -> Result<Vec<FileEntry>, CliError> {
    let mut files = registry::hash_dir(dir).or_else(|_| walk_unlimited(dir))?;
    files.retain(|f| f.path != SOURCE_FILE);
    Ok(files)
}

/// Hash an installed folder that may break the install limits (a hand-edited copy): size is not
/// the question here, only whether it differs. Symlinks are still refused.
fn walk_unlimited(dir: &Path) -> Result<Vec<FileEntry>, CliError> {
    registry::list_files(dir)?
        .into_iter()
        .map(|rel| {
            let path = dir.join(&rel);
            let bytes = std::fs::read(&path).map_err(|e| {
                CliError::refused(format!("cannot read: {e}")).at(path.display().to_string())
            })?;
            Ok(FileEntry {
                path: rel,
                sha256: registry::sha256_hex(&bytes),
            })
        })
        .collect()
}

fn diff_files(old: &[FileEntry], new: &[FileEntry]) -> Vec<FileChange> {
    let mut out = Vec::new();
    for n in new {
        match old.iter().find(|o| o.path == n.path) {
            None => out.push(FileChange {
                path: n.path.clone(),
                change: "added",
            }),
            Some(o) if o.sha256 != n.sha256 => out.push(FileChange {
                path: n.path.clone(),
                change: "changed",
            }),
            Some(_) => {}
        }
    }
    for o in old {
        if !new.iter().any(|n| n.path == o.path) {
            out.push(FileChange {
                path: o.path.clone(),
                change: "removed",
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// `create_dir_all` where the folders at or below `private` that it makes get mode 0700, like
/// the shell's writer, and any other missing parent (say `~/.config/omarchy`) gets the default
/// mode, as with `mkdir -p`.
fn private_dirs(dir: &Path, private: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut missing: Vec<&Path> = dir.ancestors().take_while(|d| !d.exists()).collect();
    missing.reverse();
    for d in missing {
        let mut b = std::fs::DirBuilder::new();
        if d.starts_with(private) {
            b.mode(0o700);
        }
        match b.create(d) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
            // Something is there that `exists` did not count as a folder: a dangling link.
            Err(_) if !d.is_dir() => {
                return Err(std::io::Error::other(format!(
                    "{} is not a folder (a dangling link?)",
                    d.display()
                )))
            }
            _ => {}
        }
    }
    Ok(())
}

/// The folders that belong to gato: the blocks folder and, when it sits in a `gato` config
/// folder, that folder too.
fn private_root(blocks: &Path) -> &Path {
    match blocks.parent() {
        Some(p) if p.file_name().is_some_and(|n| n == "gato") => p,
        _ => blocks,
    }
}

/// Copy the item into `stage` (the possibly renamed block.json written from `block_json`), then
/// write the provenance with the hashes of what was copied. Returns those hashes.
fn stage_files(
    item_dir: &Path,
    item: &Item,
    stage: &Path,
    block_json: &str,
    block_json_renamed: bool,
    source: &Provenance,
    private: &Path,
) -> Result<Vec<FileEntry>, CliError> {
    let fail = |what: &str, e: std::io::Error| {
        CliError::refused(format!("{what}: {e}")).at(stage.display().to_string())
    };
    private_dirs(stage, private).map_err(|e| fail("cannot create", e))?;
    for f in &item.files {
        let from = item_dir.join(&f.path);
        let to = stage.join(&f.path);
        if let Some(parent) = to.parent() {
            private_dirs(parent, private).map_err(|e| fail("cannot create", e))?;
        }
        std::fs::copy(&from, &to).map_err(|e| fail("cannot copy", e))?;
        if f.path == "block.json" {
            std::fs::write(&to, block_json).map_err(|e| fail("cannot write", e))?;
        }
    }
    let files = registry::hash_dir(stage)?;
    // What landed in the stage must be what was verified (a file changed between the check and
    // the copy is caught here). A renamed block.json is ours, so it is checked against its text.
    let renamed = block_json_renamed;
    let matches = files.len() == item.files.len()
        && item.files.iter().all(|f| {
            let want = if f.path == "block.json" && renamed {
                registry::sha256_hex(block_json.as_bytes())
            } else {
                f.sha256.clone()
            };
            files.iter().any(|g| g.path == f.path && g.sha256 == want)
        });
    if !matches {
        return Err(CliError::refused(
            "the copied files do not match the index (did they change while installing?)",
        )
        .at(stage.display().to_string()));
    }
    let record = SourceRecord {
        source: source.source.clone(),
        sha: source.sha.clone(),
        files: files.clone(),
    };
    let mut text = serde_json::to_string_pretty(&record).unwrap_or_default();
    text.push('\n');
    std::fs::write(stage.join(SOURCE_FILE), text).map_err(|e| fail("cannot write", e))?;
    Ok(files)
}

/// Put `stage` at `target`, moving an existing copy aside first and putting it back if the move
/// fails.
fn swap(stage: &Path, target: &Path, name: &str, replace: bool) -> Result<(), CliError> {
    let shown = target.display().to_string();
    let fail = |e: std::io::Error| CliError::refused(format!("cannot install: {e}")).at(&shown);
    if !replace {
        return std::fs::rename(stage, target).map_err(fail);
    }
    let blocks = target.parent().unwrap_or(Path::new("."));
    let aside = blocks.join(format!(".{name}.old-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::rename(target, &aside).map_err(fail)?;
    if let Err(e) = std::fs::rename(stage, target) {
        let _ = std::fs::rename(&aside, target);
        return Err(fail(e));
    }
    let _ = std::fs::remove_dir_all(&aside);
    Ok(())
}

/// `gato add <item> [--as name] [--force]`, or `gato add owner/repo#item[@sha] [--yes]` (see
/// [`remote`]).
pub fn run_add(ctx: &Ctx, mut args: Args) -> Result<(), CliError> {
    let as_name = args.value("--as")?;
    let reg = args.value("--registry")?;
    let force = args.flag("--force");
    let yes = args.flag("--yes");
    let rest = args.finish()?;
    let [spec] = rest.as_slice() else {
        return Err(CliError::usage(
            "usage: gato add <item> | <owner/repo#item[@sha]> [--as <name>] [--force] [--yes]",
        ));
    };
    if let Some(n) = &as_name {
        if !block::valid_name(n) {
            return Err(CliError::usage(format!(
                "'{n}' is not a block name (use a-z, 0-9 and -)"
            )));
        }
    }
    if spec.contains(['/', '#', '@']) {
        return remote::add(ctx, spec, as_name.as_deref(), force, yes);
    }
    if !block::valid_name(spec) {
        return Err(CliError::usage(format!(
            "'{spec}' is not a block name (use a-z, 0-9 and -), nor owner/repo#item"
        )));
    }
    let dir = reg.map_or_else(registry::first_party_dir, PathBuf::from);
    let index = registry::load(&dir)?;
    let Some(item) = index.find(spec) else {
        return Err(CliError::not_found(format!(
            "no item '{spec}' in the registry (try gato search)"
        ))
        .at(dir.display().to_string()));
    };
    // The entry is checked before its name or paths are joined onto anything.
    check_index_entry(item)?;
    let item_dir = dir.join(&item.name);
    verify_source(&item_dir, item)?;
    let (def, _) = registry::parse_item_block(&item_dir)?;
    let report = install_as(
        &item_dir,
        item,
        &ctx.blocks,
        Provenance {
            source: "first-party".into(),
            sha: None,
        },
        force,
        as_name.as_deref(),
    )?;
    emit_report(ctx, &report, &def, serde_json::Map::new());
    Ok(())
}

/// Print what an install did: the JSON report (with `extra` keys added) or the human lines.
pub(crate) fn emit_report(
    ctx: &Ctx,
    report: &InstallReport,
    def: &block::BlockDef,
    extra: serde_json::Map<String, Value>,
) {
    let missing = browse::missing_programs(&report.requires);
    let mut doc = json!({
        "ok": true,
        "name": report.name,
        "path": report.dir.display().to_string(),
        "replaced": report.replaced,
        "changes": report.changes.iter().map(|c| json!({"path": c.path, "change": c.change})).collect::<Vec<_>>(),
        "source_updated": report.source_updated,
        "requires": report.requires,
        "missing_programs": missing,
        "example": browse::example(&report.name, def),
    });
    if let Value::Object(m) = &mut doc {
        m.extend(extra);
    }
    if emit_json(ctx, &doc) {
        return;
    }
    if report.source_updated {
        println!(
            "{} is unchanged; recorded its new source in {}",
            clean(&report.name),
            clean(&report.dir.join(SOURCE_FILE).display().to_string())
        );
    } else if report.replaced && report.changes.is_empty() {
        println!("{} is already up to date", clean(&report.name));
    } else if report.replaced {
        println!(
            "updated {} in {}",
            clean(&report.name),
            clean(&report.dir.display().to_string())
        );
        for c in &report.changes {
            println!("  {:<8} {}", c.change, clean(&c.path));
        }
    } else {
        println!(
            "installed {} ({} files) in {}",
            clean(&report.name),
            report.files.len(),
            clean(&report.dir.display().to_string())
        );
    }
    for prog in &missing {
        println!(
            "warn  {} needs '{}', which is not on PATH",
            clean(&report.name),
            clean(prog)
        );
    }
    println!("next: {}", clean(&browse::example(&report.name, def)));
}

/// `gato remove <name> [--force]`.
pub fn run_remove(ctx: &Ctx, mut args: Args) -> Result<(), CliError> {
    let force = args.flag("--force");
    let rest = args.finish()?;
    let [name] = rest.as_slice() else {
        return Err(CliError::usage("usage: gato remove <name> [--force]"));
    };
    let dir = remove(name, &ctx.blocks, &ctx.config, force)?;
    if !emit_json(
        ctx,
        &json!({"ok": true, "name": name, "path": dir.display().to_string()}),
    ) {
        println!("removed {name} ({})", dir.display());
    }
    Ok(())
}

/// Delete `blocks/<name>`. Refuses (3) while `config` (deck.json) has a control using it, unless
/// `force`. Never writes deck.json.
pub fn remove(name: &str, blocks: &Path, config: &Path, force: bool) -> Result<PathBuf, CliError> {
    if !block::valid_name(name) {
        return Err(CliError::usage(format!(
            "'{name}' is not a block name (use a-z, 0-9 and -)"
        )));
    }
    let target = blocks.join(name);
    let shown = target.display().to_string();
    match std::fs::symlink_metadata(&target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(
                CliError::not_found(format!("no block named '{name}' is installed")).at(shown),
            )
        }
        Err(e) => return Err(CliError::refused(format!("cannot read: {e}")).at(shown)),
        Ok(m) if !m.is_dir() => {
            return Err(
                CliError::refused("is not a folder (a symlink or a file); not touching it")
                    .at(shown),
            )
        }
        Ok(_) => {}
    }
    if !force {
        let uses = match std::fs::symlink_metadata(config) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                return Err(CliError::refused(format!(
                    "cannot read deck.json to see whether '{name}' is used ({e}); use --force to remove anyway"
                ))
                .at(config.display().to_string()))
            }
            Ok(_) => {
                let locked = deckfile::Locked::open(config).map_err(|e| {
                    CliError::refused(format!(
                        "cannot check whether '{name}' is used: {}; use --force to remove anyway",
                        e.message
                    ))
                    .at(config.display().to_string())
                })?;
                let mut found = Vec::new();
                find_uses(locked.doc(), name, "", &mut found);
                found
            }
        };
        if !uses.is_empty() {
            return Err(CliError::refused(format!(
                "'{name}' is used by {}; unset them first, or use --force",
                uses.join(", ")
            ))
            .at(config.display().to_string()));
        }
    }
    std::fs::remove_dir_all(&target)
        .map_err(|e| CliError::refused(format!("cannot remove: {e}")).at(shown))?;
    Ok(target)
}

/// JSON pointers of every control under `decks` whose `use` is `name`.
fn find_uses(v: &Value, name: &str, at: &str, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            if at.starts_with("/decks/") && m.get("use").and_then(Value::as_str) == Some(name) {
                out.push(at.to_string());
            }
            for (k, child) in m {
                let k = k.replace('~', "~0").replace('/', "~1");
                find_uses(child, name, &format!("{at}/{k}"), out);
            }
        }
        Value::Array(a) => {
            for (i, child) in a.iter().enumerate() {
                find_uses(child, name, &format!("{at}/{i}"), out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod private_dirs_tests {
    use super::*;

    #[test]
    fn a_dangling_symlink_in_the_path_is_a_clear_error() {
        let tmp = std::env::temp_dir().join(format!("gato-pd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::os::unix::fs::symlink(tmp.join("nowhere"), tmp.join("omarchy")).unwrap();
        let err = private_dirs(&tmp.join("omarchy/gato/blocks"), &tmp.join("omarchy/gato"))
            .expect_err("a dangling link is not a folder");
        let text = err.to_string();
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(
            text.contains("omarchy") && text.contains("not a folder"),
            "{text}"
        );
    }
}
