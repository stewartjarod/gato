//! Helpers for unit tests.

use std::path::{Path, PathBuf};

/// A fresh folder for one unit test under `target/unit-tmp`: `<tag>-<pid>-<n>`, made with
/// `create_dir` so an existing path (stale or planted) is never reused. Tests remove it when
/// they finish (symlinks and FIFOs left there would trip `omarchy plugin validate`).
pub fn unit_tmp(tag: &str) -> PathBuf {
    fresh_in(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("target/unit-tmp"),
        tag,
    )
}

/// [`unit_tmp`] for a test whose files must pass the file scope rule (inside `$HOME` or
/// `$XDG_RUNTIME_DIR`): `target/unit-tmp` when the checkout is inside one of them, else see
/// [`scoped_base`].
pub fn scoped_tmp(tag: &str) -> PathBuf {
    let preferred = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/unit-tmp");
    fresh_in(&scoped_base(&preferred), tag)
}

/// `preferred` when it resolves inside `$HOME` or `$XDG_RUNTIME_DIR`. Otherwise (a CI container
/// checks out under `/__w`, outside `$HOME`) a folder in `$XDG_RUNTIME_DIR`, or, only when `CI`
/// is set, in `$HOME`. Keep in step with `home_tmp` in `tests/common/mod.rs`.
pub fn scoped_base(preferred: &Path) -> PathBuf {
    std::fs::create_dir_all(preferred).unwrap();
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let (home, runtime) = (var("HOME"), var("XDG_RUNTIME_DIR"));
    let here = std::fs::canonicalize(preferred).unwrap();
    let inside = [&home, &runtime]
        .into_iter()
        .flatten()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .any(|r| r != Path::new("/") && here.starts_with(r));
    if inside {
        return preferred.to_path_buf();
    }
    let base = match (runtime.filter(|r| r.is_dir()), home) {
        (Some(r), _) => r.join("gato-deck-scoped-tmp"),
        (None, Some(h)) if std::env::var_os("CI").is_some() => h.join("gato-deck-scoped-tmp"),
        _ => panic!(
            "{} is outside $HOME and $XDG_RUNTIME_DIR, and XDG_RUNTIME_DIR is not set",
            preferred.display()
        ),
    };
    std::fs::create_dir_all(&base).unwrap();
    base
}

/// A fresh `<tag>-<pid>-<n>` folder in `base`.
fn fresh_in(base: &Path, tag: &str) -> PathBuf {
    std::fs::create_dir_all(base).unwrap();
    for n in 0u32.. {
        let dir = base.join(format!("{tag}-{}-{n}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("{}: {e}", dir.display()),
        }
    }
    unreachable!()
}

/// A fresh folder for a unit test that binds a Unix socket: under the system temp dir as
/// `gato-deck-test-u<tag>-<pid>-<n>` (short, so socket paths stay far below the 108-byte limit;
/// the prefix is what the orphan check looks for). Tests remove it when they finish.
pub fn sock_tmp(tag: &str) -> PathBuf {
    let base = std::env::temp_dir();
    for n in 0u32.. {
        let dir = base.join(format!("gato-deck-test-u{tag}-{}-{n}", std::process::id()));
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                assert!(dir.as_os_str().len() < 80, "{} is too long", dir.display());
                return dir;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("{}: {e}", dir.display()),
        }
    }
    unreachable!()
}
