//! The `pipewire` state behavior: `{volume, muted, name}` of a node.
//!
//! `target` is `sink` (default) or `source` (the defaults, re-derived from the `default`
//! metadata object on every change) or a `node.name`. `volume` is 0-100 as `wpctl` shows it:
//! the cube root of the mean channel volume. `name` is the node's description.
//!
//! All pipewire sources share one `pw-dump --monitor --no-colors` child, alive while any of them
//! is. Its stdout is a series of JSON arrays: the first a full dump (at most 4 MiB), then
//! changed objects (at most 1 MiB each; an object with `info: null` was removed). Every array
//! is applied to a registry on the reader thread; sources are sent their state only when it changed.

use super::shared::{self, Emit, OnDrop, Subscribers};
use super::stream::{self, Fold, Framing, StreamEvent, StreamHandle};
use super::SourceSpec;
use crate::paths;
use crate::render::LiveOutcome;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::OsString;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Largest first array of a run (the full dump).
pub const DUMP_CAP: usize = 4 * 1024 * 1024;
/// Largest later array (a change).
pub const CHUNK_CAP: usize = 1024 * 1024;

/// PipeWire objects by id, as `pw-dump` last described them.
#[derive(Debug, Default)]
pub struct Registry {
    objects: HashMap<u64, Value>,
}

impl Registry {
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    pub fn clear(&mut self) {
        self.objects.clear();
    }

    /// Apply one `pw-dump` array. An update replaces `info` fields (and `params` entries) one
    /// by one and metadata entries by `(subject, key)` (a `null` value removes one), so it is
    /// right whether `pw-dump` re-sends whole objects or only what changed.
    pub fn apply(&mut self, text: &str) -> Result<(), String> {
        let Value::Array(items) =
            serde_json::from_str::<Value>(text).map_err(|e| format!("bad pw-dump JSON: {e}"))?
        else {
            return Err("pw-dump update is not an array".into());
        };
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_u64) else {
                continue;
            };
            if item.get("info").is_some_and(Value::is_null)
                || item.get("metadata").is_some_and(Value::is_null)
            {
                self.objects.remove(&id);
                continue;
            }
            match self.objects.get_mut(&id) {
                Some(old) => merge(old, item),
                None => {
                    self.objects.insert(id, item);
                }
            }
        }
        Ok(())
    }

    fn by_type<'a>(&'a self, ty: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
        self.objects
            .values()
            .filter(move |o| o.get("type").and_then(Value::as_str) == Some(ty))
    }

    /// The node name a `default` metadata key points at (`default.audio.sink`).
    fn default_name(&self, key: &str) -> Option<String> {
        let meta = self.by_type("PipeWire:Interface:Metadata").find(|o| {
            o.pointer("/props/metadata.name").and_then(Value::as_str) == Some("default")
        })?;
        let entry = meta.get("metadata")?.as_array()?.iter().find(|e| {
            e.get("subject").and_then(Value::as_u64) == Some(0)
                && e.get("key").and_then(Value::as_str) == Some(key)
        })?;
        match entry.get("value")? {
            Value::Object(v) => v.get("name")?.as_str().map(str::to_string),
            // Older versions give the JSON as a string.
            Value::String(s) => serde_json::from_str::<Value>(s)
                .ok()?
                .get("name")?
                .as_str()
                .map(str::to_string),
            _ => None,
        }
    }
}

