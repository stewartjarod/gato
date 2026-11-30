//! The `http` state behavior: fetch JSON every `every` seconds (default 60, at least 10), and
//! the request the `http` action sends ([`HttpRequest`]).
//!
//! - `url` (template; secret inputs render empty) is checked with [`scope::check_url`] before
//!   every request, and curl is given only the URL rebuilt from the checked pieces.
//! - `path`: a dot path into the JSON (`a.b.0.c`). An object result is the state; anything else
//!   becomes `{"value": …}`.
//! - `headers`: name → template. A value may be `"secret:<name>"`, and a template may use a
//!   secret input: both are resolved on the worker thread right before the request.
//!
//! curl runs as `curl -q … -K -`: the URL and headers go in a config on stdin, so neither
//! headers nor secrets are ever on argv; `-q` keeps `~/.curlrc` out. 5 s timeout, 256 KiB body
//! (`--max-filesize` and the runner's cap), `--proto =https` (`=http,https` for a LAN host), no
//! redirects.
//!
//! A LAN host ([`crate::lan`]) also gets `noproxy = "*"` (a proxy from the environment would
//! look the name up itself), and a `.local` name is looked up by the daemon and pinned with
//! `resolve = "host:port:addr"`, after every address it has was checked to be private.

use super::SourceSpec;
use crate::actions::{run_bounded_input, size_text};
use crate::lan::Resolver;
use crate::paths;
use crate::render::LiveOutcome;
use crate::scope::{check_url, parse_url, CheckedUrl};
use crate::secrets::{secret_name, Secrets};
use crate::template::{render_str, Scope};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

pub const BODY_CAP: usize = 256 * 1024;
pub const TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_EVERY: u64 = 60;
pub const MIN_EVERY: u64 = 10;
/// The most of an `http` action's response curl reads (it is discarded, except the status).
pub const RESPONSE_CAP: usize = 64 * 1024;
/// The largest `http` action body, as sent.
pub const MAX_REQUEST_BODY: usize = 64 * 1024;

const KEYS: &[&str] = &["url", "path", "every", "headers"];

pub(crate) fn header_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c))
}

/// No CR, LF or NUL: any of them would start a new curl config option or header.
pub(crate) fn single_line(s: &str) -> bool {
    !s.contains(['\r', '\n', '\0'])
}

pub fn validate(params: &Map<String, Value>) -> Result<(), String> {
    super::known_params("http", params, KEYS)?;
    match params.get("url") {
        Some(Value::String(s)) if !s.trim().is_empty() && single_line(s) => {}
        _ => return Err("http needs a non-empty, single-line string 'url'".into()),
    }
    match params.get("path") {
        None | Some(Value::String(_)) => {}
        Some(_) => return Err("http: 'path' must be a string".into()),
    }
    match params.get("every") {
        None => {}
        Some(v) if v.as_u64().is_some_and(|n| n >= MIN_EVERY) => {}
        Some(_) => {
            return Err(format!(
                "http: 'every' must be a whole number of seconds, {MIN_EVERY} or more"
            ))
        }
    }
    match params.get("headers") {
        None => {}
        Some(Value::Object(h)) => {
            for (name, v) in h {
                if !header_name_ok(name) {
                    return Err(format!("http: bad header name '{name}'"));
                }
                match v {
                    Value::String(s) if single_line(s) => {}
                    _ => return Err(format!("http: header '{name}' must be a one-line string")),
                }
            }
        }
        Some(_) => return Err("http: 'headers' must be an object".into()),
    }
    Ok(())
}

/// An http source ready to poll.
#[derive(Debug)]
pub struct HttpPlan {
    /// Rendered, not yet checked (it is checked before every request).
    url: String,
    path: Option<String>,
    /// Name and template.
    headers: Vec<(String, String)>,
    /// The control's inputs as written (secrets still placeholders).
    inputs: BTreeMap<String, Value>,
    hosts: Vec<String>,
    base_path: OsString,
    resolver: Resolver,
    pub every: u64,
}

