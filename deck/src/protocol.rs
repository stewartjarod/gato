//! JSON-lines protocol between `gato-deck` and its clients (see docs/SPEC.md, "Socket protocol").
//! Client to daemon ops are parsed here; daemon to client events are built here.

use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Protocol version announced in `hello` and accepted in the client's `hello`.
pub const PROTOCOL_VERSION: u64 = 1;

/// Where a page action goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageTarget {
    Index(usize),
    Next,
    Prev,
}

impl PageTarget {
    /// Accepts a non-negative integer, `"next"` or `"prev"`.
    pub fn from_json(v: &Value) -> Option<PageTarget> {
        match v {
            Value::Number(n) => n.as_u64().map(|x| PageTarget::Index(x as usize)),
            Value::String(s) if s == "next" => Some(PageTarget::Next),
            Value::String(s) if s == "prev" => Some(PageTarget::Prev),
            _ => None,
        }
    }
}

/// A parsed client request.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Hello {
        version: u64,
    },
    Devices,
    Palette,
    Page {
        serial: String,
        target: PageTarget,
    },
    Brightness {
        serial: Option<String>,
        pct: u8,
    },
    State {
        key: String,
        value: Value,
    },
    Theme {
        palette: BTreeMap<String, String>,
    },
    Sleep,
    Wake,
    Reload,
    Identify {
        serial: String,
    },
    /// Press one control as if the hardware had been touched (a tap: down then up).
    Press {
        serial: String,
        control: String,
        index: u8,
    },
    /// Read or change daemon variables.
    Var(VarRequest),
}

/// What a `var` op asks (`"action": "get" | "set" | "unset" | "list"`).
#[derive(Debug, Clone, PartialEq)]
pub enum VarRequest {
    Get { name: String },
    Set { name: String, value: Value },
    Unset { name: String },
    List,
}

/// A request that could not be honoured. `code` is the `error` event code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpError {
    pub code: &'static str,
    pub message: String,
}

impl OpError {
    fn bad(message: impl Into<String>) -> OpError {
        OpError {
            code: "bad-request",
            message: message.into(),
        }
    }
}

fn str_field<'a>(v: &'a Value, name: &str) -> Result<&'a str, OpError> {
    v.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| OpError::bad(format!("missing string field '{name}'")))
}

/// Parse one request line. Unknown ops return `unknown-op`; malformed input returns `bad-request`.
pub fn parse_op(line: &str) -> Result<Op, OpError> {
    let v: Value =
        serde_json::from_str(line).map_err(|e| OpError::bad(format!("invalid JSON: {e}")))?;
    let op = v
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| OpError::bad("missing 'op'"))?;
    match op {
        "hello" => Ok(Op::Hello {
            version: v
                .get("version")
                .and_then(Value::as_u64)
                .unwrap_or(PROTOCOL_VERSION),
        }),
        "devices" => Ok(Op::Devices),
        "palette" => Ok(Op::Palette),
        "page" => {
            let serial = str_field(&v, "serial")?.to_string();
            let target = v
                .get("page")
                .and_then(PageTarget::from_json)
                .ok_or_else(|| {
                    OpError::bad("'page' must be a page number, \"next\" or \"prev\"")
                })?;
            Ok(Op::Page { serial, target })
        }
        "brightness" => {
            let serial = match v.get("serial") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => return Err(OpError::bad("'serial' must be a string or null")),
            };
            let pct = v
                .get("pct")
                .and_then(Value::as_u64)
                .ok_or_else(|| OpError::bad("'pct' must be an integer"))?
                .min(100) as u8;
            Ok(Op::Brightness { serial, pct })
        }
        "state" => {
            let key = str_field(&v, "key")?.to_string();
            let value = v
                .get("value")
                .cloned()
                .ok_or_else(|| OpError::bad("missing 'value'"))?;
            Ok(Op::State { key, value })
        }
        "theme" => {
            let pal = v
                .get("palette")
                .and_then(Value::as_object)
                .ok_or_else(|| OpError::bad("missing 'palette' object"))?;
            let mut palette = BTreeMap::new();
            for (name, value) in pal {
                let s = value
                    .as_str()
                    .ok_or_else(|| OpError::bad(format!("palette.{name} must be a string")))?;
                palette.insert(name.clone(), s.to_string());
            }
            Ok(Op::Theme { palette })
        }
        "sleep" => Ok(Op::Sleep),
        "wake" => Ok(Op::Wake),
        "reload" => Ok(Op::Reload),
        "identify" => Ok(Op::Identify {
            serial: str_field(&v, "serial")?.to_string(),
        }),
        "press" => {
            let control = str_field(&v, "control")?.to_string();
            if !matches!(control.as_str(), "key" | "dial" | "strip" | "pedal") {
                return Err(OpError::bad("'control' must be key, dial, strip or pedal"));
            }
            let index = v
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|i| u8::try_from(i).ok())
                .ok_or_else(|| OpError::bad("'index' must be a small integer"))?;
            Ok(Op::Press {
                serial: str_field(&v, "serial")?.to_string(),
                control,
                index,
            })
        }
        "var" => {
            let name = || str_field(&v, "name").map(str::to_string);
            match v.get("action").and_then(Value::as_str) {
                Some("get") => Ok(Op::Var(VarRequest::Get { name: name()? })),
                Some("unset") => Ok(Op::Var(VarRequest::Unset { name: name()? })),
                Some("list") => Ok(Op::Var(VarRequest::List)),
                Some("set") => Ok(Op::Var(VarRequest::Set {
                    name: name()?,
                    value: v
                        .get("value")
                        .cloned()
                        .ok_or_else(|| OpError::bad("missing 'value'"))?,
                })),
                _ => Err(OpError::bad("'action' must be get, set, unset or list")),
            }
        }
        other => Err(OpError {
            code: "unknown-op",
            message: format!("unknown op '{other}'"),
        }),
    }
}

