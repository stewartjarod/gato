//! Cover art for `mpris`, and key icons from `url:` ([`UrlIcons`]), always handed to the
//! renderer as a file in the art cache (`~/.cache/gato/art`, folder 0700, files 0600), never as
//! the player's own path:
//!
//! - `https://` images from any public host are downloaded once. For cover art the URL is
//!   chosen by the player; for a `url:` icon it is chosen by the block (or typed in deck.json)
//!   and may carry the block's inputs or state, so a block can reach any public https host this
//!   way, never the machine or the LAN. Either way it is downloaded with the http client rules
//!   otherwise: `-q`, `--proto =https`, no redirects, 5 s timeout. Plain http, literal loopback/private/link-local IPs, dotless names
//!   (`localhost`, LAN names), `*.localhost` and `*.local` are refused ([`art_url`]).
//! - `file://` art from anywhere (players use `/tmp`) is copied in, if it opens with
//!   `O_NOFOLLOW | O_NONBLOCK` and `fstat` says it is a regular file owned by us.
//!
//! Either way the image must be at most 2 MiB, start with a PNG or JPEG signature and have a
//! header saying at most 1024 x 1024 pixels. It is
//! written to a `create_new` temp file in the cache folder (never `/tmp`) and renamed into
//! place; anything else is deleted. After each new file the cache keeps its newest 200.

use super::http::{curl_command, curl_config};
use crate::actions::run_bounded_input;
use crate::paths;
use crate::scope::{parse_url, CheckedUrl};
use std::collections::HashMap;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{DirBuilder, File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const ART_CAP: usize = 2 * 1024 * 1024;
/// Largest cover art side, in pixels (checked from the header, before anything is decoded).
pub const ART_MAX_SIDE: u32 = 1024;
/// Files the cache keeps (newest by mtime).
pub const KEEP: usize = 200;
/// Part of every cache name. Bumped when the checks on cached files change, so a file cached
/// under older rules (before the dimension check: 1) is never served again; `prune` drops it.
const CACHE_VERSION: &str = "v2";
/// A failed URL is tried again after this long.
pub const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// Most failed URLs remembered.
pub const MAX_FAILED: usize = 256;

/// `~/.cache/gato/art` (or under `$XDG_CACHE_HOME`).
pub fn default_dir() -> PathBuf {
    let cache = match std::env::var_os("XDG_CACHE_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => paths::home().join(".cache"),
    };
    cache.join("gato").join("art")
}

/// Download (or find cached) art for an https URL that passes [`art_url`]; `None` when it is
/// refused, fails or is not an image. Blocking: up to ~6 s.
pub fn fetch(url: &str, base_path: &OsString, dir: &Path) -> Option<PathBuf> {
    let checked = match art_url(url) {
        Ok(c) => c,
        Err(e) => {
            log::debug!("art: {e}");
            return None;
        }
    };
    fetch_unchecked_for_tests(&checked, base_path, dir)
}

/// The download half of [`fetch`], for a URL that already passed its checks. Public only so the
/// integration tests can exercise downloads against a loopback test server, which [`art_url`]
/// refuses; the daemon always goes through [`fetch`].
#[doc(hidden)]
pub fn fetch_unchecked_for_tests(
    checked: &CheckedUrl,
    base_path: &OsString,
    dir: &Path,
) -> Option<PathBuf> {
    ensure_dir(dir)?;
    let dest = cache_path(dir, &checked.url);
    if dest.is_file() {
        return Some(dest);
    }
    let (tmp, _) = temp_file(dir)?;
    let ok = download(checked, base_path, &tmp) && downloaded_image(&tmp);
    finish(dir, &tmp, &dest, ok)
}

/// The art URL policy: every rule of [`parse_url`], plus https only and a host that can be
/// public. The URL comes from whatever plays media (a web page's Media Session artwork, for a
/// browser), so it must not reach the machine or the LAN: loopback, private, link-local,
/// unspecified and other non-public literal IPs (IPv4, IPv6, IPv4-mapped IPv6), names without a
/// dot (`localhost`, `localhost6`, LAN names), `*.localhost` and `*.local` are refused. Names are not resolved, so a public
/// name that points at a private address is not caught (no DNS lookups in the check).
pub fn art_url(url: &str) -> Result<CheckedUrl, String> {
    let checked = parse_url(url)?;
    if checked.scheme != "https" {
        return Err(format!("{url}: cover art must be https"));
    }
    let host = checked.host.strip_suffix('.').unwrap_or(&checked.host);
    let local = if host.contains(':') {
        host.parse::<Ipv6Addr>().map_or(true, |ip| !public_v6(ip))
    } else if !host.contains('.') || host.ends_with(".localhost") || host.ends_with(".local") {
        // A name without a dot is never a public host: `localhost`, `localhost6`,
        // `ip6-localhost`, or a LAN name completed by the search domain or /etc/hosts.
        true
    } else {
        // A numeric (or hex) last label is an IPv4 literal to curl, in short, decimal, hex or
        // octal forms too (`127.1`, `2130706433`, `0x7f.1`). No real top-level domain is
        // numeric, so only a plain dotted quad is read, and every other form is refused.
        let last = host.rsplit('.').next().unwrap_or(host);
        let numeric = last.bytes().all(|b| b.is_ascii_digit()) || last.starts_with("0x");
        numeric && host.parse::<Ipv4Addr>().map_or(true, |ip| !public_v4(ip))
    };
    if local {
        return Err(format!(
            "{url}: cover art from a local or private address is refused"
        ));
    }
    Ok(checked)
}

/// False for addresses that are not on the public internet.
fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || a >= 240 // reserved 240.0.0.0/4 (broadcast included)
        || (a == 100 && (64..128).contains(&b)) // shared 100.64.0.0/10
        || (a == 198 && (18..20).contains(&b))) // benchmarking 198.18.0.0/15
}

