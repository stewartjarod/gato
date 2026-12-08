//! One obs-websocket v5 session over plain `ws://`: connect, upgrade, Hello / Identify /
//! Identified, then requests and events. Blocking, with short read timeouts so the caller can
//! interleave its own work; every step has a deadline.

use super::codec::{self, Response};
use crate::sources::stream::FloodGuard;
use serde_json::{Map, Value};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};
use tungstenite::protocol::{Role, WebSocketConfig};
use tungstenite::{Error as WsError, Message, WebSocket};

/// How long the TCP connect may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the upgrade, Hello and Identified may take in all.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// One read waits at most this long, so the caller gets control back often.
pub const POLL: Duration = Duration::from_millis(100);
/// The largest message (and frame) OBS may send (1 MiB, as the error says).
pub const MAX_MESSAGE: usize = 1024 * 1024;
/// With nothing heard for this long, the session sends a ping.
pub const KEEPALIVE: Duration = Duration::from_secs(30);
/// Once identified, a write may block this long (the handshake gets [`HANDSHAKE_TIMEOUT`]).
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(1);
/// A ping unanswered (nothing heard at all) for this long ends the session.
pub const PING_TIMEOUT: Duration = Duration::from_secs(10);

/// What one [`Session::poll`] read.
#[derive(Debug)]
pub enum Incoming {
    /// An event: its type and data.
    Event(String, Map<String, Value>),
    Response(Response),
    /// Nothing within [`POLL`], or a message the caller has no use for.
    Nothing,
}

/// The socket, with a cap on how long ONE websocket read may run in all. A read timeout only bounds a
/// single `read(2)`; a peer that drips a message one byte at a time keeps every `read(2)` short and
/// one `WebSocket::read` going for as long as the message takes. Past `until` this reports
/// `WouldBlock` (tungstenite keeps the partial message and resumes it on the next read).
struct Bounded {
    tcp: TcpStream,
    until: Instant,
    /// Past this a write reports `WouldBlock` instead of waiting on the peer's window.
    write_until: Instant,
}

impl Read for Bounded {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let now = Instant::now();
        if now >= self.until {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.tcp.set_read_timeout(Some(
            (self.until - now).min(POLL).max(Duration::from_millis(1)),
        ))?;
        self.tcp.read(buf)
    }
}

impl Write for Bounded {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let now = Instant::now();
        if now >= self.write_until {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.tcp.set_write_timeout(Some(
            (self.write_until - now)
                .min(POLL)
                .max(Duration::from_millis(1)),
        ))?;
        self.tcp.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

pub struct Session {
    ws: WebSocket<Bounded>,
    flood: FloodGuard,
    next_id: u64,
    last_heard: Instant,
    pinged: Option<Instant>,
}

/// 16 random bytes for `Sec-WebSocket-Key`, from `/dev/urandom`.
fn ws_key() -> String {
    let mut bytes = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if read.is_err() {
        // The key only has to differ between connections; it is not a secret.
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        bytes.copy_from_slice(&t.to_le_bytes());
    }
    codec::base64(&bytes)
}

/// Time left until `deadline`, at least a millisecond (a zero socket timeout means "forever").
fn left(deadline: Instant) -> Duration {
    deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1))
}

fn ws_reason(e: &WsError) -> String {
    match e {
        WsError::ConnectionClosed | WsError::AlreadyClosed => "OBS closed the connection".into(),
        WsError::Capacity(_) => "OBS sent a message over 1 MiB".into(),
        WsError::Io(io) => format!("the connection failed ({})", io.kind()),
        WsError::Protocol(_) | WsError::Utf8(_) => "OBS broke the websocket protocol".into(),
        _ => "the websocket failed".into(),
    }
}

fn would_block(e: &WsError) -> bool {
    matches!(e, WsError::Io(io) if matches!(io.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut))
}

/// Why a close frame ended the session.
fn close_reason(code: Option<u16>) -> String {
    match code {
        Some(codec::CLOSE_AUTH_FAILED) => "OBS refused the password".into(),
        Some(c) => format!("OBS closed the connection (code {c})"),
        None => "OBS closed the connection".into(),
    }
}