/// `hello` event sent on connect and in reply to `hello`. `caps` lists optional capabilities:
/// `v2` means the daemon reads deck.json version 2.
pub fn ev_hello() -> String {
    json!({"ev": "hello", "version": PROTOCOL_VERSION, "daemon": crate::VERSION, "caps": ["v2"]})
        .to_string()
}

/// `palette` event: the keys palette the daemon draws with, as `#rrggbb`.
pub fn ev_palette(p: &crate::render::Palette) -> String {
    json!({"ev": "palette", "palette": p.to_hex_map()}).to_string()
}

/// `devices` event. `decks` is the list built by the daemon.
pub fn ev_devices(decks: Vec<Value>) -> String {
    json!({"ev": "devices", "devices": decks}).to_string()
}

/// `input` event.
pub fn ev_input(serial: &str, control: &str, index: u8, action: &str, ticks: Option<u8>) -> String {
    let mut v = json!({"ev": "input", "serial": serial, "control": control, "index": index, "action": action});
    if let Some(t) = ticks {
        v["ticks"] = json!(t);
    }
    v.to_string()
}

/// `page` event.
pub fn ev_page(serial: &str, page: usize) -> String {
    json!({"ev": "page", "serial": serial, "page": page}).to_string()
}

/// `var` event: the answer to a `var` `get` (`value` null and `exists` false when unset).
pub fn ev_var(name: &str, value: Option<&Value>) -> String {
    json!({"ev": "var", "name": name, "value": value, "exists": value.is_some()}).to_string()
}

/// `vars` event: the answer to a `var` `list`, every variable by name (at most 64 KiB of them).
pub fn ev_vars(vars: &BTreeMap<String, Value>) -> String {
    json!({"ev": "vars", "vars": vars}).to_string()
}

/// The most bytes of `message` an error event carries; longer messages are cut (on a character
/// boundary), so one event line stays small whatever a block, program or file said.
pub const MAX_MESSAGE_BYTES: usize = 4096;

/// `message` cut to at most [`MAX_MESSAGE_BYTES`] bytes, never inside a character.
fn capped(message: &str) -> &str {
    if message.len() <= MAX_MESSAGE_BYTES {
        return message;
    }
    let mut end = MAX_MESSAGE_BYTES;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    &message[..end]
}

/// `error` event.
pub fn ev_error(code: &str, message: &str) -> String {
    json!({"ev": "error", "code": code, "message": capped(message)}).to_string()
}

/// `error` event about one deck (adds `serial`, so the editor can point at the deck).
pub fn ev_error_for(serial: &str, code: &str, message: &str) -> String {
    json!({"ev": "error", "code": code, "message": capped(message), "serial": serial}).to_string()
}

