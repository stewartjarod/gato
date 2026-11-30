//! A short-lived client of the running daemon's socket for `gato`: one request, one answer,
//! short timeouts. `None` means no daemon answered (not running, stale socket, or too slow).

use crate::render::{Palette, Rgb};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long to wait for the daemon's answer.
const TIMEOUT: Duration = Duration::from_secs(1);

/// Longest event line read from the socket; a longer one ends the exchange (no answer).
const MAX_LINE: u64 = 1024 * 1024;

/// `read_line` that reads at most [`MAX_LINE`] bytes: `Some(true)` for a line, `Some(false)` at
/// end of input, `None` on an error or a line over the cap.
fn read_line(reader: &mut impl BufRead, line: &mut String) -> Option<bool> {
    let mut buf = Vec::new();
    let n = reader
        .by_ref()
        .take(MAX_LINE + 1)
        .read_until(b'\n', &mut buf)
        .ok()?;
    if n == 0 {
        return Some(false);
    }
    if buf.len() as u64 > MAX_LINE {
        return None;
    }
    *line = String::from_utf8_lossy(&buf).into_owned();
    Some(true)
}

/// Send `hello` plus `op` (if any) and return the first event named `ev`. Other events (the
/// daemon's unsolicited `hello`, `devices`, `page`, ...) are skipped.
fn ask(socket: &Path, op: Option<Value>, ev: &str) -> Option<Value> {
    let stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(TIMEOUT)).ok()?;
    let mut w = stream.try_clone().ok()?;
    let mut lines = json!({"op": "hello", "client": "gato", "version": 1}).to_string() + "\n";
    if let Some(op) = op {
        lines.push_str(&op.to_string());
        lines.push('\n');
    }
    w.write_all(lines.as_bytes()).ok()?;
    let deadline = Instant::now() + TIMEOUT;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    while Instant::now() < deadline {
        line.clear();
        if !read_line(&mut reader, &mut line)? {
            return None;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            if v["ev"] == ev {
                return Some(v);
            }
        }
    }
    None
}

/// What the daemon said to a command op.
#[derive(Debug, Clone, PartialEq)]
pub enum Sent {
    /// No daemon answered.
    NoDaemon,
    /// The op went through (no `error` event came back for it).
    Done,
    /// The daemon refused it: the `error` event's code and message.
    Refused { code: String, message: String },
    /// The daemon serves its maximum number of clients and closed this one.
    Busy,
}

/// The line a daemon with no free client slot sends before closing (`busy`, no `serial`).
fn is_busy_event(v: &Value) -> bool {
    v["ev"] == "error"
        && v["code"] == crate::server::BUSY_CODE
        && v["message"] == crate::server::BUSY_MESSAGE
        && v.get("serial").is_none()
}

/// True when the daemon answers a connection with its "too many clients" line, so `gato` can
/// say that instead of "not running".
pub fn is_busy(socket: &Path) -> bool {
    let Ok(stream) = UnixStream::connect(socket) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    read_line(&mut reader, &mut line) == Some(true)
        && serde_json::from_str::<Value>(&line).is_ok_and(|v| is_busy_event(&v))
}

