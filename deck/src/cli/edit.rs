//! `gato set`, `gato unset` and `gato page ...`: edits of deck.json through [`deckfile`].

use super::args::{parse_control_ref, Args, ControlRef};
use super::daemon_client;
use super::deckfile::{self, obj_mut, set_key, Locked, Plan};
use super::out::{clean, json_text, CliError};
use super::{emit_json, Ctx};
use crate::block::{BlockStore, ControlKind, InputKind};
use crate::model::{kind_from_name, kind_name, Layout};
use elgato_streamdeck::info::Kind;
use serde_json::{json, Map, Value};

/// Options every edit command takes.
pub(super) struct Common {
    pub(super) page: Option<String>,
    pub(super) deck: Option<String>,
    pub(super) model: Option<Kind>,
    dry_run: bool,
    force: bool,
}

impl Common {
    /// The first edit-only option given (`--page`, `--dry-run`, `--force`), for commands that
    /// have no use for them and must not silently ignore them.
    pub(super) fn edit_only_option(&self) -> Option<&'static str> {
        if self.page.is_some() {
            Some("--page")
        } else if self.dry_run {
            Some("--dry-run")
        } else if self.force {
            Some("--force")
        } else {
            None
        }
    }

    pub(super) fn take(args: &mut Args) -> Result<Common, CliError> {
        let model = match args.value("--model")? {
            Some(m) => Some(kind_from_name(&m).ok_or_else(|| {
                CliError::usage(format!(
                    "unknown model '{m}' (one of {})",
                    crate::model::KINDS
                        .iter()
                        .map(|(n, _)| *n)
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?),
            None => None,
        };
        Ok(Common {
            page: args.value("--page")?,
            deck: args.value("--deck")?,
            model,
            dry_run: args.flag("--dry-run"),
            force: args.flag("--force"),
        })
    }
}

/// The deck an edit is about: its serial, whether deck.json has it, and its model if known.
pub(super) struct DeckSel {
    pub(super) serial: String,
    exists: bool,
    pub(super) kind: Option<Kind>,
}

/// Which deck: `--deck` (serial or name), else the only deck in deck.json, else the only deck
/// the running daemon knows. Its model (ruling R2): the deck entry's `model`, else the daemon's
/// `devices` kind for that serial, else `--model`.
pub(super) fn select_deck(doc: &Value, c: &Common, ctx: &Ctx) -> Result<DeckSel, CliError> {
    let decks = doc["decks"].as_object().cloned().unwrap_or_default();
    let mut devices: Option<Option<Vec<Value>>> = None;
    let mut daemon_devices = || {
        devices
            .get_or_insert_with(|| daemon_client::devices(&ctx.socket))
            .clone()
    };
    let serial = match &c.deck {
        Some(d) if decks.contains_key(d) => d.clone(),
        Some(d) => {
            let named: Vec<&String> = decks
                .iter()
                .filter(|(_, v)| v["name"].as_str() == Some(d))
                .map(|(s, _)| s)
                .collect();
            match named.as_slice() {
                [one] => (*one).clone(),
                [] => d.clone(),
                many => {
                    return Err(CliError::usage(format!(
                        "several decks are named '{d}' ({}); pass a serial",
                        join(many)
                    )))
                }
            }
        }
        None if decks.len() == 1 => decks.keys().next().cloned().unwrap_or_default(),
        None if decks.len() > 1 => {
            return Err(CliError::usage(format!(
                "deck.json has several decks ({}); pass --deck <serial|name>",
                join(&decks.keys().collect::<Vec<_>>())
            )))
        }
        None => match daemon_devices().as_deref() {
            Some([one]) => one["serial"].as_str().unwrap_or_default().to_string(),
            Some([]) | None => {
                return Err(CliError::usage(
                    "no deck in deck.json and no running daemon to ask; pass --deck <serial> --model <kind>",
                ))
            }
            Some(many) => {
                let serials: Vec<&str> =
                    many.iter().filter_map(|d| d["serial"].as_str()).collect();
                return Err(CliError::usage(format!(
                    "the daemon knows several decks ({}); pass --deck <serial>",
                    serials.join(", ")
                )));
            }
        },
    };
    if serial.is_empty() {
        return Err(CliError::usage("empty deck serial"));
    }
    let exists = decks.contains_key(&serial);
    let file_kind = decks
        .get(&serial)
        .and_then(|d| d["model"].as_str())
        .and_then(kind_from_name);
    if let (Some(f), Some(m)) = (file_kind, c.model) {
        if f != m {
            return Err(CliError::usage(format!(
                "deck {serial} is a {} in deck.json, not a {}",
                kind_name(f),
                kind_name(m)
            )));
        }
    }
    let kind = file_kind
        .or_else(|| {
            daemon_devices().and_then(|list| {
                list.iter()
                    .find(|d| d["serial"].as_str() == Some(&serial))
                    .and_then(|d| d["kind"].as_str())
                    .and_then(kind_from_name)
            })
        })
        .or(c.model);
    Ok(DeckSel {
        serial,
        exists,
        kind,
    })
}

fn join<S: AsRef<str>>(v: &[S]) -> String {
    v.iter().map(|s| s.as_ref()).collect::<Vec<_>>().join(", ")
}

pub(super) fn need_kind(sel: &DeckSel) -> Result<Kind, CliError> {
    sel.kind.ok_or_else(|| {
        CliError::usage(format!(
            "cannot tell which model deck {} is (no 'model' in deck.json, no running daemon that knows it); pass --model <kind>, e.g. --model Mk2",
            sel.serial
        ))
    })
}

fn empty_page(name: &str) -> Value {
    json!({"name": name, "keys": {}, "dials": {}, "strip": {}, "pedals": {}})
}

/// The deck entry the editor would create (`emptyDeck` in DeckModel.js).
fn empty_deck(kind: Kind) -> Value {
    json!({
        "name": "Stream Deck",
        "brightness": 70,
        "sleepAfterMin": 0,
        "model": kind_name(kind),
        "pages": [empty_page("Home")]
    })
}

/// The deck's entry in `doc`, created (when `create` has a model) if missing.
fn deck_mut<'a>(
    doc: &'a mut Value,
    serial: &str,
    create: Option<Kind>,
) -> Result<&'a mut Map<String, Value>, CliError> {
    let root = obj_mut(doc)?;
    if !root.get("decks").is_some_and(Value::is_object) {
        set_key(root, "decks", json!({}));
    }
    let decks = obj_mut(root.get_mut("decks").expect("decks was just set"))?;
    if !decks.contains_key(serial) {
        match create {
            Some(kind) => set_key(decks, serial, empty_deck(kind)),
            None => {
                return Err(CliError::not_found(format!(
                    "no deck '{serial}' in deck.json"
                )))
            }
        }
    }
    obj_mut(decks.get_mut(serial).expect("deck exists"))
}

fn pages_of(deck: &mut Map<String, Value>) -> Result<&mut Vec<Value>, CliError> {
    if !deck.get("pages").is_some_and(Value::is_array) {
        set_key(deck, "pages", json!([]));
    }
    deck.get_mut("pages")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| CliError::invalid("deck.json: 'pages' is not a list"))
}

