//! Process tests for the native state behaviors: `file` (shared watcher), `http` (curl with its
//! config on stdin), `pipewire` and `mpris` (one shared monitor child each) and cover art.
//! Nothing here reads the live desktop: monitors are fake scripts replaying captured fixtures.

mod common;

use gato_deck::daemon::Ev;
use gato_deck::lan::Resolver;
use gato_deck::render::LiveOutcome;
use gato_deck::scope::parse_url;
use gato_deck::sources::http::HttpRequest;
use gato_deck::sources::{art, SourceHub, SourceKey, SourceSpec};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

// ------------------------------------------------------------------ helpers

fn temp_dir(tag: &str) -> common::TestDir {
    let dir = common::home_tmp(&format!("n{tag}-"));
    std::fs::create_dir(dir.join("bin")).unwrap();
    dir
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures")
}

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// PATH for the hub: the test's `bin` dir first, then the real PATH.
fn test_path(dir: &Path) -> std::ffi::OsString {
    let mut p = dir.join("bin").into_os_string();
    p.push(":");
    p.push(std::env::var_os("PATH").unwrap_or_default());
    p
}

fn spec(behavior: &str, dir: &Path, params: Value, hosts: &[&str]) -> SourceSpec {
    let Value::Object(params) = params else {
        panic!("params must be an object")
    };
    SourceSpec {
        behavior: behavior.into(),
        params,
        dir: Some(dir.to_path_buf()),
        env: Vec::new(),
        hosts: hosts.iter().map(|h| h.to_string()).collect(),
        inputs: BTreeMap::new(),
    }
}

fn hub_for(dir: &Path) -> (SourceHub, Receiver<Ev>) {
    let (tx, rx) = channel();
    let mut hub = SourceHub::with_path(tx, test_path(dir));
    hub.set_art_dir(dir.join("art"));
    (hub, rx)
}

fn want(hub: &mut SourceHub, specs: &[&SourceSpec]) -> Vec<SourceKey> {
    let keys: Vec<SourceKey> = specs.iter().map(|s| s.key()).collect();
    let wanted: HashSet<SourceKey> = keys.iter().cloned().collect();
    let map: HashMap<SourceKey, SourceSpec> =
        specs.iter().map(|s| (s.key(), (*s).clone())).collect();
    hub.want(wanted, map);
    hub.tick(Instant::now());
    keys
}

/// Wait for a source event for `key` whose outcome satisfies `ok`; returns it.
fn wait_for(
    rx: &Receiver<Ev>,
    key: &SourceKey,
    wait: Duration,
    ok: impl Fn(&LiveOutcome) -> bool,
) -> Option<LiveOutcome> {
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        match rx.recv_timeout(left) {
            Ok(Ev::Source { key: k, outcome }) if &k == key && ok(&outcome) => {
                return Some(outcome)
            }
            Ok(_) => continue,
            Err(_) => return None,
        }
    }
}

/// The first state each key reports, in whatever order a shared monitor sends them.
fn first_states(
    rx: &Receiver<Ev>,
    keys: &[SourceKey],
    wait: Duration,
) -> HashMap<SourceKey, Value> {
    let mut first: HashMap<SourceKey, Value> = HashMap::new();
    let deadline = Instant::now() + wait;
    while keys.iter().any(|k| !first.contains_key(k)) {
        let left = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or_else(|| panic!("initial states missing: {first:?}"));
        if let Ok(Ev::Source { key, outcome }) = rx.recv_timeout(left) {
            if let Some(d) = data(&outcome) {
                first.entry(key).or_insert_with(|| d.clone());
            }
        }
    }
    first
}

fn data(o: &LiveOutcome) -> Option<&Value> {
    match o {
        LiveOutcome::Ok(r) => r.data.as_ref(),
        LiveOutcome::Failed(_) => None,
    }
}

fn failed(o: &LiveOutcome) -> Option<&str> {
    match o {
        LiveOutcome::Failed(m) => Some(m),
        LiveOutcome::Ok(_) => None,
    }
}

/// Serve `body` (with `content_type`) to every connection on 127.0.0.1; returns the port.
fn serve(body: Vec<u8>, content_type: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let body = body.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n"
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&body);
            });
        }
    });
    port
}

// ------------------------------------------------------------------ file