/// Send one op and report whether the daemon accepted it. A `palette` request follows the op as
/// a barrier: the daemon answers one connection in order, so an `error` event (`bad-request` or
/// `unknown-op`) before the `palette` answer belongs to the op. Older daemons that do not know
/// `palette` answer with an `unknown-op` error naming it, which is not the op's.
pub fn command(socket: &Path, op: &Value) -> Sent {
    let Ok(stream) = UnixStream::connect(socket) else {
        return Sent::NoDaemon;
    };
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let _ = stream.set_write_timeout(Some(TIMEOUT));
    let Ok(mut w) = stream.try_clone() else {
        return Sent::NoDaemon;
    };
    let lines = format!(
        "{}\n{}\n{}\n",
        json!({"op": "hello", "client": "gato", "version": 1}),
        op,
        json!({"op": "palette"})
    );
    let mut reader = BufReader::new(stream);
    if w.write_all(lines.as_bytes()).is_err() {
        // A busy daemon may have closed us before the write; its line can still be read.
        let mut line = String::new();
        let busy = read_line(&mut reader, &mut line) == Some(true)
            && serde_json::from_str::<Value>(&line).is_ok_and(|v| is_busy_event(&v));
        return if busy { Sent::Busy } else { Sent::NoDaemon };
    }
    let deadline = Instant::now() + TIMEOUT;
    let mut line = String::new();
    while Instant::now() < deadline {
        line.clear();
        if read_line(&mut reader, &mut line) != Some(true) {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if is_busy_event(&v) {
            return Sent::Busy;
        }
        match v["ev"].as_str() {
            Some("palette") => break,
            Some("error") if matches!(v["code"].as_str(), Some("bad-request" | "unknown-op")) => {
                let message = v["message"].as_str().unwrap_or_default().to_string();
                if v["code"] == "unknown-op" && message.contains("palette") {
                    break;
                }
                return Sent::Refused {
                    code: v["code"].as_str().unwrap_or_default().to_string(),
                    message,
                };
            }
            _ => {}
        }
    }
    Sent::Done
}

/// What the daemon said to a query op (one that has an answer event).
#[derive(Debug, Clone, PartialEq)]
pub enum Asked {
    /// No daemon answered, or it answered without the event.
    NoDaemon,
    Busy,
    /// The daemon refused the op: the `error` event's code and message.
    Refused {
        code: String,
        message: String,
    },
    /// The answer event.
    Answer(Value),
}

/// Send one op and wait for its answer event `ev`, or the `error` that refuses it. A `palette`
/// request follows as a barrier (see [`command`]): reaching its answer first means no answer.
pub fn query(socket: &Path, op: &Value, ev: &str) -> Asked {
    let Ok(stream) = UnixStream::connect(socket) else {
        return Asked::NoDaemon;
    };
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let _ = stream.set_write_timeout(Some(TIMEOUT));
    let Ok(mut w) = stream.try_clone() else {
        return Asked::NoDaemon;
    };
    let lines = format!(
        "{}\n{}\n{}\n",
        json!({"op": "hello", "client": "gato", "version": 1}),
        op,
        json!({"op": "palette"})
    );
    let mut reader = BufReader::new(stream);
    // A busy daemon may close before the write; its line is still read below.
    let _ = w.write_all(lines.as_bytes());
    let deadline = Instant::now() + TIMEOUT;
    let mut line = String::new();
    while Instant::now() < deadline {
        line.clear();
        if read_line(&mut reader, &mut line) != Some(true) {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if is_busy_event(&v) {
            return Asked::Busy;
        }
        match v["ev"].as_str() {
            Some(e) if e == ev => return Asked::Answer(v),
            Some("palette") => break,
            Some("error") if matches!(v["code"].as_str(), Some("bad-request" | "unknown-op")) => {
                let message = v["message"].as_str().unwrap_or_default().to_string();
                if v["code"] == "unknown-op" && message.contains("palette") {
                    break;
                }
                return Asked::Refused {
                    code: v["code"].as_str().unwrap_or_default().to_string(),
                    message,
                };
            }
            _ => {}
        }
    }
    Asked::NoDaemon
}

/// The daemon's `hello` event (`{"ev":"hello","version","daemon","caps"?}`).
pub fn hello(socket: &Path) -> Option<Value> {
    ask(socket, None, "hello")
}

/// True when a `hello` event lists the capability `cap`.
pub fn has_cap(hello: &Value, cap: &str) -> bool {
    hello["caps"]
        .as_array()
        .is_some_and(|c| c.iter().any(|x| x == cap))
}

/// The decks the daemon knows: the `devices` array of its `devices` event.
pub fn devices(socket: &Path) -> Option<Vec<Value>> {
    let ev = ask(socket, Some(json!({"op": "devices"})), "devices")?;
    ev["devices"].as_array().cloned()
}

/// What a daemon says to a new client: its `hello`, the decks it knows (`devices`) and the
/// per-deck `error` events (`{"code": "permission"|"busy"|"nohid"|"open", "serial", "message"}`)
/// it replays on connect for decks it cannot open.
#[derive(Debug, Clone, PartialEq)]
pub struct Greeting {
    pub hello: Value,
    pub devices: Vec<Value>,
    pub deck_errors: Vec<Value>,
}

/// Connect, ask for `devices`, then `palette` as a barrier: the daemon queues its connect lines
/// (hello, devices, deck errors) before it reads any op, so everything it had to say about the
/// decks has arrived once the `palette` answer (or an older daemon's `unknown-op` error naming
/// it) does. `None` when no daemon answered with a `hello`, or a busy daemon turned us away.
pub fn greeting(socket: &Path) -> Option<Greeting> {
    let stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(TIMEOUT)).ok()?;
    let mut w = stream.try_clone().ok()?;
    let lines = format!(
        "{}\n{}\n{}\n",
        json!({"op": "hello", "client": "gato", "version": 1}),
        json!({"op": "devices"}),
        json!({"op": "palette"})
    );
    let mut reader = BufReader::new(stream);
    // A busy daemon may close before the write; its line is still read below.
    let _ = w.write_all(lines.as_bytes());
    let deadline = Instant::now() + TIMEOUT;
    let mut hello = None;
    let mut devices = Vec::new();
    let mut deck_errors: Vec<Value> = Vec::new();
    let mut line = String::new();
    while Instant::now() < deadline {
        line.clear();
        if read_line(&mut reader, &mut line) != Some(true) {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if is_busy_event(&v) {
            return None;
        }
        match v["ev"].as_str() {
            Some("hello") if hello.is_none() => hello = Some(v),
            Some("devices") => devices = v["devices"].as_array().cloned().unwrap_or_default(),
            Some("palette") => break,
            Some("error") if v["code"] == "unknown-op" => {
                if v["message"].as_str().is_some_and(|m| m.contains("palette")) {
                    break;
                }
            }
            Some("error") if v["serial"].is_string() => {
                // The latest word on a deck wins.
                let serial = v["serial"].clone();
                deck_errors.retain(|e| e["serial"] != serial);
                deck_errors.push(v);
            }
            _ => {}
        }
    }
    Some(Greeting {
        hello: hello?,
        devices,
        deck_errors,
    })
}

/// The keys palette the daemon draws with. `None` without a daemon or when an older daemon does
/// not know the `palette` op.
pub fn palette(socket: &Path) -> Option<Palette> {
    let ev = ask(socket, Some(json!({"op": "palette"})), "palette")?;
    let p = &ev["palette"];
    let c = |name: &str| p[name].as_str().and_then(Rgb::parse);
    Some(Palette {
        background: c("background")?,
        foreground: c("foreground")?,
        accent: c("accent")?,
        muted: c("muted")?,
        urgent: c("urgent")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn serve(dir: &Path, replies: &'static [&'static str]) -> std::path::PathBuf {
        let sock = dir.join("s.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            let mut w = conn.try_clone().unwrap();
            for r in replies {
                let _ = writeln!(w, "{r}");
            }
            // Keep the connection open until the client goes away.
            let _ = BufReader::new(conn).lines().count();
        });
        sock
    }

    #[test]
    fn answers_skip_other_events_and_missing_daemons_are_none() {
        let dir = crate::testutil::sock_tmp("dc");
        let sock = serve(
            &dir,
            &[
                r#"{"ev":"hello","version":1,"daemon":"0.2.1","caps":["v2"]}"#,
                r#"{"ev":"page","serial":"S","page":0}"#,
                r##"{"ev":"palette","palette":{"background":"#000000","foreground":"#ffffff","accent":"#ff0000","muted":"#808080","urgent":"#00ff00"}}"##,
            ],
        );
        let p = palette(&sock).unwrap();
        assert_eq!(p.accent, Rgb([0xff, 0, 0]));
        assert_eq!(hello(&dir.join("nope.sock")), None);
        // A socket file nobody listens on.
        let stale = dir.join("stale.sock");
        drop(UnixListener::bind(&stale).unwrap());
        assert_eq!(devices(&stale), None);
        assert!(has_cap(&serde_json::json!({"caps": ["v2"]}), "v2"));
        assert!(!has_cap(&serde_json::json!({"version": 1}), "v2"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_endless_line_from_the_socket_is_not_an_answer() {
        let dir = crate::testutil::sock_tmp("dcl");
        let sock = dir.join("s.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let chunk = vec![b'a'; 64 * 1024];
            // No newline, ever: stops only when the client hangs up.
            while conn.write_all(&chunk).is_ok() {}
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let s = sock.clone();
        std::thread::spawn(move || {
            let _ = tx.send(hello(&s));
        });
        let got = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the client kept reading an endless line");
        assert_eq!(got, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