pub fn prepare(
    spec: &SourceSpec,
    base_path: &OsString,
    resolver: &Resolver,
) -> Result<HttpPlan, String> {
    validate(&spec.params)?;
    let url = spec.param_text("url").unwrap_or_default();
    let headers = spec
        .params
        .get("headers")
        .and_then(Value::as_object)
        .map(|h| {
            h.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default();
    Ok(HttpPlan {
        url,
        path: spec.param_text("path").filter(|p| !p.is_empty()),
        headers,
        inputs: spec.inputs.clone(),
        hosts: spec.hosts.clone(),
        base_path: base_path.clone(),
        resolver: resolver.clone(),
        every: spec
            .params
            .get("every")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_EVERY)
            .max(MIN_EVERY),
    })
}

/// A curl config value: double-quoted, with backslash, `"`, CR, LF and tab escaped (curl reads
/// `\n`, `\r` and `\t` back as those characters). Callers refuse NUL.
fn quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What a request needs on top of the URL and headers, written into the curl config too.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct CurlOpts {
    /// `host:port:addr`: connect there instead of looking the name up.
    pub resolve: Option<String>,
    /// `noproxy = "*"`: never through a proxy from the environment.
    pub noproxy: bool,
    /// `POST` or `PUT`.
    pub request: Option<&'static str>,
    /// Sent as is with `data-raw` (never `data`, which reads a file for a leading `@`).
    pub data: Option<String>,
}

/// The options a checked URL needs: for a LAN host no proxy, and for a `.local` name the address
/// it was checked against ([`Resolver::pin`]). Blocking (a name lookup): worker threads only.
pub fn lan_opts(url: &CheckedUrl, resolver: &Resolver) -> Result<CurlOpts, String> {
    let mut opts = CurlOpts::default();
    if url.is_lan() {
        opts.noproxy = true;
        if let Some(ip) = resolver.pin(&url.host)? {
            opts.resolve = Some(format!("{}:{}:{ip}", url.host, url.port));
        }
    }
    Ok(opts)
}

/// The config curl reads from stdin: the checked URL and the headers.
pub fn curl_config(url: &CheckedUrl, headers: &[(String, String)]) -> Result<Vec<u8>, String> {
    curl_config_with(url, headers, &CurlOpts::default())
}

/// [`curl_config`] with the extra options.
pub fn curl_config_with(
    url: &CheckedUrl,
    headers: &[(String, String)],
    opts: &CurlOpts,
) -> Result<Vec<u8>, String> {
    let mut cfg = format!("url = {}\n", quoted(&url.url));
    for (name, value) in headers {
        if !header_name_ok(name) || !single_line(value) {
            return Err(format!("header '{name}' is not a single line"));
        }
        cfg.push_str(&format!(
            "header = {}\n",
            quoted(&format!("{name}: {value}"))
        ));
    }
    if let Some(r) = &opts.resolve {
        cfg.push_str(&format!("resolve = {}\n", quoted(r)));
    }
    if opts.noproxy {
        cfg.push_str("noproxy = \"*\"\n");
    }
    if let Some(m) = opts.request {
        cfg.push_str(&format!("request = {}\n", quoted(m)));
    }
    if let Some(d) = &opts.data {
        if d.contains('\0') {
            return Err("the body has a NUL character".into());
        }
        cfg.push_str(&format!("data-raw = {}\n", quoted(d)));
    }
    Ok(cfg.into_bytes())
}

/// `curl -q -sS --fail --max-time 5 --max-filesize <cap> --proto <…> [extra…] -K -`, found on
/// `base_path`.
pub fn curl_command(
    base_path: &OsString,
    url: &CheckedUrl,
    max_bytes: usize,
    extra: &[&std::ffi::OsStr],
) -> Result<Command, String> {
    curl_command_inner(base_path, url, max_bytes, extra, true)
}

fn curl_command_inner(
    base_path: &OsString,
    url: &CheckedUrl,
    max_bytes: usize,
    extra: &[&std::ffi::OsStr],
    fail: bool,
) -> Result<Command, String> {
    // curl comes from the daemon's PATH, while secret-tool is pinned to /usr/bin first: secret-tool
    // is how every secret enters the daemon, so it must not be swappable. The daemon's PATH is the
    // user's own (the user unit), anyone who can change it can already run code as the user, and
    // a curl outside /usr/bin stays usable. Secrets reach curl only in its config on stdin, never
    // argv. Shell commands run through the pinned /bin/sh (actions::SHELL).
    let curl = paths::find_in(base_path, "curl").ok_or("curl is not installed")?;
    let mut cmd = Command::new(curl);
    cmd.args(["-q", "-sS"]);
    if fail {
        cmd.arg("--fail");
    }
    cmd.arg("--max-time")
        .arg(TIMEOUT.as_secs().to_string())
        .arg("--max-filesize")
        .arg(max_bytes.to_string())
        .arg("--proto")
        .arg(if url.is_lan() {
            "=http,https"
        } else {
            "=https"
        })
        .args(extra)
        .args(["-K", "-"]);
    Ok(cmd)
}

/// Why curl failed, from its exit code.
pub fn curl_error(code: Option<i32>, cap: usize) -> String {
    match code {
        Some(6) => "could not resolve the host".into(),
        Some(7) => "could not connect".into(),
        Some(22) => "the server returned an error".into(),
        Some(28) => "timed out".into(),
        Some(63) => format!("body over {}", size_text(cap)),
        Some(c) => format!("curl failed (exit {c})"),
        None => "curl was killed".into(),
    }
}

/// Follow a dot path (`a.b.0`) into a JSON value.
pub fn at_path<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(v, |cur, p| match cur {
        Value::Object(m) => m.get(p),
        Value::Array(a) => a.get(p.parse::<usize>().ok()?),
        _ => None,
    })
}