impl Session {
    /// Connect to `addr`, upgrade (`host` names it in the `Host` header) and identify, all
    /// before `deadline` (and within [`CONNECT_TIMEOUT`] for the TCP connect), subscribed to
    /// the `subscriptions` event categories.
    pub fn open(
        addr: SocketAddr,
        host: &str,
        password: Option<&str>,
        subscriptions: u64,
        deadline: Instant,
    ) -> Result<Session, String> {
        let stream = TcpStream::connect_timeout(&addr, left(deadline).min(CONNECT_TIMEOUT))
            .map_err(|e| match e.kind() {
                ErrorKind::ConnectionRefused => {
                    "nothing is listening (is OBS running with its websocket server on?)"
                        .to_string()
                }
                ErrorKind::TimedOut | ErrorKind::WouldBlock => "the connection timed out".into(),
                k => format!("could not connect ({k})"),
            })?;
        let _ = stream.set_nodelay(true);
        stream
            .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
            .map_err(|e| format!("socket setup failed ({})", e.kind()))?;
        let leftover = upgrade(&stream, host, addr.port(), deadline)?;
        let stream = Bounded {
            tcp: stream,
            until: Instant::now(),
            write_until: Instant::now(),
        };
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let ws = WebSocket::from_partially_read(stream, leftover, Role::Client, Some(config));
        let mut s = Session {
            ws,
            flood: FloodGuard::new(),
            next_id: 0,
            last_heard: Instant::now(),
            pinged: None,
        };
        s.identify(password, subscriptions, deadline)?;
        s.ws.get_ref()
            .tcp
            .set_write_timeout(Some(WRITE_TIMEOUT))
            .map_err(|e| format!("socket setup failed ({})", e.kind()))?;
        Ok(s)
    }

    /// Wait for Hello, answer with Identify (and the auth string), wait for Identified.
    fn identify(
        &mut self,
        password: Option<&str>,
        subscriptions: u64,
        deadline: Instant,
    ) -> Result<(), String> {
        let hello = self.wait_for(codec::OP_HELLO, deadline, "OBS did not say hello in time")?;
        let auth = match codec::hello_challenge(&hello)? {
            None => None,
            Some(c) => {
                let pw = password.ok_or(
                    "OBS asks for a password: give the block a password input from the keyring \
                     (secret:<name>)",
                )?;
                Some(codec::auth_string(pw, &c.salt, &c.challenge))
            }
        };
        self.send_text(codec::identify(auth.as_deref(), subscriptions), deadline)?;
        self.wait_for(
            codec::OP_IDENTIFIED,
            deadline,
            "OBS did not accept the session in time",
        )?;
        Ok(())
    }

    /// Read until a message with op `op`; anything else before it is skipped.
    fn wait_for(
        &mut self,
        op: u64,
        deadline: Instant,
        late: &str,
    ) -> Result<Map<String, Value>, String> {
        loop {
            if Instant::now() >= deadline {
                return Err(late.into());
            }
            if let Some(text) = self.read_text(left(deadline).min(POLL))? {
                let (got, d) = codec::parse_message(&text)?;
                if got == op {
                    return Ok(d);
                }
            }
        }
    }

    /// One read, in `budget` at most in all (a message that trickles in finishes over later reads): a text
    /// message, or `None` (nothing in time, or a control frame).
    fn read_text(&mut self, budget: Duration) -> Result<Option<String>, String> {
        self.ws.get_mut().until = Instant::now() + budget;
        match self.ws.read() {
            Ok(msg) => {
                self.last_heard = Instant::now();
                self.pinged = None;
                if self.flood.line() {
                    return Err("OBS sent too many messages".into());
                }
                match msg {
                    Message::Text(t) => Ok(Some(t.as_str().to_string())),
                    Message::Close(frame) => Err(close_reason(frame.map(|f| u16::from(f.code)))),
                    _ => Ok(None),
                }
            }
            Err(e) if would_block(&e) => Ok(None),
            Err(e) => Err(ws_reason(&e)),
        }
    }

    /// Write `text` completely before `deadline`. A send that cannot finish is an error: the
    /// half-written message would otherwise sit in the websocket buffer and be flushed after the
    /// caller gave up, so the session ends and the buffer goes with it.
    fn send_text(&mut self, text: String, deadline: Instant) -> Result<(), String> {
        const STUCK: &str = "OBS stopped accepting requests";
        self.ws.get_mut().write_until = deadline;
        let mut result = self.ws.send(Message::text(text));
        while matches!(&result, Err(e) if would_block(e)) {
            if Instant::now() >= deadline {
                return Err(STUCK.into());
            }
            result = self.ws.flush();
        }
        result.map_err(|e| ws_reason(&e))
    }

