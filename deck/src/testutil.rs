//! Helpers for unit tests.

use std::path::{Path, PathBuf};

/// A fresh folder for one unit test under `target/unit-tmp`: `<tag>-<pid>-<n>`, made with
/// `create_dir` so an existing path (stale or planted) is never reused. Tests remove it when
/// they finish (symlinks and FIFOs left there would trip `omarchy plugin validate`).
pub fn unit_tmp(tag: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/unit-tmp");
    std::fs::create_dir_all(&base).unwrap();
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