/// Header values with secrets resolved: a `"secret:<name>"` value, or a template whose secret
/// inputs take their keyring values. `inputs` are the control's inputs as written.
pub fn resolve_headers(
    headers: &[(String, String)],
    inputs: &BTreeMap<String, Value>,
    secrets: &Secrets,
) -> Result<Vec<(String, String)>, String> {
    let mentions_secret = |tpl: &str| {
        inputs
            .iter()
            .any(|(k, v)| secret_name(v).is_some() && tpl.contains(&format!("input.{k}")))
    };
    let mut inputs = inputs.clone();
    if headers.iter().any(|(_, t)| mentions_secret(t)) {
        for v in inputs.values_mut() {
            *v = secrets.resolve(v)?;
        }
    }
    let empty = Value::Object(Map::new());
    let scope = Scope {
        state: &empty,
        input: &inputs,
    };
    headers
        .iter()
        .map(|(name, tpl)| {
            let value = match secret_name(&Value::String(tpl.clone())) {
                Some(secret) => secrets.lookup(secret)?,
                None => render_str(tpl, &scope),
            };
            Ok((name.clone(), value))
        })
        .collect()
}

impl HttpPlan {
    /// One request (blocking, on a worker thread).
    pub fn run(&self, secrets: &Secrets, cancel: &AtomicBool) -> LiveOutcome {
        match self.fetch(secrets, cancel) {
            Ok(v) => super::shared::state(v),
            Err(e) => LiveOutcome::Failed(e),
        }
    }

    fn fetch(&self, secrets: &Secrets, cancel: &AtomicBool) -> Result<Value, String> {
        let url = check_url(&self.url, &self.hosts)?;
        let opts = lan_opts(&url, &self.resolver)?;
        let headers = resolve_headers(&self.headers, &self.inputs, secrets)?;
        let config = curl_config_with(&url, &headers, &opts)?;
        let mut cmd = curl_command(&self.base_path, &url, BODY_CAP, &[])?;
        let out = run_bounded_input(
            &mut cmd,
            TIMEOUT + Duration::from_secs(1),
            BODY_CAP,
            Some(cancel),
            Some(config),
        )?;
        if out.timed_out {
            return Err("timed out".into());
        }
        if !out.success() {
            return Err(curl_error(out.status.and_then(|s| s.code()), BODY_CAP));
        }
        let body: Value =
            serde_json::from_str(&out.stdout).map_err(|e| format!("bad JSON: {e}"))?;
        let picked = match &self.path {
            Some(p) => at_path(&body, p).ok_or_else(|| format!("no '{p}' in the response"))?,
            None => &body,
        };
        Ok(match picked {
            Value::Object(_) => picked.clone(),
            other => Value::Object(Map::from_iter([("value".to_string(), other.clone())])),
        })
    }
}