/// Find a page by index or name.
pub(super) fn page_index(pages: &[Value], serial: &str, sel: &str) -> Result<usize, CliError> {
    if let Ok(i) = sel.parse::<usize>() {
        if i < pages.len() {
            return Ok(i);
        }
    }
    let named: Vec<usize> = (0..pages.len())
        .filter(|&i| pages[i]["name"].as_str() == Some(sel))
        .collect();
    match named.as_slice() {
        [i] => Ok(*i),
        [] => {
            let list: Vec<String> = pages
                .iter()
                .enumerate()
                .map(|(i, p)| match p["name"].as_str() {
                    Some(n) => format!("{i} {n}"),
                    None => i.to_string(),
                })
                .collect();
            Err(CliError::not_found(format!(
                "no page '{sel}' on deck {serial} (pages: {})",
                list.join(", ")
            )))
        }
        _ => Err(CliError::usage(format!(
            "several pages on deck {serial} are named '{sel}'; use its index"
        ))),
    }
}

fn section(kind: ControlKind) -> &'static str {
    match kind {
        ControlKind::Key => "keys",
        ControlKind::Dial => "dials",
        ControlKind::Strip => "strip",
        ControlKind::Pedal => "pedals",
    }
}

/// The control map a ref lives in, created if missing. `--page` (default the first page; a
/// deck with no pages gets a "Home" page when `create` is set).
fn control_map<'a>(
    doc: &'a mut Value,
    sel: &DeckSel,
    page: Option<&str>,
    cref: ControlRef,
    create: bool,
) -> Result<&'a mut Map<String, Value>, CliError> {
    let deck = deck_mut(doc, &sel.serial, if create { sel.kind } else { None })?;
    let pages = pages_of(deck)?;
    let p = match page {
        Some(s) => page_index(pages, &sel.serial, s)?,
        None if pages.is_empty() && create => {
            pages.push(empty_page("Home"));
            0
        }
        None if pages.is_empty() => {
            return Err(CliError::not_found(format!(
                "deck {} has no pages",
                sel.serial
            )))
        }
        None => 0,
    };
    let page = obj_mut(&mut pages[p])?;
    let name = section(cref.kind);
    if !page.get(name).is_some_and(Value::is_object) {
        set_key(page, name, json!({}));
    }
    obj_mut(page.get_mut(name).expect("section was just set"))
}