    /// Change the event subscriptions (OBS answers with another Identified, which
    /// [`Session::poll`] skips).
    pub fn reidentify(&mut self, subscriptions: u64) -> Result<(), String> {
        self.send_text(
            codec::reidentify(subscriptions),
            Instant::now() + WRITE_TIMEOUT,
        )
    }

    /// Send a request; returns its id.
    pub fn send(
        &mut self,
        request_type: &str,
        data: &Map<String, Value>,
    ) -> Result<String, String> {
        self.send_by(request_type, data, Instant::now() + WRITE_TIMEOUT)
    }

    /// [`Session::send`], written out completely before `deadline` (at most [`WRITE_TIMEOUT`]).
    pub fn send_by(
        &mut self,
        request_type: &str,
        data: &Map<String, Value>,
        deadline: Instant,
    ) -> Result<String, String> {
        self.next_id += 1;
        let id = format!("g{}", self.next_id);
        let deadline = deadline.min(Instant::now() + WRITE_TIMEOUT);
        self.send_text(codec::request(request_type, &id, data), deadline)?;
        Ok(id)
    }

    /// Read once (waiting at most [`POLL`]) and keep the session alive: a ping after
    /// [`KEEPALIVE`] of silence, and an error when that ping goes unanswered for
    /// [`PING_TIMEOUT`].
    pub fn poll(&mut self) -> Result<Incoming, String> {
        let got = match self.read_text(POLL)? {
            None => Incoming::Nothing,
            Some(text) => {
                let (op, d) = codec::parse_message(&text)?;
                match op {
                    codec::OP_EVENT => {
                        let kind = d.get("eventType").and_then(Value::as_str).unwrap_or("");
                        let data = d
                            .get("eventData")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        Incoming::Event(kind.to_string(), data)
                    }
                    codec::OP_REQUEST_RESPONSE => match codec::parse_response(&d) {
                        Some(r) => Incoming::Response(r),
                        None => Incoming::Nothing,
                    },
                    _ => Incoming::Nothing,
                }
            }
        };
        match self.pinged {
            Some(at) if at.elapsed() >= PING_TIMEOUT => {
                return Err("OBS stopped answering".into());
            }
            None if self.last_heard.elapsed() >= KEEPALIVE => {
                self.ws.get_mut().write_until = Instant::now() + WRITE_TIMEOUT;
                match self.ws.send(Message::Ping(Default::default())) {
                    Ok(()) => {}
                    // A ping left queued is harmless: PING_TIMEOUT ends the session if unanswered.
                    Err(e) if would_block(&e) => {}
                    Err(e) => return Err(ws_reason(&e)),
                }
                self.pinged = Some(Instant::now());
            }
            _ => {}
        }
        Ok(got)
    }

    /// Send a close frame (best effort) and drop the connection.
    pub fn close(mut self) {
        let _ = self.ws.close(None);
        let _ = self.ws.flush();
    }
}

/// Send the upgrade request and read the reply head (at most [`codec::MAX_UPGRADE_REPLY`]
/// bytes) before `deadline`. Returns whatever came after the head (the start of the first
/// websocket frame).
fn upgrade(
    mut stream: &TcpStream,
    host: &str,
    port: u16,
    deadline: Instant,
) -> Result<Vec<u8>, String> {
    let key = ws_key();
    stream
        .write_all(codec::upgrade_request(host, port, &key).as_bytes())
        .map_err(|e| format!("could not send the upgrade ({})", e.kind()))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(end) = codec::head_end(&buf) {
            if end > codec::MAX_UPGRADE_REPLY {
                return Err("the server's upgrade reply is too long".into());
            }
            codec::check_upgrade_reply(&buf[..end], &key)?;
            return Ok(buf[end..].to_vec());
        }
        if buf.len() > codec::MAX_UPGRADE_REPLY {
            return Err("the server's upgrade reply is too long".into());
        }
        if Instant::now() >= deadline {
            return Err("the server did not answer the upgrade in time".into());
        }
        stream
            .set_read_timeout(Some(left(deadline).min(POLL)))
            .map_err(|e| format!("socket setup failed ({})", e.kind()))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Err("the server closed the connection during the upgrade".into()),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("the upgrade failed ({})", e.kind())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn a_write_past_its_deadline_is_refused_not_waited_on() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let mut b = Bounded {
            tcp,
            until: Instant::now(),
            write_until: Instant::now(),
        };
        assert_eq!(b.write(b"x").unwrap_err().kind(), ErrorKind::WouldBlock);
        b.write_until = Instant::now() + Duration::from_secs(1);
        assert_eq!(b.write(b"x").unwrap(), 1);
    }
}