/// False for addresses that are not on the public internet, and for IPv4-mapped (`::ffff:`),
/// IPv4-compatible (`::a.b.c.d`) and NAT64 (`64:ff9b::/96`) addresses whose IPv4 address is
/// not public.
fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let s = ip.segments();
    // IPv4-compatible `::a.b.c.d` (deprecated, but a stack may still route it) and NAT64.
    let compatible = s[..6] == [0, 0, 0, 0, 0, 0] && !ip.is_loopback() && !ip.is_unspecified();
    if compatible || s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return public_v4(Ipv4Addr::new(
            (s[6] >> 8) as u8,
            s[6] as u8,
            (s[7] >> 8) as u8,
            s[7] as u8,
        ));
    }
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
        || (s[0] & 0xffc0) == 0xfec0) // old site-local fec0::/10
}

/// Copy a local art file into the cache; `None` unless it is a regular file we own, at most
/// 2 MiB, with an image signature. Unchanged files (same inode, size and mtime) are not re-read.
pub fn copy_local(path: &Path, dir: &Path) -> Option<PathBuf> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    // SAFETY: getuid has no arguments and cannot fail.
    let uid = unsafe { libc::getuid() };
    if !meta.is_file() || meta.uid() != uid || meta.len() > ART_CAP as u64 {
        return None;
    }
    ensure_dir(dir)?;
    let id = format!(
        "file\0{}\0{}:{}:{}:{}:{}",
        path.display(),
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.len()
    );
    let dest = cache_path(dir, &id);
    if dest.is_file() {
        return Some(dest);
    }
    let mut bytes = Vec::new();
    file.take(ART_CAP as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > ART_CAP || !is_small_image(&bytes) {
        return None;
    }
    let (tmp, mut out) = temp_file(dir)?;
    let ok = out.write_all(&bytes).is_ok();
    finish(dir, &tmp, &dest, ok)
}

/// The cache file for an id (a URL, or a local file's identity), named under [`CACHE_VERSION`].
fn cache_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!(
        "{}.img",
        sha256_hex(format!("{CACHE_VERSION}\0{id}").as_bytes())
    ))
}

