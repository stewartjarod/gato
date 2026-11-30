//! Keyring secrets for block inputs.
//!
//! A string input may be `"secret:<name>"`. At run time it is looked up with
//! `secret-tool lookup gato <name>` (2 s deadline, 4 KiB cap, trailing newline trimmed) and the
//! value goes only into the child's environment. Values are cached for 5 minutes and never
//! logged: messages name the secret, never its value.

use crate::actions::run_bounded_capped;
use crate::paths;
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);
const LOOKUP_CAP: usize = 4 * 1024;
const CACHE_FOR: Duration = Duration::from_secs(5 * 60);
const PREFIX: &str = "secret:";

/// The secret name in a `"secret:<name>"` value, if it is one.
pub fn secret_name(v: &Value) -> Option<&str> {
    v.as_str()?.strip_prefix(PREFIX)
}

/// Resolve a value: `"secret:<name>"` becomes the keyring value, anything else is returned as is.
/// Uses [`Secrets::system`].
pub fn resolve(v: &Value) -> Result<Value, String> {
    static GLOBAL: OnceLock<Secrets> = OnceLock::new();
    GLOBAL.get_or_init(Secrets::system).resolve(v)
}

/// The system `secret-tool`, preferred over any `PATH` entry.
const SYSTEM_TOOL: &str = "/usr/bin/secret-tool";

/// Where `secret-tool` is found.
enum Tool {
    /// `/usr/bin/secret-tool`, else the daemon's `PATH`.
    System,
    /// Only this `PATH` value (tests put a fake tool here).
    OnPath(OsString),
}

/// A secret resolver with its own way of finding `secret-tool` and its own cache.
pub struct Secrets {
    tool: Tool,
    cache: Mutex<HashMap<String, (Instant, String)>>,
}

impl Secrets {
    /// `/usr/bin/secret-tool` when it exists, else `secret-tool` on the daemon's `PATH`.
    pub fn system() -> Secrets {
        Secrets::with_tool(Tool::System)
    }

    /// `secret-tool` looked up only on the given `PATH` value.
    pub fn on_path(path: impl Into<OsString>) -> Secrets {
        Secrets::with_tool(Tool::OnPath(path.into()))
    }

    fn with_tool(tool: Tool) -> Secrets {
        Secrets {
            tool,
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Where `secret-tool` is found, if anywhere.
    pub fn find_tool(&self) -> Option<PathBuf> {
        match &self.tool {
            Tool::System => {
                let sys = PathBuf::from(SYSTEM_TOOL);
                if sys.is_file() {
                    Some(sys)
                } else {
                    paths::find_in_path("secret-tool")
                }
            }
            Tool::OnPath(path) => paths::find_in(path, "secret-tool"),
        }
    }

    /// See [`resolve`].
    pub fn resolve(&self, v: &Value) -> Result<Value, String> {
        match secret_name(v) {
            Some(name) => self.lookup(name).map(Value::String),
            None => Ok(v.clone()),
        }
    }

    /// Look a secret up by name (cached for 5 minutes; failures are not cached).
    pub fn lookup(&self, name: &str) -> Result<String, String> {
        if name.is_empty() {
            return Err("secret name is empty".into());
        }
        if let Some((at, value)) = self.cache.lock().unwrap().get(name) {
            if at.elapsed() < CACHE_FOR {
                return Ok(value.clone());
            }
        }
        let tool = self
            .find_tool()
            .ok_or_else(|| format!("secret '{name}': secret-tool is not installed"))?;
        let mut cmd = Command::new(tool);
        cmd.args(["lookup", "gato", name]);
        let out = run_bounded_capped(&mut cmd, LOOKUP_TIMEOUT, LOOKUP_CAP)
            .map_err(|e| format!("secret '{name}': {e}"))?;
        if out.timed_out {
            return Err(format!("secret '{name}': keyring lookup timed out"));
        }
        if !out.success() {
            return Err(format!("secret '{name}' not found in the keyring"));
        }
        let value = out
            .stdout
            .strip_suffix('\n')
            .unwrap_or(&out.stdout)
            .to_string();
        if value.is_empty() {
            return Err(format!("secret '{name}' not found in the keyring"));
        }
        self.cache
            .lock()
            .unwrap()
            .insert(name.to_string(), (Instant::now(), value.clone()));
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    /// A PATH whose first folder holds a fake `secret-tool`; remove it with [`cleanup`].
    fn fake_tool(tag: &str, body: &str) -> OsString {
        let dir = crate::testutil::unit_tmp(&format!("secrets-{tag}"));
        let tool = dir.join("secret-tool");
        std::fs::write(&tool, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut p = dir.into_os_string();
        p.push(":/usr/bin:/bin");
        p
    }

    #[test]
    fn secrets_resolve_trim_and_cache() {
        let path = fake_tool(
            "ok",
            r#"[ "$1 $2 $3" = "lookup gato gh" ] || exit 1; echo x >> "$(dirname "$0")/calls"; printf 'tok\n'"#,
        );
        let s = Secrets::on_path(path.clone());
        assert_eq!(s.resolve(&json!("secret:gh")).unwrap(), json!("tok"));
        assert_eq!(s.resolve(&json!("secret:gh")).unwrap(), json!("tok"));
        let calls = std::path::Path::new(std::env::split_paths(&path).next().unwrap().as_path())
            .join("calls");
        assert_eq!(
            std::fs::read_to_string(calls).unwrap().lines().count(),
            1,
            "cached"
        );
        assert_eq!(s.resolve(&json!("plain")).unwrap(), json!("plain"));
        assert_eq!(s.resolve(&json!(3)).unwrap(), json!(3));
        let err = s.resolve(&json!("secret:other")).unwrap_err();
        assert!(err.contains("other") && err.contains("not found"), "{err}");
        cleanup(&path);
    }

    /// Remove the fake tool's folder (the first entry of `path`).
    fn cleanup(path: &OsString) {
        if let Some(dir) = std::env::split_paths(path).next() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn oversized_and_missing_tools_are_errors() {
        let path = fake_tool("big", "head -c 5000 /dev/zero | tr '\\0' x");
        let big = Secrets::on_path(path.clone());
        let err = big.lookup("x").unwrap_err();
        assert!(err.contains("KiB") && !err.contains("xxxx"), "{err}");
        cleanup(&path);
        let none = Secrets::on_path("/nonexistent");
        assert!(none.lookup("x").unwrap_err().contains("secret-tool"));
    }
}