/// `block-error` event: one control failed to resolve (missing or broken block, bad inputs).
/// Sent once per change of a control's message.
pub fn ev_block_error(
    serial: &str,
    control: &str,
    index: u8,
    block: Option<&str>,
    message: &str,
) -> String {
    json!({"ev": "block-error", "serial": serial, "control": control, "index": index,
           "block": block, "message": capped(message)})
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_messages_are_cut_to_4_kib_on_a_char_boundary() {
        let msg = |line: &str| -> String {
            serde_json::from_str::<Value>(line).unwrap()["message"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let short = "fine";
        assert_eq!(msg(&ev_error("x", short)), short);
        let long = "a".repeat(10_000);
        assert_eq!(msg(&ev_error("x", &long)).len(), MAX_MESSAGE_BYTES);
        assert_eq!(msg(&ev_error_for("S", "x", &long)).len(), MAX_MESSAGE_BYTES);
        let b = ev_block_error("S", "key", 0, Some("ci"), &long);
        assert_eq!(msg(&b).len(), MAX_MESSAGE_BYTES);
        // A multi-byte character across the cut is dropped whole.
        let mixed = format!("{}é{}", "a".repeat(MAX_MESSAGE_BYTES - 1), "b".repeat(10));
        assert_eq!(
            msg(&ev_error("x", &mixed)),
            "a".repeat(MAX_MESSAGE_BYTES - 1)
        );
    }

    #[test]
    fn parses_every_client_op() {
        assert_eq!(
            parse_op(r#"{"op":"hello","client":"gato","version":1}"#),
            Ok(Op::Hello { version: 1 })
        );
        assert_eq!(parse_op(r#"{"op":"devices"}"#), Ok(Op::Devices));
        assert_eq!(parse_op(r#"{"op":"palette"}"#), Ok(Op::Palette));
        assert_eq!(
            parse_op(r#"{"op":"page","serial":"S1","page":2}"#),
            Ok(Op::Page {
                serial: "S1".into(),
                target: PageTarget::Index(2)
            })
        );
        assert_eq!(
            parse_op(r#"{"op":"page","serial":"S1","page":"next"}"#),
            Ok(Op::Page {
                serial: "S1".into(),
                target: PageTarget::Next
            })
        );
        assert_eq!(
            parse_op(r#"{"op":"brightness","serial":null,"pct":250}"#),
            Ok(Op::Brightness {
                serial: None,
                pct: 100
            })
        );
        assert_eq!(
            parse_op(r#"{"op":"state","key":"lights.on","value":true}"#),
            Ok(Op::State {
                key: "lights.on".into(),
                value: json!(true)
            })
        );
        assert_eq!(parse_op(r#"{"op":"sleep"}"#), Ok(Op::Sleep));
        assert_eq!(parse_op(r#"{"op":"wake"}"#), Ok(Op::Wake));
        assert_eq!(parse_op(r#"{"op":"reload"}"#), Ok(Op::Reload));
        assert_eq!(
            parse_op(r#"{"op":"identify","serial":"S1"}"#),
            Ok(Op::Identify {
                serial: "S1".into()
            })
        );
        match parse_op(r##"{"op":"theme","palette":{"accent":"#ff0000"}}"##) {
            Ok(Op::Theme { palette }) => {
                assert_eq!(palette.get("accent").map(String::as_str), Some("#ff0000"))
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn unknown_and_bad_requests_are_errors_not_panics() {
        assert_eq!(
            parse_op(r#"{"op":"frobnicate"}"#).unwrap_err().code,
            "unknown-op"
        );
        assert_eq!(parse_op("not json").unwrap_err().code, "bad-request");
        assert_eq!(
            parse_op(r#"{"op":"page","serial":"S1"}"#).unwrap_err().code,
            "bad-request"
        );
        assert_eq!(parse_op(r#"{"nope":1}"#).unwrap_err().code, "bad-request");
    }

    #[test]
    fn events_have_the_spec_shape() {
        let v: Value = serde_json::from_str(&ev_input("S", "dial", 2, "cw", Some(3))).unwrap();
        assert_eq!(v["ev"], "input");
        assert_eq!(v["control"], "dial");
        assert_eq!(v["ticks"], 3);
        let e: Value = serde_json::from_str(&ev_error("busy", "held")).unwrap();
        assert_eq!(
            (e["ev"].as_str(), e["code"].as_str()),
            (Some("error"), Some("busy"))
        );
        let b: Value = serde_json::from_str(&ev_block_error(
            "S",
            "key",
            4,
            Some("ci"),
            "no block named ci",
        ))
        .unwrap();
        assert_eq!(
            b,
            serde_json::json!({"ev": "block-error", "serial": "S", "control": "key", "index": 4,
                               "block": "ci", "message": "no block named ci"})
        );
    }

    #[test]
    fn hello_announces_the_v2_capability() {
        assert_eq!(
            ev_hello(),
            format!(
                r#"{{"ev":"hello","version":1,"daemon":"{}","caps":["v2"]}}"#,
                crate::VERSION
            )
        );
    }

    #[test]
    fn palette_event_lists_hex_colours() {
        let ev: Value =
            serde_json::from_str(&ev_palette(&crate::render::Palette::default())).unwrap();
        assert_eq!(ev["ev"], "palette");
        assert_eq!(ev["palette"]["background"], "#1e1e2e");
        assert_eq!(ev["palette"]["urgent"], "#f38ba8");
        assert_eq!(ev["palette"].as_object().unwrap().len(), 5);
    }
}