/// A fresh `create_new` 0600 temp file in the cache folder.
fn temp_file(dir: &Path) -> Option<(PathBuf, File)> {
    static N: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(format!(
        ".part-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .ok()?;
    Some((tmp, f))
}

/// Rename a good temp file into place (then prune), or delete it.
fn finish(dir: &Path, tmp: &Path, dest: &Path, ok: bool) -> Option<PathBuf> {
    if ok && std::fs::rename(tmp, dest).is_ok() {
        prune(dir, KEEP);
        return Some(dest.to_path_buf());
    }
    let _ = std::fs::remove_file(tmp);
    None
}

fn download(url: &CheckedUrl, base_path: &OsString, tmp: &Path) -> bool {
    let Ok(config) = curl_config(url, &[]) else {
        return false;
    };
    let extra = [std::ffi::OsStr::new("-o"), tmp.as_os_str()];
    let Ok(mut cmd) = curl_command(base_path, url, ART_CAP, &extra) else {
        return false;
    };
    matches!(
        run_bounded_input(&mut cmd, Duration::from_secs(6), 4096, None, Some(config)),
        Ok(out) if out.success()
    )
}

fn has_signature(b: &[u8]) -> bool {
    b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        || b.starts_with(&[0xFF, 0xD8, 0xFF])
}

/// An image signature and a header whose dimensions are at most [`ART_MAX_SIDE`] a side.
fn is_small_image(b: &[u8]) -> bool {
    has_signature(b)
        && image::ImageReader::new(std::io::Cursor::new(b))
            .with_guessed_format()
            .ok()
            .and_then(|r| r.into_dimensions().ok())
            .is_some_and(|(w, h)| w <= ART_MAX_SIDE && h <= ART_MAX_SIDE)
}

/// What curl wrote: at most [`ART_CAP`] bytes, an image signature and small dimensions.
fn downloaded_image(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > ART_CAP as u64 {
        return false;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(ART_CAP as u64 + 1).read_to_end(&mut bytes))
        .is_ok()
        && bytes.len() <= ART_CAP
        && is_small_image(&bytes)
}

/// Keep the newest `keep` cached images (by mtime); delete the rest.
pub fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".img"))
        .filter_map(|e| {
            let m = std::fs::symlink_metadata(e.path()).ok()?;
            if m.is_file() {
                Some((m.modified().ok()?, e.path()))
            } else {
                None
            }
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    for (_, p) in files.drain(keep..) {
        let _ = std::fs::remove_file(p);
    }
}

/// Create the cache folder 0700 (and tighten it if it exists); refuse a symlink.
fn ensure_dir(dir: &Path) -> Option<()> {
    if !dir.exists() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .ok()?;
    }
    let meta = std::fs::symlink_metadata(dir).ok()?;
    if !meta.is_dir() {
        return None;
    }
    if meta.permissions().mode() & 0o777 != 0o700 {
        std::fs::set_permissions(dir, Permissions::from_mode(0o700)).ok()?;
    }
    Some(())
}

/// Art URLs that failed, so they are not tried on every rescan: retried after
/// [`RETRY_AFTER`], at most [`MAX_FAILED`] remembered (the oldest go first).
#[derive(Default)]
pub struct FailCache {
    at: HashMap<String, Instant>,
}

impl FailCache {
    /// Whether to try `url` now.
    pub fn should_try(&mut self, url: &str, now: Instant) -> bool {
        match self.at.get(url) {
            Some(t) if now.saturating_duration_since(*t) < RETRY_AFTER => false,
            Some(_) => {
                self.at.remove(url);
                true
            }
            None => true,
        }
    }

    pub fn failed(&mut self, url: &str, now: Instant) {
        if self.at.len() >= MAX_FAILED && !self.at.contains_key(url) {
            self.at
                .retain(|_, t| now.saturating_duration_since(*t) < RETRY_AFTER);
            while self.at.len() >= MAX_FAILED {
                let oldest = self
                    .at
                    .iter()
                    .min_by_key(|(_, t)| **t)
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(k) => self.at.remove(&k),
                    None => break,
                };
            }
        }
        self.at.insert(url.to_string(), now);
    }

    pub fn len(&self) -> usize {
        self.at.len()
    }

    pub fn is_empty(&self) -> bool {
        self.at.is_empty()
    }
}

/// Most key-icon downloads running at once.
pub const MAX_ICON_FETCHES: usize = 4;
/// A control starts at most one new download per this window; a faster-changing `url:` keeps
/// showing its fallback (or last cached icon) until the window passes.
pub const ICON_WINDOW: Duration = Duration::from_secs(10);
/// Most controls remembered for [`ICON_WINDOW`] (older entries are dropped first).
const MAX_ICON_CONTROLS: usize = 256;

