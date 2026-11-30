//! Evaluate a control's render slots against its state into a `LiveReport`, so block controls
//! draw through the same `key_visual` path as live sources.
//!
//! Slot names map onto report fields: `caption` is the report's `text`, `bandColor` its
//! `band_color`. Colour slots keep theme words (`accent`, `urgent`, ...) as words; `key_visual`
//! resolves them against the palette.

use crate::render::{value_text, LiveReport};
use crate::resolve::ResolvedControl;
use crate::template::{eval_slot, Scope};
use serde_json::Value;

/// The text a slot evaluates to; nulls and absent slots are `None`.
fn text_slot(rc: &ResolvedControl, name: &str, scope: &Scope) -> Option<String> {
    match eval_slot(rc.render.get(name)?, scope)? {
        Value::Null => None,
        Value::String(s) => Some(s),
        other => Some(value_text(&other)),
    }
}

/// A slot that must be a number (a numeric string counts); anything else is ignored.
fn number_slot(rc: &ResolvedControl, name: &str, scope: &Scope) -> Option<f32> {
    let n = match eval_slot(rc.render.get(name)?, scope)? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    n.is_finite().then_some(n as f32)
}

/// Evaluate every render slot of `rc` against `state`.
pub fn report_from(rc: &ResolvedControl, state: &Value) -> LiveReport {
    let scope = Scope {
        state,
        input: &rc.inputs,
    };
    let text = |name: &str| text_slot(rc, name, &scope);
    LiveReport {
        title: text("title"),
        value: text("value"),
        text: text("caption"),
        icon: text("icon"),
        icon_color: None,
        color: text("color"),
        band: text("band"),
        band_color: text("bandColor"),
        progress: number_slot(rc, "progress", &scope),
        state: None,
        data: None,
    }
}
