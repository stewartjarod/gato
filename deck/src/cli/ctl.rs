//! `gato ctl`: one protocol op each to the running daemon.

use super::args::Args;
use super::daemon_client::{self, Sent};
use super::edit::{parse_ref, select_deck, Common};
use super::out::{clean, CliError};
use super::{emit_json, Ctx};
use serde_json::{json, Value};

const USAGE: &str = "usage: gato ctl devices | page <n|next|prev> | brightness <pct> | reload | press <control> | state <key> <json> | var list|get <name>|set <name> <json>|unset <name>";
const VAR_USAGE: &str = "usage: gato ctl var list | get <name> | set <name> <json> | unset <name>";

pub fn run(ctx: &Ctx, mut args: Args) -> Result<(), CliError> {
    let common = Common::take(&mut args)?;
    if let Some(opt) = common.edit_only_option() {
        return Err(CliError::usage(format!(
            "gato ctl does not take {opt} (it acts on the deck's current page)"
        )));
    }
    let Some(sub) = args.next_positional() else {
        return Err(CliError::usage(USAGE));
    };
    let rest = args.finish()?;
    let one = |what: &str| -> Result<String, CliError> {
        match rest.as_slice() {
            [x] => Ok(x.clone()),
            _ => Err(CliError::usage(format!("gato ctl {sub} takes {what}"))),
        }
    };
    match sub.as_str() {
        "devices" => {
            if !rest.is_empty() {
                return Err(CliError::usage("gato ctl devices takes no arguments"));
            }
            let list = daemon_client::devices(&ctx.socket).ok_or_else(|| no_answer(ctx))?;
            if !emit_json(ctx, &json!({"devices": list})) {
                for d in &list {
                    println!("{}", device_line(d));
                }
                if list.is_empty() {
                    println!("no decks connected");
                }
            }
            Ok(())
        }
        "reload" => {
            if !rest.is_empty() {
                return Err(CliError::usage("gato ctl reload takes no arguments"));
            }
            send(ctx, json!({"op": "reload"}), "reloaded the config".into())
        }
        "brightness" => {
            let raw = one("a percentage (0-100)")?;
            let pct: u8 = raw
                .parse()
                .ok()
                .filter(|p| *p <= 100)
                .ok_or_else(|| CliError::usage(format!("bad brightness '{raw}': use 0-100")))?;
            let serial = match &common.deck {
                Some(_) => Some(deck_serial(ctx, &common)?),
                None => None,
            };
            send(
                ctx,
                json!({"op": "brightness", "serial": serial, "pct": pct}),
                format!("brightness {pct}%"),
            )
        }
        "page" => {
            let raw = one("a page number, next or prev")?;
            let page = match raw.as_str() {
                "next" | "prev" => json!(raw),
                n => json!(n.parse::<u64>().map_err(|_| CliError::usage(format!(
                    "bad page '{n}': use a number, next or prev"
                )))?),
            };
            let serial = deck_serial(ctx, &common)?;
            send(
                ctx,
                json!({"op": "page", "serial": serial, "page": page}),
                format!("page {raw}"),
            )
        }
        "state" => {
            let [key, value] = rest.as_slice() else {
                return Err(CliError::usage("gato ctl state takes <key> <json>"));
            };
            let value: Value = serde_json::from_str(value).map_err(|e| {
                CliError::usage(format!("the value must be JSON (quote strings): {e}"))
            })?;
            send(
                ctx,
                json!({"op": "state", "key": key, "value": value}),
                format!("set state {}", clean(key)),
            )
        }
        "var" => var(ctx, &rest),
        "press" => {
            let raw = one("a control (5, key:5, dial:1, strip:0, pedal:2)")?;
            let doc = read_doc(ctx);
            let sel = select_deck(&doc, &common, ctx)?;
            let r = parse_ref(&raw, &sel)?;
            send(
                ctx,
                json!({"op": "press", "serial": sel.serial, "control": r.kind.word(), "index": r.index}),
                format!("pressed {} on {}", r.label(), clean(&sel.serial)),
            )
        }
        other => Err(CliError::usage(format!(
            "unknown ctl command '{other}'. {USAGE}"
        ))),
    }
}