/// Downloads a URL into the cache (blocking); `None` on refusal or failure.
pub type FetchFn = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

#[derive(Default)]
struct IconState {
    in_flight: HashSet<String>,
    failed: FailCache,
    /// When each control last started a download.
    started: HashMap<String, Instant>,
}

/// Takes a URL out of the in-flight set when dropped, so a download that panics frees its slot.
struct InFlight {
    state: Arc<Mutex<IconState>>,
    url: String,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if let Ok(mut g) = self.state.lock() {
            g.in_flight.remove(&self.url);
        }
    }
}

/// The host of a URL for log lines (never the path or query, which may carry state).
fn host_of(url: &str) -> String {
    parse_url(url).map_or_else(|_| "?".into(), |c| c.host)
}

/// Key icons from `url:<https url>`: the art cache and the art policy ([`art_url`], 2 MiB,
/// at most 1024 px, PNG/JPEG), fetched off the daemon thread. [`UrlIcons::icon`] answers from
/// the cache at once; an uncached URL starts a download (at most [`MAX_ICON_FETCHES`] at once,
/// one per URL, one new one per control per [`ICON_WINDOW`], a failed one not again for
/// [`RETRY_AFTER`]) and `done` is called when it ends, so the daemon can redraw. The block's
/// `hosts` rule is applied by the caller ([`crate::render::control_visual_with`]).
pub struct UrlIcons {
    dir: PathBuf,
    fetch: FetchFn,
    done: Arc<dyn Fn() + Send + Sync>,
    state: Arc<Mutex<IconState>>,
}

impl UrlIcons {
    /// Production: [`fetch`] into `dir` with the daemon's `PATH`.
    pub fn new(dir: PathBuf, base_path: OsString, done: Arc<dyn Fn() + Send + Sync>) -> UrlIcons {
        let into = dir.clone();
        UrlIcons::with_fetch(
            dir,
            Arc::new(move |url: &str| fetch(url, &base_path, &into)),
            done,
        )
    }

    pub fn with_fetch(dir: PathBuf, fetch: FetchFn, done: Arc<dyn Fn() + Send + Sync>) -> UrlIcons {
        UrlIcons {
            dir,
            fetch,
            done,
            state: Arc::default(),
        }
    }

    /// The cached file for `url`, or `None` (and a background download when allowed).
    /// `control` names the control asking (its `GATO_CONTROL`), for the per-control window.
    pub fn icon(&self, control: &str, url: &str) -> Option<PathBuf> {
        if art_url(url).is_err() {
            log::debug!(
                "icon from {}: refused (https from a public host only)",
                host_of(url)
            );
            return None;
        }
        if let Some(p) = cached(url, &self.dir) {
            return Some(p);
        }
        let mut g = self.state.lock().unwrap();
        let now = Instant::now();
        let recent = g
            .started
            .get(control)
            .is_some_and(|t| now.saturating_duration_since(*t) < ICON_WINDOW);
        if recent
            || g.in_flight.contains(url)
            || g.in_flight.len() >= MAX_ICON_FETCHES
            || !g.failed.should_try(url, now)
        {
            return None;
        }
        if g.started.len() >= MAX_ICON_CONTROLS {
            g.started
                .retain(|_, t| now.saturating_duration_since(*t) < ICON_WINDOW);
            while g.started.len() >= MAX_ICON_CONTROLS {
                let oldest = g
                    .started
                    .iter()
                    .min_by_key(|(_, t)| **t)
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(k) => g.started.remove(&k),
                    None => break,
                };
            }
        }
        g.started.insert(control.to_string(), now);
        g.in_flight.insert(url.to_string());
        drop(g);
        let guard = InFlight {
            state: self.state.clone(),
            url: url.to_string(),
        };
        let (fetch, done) = (self.fetch.clone(), self.done.clone());
        std::thread::spawn(move || {
            let got = fetch(&guard.url);
            if got.is_none() {
                log::warn!(
                    "icon from {}: not downloaded (tried again in 5 min)",
                    host_of(&guard.url)
                );
                if let Ok(mut g) = guard.state.lock() {
                    g.failed.failed(&guard.url, Instant::now());
                }
            }
            drop(guard);
            done();
        });
        None
    }

    /// Downloads running now.
    pub fn in_flight(&self) -> usize {
        self.state.lock().map_or(0, |g| g.in_flight.len())
    }
}

