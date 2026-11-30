//! What a block may read: file paths and URLs.
//!
//! A `file` path must resolve, after symlinks, inside `$HOME` or `$XDG_RUNTIME_DIR`, and never
//! under a private store (`~/.ssh`, `~/.gnupg`, `~/.local/share/keyrings`, `~/.password-store`)
//! or another block's folder. An `http` URL must be https (plain http only to a host on the
//! user's network, see [`crate::lan`]) and its host must be one the block declares in `hosts`.

use crate::paths;
use std::path::{Path, PathBuf};

/// Folders under `$HOME` no block may read.
const PRIVATE: &[&str] = &[".ssh", ".gnupg", ".local/share/keyrings", ".password-store"];

/// Check a file path for a block with no folder of its own (every block folder is refused).
/// Returns the resolved path.
///
/// The check and a later open are separate steps, so callers must open the returned path with
/// `O_NOFOLLOW` (a symlink swapped in after the check then fails instead of being followed).
pub fn check_file(path: &Path) -> Result<PathBuf, String> {
    check_file_for(path, None)
}

/// Check a file path for the block in `own_block` (its own folder is allowed, other blocks'
/// folders are not). A leading `~/` is expanded. Returns the resolved path.
pub fn check_file_for(path: &Path, own_block: Option<&Path>) -> Result<PathBuf, String> {
    check_file_in(
        path,
        &paths::home(),
        &paths::runtime_dir(),
        &paths::blocks_dir(),
        own_block,
    )
}

/// [`check_file_for`] with the roots given explicitly (tests use temp folders).
pub fn check_file_in(
    path: &Path,
    home: &Path,
    runtime: &Path,
    blocks: &Path,
    own_block: Option<&Path>,
) -> Result<PathBuf, String> {
    let shown = path.display().to_string();
    let path = match path.to_str().and_then(|s| s.strip_prefix("~/")) {
        Some(rest) => home.join(rest),
        None => path.to_path_buf(),
    };
    if !path.is_absolute() {
        return Err(format!("{shown}: path must be absolute"));
    }
    let home = canon(home);
    if home == Path::new("/") {
        return Err("HOME is not set".into());
    }
    let resolved = resolve(&path).ok_or_else(|| format!("{shown}: no such file or folder"))?;
    let runtime = canon(runtime);
    let inside_home = resolved.starts_with(&home);
    if !inside_home && !resolved.starts_with(&runtime) {
        return Err(format!("{shown}: outside $HOME and $XDG_RUNTIME_DIR"));
    }
    if inside_home {
        if let Some(p) = PRIVATE.iter().find(|p| resolved.starts_with(home.join(p))) {
            return Err(format!("{shown}: ~/{p} is private"));
        }
    }
    let blocks = canon(blocks);
    if let Ok(rest) = resolved.strip_prefix(&blocks) {
        if let Some(first) = rest.components().next() {
            let folder = blocks.join(first);
            if own_block.map(canon) != Some(folder) {
                return Err(format!("{shown}: inside another block's folder"));
            }
        }
    }
    Ok(resolved)
}

/// Canonicalize, or keep the path as given when it does not exist.
fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Canonicalize a path whose last component may not exist yet (a state file not written yet):
/// its parent must exist, and nothing at all may be at the path itself. A dangling symlink
/// fails to canonicalize, and keeping its name would let a later open follow it anywhere.
fn resolve(path: &Path) -> Option<PathBuf> {
    if let Ok(p) = std::fs::canonicalize(path) {
        return Some(p);
    }
    if std::fs::symlink_metadata(path).is_ok() {
        return None;
    }
    let name = path.file_name()?;
    if name == ".." {
        return None;
    }
    Some(std::fs::canonicalize(path.parent()?).ok()?.join(name))
}

/// A URL that passed [`check_url`], taken apart. `url` is rebuilt from the checked pieces
/// (`scheme://host:port/path?query`, fragment dropped), and it is the only form a client may
/// fetch, so the client and the check can never read the host differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedUrl {
    /// `https` or `http`.
    pub scheme: String,
    /// Lower case; an IPv6 address without brackets.
    pub host: String,
    pub port: u16,
    pub url: String,
}

impl CheckedUrl {
    /// A host on the user's network ([`crate::lan::is_lan_host`]): the only kind plain http may
    /// reach, and the kind whose `.local` names are looked up and pinned before a request.
    pub fn is_lan(&self) -> bool {
        crate::lan::is_lan_host(&self.host)
    }
}

/// Check a URL against the block's declared `hosts`: https, or http to a LAN host, and the
/// host (case-insensitive) must be listed. Only printable ASCII without spaces, quotes, angle
/// brackets, braces, `|`, `^`, backticks or backslashes is accepted.
pub fn check_url(url: &str, hosts: &[String]) -> Result<CheckedUrl, String> {
    let checked = parse_url(url)?;
    if !hosts.iter().any(|h| h.eq_ignore_ascii_case(&checked.host)) {
        return Err(format!(
            "{url}: host {} is not in the block's hosts",
            checked.host
        ));
    }
    Ok(checked)
}