#[test]
fn file_source_follows_atomic_replace() {
    let dir = temp_dir("file");
    let state = dir.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let target = state.join("mode.json");
    std::fs::write(&target, r#"{"mode": "one"}"#).unwrap();
    let (mut hub, rx) = hub_for(&dir);
    let s = spec(
        "file",
        &dir,
        json!({"path": target.to_str().unwrap(), "format": "json"}),
        &[],
    );
    let key = &want(&mut hub, &[&s])[0];
    let first =
        wait_for(&rx, key, Duration::from_secs(3), |o| data(o).is_some()).expect("initial read");
    assert_eq!(data(&first).unwrap()["mode"], "one");

    // Atomic replace: write a temp file next to it and rename over the target.
    let tmp = state.join(".mode.json.tmp");
    std::fs::write(&tmp, r#"{"mode": "two"}"#).unwrap();
    std::fs::rename(&tmp, &target).unwrap();
    wait_for(&rx, key, Duration::from_secs(3), |o| {
        data(o).is_some_and(|d| d["mode"] == "two")
    })
    .expect("follows the replace");

    // Over 64 KiB is an error, not a truncation.
    std::fs::write(&tmp, format!("{{\"x\": \"{}\"}}", "a".repeat(70 * 1024))).unwrap();
    std::fs::rename(&tmp, &target).unwrap();
    let big = wait_for(&rx, key, Duration::from_secs(3), |o| failed(o).is_some())
        .expect("over-cap error");
    assert!(failed(&big).unwrap().contains("KiB"), "{big:?}");
}

#[test]
fn file_source_refuses_private_paths() {
    let dir = temp_dir("file-scope");
    let (mut hub, rx) = hub_for(&dir);
    let s = spec("file", &dir, json!({"path": "~/.ssh/id_ed25519"}), &[]);
    let key = &want(&mut hub, &[&s])[0];
    let out = wait_for(&rx, key, Duration::from_secs(2), |_| true).expect("an outcome");
    assert!(failed(&out).is_some(), "{out:?}");
}

// ------------------------------------------------------------------ http

#[test]
fn http_rejects_unlisted_host_and_caps_body() {
    let dir = temp_dir("http");
    // Valid JSON over the cap, so only the cap can make it fail.
    let big_json = format!("{{\"x\": \"{}\"}}", "a".repeat(300 * 1024)).into_bytes();
    let port = serve(big_json, "application/json");
    let (mut hub, rx) = hub_for(&dir);
    let url = format!("http://127.0.0.1:{port}/big");
    let unlisted = spec(
        "http",
        &dir,
        json!({"url": url, "every": 10}),
        &["example.test"],
    );
    let big = spec(
        "http",
        &dir,
        json!({"url": url, "every": 10}),
        &["127.0.0.1"],
    );
    let keys = want(&mut hub, &[&unlisted, &big]);
    let out = wait_for(&rx, &keys[0], Duration::from_secs(3), |_| true).expect("refused");
    assert!(
        failed(&out).unwrap().contains("not in the block's hosts"),
        "{out:?}"
    );
    let out = wait_for(&rx, &keys[1], Duration::from_secs(8), |_| true).expect("capped");
    let msg = failed(&out).unwrap_or_else(|| panic!("300 KiB must fail: {out:?}"));
    assert!(msg.contains("256 KiB"), "{msg}");

    // A small body is parsed, and `path` picks a field.
    let port = serve(br#"{"a": {"b": {"left": 7}}}"#.to_vec(), "application/json");
    let ok = spec(
        "http",
        &dir,
        json!({"url": format!("http://127.0.0.1:{port}/x"), "path": "a.b"}),
        &["127.0.0.1"],
    );
    let key = &want(&mut hub, &[&ok])[0];
    let out = wait_for(&rx, key, Duration::from_secs(8), |_| true).expect("fetched");
    assert_eq!(data(&out), Some(&json!({"left": 7})), "{out:?}");
}

#[test]
fn http_does_not_follow_redirects() {
    let dir = temp_dir("http-302");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = std::sync::Arc::new(AtomicU64::new(0));
    let counter = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: http://unlisted.test/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    let (mut hub, rx) = hub_for(&dir);
    let s = spec(
        "http",
        &dir,
        json!({"url": format!("http://127.0.0.1:{port}/moved")}),
        &["127.0.0.1"],
    );
    let key = &want(&mut hub, &[&s])[0];
    let out = wait_for(&rx, key, Duration::from_secs(8), |_| true).expect("ran");
    assert!(
        failed(&out).is_some(),
        "a redirect is not a result: {out:?}"
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(hits.load(Ordering::SeqCst), 1, "no second request");
}

#[test]
fn http_secret_header_not_on_argv() {
    let dir = temp_dir("http-secret");
    let bin = dir.join("bin");
    write_script(
        &bin.join("secret-tool"),
        r#"[ "$1 $2 $3" = "lookup gato api" ] && printf 'hunter2-token\n'"#,
    );
    // A fake curl: records its argv and stdin, prints a JSON body.
    write_script(
        &bin.join("curl"),
        &format!(
            r#"printf '%s\n' "$@" > "{0}/argv"; cat > "{0}/stdin"; printf '{{"ok": true}}'"#,
            dir.display()
        ),
    );
    let (mut hub, rx) = hub_for(&dir);
    let mut s = spec(
        "http",
        &dir,
        json!({
            "url": "https://api.example.test/v1?q=1",
            "headers": {"Authorization": "Bearer {input.token}", "X-Raw": "secret:api"}
        }),
        &["api.example.test"],
    );
    s.inputs.insert("token".into(), json!("secret:api"));
    let key = &want(&mut hub, &[&s])[0];
    let out = wait_for(&rx, key, Duration::from_secs(5), |_| true).expect("ran");
    assert_eq!(data(&out), Some(&json!({"ok": true})), "{out:?}");
    let argv = std::fs::read_to_string(dir.join("argv")).unwrap();
    let stdin = std::fs::read_to_string(dir.join("stdin")).unwrap();
    assert!(!argv.contains("hunter2"), "secret on argv: {argv}");
    assert!(
        !argv.contains("api.example.test"),
        "url belongs in the config: {argv}"
    );
    assert!(
        argv.lines().next() == Some("-q"),
        "-q first (no ~/.curlrc): {argv}"
    );
    for flag in [
        "--max-time",
        "--max-filesize",
        "--proto",
        "=https",
        "-K",
        "-",
    ] {
        assert!(argv.lines().any(|l| l == flag), "{flag} missing: {argv}");
    }
    assert!(
        stdin.contains("header = \"Authorization: Bearer hunter2-token\""),
        "{stdin}"
    );
    assert!(
        stdin.contains("header = \"X-Raw: hunter2-token\""),
        "{stdin}"
    );
    assert!(
        stdin.contains("url = \"https://api.example.test:443/v1?q=1\""),
        "{stdin}"
    );
}

/// A resolver that answers from a fixed table (never real DNS).
fn table(entries: &[(&str, &[&str])]) -> Resolver {
    Resolver::table(
        entries
            .iter()
            .map(|(h, ips)| {
                (
                    h.to_string(),
                    ips.iter().map(|i| i.parse().unwrap()).collect(),
                )
            })
            .collect(),
    )
}

#[test]
fn http_source_reaches_a_local_name_pinned_to_its_checked_address() {
    let dir = temp_dir("http-lan");
    let port = serve(br#"{"state": "on"}"#.to_vec(), "application/json");
    let (mut hub, rx) = hub_for(&dir);
    // Real curl against the loopback server: only the pin can make `ha.local` reach it.
    hub.set_resolver(table(&[("ha.local", &["127.0.0.1"])]));
    let s = spec(
        "http",
        &dir,
        json!({"url": format!("http://ha.local:{port}/api/states/light.desk")}),
        &["ha.local"],
    );
    let key = &want(&mut hub, &[&s])[0];
    let out = wait_for(&rx, key, Duration::from_secs(8), |_| true).expect("fetched");
    assert_eq!(data(&out), Some(&json!({"state": "on"})), "{out:?}");
}

#[test]
fn http_source_refuses_a_local_name_that_resolves_to_a_public_address() {
    let dir = temp_dir("http-rebind");
    let bin = dir.join("bin");
    write_script(
        &bin.join("curl"),
        &format!(
            r#"echo x >> "{0}/curls"; printf '%s\n' "$@" > "{0}/argv"; cat > "{0}/stdin"; printf '{{"ok": true}}'"#,
            dir.display()
        ),
    );
    let (mut hub, rx) = hub_for(&dir);
    hub.set_resolver(table(&[
        ("evil.local", &["8.8.8.8"]),
        ("mixed.local", &["192.168.1.9", "203.0.113.7"]),
        ("ha.local", &["fe80::1", "192.168.1.20"]),
    ]));
    let evil = spec(
        "http",
        &dir,
        json!({"url": "http://evil.local/x"}),
        &["evil.local"],
    );
    let mixed = spec(
        "http",
        &dir,
        json!({"url": "http://mixed.local/x"}),
        &["mixed.local"],
    );
    let keys = want(&mut hub, &[&evil, &mixed]);
    let mut refused = HashSet::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while refused.len() < keys.len() {
        let left = deadline
            .checked_duration_since(Instant::now())
            .expect("both refused in time");
        if let Ok(Ev::Source { key, outcome }) = rx.recv_timeout(left) {
            let msg = failed(&outcome).unwrap_or_else(|| panic!("must be refused: {outcome:?}"));
            assert!(msg.contains("outside your network"), "{msg}");
            refused.insert(key);
        }
    }
    assert!(
        !dir.join("curls").exists(),
        "curl never ran for a rebound name"
    );

    // A private answer: curl runs, pinned to the checked IPv4 address, with no proxy.
    let ok = spec(
        "http",
        &dir,
        json!({"url": "http://ha.local:8123/api"}),
        &["ha.local"],
    );
    let key = &want(&mut hub, &[&ok])[0];
    let out = wait_for(&rx, key, Duration::from_secs(5), |_| true).expect("ran");
    assert_eq!(data(&out), Some(&json!({"ok": true})), "{out:?}");
    let stdin = std::fs::read_to_string(dir.join("stdin")).unwrap();
    let argv = std::fs::read_to_string(dir.join("argv")).unwrap();
    assert!(
        stdin.contains("resolve = \"ha.local:8123:192.168.1.20\"\n"),
        "{stdin}"
    );
    assert!(stdin.contains("noproxy = \"*\"\n"), "{stdin}");
    assert!(argv.lines().any(|l| l == "=http,https"), "{argv}");
    assert!(
        !argv.contains("ha.local"),
        "the pin is in the config: {argv}"
    );
}

// ------------------------------------------------------------------ http action

/// An `http` action request to `url` (block hosts `hosts`, or deck.json rules with `None`).
fn request(dir: &Path, url: &str, hosts: Option<&[&str]>) -> HttpRequest {
    HttpRequest {
        method: "POST",
        url: url.into(),
        hosts: hosts.map(|h| h.iter().map(|x| x.to_string()).collect()),
        headers: Vec::new(),
        inputs: BTreeMap::new(),
        body: None,
        base_path: test_path(dir),
        resolver: table(&[]),
    }
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(8)
}

/// Answer every connection with `status` (and `extra` body bytes); each request's bytes go to
/// the returned receiver.
fn answer(status: &'static str, extra: usize) -> (u16, Receiver<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let tx = tx.clone();
            std::thread::spawn(move || {
                s.set_read_timeout(Some(Duration::from_millis(300)))
                    .unwrap();
                let mut got = Vec::new();
                let mut buf = [0u8; 65536];
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..n]);
                }
                let _ = tx.send(got);
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {extra}\r\nConnection: close\r\n\r\n"
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&vec![b'x'; extra]);
            });
        }
    });
    (port, rx)
}