fn merge(old: &mut Value, new: Value) {
    let (Value::Object(old), Value::Object(new)) = (old, new) else {
        return;
    };
    for (k, v) in new {
        match (k.as_str(), old.get_mut(&k), v) {
            ("info", Some(Value::Object(oi)), Value::Object(ni)) => {
                for (ik, iv) in ni {
                    match (ik.as_str(), oi.get_mut(&ik), iv) {
                        ("params", Some(Value::Object(op)), Value::Object(np)) => op.extend(np),
                        (_, _, iv) => {
                            oi.insert(ik, iv);
                        }
                    }
                }
            }
            ("metadata", Some(Value::Array(oe)), Value::Array(ne)) => {
                for e in ne {
                    let same = |x: &Value| {
                        x.get("subject") == e.get("subject") && x.get("key") == e.get("key")
                    };
                    oe.retain(|x| !same(x));
                    if !e.get("value").is_some_and(Value::is_null) {
                        oe.push(e);
                    }
                }
            }
            (_, _, v) => {
                old.insert(k, v);
            }
        }
    }
}

/// The state for a target: `sink`, `source` or a node name.
pub fn derive(reg: &Registry, target: &str) -> Result<Value, String> {
    let name = match target {
        "sink" => reg
            .default_name("default.audio.sink")
            .ok_or("no default sink")?,
        "source" => reg
            .default_name("default.audio.source")
            .ok_or("no default source")?,
        other => other.to_string(),
    };
    let node = reg
        .by_type("PipeWire:Interface:Node")
        .find(|o| o.pointer("/info/props/node.name").and_then(Value::as_str) == Some(&name))
        .ok_or_else(|| format!("no PipeWire node '{name}'"))?;
    let props = node
        .pointer("/info/params/Props")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|p| p.get("channelVolumes").is_some() || p.get("mute").is_some())
        })
        .ok_or_else(|| format!("'{name}' has no volume"))?;
    let linear = match props.get("channelVolumes").and_then(Value::as_array) {
        Some(ch) if !ch.is_empty() => {
            ch.iter().filter_map(Value::as_f64).sum::<f64>() / ch.len() as f64
        }
        _ => props.get("volume").and_then(Value::as_f64).unwrap_or(0.0),
    };
    let volume = (linear.max(0.0).cbrt() * 100.0).round() as i64;
    let muted = props.get("mute").and_then(Value::as_bool).unwrap_or(false);
    let text = |k: &str| {
        node.pointer(&format!("/info/props/{k}"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let label = text("node.description")
        .or_else(|| text("node.nick"))
        .unwrap_or(&name);
    Ok(json!({"volume": volume, "muted": muted, "name": label}))
}

fn outcome(reg: &Registry, target: &str) -> LiveOutcome {
    match derive(reg, target) {
        Ok(v) => shared::state(v),
        Err(e) => LiveOutcome::Failed(e),
    }
}

/// The shared monitor: the registry, the subscribers (their targets) and the child.
pub struct Monitor {
    base_path: OsString,
    registry: Arc<Mutex<Registry>>,
    subs: Arc<Subscribers<String>>,
    child: Mutex<Option<StreamHandle>>,
}

impl Monitor {
    pub fn new(base_path: OsString) -> Monitor {
        Monitor {
            base_path,
            registry: Arc::default(),
            subs: Arc::default(),
            child: Mutex::new(None),
        }
    }

    fn start_child(&self) -> StreamHandle {
        let base_path = self.base_path.clone();
        let make = move || {
            let exe = paths::find_in(&base_path, "pw-dump").ok_or("pw-dump is not installed")?;
            let mut cmd = Command::new(exe);
            cmd.args(["--monitor", "--no-colors"]);
            Ok(cmd)
        };
        let (registry, subs) = (self.registry.clone(), self.subs.clone());
        stream::start(
            make,
            Framing::JsonArrays {
                first: DUMP_CAP,
                rest: CHUNK_CAP,
            },
            Apply(self.registry.clone()),
            move |ev| match ev {
                StreamEvent::Data(_) => {
                    let reg = registry.lock().unwrap();
                    subs.with(|m| {
                        for sub in m.values_mut() {
                            let o = outcome(&reg, &sub.param);
                            sub.send(o);
                        }
                    });
                }
                StreamEvent::Failed(msg) => subs.with(|m| {
                    for sub in m.values_mut() {
                        sub.send(LiveOutcome::Failed(format!("pw-dump: {msg}")));
                    }
                }),
            },
        )
    }
}

/// Applies every array to the registry (a restart starts it over) and asks for a resend.
struct Apply(Arc<Mutex<Registry>>);

impl Fold for Apply {
    fn restart(&mut self) -> Option<String> {
        self.0.lock().unwrap().clear();
        None
    }

    fn item(&mut self, text: String) -> Option<String> {
        match self.0.lock().unwrap().apply(&text) {
            Ok(()) => Some(String::new()),
            Err(e) => {
                log::warn!("{e}");
                None
            }
        }
    }
}

/// Start a pipewire source: subscribe to the shared monitor (starting it if this is the first).
/// A late subscriber gets the current state at once.
pub fn subscribe(monitor: &Arc<Monitor>, spec: &SourceSpec, emit: Emit) -> Result<OnDrop, String> {
    let target = spec
        .param_text("target")
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "sink".into());
    let (id, first) = monitor.subs.add(target, emit);
    if first {
        *monitor.child.lock().unwrap() = Some(monitor.start_child());
    } else {
        let reg = monitor.registry.lock().unwrap();
        if !reg.is_empty() {
            monitor.subs.with(|m| {
                if let Some(sub) = m.get_mut(&id) {
                    let o = outcome(&reg, &sub.param);
                    sub.send(o);
                }
            });
        }
    }
    let monitor = monitor.clone();
    Ok(OnDrop::new(move || {
        if let (_, true) = monitor.subs.remove(id) {
            // Dropping the handle kills pw-dump.
            monitor.child.lock().unwrap().take();
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/fixtures/pw-dump")
                .join(name),
        )
        .unwrap()
    }

    #[test]
    fn pipewire_parses_pw_dump_fixture() {
        let mut reg = Registry::default();
        reg.apply(&fixture("initial.json")).unwrap();
        assert_eq!(
            derive(&reg, "sink").unwrap(),
            json!({"volume": 30, "muted": false, "name": "Built-in Audio Analog Stereo"})
        );
        assert_eq!(
            derive(&reg, "source").unwrap(),
            json!({"volume": 100, "muted": false, "name": "USB Microphone Mono"})
        );
        let other = "alsa_input.pci-0000_00_1f.3.analog-stereo";
        assert_eq!(derive(&reg, other).unwrap()["muted"], true);
        assert_eq!(derive(&reg, other).unwrap()["volume"], 50);

        reg.apply(&fixture("mute-change.json")).unwrap();
        assert_eq!(derive(&reg, "source").unwrap()["muted"], true);
        assert!(derive(&reg, other).is_err(), "removed node is gone");
        assert!(derive(&reg, "nope").is_err());
    }

    #[test]
    fn partial_updates_merge() {
        let mut reg = Registry::default();
        reg.apply(&fixture("initial.json")).unwrap();
        // A metadata update carrying only the changed entry keeps the others.
        reg.apply(
            r#"[{"id": 51, "metadata": [{"subject": 0, "key": "default.audio.sink",
                 "type": "Spa:String:JSON",
                 "value": {"name": "alsa_input.pci-0000_00_1f.3.analog-stereo"}}]}]"#,
        )
        .unwrap();
        assert_eq!(derive(&reg, "sink").unwrap()["muted"], true);
        assert_eq!(derive(&reg, "source").unwrap()["volume"], 100);
        // A node update with only params keeps its props.
        reg.apply(r#"[{"id": 69, "info": {"params": {"Props": [{"mute": true, "channelVolumes": [0.001]}]}}}]"#)
            .unwrap();
        let s = derive(&reg, "source").unwrap();
        assert_eq!(
            (s["muted"].clone(), s["volume"].clone()),
            (json!(true), json!(10))
        );
        assert_eq!(s["name"], "USB Microphone Mono");
        assert!(reg.apply("{}").is_err());
    }
}