/// An `http` action's request: rendered on the daemon thread (secrets still placeholders), sent
/// on a worker by [`HttpRequest::send`].
#[derive(Debug)]
pub struct HttpRequest {
    /// `POST` or `PUT`.
    pub method: &'static str,
    /// Rendered, not yet checked.
    pub url: String,
    /// The block's hosts the url must use; `None` for a url written out in deck.json, which may
    /// reach any https host, or a LAN host over plain http.
    pub hosts: Option<Vec<String>>,
    /// Name and template; secrets are resolved right before the request.
    pub headers: Vec<(String, String)>,
    /// The control's inputs as written (secrets still placeholders).
    pub inputs: BTreeMap<String, Value>,
    /// The rendered body and its default `Content-Type`.
    pub body: Option<(String, &'static str)>,
    pub base_path: OsString,
    pub resolver: Resolver,
}

/// The reason in a URL check error on `url`, without the URL (log lines name the host, never
/// the path): the check's `"<url>: "` prefix (or its escaped form, for a refused character) is
/// cut off, and anything else becomes a fixed phrase.
pub fn url_reason(url: &str, e: String) -> String {
    let plain = format!("{url}: ");
    let escaped = format!("{}: ", url.escape_debug());
    match e.strip_prefix(&plain).or_else(|| e.strip_prefix(&escaped)) {
        Some(r) => r.to_string(),
        None => "the url is not allowed".into(),
    }
}

impl HttpRequest {
    /// The url's host for log lines (`?` when it does not parse).
    pub fn host(&self) -> String {
        parse_url(&self.url).map_or_else(|_| "?".into(), |c| c.host)
    }

    /// Send the request (blocking, on a worker) and return the response status; the response
    /// itself is read up to [`RESPONSE_CAP`] and thrown away. Errors never contain the url's path
    /// or query. `deadline` bounds the whole send (secret and name lookups included); curl gets
    /// at most [`TIMEOUT`].
    pub fn send(&self, secrets: &Secrets, deadline: Instant) -> Result<u16, String> {
        let url = match &self.hosts {
            Some(hosts) => check_url(&self.url, hosts),
            None => parse_url(&self.url),
        }
        .map_err(|e| url_reason(&self.url, e))?;
        let mut opts = lan_opts(&url, &self.resolver)?;
        let mut headers = resolve_headers(&self.headers, &self.inputs, secrets)?;
        opts.request = Some(self.method);
        match &self.body {
            Some((text, kind)) => {
                if text.len() > MAX_REQUEST_BODY {
                    return Err(format!("body over {}", size_text(MAX_REQUEST_BODY)));
                }
                if !headers
                    .iter()
                    .any(|(n, _)| n.eq_ignore_ascii_case("content-type"))
                {
                    headers.push(("Content-Type".into(), kind.to_string()));
                }
                opts.data = Some(text.clone());
            }
            // No body: no data and no Content-Type (curl sends the bare method).
            None => {}
        }
        let config = curl_config_with(&url, &headers, &opts)?;
        let extra = ["-o", "/dev/null", "-w", "%{http_code}"].map(std::ffi::OsStr::new);
        let mut cmd = curl_command_inner(&self.base_path, &url, RESPONSE_CAP, &extra, false)?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("timed out".into());
        }
        let out = run_bounded_input(
            &mut cmd,
            left.min(TIMEOUT + Duration::from_secs(1)),
            64,
            None,
            Some(config),
        )?;
        if out.timed_out {
            return Err("timed out".into());
        }
        // `%{http_code}` is `000` when no response came; a response over the cap (exit 63)
        // still has its status.
        match out.stdout.trim().parse::<u16>() {
            Ok(code) if code >= 100 => Ok(code),
            _ => Err(curl_error(out.status.and_then(|s| s.code()), RESPONSE_CAP)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_quotes_and_refuses_newlines() {
        let url = check_url("https://a.test/x?q=\"1\"", &["a.test".into()]);
        assert!(url.is_err(), "quotes are refused in URLs");
        let url = check_url("https://a.test/x", &["a.test".into()]).unwrap();
        let cfg = curl_config(&url, &[("X-A".into(), "va\\l\"ue".into())]).unwrap();
        assert_eq!(
            String::from_utf8(cfg).unwrap(),
            "url = \"https://a.test:443/x\"\nheader = \"X-A: va\\\\l\\\"ue\"\n"
        );
        assert!(curl_config(&url, &[("X".into(), "a\nurl = x".into())]).is_err());
        assert!(curl_config(&url, &[("Bad Name".into(), "x".into())]).is_err());
    }

    #[test]
    fn dot_paths() {
        let v = json!({"a": {"b": [10, {"c": 3}]}});
        assert_eq!(at_path(&v, "a.b.1.c"), Some(&json!(3)));
        assert_eq!(at_path(&v, "a.b.0"), Some(&json!(10)));
        assert_eq!(at_path(&v, "a.x"), None);
    }
}
