//! `gato render`: draw one control to a PNG with the daemon's own renderer, offline. It resolves
//! the control against the installed blocks and draws it from the `--state` you give (or from no
//! state, like a control the daemon has not heard from yet). It never starts a block's state
//! source and never runs a script of the block.

use super::args::Args;
use super::daemon_client;
use super::edit::{need_kind, page_index, parse_ref, parse_with, select_deck, Common};
use super::out::{clean, CliError};
use super::{emit_json, Ctx};
use crate::block::{BlockStore, ControlKind};
use crate::config::{self, DialCfg, KeyCfg, StripCfg};
use crate::face;
use crate::model::Layout;
use crate::render::{self, Palette, Renderer, SegmentVisual};
use crate::resolve::{self, Resolved};
use elgato_streamdeck::info::Kind;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// The configuration of the one control to draw.
enum Control {
    Key(KeyCfg),
    /// A strip segment: a dial and its strip entry share one segment (the daemon draws both).
    Segment {
        strip: Option<StripCfg>,
        dial: Option<DialCfg>,
    },
}

pub fn run(ctx: &Ctx, mut args: Args) -> Result<(), CliError> {
    let c = Common::take(&mut args)?;
    let block = args.value("--block")?;
    let control_word = args.value("--control")?;
    let with = args.values("--with")?;
    let state_arg = args.value("--state")?;
    let out = args.value("--out")?;
    let rest = args.finish()?;
    let Some(out) = out else {
        return Err(CliError::usage(
            "usage: gato render <control> --out file.png | gato render --block <name> --with k=v --out file.png",
        ));
    };
    let state = state_arg.as_deref().map(read_state).transpose()?;
    let store = BlockStore::load(&ctx.blocks);

    let (control, layout) = match &block {
        Some(name) => {
            if !rest.is_empty() {
                return Err(CliError::usage(
                    "give a control reference or --block, not both",
                ));
            }
            let word = control_word.as_deref().unwrap_or("key");
            let kind = match word {
                "key" => ControlKind::Key,
                "dial" => ControlKind::Dial,
                "strip" => ControlKind::Strip,
                "pedal" => ControlKind::Pedal,
                other => {
                    return Err(CliError::usage(format!(
                        "--control is key, dial, strip or pedal, not '{other}'"
                    )))
                }
            };
            if kind == ControlKind::Pedal {
                return Err(no_display());
            }
            if !store.names().contains(name) {
                return Err(CliError::not_found(format!(
                    "block '{name}' is not installed; run `gato add {name}` first (gato search lists blocks)"
                )));
            }
            let inputs = parse_with(store.get(name).ok(), &with)?;
            let with: BTreeMap<String, Value> = inputs.into_iter().collect();
            let use_block = Some(name.clone());
            let control = match kind {
                ControlKind::Key => Control::Key(KeyCfg {
                    use_block,
                    with,
                    ..KeyCfg::default()
                }),
                ControlKind::Dial => Control::Segment {
                    strip: None,
                    dial: Some(DialCfg {
                        use_block,
                        with,
                        ..DialCfg::default()
                    }),
                },
                _ => Control::Segment {
                    strip: Some(StripCfg {
                        use_block,
                        with,
                        ..StripCfg::default()
                    }),
                    dial: None,
                },
            };
            // The deck's pixel size is only known when the user names the model.
            let layout = Layout::of(c.model.unwrap_or(Kind::Plus));
            let layout = (layout, c.model.is_some());
            (control, layout)
        }
        None => {
            if control_word.is_some() || !with.is_empty() {
                return Err(CliError::usage("--control and --with go with --block"));
            }
            let [cref_text] = rest.as_slice() else {
                return Err(CliError::usage(
                    "usage: gato render <control> --out file.png | gato render --block <name> --with k=v --out file.png",
                ));
            };
            from_deck(ctx, &c, cref_text)?
        }
    };
    let (layout, known) = layout;

    let (pal, source) = match daemon_client::palette(&ctx.socket) {
        Some(p) => (p, "daemon"),
        None => (Palette::default().for_keys(), "default"),
    };
    let image = match control {
        Control::Key(k) => {
            let rc = resolve::resolve_key(&k, &store);
            fail_on_error(&rc)?;
            let px = if known && layout.key_px > 0 {
                layout.key_px
            } else if known {
                return Err(no_display());
            } else {
                72
            };
            let states = state_map(&state);
            let visual = render::control_visual(&rc, None, state.as_ref(), &states, &pal, false);
            let mut frames = Renderer::new().key_frames(px, &visual);
            frames.swap_remove(0).0
        }
        Control::Segment { strip, dial } => {
            let Some(geom) = layout.strip else {
                return Err(CliError::invalid(format!(
                    "a {} has no touch strip to draw dials and strip segments on",
                    layout.name()
                )));
            };
            let seg = segment(strip.as_ref(), dial.as_ref(), &store, &state)?;
            Renderer::new().strip(
                u32::from(geom.w) / u32::from(geom.segments.max(1)),
                geom.h,
                &[seg],
                &pal,
            )
        }
    };
    let (w, h) = (image.width(), image.height());
    image
        .save_with_format(&out, image::ImageFormat::Png)
        .map_err(|e| CliError::invalid(format!("cannot write: {e}")).at(&out))?;
    let doc = json!({"out": out, "palette": source, "width": w, "height": h});
    if !emit_json(ctx, &doc) {
        println!("wrote {out} ({w}x{h}) palette: {source}");
    }
    Ok(())
}

