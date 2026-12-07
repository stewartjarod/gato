//! A fake obs-websocket v5 server on 127.0.0.1, built with tungstenite like the daemon's
//! client: hand-written upgrade, Hello (with an auth challenge when it has a password),
//! Identify, Identified, canned answers and pushed events. Modes misbehave on purpose.

use gato_deck::obs::codec;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{CloseFrame, Role};
use tungstenite::{Message, WebSocket};

pub const SALT: &str = "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=";
pub const CHALLENGE: &str = "+IxH4CnCiqpX1rM9scsNynZzbOe4KhDeYcTNS3PDaeY=";

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    /// A well-behaved OBS.
    Normal,
    /// Upgrades, then never says hello.
    Silent,
    /// Sends a 2 MiB message right after the upgrade.
    Huge,
    /// Says hello, identifies, then sends events as fast as it can.
    Flood,
    /// Says hello and identifies, then never answers a request.
    Mute,
    /// Upgrades, then drips one huge message a byte at a time, each byte inside the client's read timeout.
    Drip,
}

/// What the fake OBS reports, and what it saw.
pub struct Fake {
    pub port: u16,
    /// Every text frame a client sent, in order.
    pub frames: Arc<Mutex<Vec<String>>>,
    /// When each connection was accepted.
    pub accepts: Arc<Mutex<Vec<Instant>>>,
    /// Events to push to every open session.
    pub events: Arc<Mutex<Vec<String>>>,
    /// Connections that are still open.
    pub open: Arc<Mutex<usize>>,
    pub stop: Arc<AtomicBool>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Fake {
    pub fn start(mode: Mode, password: Option<&str>) -> Fake {
        Fake::start_on(0, mode, password)
    }

    /// A free port nothing listens on yet (for [`Fake::start_on`] later).
    pub fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    /// [`Fake::start`] on a given port (0: any free one).
    pub fn start_on(port: u16, mode: Mode, password: Option<&str>) -> Fake {
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let fake = Fake {
            port,
            frames: Arc::default(),
            accepts: Arc::default(),
            events: Arc::default(),
            open: Arc::default(),
            stop: Arc::default(),
        };
        let (frames, accepts, events, open, stop) = (
            fake.frames.clone(),
            fake.accepts.clone(),
            fake.events.clone(),
            fake.open.clone(),
            fake.stop.clone(),
        );
        let password = password.map(str::to_string);
        std::thread::spawn(move || {
            let mut seen = 0usize;
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((s, _)) => {
                        accepts.lock().unwrap().push(Instant::now());
                        *open.lock().unwrap() += 1;
                        seen += 1;
                        let (frames, events, open, stop, password) = (
                            frames.clone(),
                            events.clone(),
                            open.clone(),
                            stop.clone(),
                            password.clone(),
                        );
                        std::thread::spawn(move || {
                            let _ = session(s, mode, password.as_deref(), &frames, &events, &stop);
                            *open.lock().unwrap() -= 1;
                        });
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
            let _ = seen;
        });
        fake
    }

    pub fn push(&self, event_type: &str, data: Value) {
        self.events.lock().unwrap().push(
            json!({"op": 5, "d": {"eventType": event_type, "eventIntent": 1, "eventData": data}})
                .to_string(),
        );
    }

    pub fn frames(&self) -> Vec<Value> {
        self.frames
            .lock()
            .unwrap()
            .iter()
            .map(|f| serde_json::from_str(f).unwrap())
            .collect()
    }

    /// Requests clients sent, as `(requestType, requestData)`.
    pub fn requests(&self) -> Vec<(String, Value)> {
        self.frames()
            .into_iter()
            .filter(|f| f["op"] == 6)
            .map(|f| {
                (
                    f["d"]["requestType"].as_str().unwrap().to_string(),
                    f["d"]["requestData"].clone(),
                )
            })
            .collect()
    }

    pub fn accepts(&self) -> Vec<Instant> {
        self.accepts.lock().unwrap().clone()
    }

    pub fn open(&self) -> usize {
        *self.open.lock().unwrap()
    }
}

/// Read the client's upgrade request and switch to a websocket.
fn upgrade(mut s: TcpStream) -> std::io::Result<WebSocket<TcpStream>> {
    let mut buf = Vec::new();
    let mut b = [0u8; 1];
    while codec::head_end(&buf).is_none() {
        if s.read(&mut b)? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.push(b[0]);
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let key = head
        .lines()
        .find_map(|l| l.strip_prefix("Sec-WebSocket-Key: "))
        .unwrap_or("")
        .trim()
        .to_string();
    assert!(head.starts_with("GET / HTTP/1.1\r\n"), "{head}");
    assert!(head.contains("Sec-WebSocket-Protocol: obswebsocket.json\r\n"));
    write!(
        s,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\nSec-WebSocket-Protocol: obswebsocket.json\r\n\r\n",
        codec::accept_key(&key)
    )?;
    Ok(WebSocket::from_raw_socket(s, Role::Server, None))
}

fn send(ws: &mut WebSocket<TcpStream>, v: Value) -> tungstenite::Result<()> {
    ws.send(Message::text(v.to_string()))
}

/// Read one text message (or `None` on a timeout).
fn recv(
    ws: &mut WebSocket<TcpStream>,
    frames: &Mutex<Vec<String>>,
) -> tungstenite::Result<Option<Value>> {
    match ws.read() {
        Ok(Message::Text(t)) => {
            frames.lock().unwrap().push(t.as_str().to_string());
            Ok(Some(serde_json::from_str(t.as_str()).unwrap()))
        }
        Ok(Message::Close(_)) => Err(tungstenite::Error::ConnectionClosed),
        Ok(_) => Ok(None),
        Err(tungstenite::Error::Io(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// The answer the fake gives to one request.
fn answer(kind: &str, data: &Value) -> (bool, Value) {
    match kind {
        "GetCurrentProgramScene" => (
            true,
            json!({"sceneName": "Intro", "currentProgramSceneName": "Intro"}),
        ),
        "GetStreamStatus" => (true, json!({"outputActive": false})),
        "GetRecordStatus" => (true, json!({"outputActive": true})),
        "GetStudioModeEnabled" => (true, json!({"studioModeEnabled": true})),
        "GetCurrentPreviewScene" => (true, json!({"sceneName": "Next"})),
        "GetInputMute" if data["inputName"] == "Mic" => (true, json!({"inputMuted": true})),
        "GetInputMute" => (false, Value::Null),
        "SetCurrentProgramScene" if data["sceneName"] == "Missing" => (false, Value::Null),
        _ => (true, Value::Null),
    }
}

fn session(
    s: TcpStream,
    mode: Mode,
    password: Option<&str>,
    frames: &Mutex<Vec<String>>,
    events: &Mutex<Vec<String>>,
    stop: &AtomicBool,
) -> tungstenite::Result<()> {
    let mut ws = upgrade(s)?;
    ws.get_ref()
        .set_read_timeout(Some(Duration::from_millis(20)))?;
    match mode {
        Mode::Silent => {
            while !stop.load(Ordering::SeqCst) {
                recv(&mut ws, frames)?;
            }
            return Ok(());
        }
        Mode::Drip => {
            // A text frame header for 60000 bytes, then one byte every 30 ms.
            let tcp = ws.get_mut();
            tcp.write_all(&[0x81, 126, 0xEA, 0x60])?;
            while !stop.load(Ordering::SeqCst) {
                if tcp.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            return Ok(());
        }
        Mode::Huge => {
            ws.send(Message::text("x".repeat(2 * 1024 * 1024)))?;
            while !stop.load(Ordering::SeqCst) {
                recv(&mut ws, frames)?;
            }
            return Ok(());
        }
        _ => {}
    }
    let mut hello = json!({"op": 0, "d": {"obsWebSocketVersion": "5.5.0", "rpcVersion": 1}});
    if password.is_some() {
        hello["d"]["authentication"] = json!({"challenge": CHALLENGE, "salt": SALT});
    }
    send(&mut ws, hello)?;
    let identify = loop {
        if let Some(v) = recv(&mut ws, frames)? {
            break v;
        }
    };
    assert_eq!(identify["op"], 1);
    if let Some(pw) = password {
        if identify["d"]["authentication"] != codec::auth_string(pw, SALT, CHALLENGE) {
            ws.close(Some(CloseFrame {
                code: CloseCode::from(4009),
                reason: "Authentication failed.".into(),
            }))?;
            // Let the close go out before the socket drops.
            for _ in 0..10 {
                if recv(&mut ws, frames).is_err() {
                    break;
                }
            }
            return Ok(());
        }
    }
    send(&mut ws, json!({"op": 2, "d": {"negotiatedRpcVersion": 1}}))?;
    let mut pushed = 0;
    while !stop.load(Ordering::SeqCst) {
        if mode == Mode::Flood {
            for _ in 0..200 {
                send(
                    &mut ws,
                    json!({"op": 5, "d": {"eventType": "Noise", "eventData": {}}}),
                )?;
            }
        }
        let queued: Vec<String> = events.lock().unwrap()[pushed..].to_vec();
        for e in queued {
            ws.send(Message::text(e))?;
            pushed += 1;
        }
        if let Some(req) = recv(&mut ws, frames)? {
            if req["op"] == 3 {
                send(&mut ws, json!({"op": 2, "d": {"negotiatedRpcVersion": 1}}))?;
                continue;
            }
            if req["op"] != 6 || mode == Mode::Mute {
                continue;
            }
            let d = &req["d"];
            let kind = d["requestType"].as_str().unwrap_or("");
            let (ok, data) = answer(kind, &d["requestData"]);
            let mut status = json!({"result": ok, "code": if ok { 100 } else { 600 }});
            if !ok {
                status["comment"] = json!("No source was found by the name of `Missing`.");
            }
            let mut out = json!({"requestType": kind, "requestId": d["requestId"],
                                 "requestStatus": status});
            if !data.is_null() {
                out["responseData"] = data;
            }
            send(&mut ws, json!({"op": 7, "d": out}))?;
        }
    }
    Ok(())
}