#[test]
fn http_action_sends_method_headers_and_body_and_reads_only_the_status() {
    let dir = temp_dir("act-http");
    let (port, got) = answer("201 Created", 0);
    let mut r = request(
        &dir,
        &format!("http://127.0.0.1:{port}/api/services/light/toggle?x=1"),
        Some(&["127.0.0.1"]),
    );
    r.method = "PUT";
    r.headers = vec![("X-Room".into(), "{input.room}".into())];
    r.inputs.insert("room".into(), json!("desk"));
    // `@` first: data-raw sends it as is (curl's `data` would read a file).
    r.body = Some(("@/etc/passwd\nline two".into(), "text/plain"));
    let status = r.send(&gato_deck::secrets::Secrets::on_path(""), soon());
    assert_eq!(status, Ok(201));
    let req = String::from_utf8(got.recv_timeout(Duration::from_secs(2)).unwrap()).unwrap();
    assert!(
        req.starts_with("PUT /api/services/light/toggle?x=1 HTTP/1.1\r\n"),
        "{req}"
    );
    assert!(req.contains("\r\nX-Room: desk\r\n"), "{req}");
    assert!(req.contains("\r\nContent-Type: text/plain\r\n"), "{req}");
    assert!(req.ends_with("\r\n\r\n@/etc/passwd\nline two"), "{req}");
    // No body: the bare method, with no data and no Content-Type.
    r.body = None;
    r.headers.clear();
    assert_eq!(
        r.send(&gato_deck::secrets::Secrets::on_path(""), soon()),
        Ok(201)
    );
    let req = String::from_utf8(got.recv_timeout(Duration::from_secs(2)).unwrap()).unwrap();
    assert!(req.starts_with("PUT /api/"), "{req}");
    assert!(!req.to_ascii_lowercase().contains("content-type"), "{req}");
    assert!(req.ends_with("\r\n\r\n"), "{req}");
}