/// The cache file for an art URL that passes [`art_url`], if it was downloaded already.
pub fn cached(url: &str, dir: &Path) -> Option<PathBuf> {
    art_url(url).ok()?;
    let p = cache_path(dir, url);
    std::fs::symlink_metadata(&p)
        .ok()
        .filter(|m| m.is_file())
        .map(|_| p)
}

/// SHA-256 of `data` as lower-case hex (cache file names depend on it staying stable).
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        crate::testutil::unit_tmp(&format!("art-{tag}"))
    }

    /// A real `w` x `h` PNG.
    fn encode(w: u32, h: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(w, h)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    /// A small PNG padded with `extra` zero bytes.
    fn png(extra: usize) -> Vec<u8> {
        let mut v = encode(4, 4);
        v.resize(v.len() + extra, 0);
        v
    }

    /// A `UrlIcons` whose fetch counts calls and returns `result` for every URL.
    fn counting(
        dir: &Path,
        result: Option<PathBuf>,
    ) -> (
        UrlIcons,
        Arc<std::sync::atomic::AtomicUsize>,
        std::sync::mpsc::Receiver<()>,
    ) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = calls.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let icons = UrlIcons::with_fetch(
            dir.to_path_buf(),
            Arc::new(move |_url: &str| {
                n.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(50));
                result.clone()
            }),
            Arc::new(move || {
                let _ = tx.send(());
            }),
        );
        (icons, calls, rx)
    }

    #[test]
    fn url_icons_fetch_once_in_the_background_and_follow_the_art_policy() {
        let d = tmp("url-icons");
        let got = d.join("got.img");
        std::fs::write(&got, png(0)).unwrap();
        let (icons, calls, done) = counting(&d, Some(got.clone()));
        let url = "https://img.example.org/a.png";
        // Not cached: nothing yet, one fetch however often it is asked for.
        assert_eq!(icons.icon("k1", url), None);
        assert_eq!(icons.icon("k1", url), None);
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Refused by the art policy: never fetched.
        for bad in [
            "http://img.example.org/a.png",
            "https://127.0.0.1/a.png",
            "https://192.168.1.10/a.png",
            "https://localhost/a.png",
            "https://printer.local/a.png",
            "file:///etc/passwd",
        ] {
            assert_eq!(icons.icon("k1", bad), None, "{bad}");
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_cached_url_icon_is_served_from_the_cache() {
        let d = tmp("url-icons-cached");
        let (icons, calls, _done) = counting(&d, None);
        let url = "https://img.example.org/c.png";
        std::fs::write(cache_path(&d, url), png(0)).unwrap();
        assert_eq!(icons.icon("k1", url), Some(cache_path(&d, url)));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn failed_url_icons_wait_before_another_try_and_fetches_are_capped() {
        let d = tmp("url-icons-fail");
        let (icons, calls, done) = counting(&d, None);
        assert_eq!(icons.icon("k1", "https://img.example.org/f.png"), None);
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(icons.icon("k1", "https://img.example.org/f.png"), None);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "not retried at once");
        // At most MAX_ICON_FETCHES at a time; the rest are asked for again on a later draw.
        for i in 0..20 {
            icons.icon(
                &format!("k{i}"),
                &format!("https://img.example.org/{i}.png"),
            );
        }
        assert!(icons.in_flight() <= MAX_ICON_FETCHES);
        for _ in 0..MAX_ICON_FETCHES {
            done.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn each_control_starts_at_most_one_new_download_per_window() {
        let d = tmp("url-icons-per-control");
        let (icons, calls, done) = counting(&d, None);
        assert_eq!(icons.icon("k1", "https://img.example.org/1.png"), None);
        // A second new URL from the same control within the window waits (the fallback shows).
        assert_eq!(icons.icon("k1", "https://img.example.org/2.png"), None);
        // Another control is not held back.
        assert_eq!(icons.icon("k2", "https://img.example.org/3.png"), None);
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // A cached URL is always served, whatever the window.
        let cached_url = "https://img.example.org/cached.png";
        std::fs::write(cache_path(&d, cached_url), png(0)).unwrap();
        assert_eq!(
            icons.icon("k1", cached_url),
            Some(cache_path(&d, cached_url))
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_panicking_download_frees_its_slot() {
        let d = tmp("url-icons-panic");
        let icons = UrlIcons::with_fetch(
            d.clone(),
            Arc::new(|_url: &str| -> Option<PathBuf> { panic!("fetch blew up") }),
            Arc::new(|| {}),
        );
        assert_eq!(icons.icon("k1", "https://img.example.org/p.png"), None);
        let until = Instant::now() + Duration::from_secs(5);
        while icons.in_flight() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(icons.in_flight(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn local_art_with_huge_dimensions_is_refused() {
        let d = tmp("dims");
        let cache = d.join("cache");
        for (w, h, ok) in [(1024, 1024, true), (1025, 1, false), (1, 1025, false)] {
            let src = d.join(format!("{w}x{h}.png"));
            std::fs::write(&src, encode(w, h)).unwrap();
            assert_eq!(copy_local(&src, &cache).is_some(), ok, "{w}x{h}");
        }
        // A signature with no readable header is not an image either.
        let junk = d.join("junk.png");
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.resize(64, 0);
        std::fs::write(&junk, bytes).unwrap();
        assert_eq!(copy_local(&junk, &cache), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Art cached before the dimension check existed lives under the old, unversioned names; it
    /// must never be served without being checked again.
    #[test]
    fn art_cached_before_the_dimension_check_is_not_served() {
        let d = tmp("legacy");
        let cache = d.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let src = d.join("big.png");
        std::fs::write(&src, encode(1025, 1)).unwrap();
        let meta = std::fs::metadata(&src).unwrap();
        let old_id = format!(
            "file\0{}\0{}:{}:{}:{}:{}",
            src.display(),
            meta.dev(),
            meta.ino(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.len()
        );
        let planted = cache.join(format!("{}.img", sha256_hex(old_id.as_bytes())));
        std::fs::write(&planted, encode(1025, 1)).unwrap();
        assert_eq!(copy_local(&src, &cache), None);
        // The same for a download cached under its bare URL hash.
        let url = "https://art.example.test/big.png";
        let planted = cache.join(format!("{}.img", sha256_hex(url.as_bytes())));
        std::fs::write(&planted, encode(1025, 1)).unwrap();
        assert_ne!(cache_path(&cache, url), planted);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn local_art_is_copied_only_when_safe() {
        let d = tmp("local");
        let cache = d.join("cache");
        let src = d.join("cover.png");
        std::fs::write(&src, png(32)).unwrap();
        let got = copy_local(&src, &cache).expect("copied");
        assert!(got.starts_with(&cache) && got != src);
        assert_eq!(std::fs::read(&got).unwrap(), png(32));
        let mode = std::fs::metadata(&got).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Unchanged: the same cache file.
        assert_eq!(copy_local(&src, &cache), Some(got));
        // A symlink is refused, even to a good image.
        let link = d.join("link.png");
        std::os::unix::fs::symlink(&src, &link).unwrap();
        assert_eq!(copy_local(&link, &cache), None);
        // Not an image, too big, not a regular file.
        let text = d.join("x.png");
        std::fs::write(&text, b"<svg/>").unwrap();
        assert_eq!(copy_local(&text, &cache), None);
        let big = d.join("big.png");
        std::fs::write(&big, png(ART_CAP)).unwrap();
        assert_eq!(copy_local(&big, &cache), None);
        assert_eq!(copy_local(&d, &cache), None);
        let fifo = d.join("fifo");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: plain libc call with a valid C string.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(copy_local(&fifo, &cache), None);
        let names: Vec<_> = std::fs::read_dir(&cache).unwrap().flatten().collect();
        assert_eq!(names.len(), 1, "no temp files left: {names:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn prune_keeps_the_newest() {
        let d = tmp("prune");
        let base = std::time::SystemTime::now() - Duration::from_secs(10_000);
        for i in 0..205u64 {
            let p = d.join(format!("{i:03}.img"));
            let f = File::create(&p).unwrap();
            f.set_modified(base + Duration::from_secs(i)).unwrap();
        }
        std::fs::write(d.join("keep.txt"), b"x").unwrap();
        prune(&d, KEEP);
        let mut left: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left.len(), 201);
        assert_eq!(left[0], "005.img", "the five oldest went");
        assert!(left.contains(&"keep.txt".to_string()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn failures_retry_later_and_stay_bounded() {
        let mut c = FailCache::default();
        let t0 = Instant::now();
        assert!(c.should_try("a", t0));
        c.failed("a", t0);
        assert!(!c.should_try("a", t0 + Duration::from_secs(60)));
        assert!(c.should_try("a", t0 + RETRY_AFTER));
        for i in 0..400 {
            c.failed(&format!("u{i}"), t0 + Duration::from_millis(i));
        }
        assert_eq!(c.len(), MAX_FAILED);
        assert!(
            c.should_try("u0", t0 + Duration::from_secs(1)),
            "oldest evicted"
        );
        assert!(!c.should_try("u399", t0 + Duration::from_secs(1)));
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn art_urls_are_public_https_only() {
        for ok in [
            "https://i.scdn.co/image/ab67616d0000b273",
            "https://lh3.googleusercontent.com/x=w544-h544",
            "https://8.8.8.8/cover.jpg",
            "https://[2606:4700::1111]/a.png",
            "https://example.com./a.png",
            "https://music.localhost.example.com/a.png",
            "https://1e100.net/a.png",
        ] {
            assert!(art_url(ok).is_ok(), "{ok}: {:?}", art_url(ok));
        }
        for bad in [
            // Plain http, even to a public host or loopback.
            "http://example.com/a.png",
            "http://127.0.0.1:8080/a.png",
            "http://localhost/a.png",
            // Local names.
            "https://localhost/a.png",
            "https://LOCALHOST./a.png",
            "https://printer.localhost/a.png",
            "https://nas.local/a.png",
            "https://nas.local./a.png",
            // Loopback, private, link-local, unspecified and other non-public IPv4.
            "https://127.0.0.1/a.png",
            "https://127.1.2.3/a.png",
            "https://10.0.0.5/a.png",
            "https://172.16.1.1/a.png",
            "https://192.168.1.1/a.png",
            "https://169.254.169.254/latest/meta-data",
            "https://0.0.0.0/a.png",
            "https://100.64.0.1/a.png",
            "https://255.255.255.255/a.png",
            "https://192.168.1.1./a.png",
            // Short, decimal, hex and octal IPv4 forms that curl would still resolve.
            "https://127.1/a.png",
            "https://2130706433/a.png",
            "https://0x7f.1/a.png",
            "https://0x7f000001/a.png",
            "https://0177.0.0.1/a.png",
            // IPv6: loopback, unspecified, unique local, link-local, IPv4-mapped and NAT64 of
            // private IPv4.
            "https://[::1]/a.png",
            "https://[::]/a.png",
            "https://[fd00::1]/a.png",
            "https://[fc12::1]/a.png",
            "https://[fe80::1]/a.png",
            "https://[::ffff:127.0.0.1]/a.png",
            "https://[::ffff:192.168.1.1]/a.png",
            "https://[::ffff:7f00:1]/a.png",
            "https://[64:ff9b::a00:1]/a.png",
            "https://[ff02::1]/a.png",
            // Single-label names (resolved through the local search domain or /etc/hosts) and
            // the IPv6 localhost names.
            "https://intranet/a.png",
            "https://router./a.png",
            "https://localhost6/a.png",
            "https://ip6-localhost/a.png",
            "https://ip6-loopback/a.png",
            // Benchmarking and reserved IPv4, and IPv4-compatible IPv6.
            "https://198.18.0.1/a.png",
            "https://198.19.255.1/a.png",
            "https://240.0.0.1/a.png",
            "https://[::127.0.0.1]/a.png",
            "https://[::10.0.0.1]/a.png",
        ] {
            assert!(art_url(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn a_refused_art_url_is_never_fetched() {
        let dir = tmp("refused");
        let base: OsString = "".into();
        // An empty PATH: were the check skipped, curl would not even be found; the cache folder
        // is not created either.
        assert_eq!(
            fetch("http://127.0.0.1:1/a.png", &base, &dir.join("c")),
            None
        );
        assert_eq!(
            fetch("https://nas.local/a.png", &base, &dir.join("c")),
            None
        );
        assert!(!dir.join("c").exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