/// The page index an edit lands on, for the summary.
fn page_label(doc: &Value, sel: &DeckSel, page: Option<&str>) -> String {
    let pages = doc["decks"][&sel.serial]["pages"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    match page {
        Some(s) => match page_index(&pages, &sel.serial, s) {
            Ok(i) => i.to_string(),
            Err(_) => s.to_string(),
        },
        None => "0".into(),
    }
}

pub(super) fn parse_ref(s: &str, sel: &DeckSel) -> Result<ControlRef, CliError> {
    let kind = need_kind(sel)?;
    parse_control_ref(s, &Layout::of(kind)).map_err(|mut e| {
        e.message = format!(
            "{} (deck {} is a {})",
            e.message,
            sel.serial,
            kind_name(kind)
        );
        e
    })
}

/// Turn a `--with` value into the input's JSON type. Anything that does not parse stays a
/// string, so `check_inputs` reports it with the daemon's own message.
pub(super) fn coerce(kind: Option<InputKind>, raw: &str) -> Value {
    match kind {
        Some(InputKind::Number) => match serde_json::from_str::<Value>(raw.trim()) {
            Ok(v @ Value::Number(_)) => v,
            _ => json!(raw),
        },
        Some(InputKind::Bool) => match raw {
            "true" => json!(true),
            "false" => json!(false),
            _ => json!(raw),
        },
        _ => json!(raw),
    }
}

/// `--with key=value` items as block inputs, each coerced to the input's declared type.
pub(super) fn parse_with(
    def: Option<&crate::block::BlockDef>,
    items: &[String],
) -> Result<Map<String, Value>, CliError> {
    let mut inputs = Map::new();
    for item in items {
        let (k, v) = item
            .split_once('=')
            .ok_or_else(|| CliError::usage(format!("--with needs key=value, got '{item}'")))?;
        let kind = def.and_then(|d| d.inputs.get(k)).map(|spec| spec.kind);
        inputs.insert(k.to_string(), coerce(kind, v));
    }
    Ok(inputs)
}

fn parse_on(items: Vec<String>) -> Result<Map<String, Value>, CliError> {
    let mut on = Map::new();
    for item in items {
        let bad = || {
            CliError::usage(format!(
                "--on needs <gesture>=<action JSON object>, got '{item}'"
            ))
        };
        let (gesture, action) = item.split_once('=').ok_or_else(bad)?;
        let action: Value = serde_json::from_str(action).map_err(|_| bad())?;
        if !action.is_object() || gesture.is_empty() {
            return Err(bad());
        }
        on.insert(gesture.to_string(), action);
    }
    Ok(on)
}

pub fn run_set(ctx: &Ctx, mut args: Args) -> Result<(), CliError> {
    let c = Common::take(&mut args)?;
    let with = args.values("--with")?;
    let on = parse_on(args.values("--on")?)?;
    let label = args.value("--label")?;
    let run = args.value("--run")?;
    let rest = args.finish()?;
    let (cref_text, block) = match rest.as_slice() {
        [r] => (r.clone(), None),
        [r, b] => (r.clone(), Some(b.clone())),
        _ => {
            return Err(CliError::usage(
                "usage: gato set <control> <block> [--with k=v]... | gato set <control> --label <text> --run <command>",
            ))
        }
    };
    if block.is_some() && run.is_some() {
        return Err(CliError::usage(
            "--run is for inline controls; a block brings its own actions (use --on to override one)",
        ));
    }
    if block.is_none() && !with.is_empty() {
        return Err(CliError::usage(
            "--with needs a block: gato set <control> <block> --with k=v",
        ));
    }
    if block.is_none() && label.is_none() && run.is_none() && on.is_empty() {
        return Err(CliError::usage(
            "nothing to set: name a block, or give --label and/or --run",
        ));
    }
    let locked = Locked::open(&ctx.config)?;
    let sel = select_deck(locked.doc(), &c, ctx)?;
    let cref = parse_ref(&cref_text, &sel)?;
    if label.is_some() && cref.kind == ControlKind::Pedal {
        return Err(CliError::usage("pedals have no label"));
    }
    let mut node = Map::new();
    let what = match &block {
        Some(b) => {
            let store = BlockStore::load(&ctx.blocks);
            if !store.names().contains(b) {
                return Err(CliError::not_found(format!(
                    "block '{b}' is not installed; run `gato add {b}` first (gato search lists blocks)"
                )));
            }
            let def = store.get(b).ok();
            let inputs = parse_with(def, &with)?;
            node.insert("use".into(), json!(b));
            if !inputs.is_empty() {
                node.insert("with".into(), Value::Object(inputs));
            }
            if let Some(l) = &label {
                node.insert("label".into(), json!(l));
            }
            b.clone()
        }
        None => {
            if let Some(l) = &label {
                node.insert("label".into(), json!(l));
            }
            if let Some(r) = &run {
                let field = match cref.kind {
                    ControlKind::Key => "action",
                    ControlKind::Dial | ControlKind::Pedal => "press",
                    ControlKind::Strip => return Err(CliError::usage(
                        "a strip segment has no inline action; use a block or --on tap=<action>",
                    )),
                };
                node.insert(field.into(), json!({"type": "command", "run": r}));
            }
            match (&label, &run) {
                (Some(l), Some(r)) => format!("\"{l}\" runs {r}"),
                (Some(l), None) => format!("\"{l}\""),
                (None, Some(r)) => format!("runs {r}"),
                (None, None) => "overrides only".into(),
            }
        }
    };
    if !on.is_empty() {
        node.insert("on".into(), Value::Object(on));
    }
    let node = Value::Object(node);
    let page = c.page.clone();
    let summary = format!(
        "set {} on {} page {}: {what}",
        cref.label(),
        sel.serial,
        page_label(locked.doc(), &sel, page.as_deref())
    );
    let edit = |doc: &mut Value| {
        let map = control_map(doc, &sel, page.as_deref(), cref, true)?;
        set_key(map, &cref.index.to_string(), node.clone());
        Ok(())
    };
    finish(ctx, &c, locked, &edit, summary)
}

pub fn run_unset(ctx: &Ctx, mut args: Args) -> Result<(), CliError> {
    let c = Common::take(&mut args)?;
    let rest = args.finish()?;
    let [cref_text] = rest.as_slice() else {
        return Err(CliError::usage("usage: gato unset <control>"));
    };
    let locked = Locked::open(&ctx.config)?;
    let sel = select_deck(locked.doc(), &c, ctx)?;
    let cref = parse_ref(cref_text, &sel)?;
    let page = c.page.clone();
    let summary = format!(
        "cleared {} on {} page {}",
        cref.label(),
        sel.serial,
        page_label(locked.doc(), &sel, page.as_deref())
    );
    let edit = |doc: &mut Value| {
        let deck = doc["decks"][&sel.serial].clone();
        if deck.is_null() {
            return Err(CliError::not_found(format!(
                "no deck '{}' in deck.json",
                sel.serial
            )));
        }
        let name = section(cref.kind);
        let idx = cref.index.to_string();
        let pages = deck["pages"].as_array().cloned().unwrap_or_default();
        let p = match page.as_deref() {
            Some(s) => page_index(&pages, &sel.serial, s)?,
            None if pages.is_empty() => return Ok(()),
            None => 0,
        };
        if pages[p][name].get(&idx).is_none() {
            return Ok(());
        }
        let map = control_map(doc, &sel, page.as_deref(), cref, false)?;
        map.shift_remove(&idx);
        Ok(())
    };
    finish(ctx, &c, locked, &edit, summary)
}

/// `"Firefox, code"`-style classes: trimmed, lowercase, no repeats (DeckModel.js `parseApps`).
fn parse_apps(items: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in items.join(",").split(',') {
        let app = part.trim().to_lowercase();
        if !app.is_empty() && !out.contains(&app) {
            out.push(app);
        }
    }
    out
}

/// Move integer page targets with `map`, in every action of every control (top level, `on`
/// overrides and nested `toggle`/`sequence` steps).
fn remap_targets(pages: &mut [Value], map: &dyn Fn(i64) -> i64) {
    fn fix(a: &mut Value, map: &dyn Fn(i64) -> i64) {
        let Some(o) = a.as_object_mut() else { return };
        if o.get("type").and_then(Value::as_str) == Some("page") {
            if let Some(to) = o.get("to").and_then(Value::as_i64) {
                o.insert("to".into(), json!(map(to)));
            }
        }
        for f in ["then", "else"] {
            if let Some(x) = o.get_mut(f) {
                fix(x, map);
            }
        }
        if let Some(steps) = o.get_mut("steps").and_then(Value::as_array_mut) {
            steps.iter_mut().for_each(|s| fix(s, map));
        }
    }
    for page in pages.iter_mut() {
        for s in deckfile::SECTIONS {
            let Some(m) = page.get_mut(*s).and_then(Value::as_object_mut) else {
                continue;
            };
            for node in m.values_mut() {
                for f in ["action", "cw", "ccw", "press", "release"] {
                    if let Some(a) = node.get_mut(f) {
                        fix(a, map);
                    }
                }
                if let Some(on) = node.get_mut("on").and_then(Value::as_object_mut) {
                    on.values_mut().for_each(|a| fix(a, map));
                }
            }
        }
    }
}

/// Remove page `p` (the caller keeps at least one page). Like the editor's `deletePage`: targets
/// of the removed page move to the page now at its place (the one before when it was last);
/// later pages shift down. Pinned with the editor by tests/fixtures/deck-v2/page-remove-remap.json.
fn remove_page(pages: &mut Vec<Value>, p: usize) {
    let count = pages.len() as i64;
    let pi = p as i64;
    remap_targets(pages, &|i| {
        if i == pi {
            pi.min(count - 2)
        } else if i > pi {
            i - 1
        } else {
            i
        }
    });
    pages.remove(p);
}

pub fn run_page(ctx: &Ctx, mut args: Args) -> Result<(), CliError> {
    let c = Common::take(&mut args)?;
    let rest = args.finish()?;
    let usage = || {
        CliError::usage(
            "usage: gato page add <name> | rename <page> <name> | apps <page> [class]... | remove <page>",
        )
    };
    let (sub, rest) = rest.split_first().ok_or_else(usage)?;
    let locked = Locked::open(&ctx.config)?;
    let sel = select_deck(locked.doc(), &c, ctx)?;
    let serial = sel.serial.clone();
    match (sub.as_str(), rest) {
        ("add", [name]) => {
            if !sel.exists {
                need_kind(&sel)?;
            }
            let name = name.clone();
            let summary = format!("added page \"{name}\" to {serial}");
            let edit = |doc: &mut Value| {
                let deck = deck_mut(doc, &serial, sel.kind)?;
                let pages = pages_of(deck)?;
                if pages.iter().any(|p| p["name"].as_str() == Some(&name)) {
                    return Err(CliError::refused(format!(
                        "deck {serial} already has a page named '{name}'"
                    )));
                }
                pages.push(empty_page(&name));
                Ok(())
            };
            finish(ctx, &c, locked, &edit, summary)
        }
        ("rename", [page, name]) => {
            let (page, name) = (page.clone(), name.clone());
            let summary = format!("renamed page {page} of {serial} to \"{name}\"");
            let edit = |doc: &mut Value| {
                let pages = pages_of(deck_mut(doc, &serial, None)?)?;
                let p = page_index(pages, &serial, &page)?;
                if (0..pages.len()).any(|i| i != p && pages[i]["name"].as_str() == Some(&name)) {
                    return Err(CliError::refused(format!(
                        "deck {serial} already has a page named '{name}'"
                    )));
                }
                set_key(obj_mut(&mut pages[p])?, "name", json!(name));
                Ok(())
            };
            finish(ctx, &c, locked, &edit, summary)
        }
        ("apps", [page, classes @ ..]) => {
            let page = page.clone();
            let apps = parse_apps(classes);
            let summary = if apps.is_empty() {
                format!("page {page} of {serial} no longer follows any app")
            } else {
                format!("page {page} of {serial} shows for: {}", apps.join(", "))
            };
            let edit = |doc: &mut Value| {
                let pages = pages_of(deck_mut(doc, &serial, None)?)?;
                let p = page_index(pages, &serial, &page)?;
                let po = obj_mut(&mut pages[p])?;
                if apps.is_empty() {
                    po.shift_remove("apps");
                } else {
                    set_key(po, "apps", json!(apps));
                }
                Ok(())
            };
            let pages = locked.doc()["decks"][&serial]["pages"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let mut notes = Vec::new();
            if let Ok(p) = page_index(&pages, &serial, &page) {
                for (i, other) in pages.iter().enumerate().filter(|(i, _)| *i != p) {
                    for a in other["apps"].as_array().into_iter().flatten() {
                        if let Some(a) = a.as_str().filter(|a| apps.iter().any(|x| x == a)) {
                            notes.push(format!(
                                "page {i} also lists '{a}'; the daemon follows the first page that lists a class"
                            ));
                        }
                    }
                }
            }
            finish_with(ctx, &c, locked, &edit, summary, notes)
        }
        ("remove", [page]) => {
            let page = page.clone();
            let summary = format!("removed page {page} from {serial}");
            let edit = |doc: &mut Value| {
                let pages = pages_of(deck_mut(doc, &serial, None)?)?;
                let p = page_index(pages, &serial, &page)?;
                let count = pages.len() as i64;
                if count <= 1 {
                    return Err(CliError::refused(format!(
                        "page '{page}' is the last page of deck {serial}; a deck keeps at least one page"
                    )));
                }
                remove_page(pages, p);
                Ok(())
            };
            finish(ctx, &c, locked, &edit, summary)
        }
        _ => Err(usage()),
    }
}

fn finish(
    ctx: &Ctx,
    c: &Common,
    locked: Locked,
    edit: &deckfile::Edit,
    summary: String,
) -> Result<(), CliError> {
    finish_with(ctx, c, locked, edit, summary, Vec::new())
}

/// Plan, check the daemon can load the result, write (unless `--dry-run`) and report.
fn finish_with(
    ctx: &Ctx,
    c: &Common,
    locked: Locked,
    edit: &deckfile::Edit,
    summary: String,
    mut warnings: Vec<String>,
) -> Result<(), CliError> {
    let plan = locked.plan(edit, &ctx.blocks)?;
    warnings.extend(plan.warnings.iter().cloned());
    if plan.changed && !c.dry_run && plan.version() >= 2 {
        match daemon_client::hello(&ctx.socket) {
            Some(h) if !daemon_client::has_cap(&h, "v2") && !c.force => {
                return Err(CliError::refused(
                    "the running gato-deck daemon cannot load a version 2 deck.json (no 'v2' in its hello); update it, or pass --force to write anyway",
                )
                .at(ctx.config.display().to_string()));
            }
            Some(_) => {}
            None => warnings.push(
                "no gato-deck daemon answered, so nobody confirmed it can load a version 2 deck.json; written anyway".into(),
            ),
        }
    }
    if !c.dry_run {
        locked.write(&plan)?;
    }
    drop(locked);
    report(ctx, c, &plan, &summary, &warnings);
    Ok(())
}

fn report(ctx: &Ctx, c: &Common, plan: &Plan, summary: &str, warnings: &[String]) {
    let upgraded = plan.upgraded && plan.before_text.is_some();
    let doc = json!({
        "ok": true,
        "summary": if plan.changed { summary } else { "nothing to change" },
        "changed": plan.changed,
        "written": plan.changed && !c.dry_run,
        "dryRun": c.dry_run,
        "upgraded": upgraded,
        "escaped": plan.escaped,
        "changes": plan.changes.iter().map(|ch| ch.to_json()).collect::<Vec<_>>(),
        "warnings": warnings,
    });
    if emit_json(ctx, &doc) {
        return;
    }
    for w in warnings {
        eprintln!("gato: warning: {}", clean(w));
    }
    if !plan.changed {
        println!("nothing to change");
        return;
    }
    if upgraded {
        println!("{}", deckfile::UPGRADE_MESSAGE);
        if plan.escaped > 0 {
            println!(
                "  {} v1 command(s) had '{{' doubled to '{{{{' so they mean the same in version 2",
                plan.escaped
            );
        }
    }
    println!("{}", clean(summary));
    let compact = |v: &Option<Value>| v.as_ref().map(json_text);
    for ch in &plan.changes {
        if let Some(b) = compact(&ch.before) {
            println!("- {}: {b}", clean(&ch.path));
        }
        if let Some(a) = compact(&ch.after) {
            println!("+ {}: {a}", clean(&ch.path));
        }
    }
    if c.dry_run {
        println!("dry run: nothing written");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_are_trimmed_lowercased_and_unique() {
        let v = |s: &[&str]| parse_apps(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(v(&["Firefox, code", " firefox", ""]), ["firefox", "code"]);
        assert!(v(&[]).is_empty());
    }

    #[test]
    fn with_values_take_the_input_type() {
        assert_eq!(coerce(Some(InputKind::Number), "5"), json!(5));
        assert_eq!(coerce(Some(InputKind::Number), "-2.5"), json!(-2.5));
        assert_eq!(coerce(Some(InputKind::Number), "five"), json!("five"));
        assert_eq!(coerce(Some(InputKind::Bool), "true"), json!(true));
        assert_eq!(coerce(Some(InputKind::Bool), "yes"), json!("yes"));
        assert_eq!(coerce(Some(InputKind::String), "5"), json!("5"));
        assert_eq!(coerce(None, "5"), json!("5"));
    }

    #[test]
    fn page_targets_move_everywhere() {
        let mut pages = vec![json!({"keys": {"0": {
            "action": {"type": "page", "to": 2},
            "on": {"hold": {"type": "toggle", "if": "x", "then": {"type": "page", "to": 3},
                            "else": {"type": "sequence", "steps": [{"type": "page", "to": "next"}]}}}
        }}, "pedals": {"0": {"press": {"type": "page", "to": 1}}}})];
        remap_targets(&mut pages, &|i| i * 10);
        assert_eq!(pages[0]["keys"]["0"]["action"]["to"], 20);
        assert_eq!(pages[0]["keys"]["0"]["on"]["hold"]["then"]["to"], 30);
        assert_eq!(
            pages[0]["keys"]["0"]["on"]["hold"]["else"]["steps"][0]["to"],
            "next"
        );
        assert_eq!(pages[0]["pedals"]["0"]["press"]["to"], 10);
    }

    /// The shared table: the editor's `deletePage` (tests/deck.test.js) gives the same pages.
    #[test]
    fn page_remove_matches_the_shared_fixture() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/deck-v2/page-remove-remap.json");
        let table: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let cases = table["cases"].as_array().unwrap();
        assert!(cases.len() >= 2);
        for c in cases {
            let mut pages = c["pages"].as_array().unwrap().clone();
            remove_page(&mut pages, c["remove"].as_u64().unwrap() as usize);
            assert_eq!(Value::Array(pages), c["expected"], "{}", c["name"]);
        }
    }
}