/// `gato ctl var …`: daemon variables (the socket `var` op).
fn var(ctx: &Ctx, rest: &[String]) -> Result<(), CliError> {
    let args: Vec<&str> = rest.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["list"] => {
            let ev = ask(ctx, json!({"op": "var", "action": "list"}), "vars")?;
            let vars = ev["vars"].as_object().cloned().unwrap_or_default();
            if !emit_json(ctx, &json!({ "vars": vars })) {
                for (name, value) in &vars {
                    println!("{} = {}", clean(name), clean(&value.to_string()));
                }
                if vars.is_empty() {
                    println!("no variables");
                }
            }
            Ok(())
        }
        ["get", name] => {
            let ev = ask(
                ctx,
                json!({"op": "var", "action": "get", "name": name}),
                "var",
            )?;
            if ev["exists"] != true {
                return Err(CliError::not_found(format!(
                    "no variable named {}",
                    clean(name)
                )));
            }
            let value = &ev["value"];
            if !emit_json(ctx, &json!({"name": name, "value": value})) {
                println!("{}", clean(&value.to_string()));
            }
            Ok(())
        }
        ["set", name, value] => {
            let value: Value = serde_json::from_str(value).map_err(|e| {
                CliError::usage(format!("the value must be JSON (quote strings): {e}"))
            })?;
            send(
                ctx,
                json!({"op": "var", "action": "set", "name": name, "value": value}),
                format!("set var {}", clean(name)),
            )
        }
        ["unset", name] => send(
            ctx,
            json!({"op": "var", "action": "unset", "name": name}),
            format!("unset var {}", clean(name)),
        ),
        _ => Err(CliError::usage(VAR_USAGE)),
    }
}

/// Send a query op and return its answer event.
fn ask(ctx: &Ctx, op: Value, ev: &str) -> Result<Value, CliError> {
    match daemon_client::query(&ctx.socket, &op, ev) {
        daemon_client::Asked::Answer(v) => Ok(v),
        daemon_client::Asked::NoDaemon => Err(not_running()),
        daemon_client::Asked::Busy => Err(busy()),
        daemon_client::Asked::Refused { message, .. } => Err(CliError::invalid(clean(&message))),
    }
}

fn not_running() -> CliError {
    CliError::refused("gato-deck is not running")
}

fn busy() -> CliError {
    CliError::refused("gato-deck is busy (too many clients)")
}

/// Why the daemon did not answer: busy (all client slots taken) or not running.
fn no_answer(ctx: &Ctx) -> CliError {
    if daemon_client::is_busy(&ctx.socket) {
        busy()
    } else {
        not_running()
    }
}

/// deck.json as written, or an empty document when there is none (the daemon may still know
/// the deck).
fn read_doc(ctx: &Ctx) -> Value {
    crate::config::read_deck_json(&ctx.config)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}))
}

fn deck_serial(ctx: &Ctx, common: &Common) -> Result<String, CliError> {
    Ok(select_deck(&read_doc(ctx), common, ctx)?.serial)
}

fn send(ctx: &Ctx, op: Value, done: String) -> Result<(), CliError> {
    match daemon_client::command(&ctx.socket, &op) {
        Sent::NoDaemon => Err(not_running()),
        Sent::Busy => Err(busy()),
        Sent::Refused { message, .. } if message.contains("not connected") => {
            Err(CliError::not_found(clean(&message)))
        }
        Sent::Refused { message, .. }
            if message.contains("is locked") || message.contains("is asleep") =>
        {
            Err(CliError::refused(clean(&message)))
        }
        Sent::Refused { message, .. } => Err(CliError::invalid(clean(&message))),
        Sent::Done => {
            if !emit_json(ctx, &json!({"ok": true, "op": op})) {
                println!("{done}");
            }
            Ok(())
        }
    }
}

fn device_line(d: &Value) -> String {
    let s = |k: &str| clean(d[k].as_str().unwrap_or("?"));
    format!(
        "{}  {}  {}  page {}",
        s("serial"),
        s("kind"),
        d["name"].as_str().map_or(String::new(), clean),
        d["page"].as_u64().unwrap_or(0)
    )
}