/// Every rule of [`check_url`] except the `hosts` list (cover art may come from any public host: see `art::art_url`).
pub fn parse_url(url: &str) -> Result<CheckedUrl, String> {
    if let Some(c) = url
        .chars()
        .find(|c| !c.is_ascii_graphic() || "\\\"<>{}|^`".contains(*c))
    {
        return Err(format!(
            "{}: character {c:?} is not allowed",
            url.escape_debug()
        ));
    }
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("{url}: not a URL"))?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(format!("{url}: only https URLs are allowed"));
    }
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split);
    if authority.contains('@') {
        return Err(format!("{url}: user names in URLs are not allowed"));
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, after) = v6
            .split_once(']')
            .ok_or_else(|| format!("{url}: bad IPv6 host"))?;
        if h.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(format!("{url}: bad IPv6 host"));
        }
        let port = match after {
            "" => None,
            p => Some(
                p.strip_prefix(':')
                    .ok_or_else(|| format!("{url}: bad port"))?,
            ),
        };
        (h, port)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    let host = host.to_ascii_lowercase();
    if host.is_empty() {
        return Err(format!("{url}: no host"));
    }
    if !host.contains(':')
        && !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return Err(format!("{url}: bad host"));
    }
    let port = match port {
        None => {
            if scheme == "https" {
                443
            } else {
                80
            }
        }
        Some(p) => p
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0 && p.to_string().len() <= 5)
            .ok_or_else(|| format!("{url}: bad port"))?,
    };
    if scheme == "http" && !crate::lan::is_lan_host(&host) {
        return Err(format!(
            "{url}: plain http is only allowed to hosts on your network"
        ));
    }
    let tail = tail.split('#').next().unwrap_or("");
    let path = if tail.starts_with('/') {
        tail.to_string()
    } else {
        format!("/{tail}")
    };
    let shown_host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    Ok(CheckedUrl {
        url: format!("{scheme}://{shown_host}:{port}{path}"),
        scheme,
        host,
        port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Roots {
        base: PathBuf,
        home: PathBuf,
        runtime: PathBuf,
        blocks: PathBuf,
    }

    fn roots(tag: &str) -> Roots {
        let base = crate::testutil::unit_tmp(&format!("scope-{tag}"));
        let home = base.join("home");
        let runtime = base.join("run");
        let blocks = home.join(".config/omarchy/gato/blocks");
        for d in [
            home.join(".ssh"),
            home.join(".gnupg"),
            home.join(".local/share/keyrings"),
            runtime.clone(),
            blocks.join("mine"),
            blocks.join("theirs"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        for f in [
            home.join(".ssh/id"),
            home.join(".gnupg/key"),
            home.join("x"),
            runtime.join("y"),
            blocks.join("mine/state.json"),
            blocks.join("theirs/state.json"),
        ] {
            std::fs::write(f, "1").unwrap();
        }
        Roots {
            base,
            home,
            runtime,
            blocks,
        }
    }

    /// The tests plant symlinks; leaving them under `target/` breaks `omarchy plugin validate`.
    impl Drop for Roots {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    fn check(r: &Roots, p: &Path) -> Result<PathBuf, String> {
        check_file_in(
            p,
            &r.home,
            &r.runtime,
            &r.blocks,
            Some(&r.blocks.join("mine")),
        )
    }

    #[test]
    fn file_scope_rules() {
        let r = roots("files");
        assert!(check(&r, &r.home.join(".ssh/id")).is_err());
        assert!(check(&r, Path::new("~/.ssh/id")).is_err());
        assert!(check(&r, &r.home.join(".local/share/keyrings/x")).is_err());
        symlink(r.home.join(".gnupg/key"), r.home.join("innocent")).unwrap();
        let err = check(&r, &r.home.join("innocent")).unwrap_err();
        assert!(err.contains(".gnupg"), "{err}");
        assert!(check(&r, Path::new("/etc/passwd")).is_err());
        let up = r.home.join(format!(".ssh/{}etc/passwd", "../".repeat(40)));
        assert!(up.exists(), "the traversal resolves to a real file");
        let err = check(&r, &up).unwrap_err();
        assert!(err.contains("outside"), "{err}");
        assert!(check(&r, Path::new("relative/x")).is_err());

        assert_eq!(
            check(&r, &r.home.join("x")).unwrap(),
            std::fs::canonicalize(r.home.join("x")).unwrap()
        );
        assert!(check(&r, Path::new("~/x")).is_ok());
        assert!(check(&r, &r.runtime.join("y")).is_ok());
        // A dangling symlink is refused, even though its folder is fine.
        symlink(r.home.join(".ssh/missing"), r.home.join("dangle")).unwrap();
        assert!(check(&r, &r.home.join("dangle")).is_err());
        // Without a usable HOME nothing is allowed.
        assert_eq!(
            check_file_in(
                &r.runtime.join("y"),
                Path::new("/"),
                &r.runtime,
                &r.blocks,
                None
            ),
            Err("HOME is not set".into())
        );
        // Not written yet, but its folder exists.
        assert!(check(&r, &r.runtime.join("later.json")).is_ok());
        // A name that only starts like a private folder is fine.
        std::fs::write(r.home.join(".sshx"), "1").unwrap();
        assert!(check(&r, &r.home.join(".sshx")).is_ok());

        // Own block folder yes, another block's no; with no own block, none.
        assert!(check(&r, &r.blocks.join("mine/state.json")).is_ok());
        assert!(check(&r, &r.blocks.join("theirs/state.json")).is_err());
        assert!(check_file_in(
            &r.blocks.join("mine/state.json"),
            &r.home,
            &r.runtime,
            &r.blocks,
            None
        )
        .is_err());
    }

    #[test]
    fn plain_http_reaches_lan_hosts_only() {
        let hosts: Vec<String> = ["192.168.1.5", "ha.local", "8.8.8.8", "nas", "10.1"]
            .iter()
            .map(|h| h.to_string())
            .collect();
        let c = check_url("http://192.168.1.5:8123/api", &hosts).unwrap();
        assert!(c.is_lan());
        let c = check_url("http://HA.local:8123/api/services", &hosts).unwrap();
        assert_eq!((c.host.as_str(), c.port), ("ha.local", 8123));
        assert!(c.is_lan());
        assert!(check_url("https://ha.local/x", &hosts).unwrap().is_lan());
        for bad in ["http://8.8.8.8/", "http://nas/", "http://10.1/"] {
            let e = check_url(bad, &hosts).unwrap_err();
            assert!(
                e.contains("only allowed to hosts on your network"),
                "{bad}: {e}"
            );
        }
        assert!(!check_url("https://8.8.8.8/", &hosts).unwrap().is_lan());
    }

    /// The cloud metadata address is link-local but never a LAN host: plain http to it is
    /// refused even when a block lists it in `hosts` (a literal host) or deck.json writes it out.
    #[test]
    fn plain_http_never_reaches_the_metadata_address() {
        let hosts = vec!["169.254.169.254".to_string(), "169.254.10.10".to_string()];
        for url in [
            "http://169.254.169.254/latest/meta-data/",
            "http://169.254.169.254:8080/x",
        ] {
            let e = check_url(url, &hosts).unwrap_err();
            assert!(e.contains("only allowed to hosts on your network"), "{e}");
            let e = parse_url(url).unwrap_err();
            assert!(e.contains("only allowed to hosts on your network"), "{e}");
        }
        assert!(!crate::lan::is_lan_host("169.254.169.254"));
        // https to it is not a LAN request (no proxy bypass, no pinning).
        assert!(!check_url("https://169.254.169.254/", &hosts)
            .unwrap()
            .is_lan());
        // The rest of 169.254/16 is still on the user's network.
        assert!(check_url("http://169.254.10.10/x", &hosts)
            .unwrap()
            .is_lan());
    }

    #[test]
    fn url_scope_rules() {
        let hosts = vec!["api.github.com".to_string(), "127.0.0.1".to_string()];
        assert!(check_url("https://api.github.com/repos/x", &hosts).is_ok());
        assert!(check_url("https://API.GitHub.com:443/x", &hosts).is_ok());
        assert!(check_url("http://api.github.com/x", &hosts).is_err());
        assert!(check_url("https://evil.example/x", &hosts).is_err());
        assert!(check_url("https://api.github.com@example.net/x", &hosts).is_err());
        assert!(check_url("https://api.github.com.evil.example/", &hosts).is_err());
        assert!(check_url("http://127.0.0.1:8080/status", &hosts).is_ok());
        assert!(
            check_url("http://localhost/", &hosts).is_err(),
            "not listed"
        );
        assert!(check_url("http://localhost/", &["localhost".to_string()]).is_ok());
        assert!(check_url("http://[::1]:9/x", &["::1".to_string()]).is_ok());
        assert!(check_url("ftp://api.github.com/", &hosts).is_err());
        assert!(check_url("api.github.com", &hosts).is_err());
        // What the client fetches is rebuilt from the checked pieces.
        let c = check_url("https://API.GitHub.com/repos/x?a=1#frag", &hosts).unwrap();
        assert_eq!(
            (c.scheme.as_str(), c.host.as_str(), c.port),
            ("https", "api.github.com", 443)
        );
        assert_eq!(c.url, "https://api.github.com:443/repos/x?a=1");
        assert_eq!(
            check_url("http://127.0.0.1:8080?x", &hosts).unwrap().url,
            "http://127.0.0.1:8080/?x"
        );
        assert_eq!(
            check_url("http://[::1]:9/x", &["::1".to_string()])
                .unwrap()
                .url,
            "http://[::1]:9/x"
        );
        // Parser-differential bait is refused outright.
        for bad in [
            "https://api.github.com\\@evil.example/",
            "https://api.github.com /x",
            "https://api.github.com\nheader = x",
            "https://api.github.com:99999/",
            "https://api.github.com:/",
            "https://api.github.com:44a/",
            "https://[::1/",
            "https://api_github.com/",
        ] {
            assert!(check_url(bad, &hosts).is_err(), "{bad}");
        }
    }
}