#[test]
fn http_action_secrets_stay_off_argv_and_lan_names_are_pinned() {
    let dir = temp_dir("act-secret");
    let bin = dir.join("bin");
    write_script(
        &bin.join("secret-tool"),
        r#"[ "$1 $2 $3" = "lookup gato ha" ] && printf 'hunter2-token\n'"#,
    );
    write_script(
        &bin.join("curl"),
        &format!(
            r#"printf '%s\n' "$@" > "{0}/argv"; cat > "{0}/stdin"; printf 204"#,
            dir.display()
        ),
    );
    let mut r = request(&dir, "http://ha.local:8123/api/x", Some(&["ha.local"]));
    r.resolver = table(&[("ha.local", &["192.168.1.20"])]);
    r.headers = vec![
        ("Authorization".into(), "Bearer {input.token}".into()),
        ("X-Raw".into(), "secret:ha".into()),
    ];
    r.inputs.insert("token".into(), json!("secret:ha"));
    r.body = Some((r#"{"entity_id":"light.desk"}"#.into(), "application/json"));
    let secrets = gato_deck::secrets::Secrets::on_path(bin.as_os_str());
    assert_eq!(r.send(&secrets, soon()), Ok(204));
    let argv = std::fs::read_to_string(dir.join("argv")).unwrap();
    let stdin = std::fs::read_to_string(dir.join("stdin")).unwrap();
    assert!(!argv.contains("hunter2"), "secret on argv: {argv}");
    assert!(
        !argv.contains("ha.local"),
        "url and pin belong in the config: {argv}"
    );
    assert!(
        !argv.lines().any(|l| l == "--fail"),
        "the status is read: {argv}"
    );
    for flag in [
        "-q",
        "--max-time",
        "5",
        "--max-filesize",
        "65536",
        "=http,https",
        "-K",
        "-",
    ] {
        assert!(argv.lines().any(|l| l == flag), "{flag} missing: {argv}");
    }
    for line in [
        "url = \"http://ha.local:8123/api/x\"",
        "header = \"Authorization: Bearer hunter2-token\"",
        "header = \"X-Raw: hunter2-token\"",
        "header = \"Content-Type: application/json\"",
        "resolve = \"ha.local:8123:192.168.1.20\"",
        "noproxy = \"*\"",
        "request = \"POST\"",
        "data-raw = \"{\\\"entity_id\\\":\\\"light.desk\\\"}\"",
    ] {
        assert!(stdin.lines().any(|l| l == line), "{line} missing: {stdin}");
    }
    // A header that sets Content-Type wins over the default.
    r.headers = vec![(
        "content-type".into(),
        "application/x-www-form-urlencoded".into(),
    )];
    assert_eq!(r.send(&secrets, soon()), Ok(204));
    let stdin = std::fs::read_to_string(dir.join("stdin")).unwrap();
    assert_eq!(stdin.matches("ontent-").count(), 1, "{stdin}");
}

#[test]
fn http_action_refuses_rebinding_unlisted_hosts_and_plain_http_to_public_hosts() {
    let dir = temp_dir("act-refuse");
    write_script(
        &dir.join("bin/curl"),
        &format!(r#"echo x >> "{}/curls"; printf 200"#, dir.display()),
    );
    let secrets = gato_deck::secrets::Secrets::on_path("");
    let mut r = request(&dir, "http://evil.local/x", Some(&["evil.local"]));
    r.resolver = table(&[("evil.local", &["192.168.1.2", "93.184.216.34"])]);
    let e = r.send(&secrets, soon()).unwrap_err();
    assert!(e.contains("outside your network"), "{e}");
    let e = request(
        &dir,
        "https://other.example.org/x?token=abc",
        Some(&["api.example.org"]),
    )
    .send(&secrets, soon())
    .unwrap_err();
    assert!(e.contains("not in the block's hosts"), "{e}");
    assert!(
        !e.contains("token=abc"),
        "errors name the host, never the path: {e}"
    );
    // Even a refusal over a character in the path says nothing of the path.
    let e = request(
        &dir,
        "https://api.example.org/a: secretish",
        Some(&["api.example.org"]),
    )
    .send(&secrets, soon())
    .unwrap_err();
    assert!(!e.contains("secretish") && !e.contains("/a"), "{e}");
    // A body over the cap once rendered is refused before curl runs.
    let mut big = request(
        &dir,
        "https://api.example.org/x",
        Some(&["api.example.org"]),
    );
    big.body = Some(("a".repeat(64 * 1024 + 1), "text/plain"));
    assert_eq!(big.send(&secrets, soon()), Err("body over 64 KiB".into()));
    // deck.json rules (no hosts list): any https host, plain http only on the LAN.
    let e = request(&dir, "http://93.184.216.34/x", None)
        .send(&secrets, soon())
        .unwrap_err();
    assert!(e.contains("only allowed to hosts on your network"), "{e}");
    assert!(!dir.join("curls").exists(), "curl never ran");
    assert_eq!(
        request(&dir, "https://hooks.example.org/x", None).send(&secrets, soon()),
        Ok(200)
    );
}

#[test]
fn http_action_reports_non_2xx_redirects_and_caps() {
    let dir = temp_dir("act-caps");
    let secrets = gato_deck::secrets::Secrets::on_path("");
    let (port, _got) = answer("500 Internal Server Error", 0);
    let url = format!("http://127.0.0.1:{port}/x");
    assert_eq!(
        request(&dir, &url, Some(&["127.0.0.1"])).send(&secrets, soon()),
        Ok(500)
    );
    // A redirect is a status like any other: not followed.
    let (port, got) = answer("302 Found\r\nLocation: http://127.0.0.1:9/elsewhere", 0);
    let url = format!("http://127.0.0.1:{port}/x");
    assert_eq!(
        request(&dir, &url, Some(&["127.0.0.1"])).send(&secrets, soon()),
        Ok(302)
    );
    got.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(
        got.recv_timeout(Duration::from_millis(300)).is_err(),
        "one request only"
    );
    // A large response is not read past the cap; the status still counts.
    let (port, _got) = answer("200 OK", 1024 * 1024);
    let url = format!("http://127.0.0.1:{port}/x");
    assert_eq!(
        request(&dir, &url, Some(&["127.0.0.1"])).send(&secrets, soon()),
        Ok(200)
    );
    // Nothing listening: an error, not a status.
    let free = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{free}/x");
    let e = request(&dir, &url, Some(&["127.0.0.1"]))
        .send(&secrets, soon())
        .unwrap_err();
    assert!(e.contains("could not connect"), "{e}");
    // A server that never answers: stopped at the 5 s timeout.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/x", silent.local_addr().unwrap().port());
    let started = Instant::now();
    let e = request(&dir, &url, Some(&["127.0.0.1"]))
        .send(&secrets, soon())
        .unwrap_err();
    assert!(e.contains("timed out"), "{e}");
    assert!(
        started.elapsed() < Duration::from_secs(7),
        "{:?}",
        started.elapsed()
    );
    drop(silent);
}

// ------------------------------------------------------------------ pipewire

#[test]
fn pipewire_monitor_is_shared_and_follows_changes() {
    let dir = temp_dir("pw");
    let fx = fixtures().join("pw-dump");
    write_script(
        &dir.join("bin/pw-dump"),
        &format!(
            r#"echo x >> "{dir}/spawns"; cat "{fx}/initial.json"; sleep 1; cat "{fx}/mute-change.json"; exec sleep 60"#,
            dir = dir.display(),
            fx = fx.display()
        ),
    );
    let (mut hub, rx) = hub_for(&dir);
    let sink = spec("pipewire", &dir, json!({"target": "sink"}), &[]);
    let source = spec("pipewire", &dir, json!({"target": "source"}), &[]);
    let keys = want(&mut hub, &[&sink, &source]);
    let first = first_states(&rx, &keys, Duration::from_secs(3));
    assert_eq!(
        first[&keys[0]],
        json!({"volume": 30, "muted": false, "name": "Built-in Audio Analog Stereo"})
    );
    assert_eq!(
        first[&keys[1]],
        json!({"volume": 100, "muted": false, "name": "USB Microphone Mono"})
    );
    wait_for(&rx, &keys[1], Duration::from_secs(3), |o| {
        data(o).is_some_and(|d| d["muted"] == true)
    })
    .expect("mute change");
    let spawns = std::fs::read_to_string(dir.join("spawns")).unwrap();
    assert_eq!(spawns.lines().count(), 1, "one shared pw-dump");
}

// ------------------------------------------------------------------ mpris

#[test]
fn mpris_source_reads_players_over_busctl() {
    let dir = temp_dir("mpris");
    let fx = fixtures().join("mpris");
    write_script(
        &dir.join("bin/busctl"),
        &format!(
            r#"case "$*" in
  *monitor*) echo x >> "{dir}/monitors"; exec sleep 60 ;;
  *ListNames*) printf '{{"type":"as","data":[["org.freedesktop.DBus","org.mpris.MediaPlayer2.quiet","org.mpris.MediaPlayer2.loud.instance_1"]]}}\n' ;;
  *MediaPlayer2.quiet*) cat "{fx}/paused.jsonl" ;;
  *MediaPlayer2.loud*) cat "{fx}/playing.jsonl" ;;
  *) exit 1 ;;
esac"#,
            dir = dir.display(),
            fx = fx.display()
        ),
    );
    // No network in tests: curl fails as if the host did not resolve.
    write_script(
        &dir.join("bin/curl"),
        &format!(r#"echo x >> "{}/curls"; exit 6"#, dir.display()),
    );
    let (mut hub, rx) = hub_for(&dir);
    let active = spec("mpris", &dir, json!({"player": "active"}), &[]);
    let quiet = spec("mpris", &dir, json!({"player": "quiet"}), &[]);
    let keys = want(&mut hub, &[&active, &quiet]);
    let first = first_states(&rx, &keys, Duration::from_secs(5));
    let a = &first[&keys[0]];
    assert_eq!(a["title"], "Loud Song");
    assert_eq!(a["artist"], "Band One, Band Two");
    assert_eq!(a["status"], "Playing");
    assert_eq!(a["length"], 240);
    assert_eq!(a["position"], 61);
    assert!(
        a.get("art").is_none(),
        "the fake curl fails, so no art: {a}"
    );
    // Art from any host is tried (once: the failure is remembered).
    let curls = std::fs::read_to_string(dir.join("curls")).unwrap_or_default();
    assert_eq!(curls.lines().count(), 1, "{curls}");
    assert_eq!(first[&keys[1]]["title"], "Quiet Song");
    assert_eq!(
        std::fs::read_to_string(dir.join("monitors"))
            .unwrap()
            .lines()
            .count(),
        1,
        "one shared busctl monitor"
    );
}