fn no_display() -> CliError {
    CliError::invalid("pedals have no display")
}

fn fail_on_error(rc: &Resolved) -> Result<(), CliError> {
    match rc {
        Err(e) => Err(CliError::invalid(e.clone())),
        Ok(_) => Ok(()),
    }
}

/// `--state`: a JSON object, or `@file.json` holding one.
fn read_state(arg: &str) -> Result<Value, CliError> {
    let text = match arg.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(Path::new(path)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CliError::not_found("no such state file").at(path)
            } else {
                CliError::invalid(format!("cannot read: {e}")).at(path)
            }
        })?,
        None => arg.to_string(),
    };
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| CliError::usage(format!("--state is not valid JSON: {e}")))?;
    if !v.is_object() {
        return Err(CliError::usage("--state must be a JSON object"));
    }
    Ok(v)
}

/// What a v1 key reads with `stateFrom`: the state object's own entries.
fn state_map(state: &Option<Value>) -> BTreeMap<String, Value> {
    state
        .as_ref()
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

/// One segment as the daemon draws it: a block strip (or a block dial with no strip entry)
/// draws from its render slots, anything else from the inline fields.
fn segment(
    strip: Option<&StripCfg>,
    dial: Option<&DialCfg>,
    store: &BlockStore,
    state: &Option<Value>,
) -> Result<SegmentVisual, CliError> {
    let rc = match (strip, dial) {
        (Some(s), _) if s.use_block.is_some() => Some(resolve::resolve_strip(s, store)),
        (None, Some(d)) if d.use_block.is_some() => Some(resolve::resolve_dial(d, store)),
        _ => None,
    };
    if let Some(rc) = rc {
        fail_on_error(&rc)?;
        if let Ok(rc) = &rc {
            let empty = Value::Object(Default::default());
            let report = face::report_from(rc, state.as_ref().unwrap_or(&empty));
            return Ok(SegmentVisual {
                label: report.title,
                value: report.value,
                progress: report.progress,
            });
        }
    }
    let states = state_map(state);
    Ok(render::segment_visual(
        strip,
        dial.and_then(|d| d.label.as_deref()),
        dial.and_then(|d| d.value_from.as_deref()),
        &states,
    ))
}

/// The control a reference names in deck.json, with the layout of its deck's model.
fn from_deck(
    ctx: &Ctx,
    c: &Common,
    cref_text: &str,
) -> Result<(Control, (Layout, bool)), CliError> {
    let path = ctx.config.display().to_string();
    let text = super::deckfile::read_text(&ctx.config)?;
    let file = config::parse(&text).map_err(|e| CliError::invalid(clean(&e)).at(&path))?;
    let raw: Value = serde_json::from_str(&text).map_err(|e| CliError::invalid(e.to_string()))?;
    let sel = select_deck(&raw, c, ctx)?;
    let kind = need_kind(&sel)?;
    let cref = parse_ref(cref_text, &sel)?;
    let deck = file
        .decks
        .get(&sel.serial)
        .ok_or_else(|| CliError::not_found(format!("deck {} is not in deck.json", sel.serial)))?;
    let raw_pages = raw["decks"][&sel.serial]["pages"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let p = match &c.page {
        Some(s) => page_index(&raw_pages, &sel.serial, s)?,
        None => 0,
    };
    let page = deck
        .pages
        .get(p)
        .ok_or_else(|| CliError::not_found(format!("deck {} has no pages", sel.serial)))?;
    let idx = cref.index.to_string();
    let missing = || {
        CliError::not_found(format!(
            "nothing is set on {} of page {p} (deck {})",
            cref.label(),
            sel.serial
        ))
    };
    let control = match cref.kind {
        ControlKind::Pedal => return Err(no_display()),
        ControlKind::Key => Control::Key(page.keys.get(&idx).cloned().ok_or_else(missing)?),
        ControlKind::Dial | ControlKind::Strip => {
            let strip = page.strip.get(&idx).cloned();
            let dial = page.dials.get(&idx).cloned();
            if strip.is_none() && dial.is_none() {
                return Err(missing());
            }
            Control::Segment { strip, dial }
        }
    };
    Ok((control, (Layout::of(kind), true)))
}
