//! Filesystem locations. Nothing here is hardcoded to a home directory: everything is
//! derived from the environment (`HOME`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR`).

use std::path::{Path, PathBuf};

/// `$HOME`, or `/` when it is unset.
pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Expand a leading `~/` (or a lone `~`) to the home directory.
pub fn expand_tilde(spec: &str) -> PathBuf {
    if spec == "~" {
        home()
    } else if let Some(rest) = spec.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(spec)
    }
}

/// `$XDG_CONFIG_HOME` or `~/.config`.
pub fn config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(".config"),
    }
}

/// `$XDG_CACHE_HOME` or `~/.cache`.
pub fn cache_home() -> PathBuf {
    match std::env::var_os("XDG_CACHE_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(".cache"),
    }
}

/// `$XDG_STATE_HOME` or `~/.local/state`.
pub fn state_home() -> PathBuf {
    match std::env::var_os("XDG_STATE_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(".local").join("state"),
    }
}

/// Where daemon variables persist: `$XDG_STATE_HOME/gato/vars.json`.
pub fn vars_path() -> PathBuf {
    state_home().join("gato").join("vars.json")
}

/// The deck config the editor writes: `$XDG_CONFIG_HOME/omarchy/gato/deck.json`.
pub fn default_config_path() -> PathBuf {
    config_home().join("omarchy").join("gato").join("deck.json")
}

/// Where block folders live: `$XDG_CONFIG_HOME/omarchy/gato/blocks`.
pub fn blocks_dir() -> PathBuf {
    config_home().join("omarchy").join("gato").join("blocks")
}

/// `$XDG_RUNTIME_DIR`, or `/run/user/<uid>` when unset.
pub fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })),
    }
}

/// The client socket: `$XDG_RUNTIME_DIR/gato/deck.sock`.
pub fn default_socket_path() -> PathBuf {
    runtime_dir().join("gato").join("deck.sock")
}

/// Find an executable on `$PATH`.
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    find_in(&std::env::var_os("PATH")?, name)
}

/// Find an executable on a given `PATH` value.
pub fn find_in(path: &std::ffi::OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// `omarchy-shell` from `$PATH`, falling back to the package's install location.
pub fn omarchy_shell_bin() -> PathBuf {
    find_in_path("omarchy-shell")
        .unwrap_or_else(|| PathBuf::from("/usr/share/omarchy/bin/omarchy-shell"))
}