#[test]
fn art_download_checks_signature() {
    let dir = temp_dir("art");
    let cache = dir.join("cache");
    let path = test_path(&dir);

    // The test server is plain http on loopback, which the art policy refuses, so downloads go
    // through `fetch_unchecked_for_tests` (the policy itself is unit-tested in art.rs).
    let fetch = |url: &str| art::fetch_unchecked_for_tests(&parse_url(url).unwrap(), &path, &cache);
    let port = serve(b"<html>not an image</html>".to_vec(), "text/html");
    let url = format!("http://127.0.0.1:{port}/a.png");
    assert_eq!(fetch(&url), None);

    let encode = |w: u32, h: u32| {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(w, h)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    };
    // A tiny file that would decode to a huge picture is refused before it is cached.
    let port = serve(encode(1025, 1), "image/png");
    let url = format!("http://127.0.0.1:{port}/huge.png");
    assert_eq!(fetch(&url), None);

    let png = encode(16, 16);
    let port = serve(png.clone(), "image/png");
    let url = format!("http://127.0.0.1:{port}/b.png");
    // The daemon's path refuses this URL (plain http to loopback) without fetching it.
    assert_eq!(art::fetch(&url, &path, &cache), None);
    let got = fetch(&url).expect("png accepted");
    assert!(got.starts_with(&cache), "{got:?}");
    assert_eq!(std::fs::read(&got).unwrap(), png);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&got), 0o600);
    assert_eq!(mode(&cache), 0o700);
    assert_eq!(
        art::fetch("http://art.example.test/c.png", &path, &cache),
        None
    );
    // Nothing but finished images is left in the cache folder.
    let names: Vec<_> = std::fs::read_dir(&cache).unwrap().flatten().collect();
    assert_eq!(names.len(), 1, "{names:?}");
}
