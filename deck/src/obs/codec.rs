//! The pure parts of obs-websocket v5: base64 and SHA-1 (hand-written; tungstenite runs without
//! its handshake feature), the auth string, the HTTP upgrade request and reply, and the JSON
//! messages.

use serde_json::{json, Map, Value};

/// Hello: the server's greeting, with the auth challenge when a password is set.
pub const OP_HELLO: u64 = 0;
/// Identify: the client's answer to Hello.
pub const OP_IDENTIFY: u64 = 1;
/// Identified: the session is ready.
pub const OP_IDENTIFIED: u64 = 2;
/// Event: something changed in OBS.
pub const OP_EVENT: u64 = 5;
/// Request: the client asks OBS to do or report something.
pub const OP_REQUEST: u64 = 6;
/// RequestResponse: OBS's answer to one request.
pub const OP_REQUEST_RESPONSE: u64 = 7;

/// The event categories a connection subscribes to: Scenes (1 << 2), Outputs (1 << 6) and
/// Ui (1 << 10).
pub const EVENT_SUBSCRIPTIONS: u64 = (1 << 2) | (1 << 6) | (1 << 10);
/// Inputs (1 << 3), added while some source follows an input's mute.
pub const EVENTS_INPUTS: u64 = 1 << 3;
/// Reidentify: change the event subscriptions of a live session.
pub const OP_REIDENTIFY: u64 = 3;
/// The close code obs-websocket uses when the password is wrong.
pub const CLOSE_AUTH_FAILED: u16 = 4009;

/// The upgrade reply's head may be at most this long.
pub const MAX_UPGRADE_REPLY: usize = 16 * 1024;
/// RFC 6455's GUID for `Sec-WebSocket-Accept`.
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding (RFC 4648 section 4).
pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// SHA-1 (FIPS 180-4), used for one thing: checking the server's `Sec-WebSocket-Accept`, as
/// RFC 6455 requires. That check only confirms the server speaks websocket; it is not a
/// security boundary, and SHA-1 must not be used for anything that is.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, x) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// The obs-websocket v5 auth string:
/// `base64(sha256(base64(sha256(password + salt)) + challenge))`.
pub fn auth_string(password: &str, salt: &str, challenge: &str) -> String {
    use sha2::{Digest, Sha256};
    let secret = base64(&Sha256::digest(format!("{password}{salt}").as_bytes()));
    base64(&Sha256::digest(format!("{secret}{challenge}").as_bytes()))
}

/// The `Sec-WebSocket-Accept` a server must answer `key` with (RFC 6455 section 4.2.2).
pub fn accept_key(key: &str) -> String {
    base64(&sha1(format!("{key}{WS_GUID}").as_bytes()))
}

/// The HTTP request that opens the websocket. `host` is what the `Host` header names.
pub fn upgrade_request(host: &str, port: u16, key: &str) -> String {
    format!(
        "GET / HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: obswebsocket.json\r\n\r\n"
    )
}

/// Where the head of an HTTP message ends (the index just past `\r\n\r\n`), if it has.
pub fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

/// Check the server's reply head: status 101, `Upgrade: websocket`, a `Connection` header with
/// the `upgrade` token, the right `Sec-WebSocket-Accept` for `key`, no subprotocol other than
/// `obswebsocket.json` and no extension (we offer none).
pub fn check_upgrade_reply(head: &[u8], key: &str) -> Result<(), String> {
    let text = std::str::from_utf8(head).map_err(|_| "the upgrade reply is not text")?;
    let mut lines = text.split("\r\n");
    let status = lines.next().unwrap_or_default();
    let mut parts = status.split(' ');
    let (version, code) = (parts.next(), parts.next());
    if !version.is_some_and(|v| v.starts_with("HTTP/1.")) {
        return Err("the server did not answer with HTTP".into());
    }
    if code != Some("101") {
        let code = code.unwrap_or("?");
        let code: String = code.chars().filter(char::is_ascii_digit).take(3).collect();
        return Err(format!("the server refused the websocket (status {code})"));
    }
    let mut upgrade = false;
    let mut connection = false;
    let mut accept = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("upgrade") {
            upgrade = value.eq_ignore_ascii_case("websocket");
        } else if name.eq_ignore_ascii_case("connection") {
            connection |= value
                .split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("upgrade"));
        } else if name.eq_ignore_ascii_case("sec-websocket-accept") {
            accept = Some(value.to_string());
        } else if name.eq_ignore_ascii_case("sec-websocket-protocol") {
            if value != "obswebsocket.json" {
                return Err("the server picked a websocket subprotocol other than JSON".into());
            }
        } else if name.eq_ignore_ascii_case("sec-websocket-extensions") {
            return Err("the server asked for a websocket extension we did not offer".into());
        }
    }
    if !upgrade {
        return Err("the server did not switch to a websocket".into());
    }
    if !connection {
        return Err("the server's Connection header does not say upgrade".into());
    }
    if accept.as_deref() != Some(accept_key(key).as_str()) {
        return Err("the server's websocket accept key is wrong".into());
    }
    Ok(())
}

/// The auth challenge in a Hello's `d`, if the server asks for a password.
#[derive(Debug, Clone, PartialEq)]
pub struct Challenge {
    pub challenge: String,
    pub salt: String,
}

/// Read a message: its op code and `d` object.
pub fn parse_message(text: &str) -> Result<(u64, Map<String, Value>), String> {
    let v: Value = serde_json::from_str(text).map_err(|_| "OBS sent a message that is not JSON")?;
    let op = v
        .get("op")
        .and_then(Value::as_u64)
        .ok_or("OBS sent a message without an op code")?;
    let d = match v.get("d") {
        Some(Value::Object(d)) => d.clone(),
        _ => return Err("OBS sent a message without data".into()),
    };
    Ok((op, d))
}

/// A Hello's challenge (`None` when OBS has no password set). Errors when the server speaks an
/// RPC version other than 1.
pub fn hello_challenge(d: &Map<String, Value>) -> Result<Option<Challenge>, String> {
    if let Some(v) = d.get("rpcVersion") {
        if v.as_u64() != Some(1) {
            return Err("OBS speaks an obs-websocket RPC version other than 1".into());
        }
    }
    let Some(auth) = d.get("authentication") else {
        return Ok(None);
    };
    let text = |k: &str| auth.get(k).and_then(Value::as_str).map(str::to_string);
    match (text("challenge"), text("salt")) {
        (Some(challenge), Some(salt)) => Ok(Some(Challenge { challenge, salt })),
        _ => Err("OBS sent a bad auth challenge".into()),
    }
}

/// The Identify message; `auth` is the [`auth_string`] when OBS asked for one.
pub fn identify(auth: Option<&str>, subscriptions: u64) -> String {
    let mut d = json!({"rpcVersion": 1, "eventSubscriptions": subscriptions});
    if let Some(a) = auth {
        d["authentication"] = json!(a);
    }
    json!({"op": OP_IDENTIFY, "d": d}).to_string()
}

/// The Reidentify message with new event subscriptions.
pub fn reidentify(subscriptions: u64) -> String {
    json!({"op": OP_REIDENTIFY, "d": {"eventSubscriptions": subscriptions}}).to_string()
}

/// A Request message.
pub fn request(request_type: &str, id: &str, data: &Map<String, Value>) -> String {
    let mut d = json!({"requestType": request_type, "requestId": id});
    if !data.is_empty() {
        d["requestData"] = Value::Object(data.clone());
    }
    json!({"op": OP_REQUEST, "d": d}).to_string()
}

/// One RequestResponse: the id, whether it worked (with OBS's reason when not) and its data.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub id: String,
    pub result: Result<Map<String, Value>, String>,
}

pub fn parse_response(d: &Map<String, Value>) -> Option<Response> {
    let id = d.get("requestId")?.as_str()?.to_string();
    let status = d.get("requestStatus")?;
    let ok = status.get("result").and_then(Value::as_bool) == Some(true);
    let result = if ok {
        Ok(d.get("responseData")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default())
    } else {
        let code = status.get("code").and_then(Value::as_u64).unwrap_or(0);
        // OBS's comment can name a scene or input; keep it short and on one line.
        let comment: String = status
            .get("comment")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect();
        Err(if comment.is_empty() {
            format!("OBS refused the request (code {code})")
        } else {
            format!("OBS refused the request (code {code}): {comment}")
        })
    };
    Some(Response { id, result })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc_4648() {
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), coded, "{plain:?}");
        }
        assert_eq!(base64(&[0xfb, 0xff, 0xbf]), "+/+/");
        assert_eq!(base64(&[0, 0, 0, 0]), "AAAAAA==");
    }

    #[test]
    fn sha1_matches_known_digests() {
        let hex = |d: [u8; 20]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(
            hex(sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        // 1000 bytes: several blocks, and a length that needs its own padding block.
        assert_eq!(
            hex(sha1(&[b'a'; 1000])),
            "291e9a6c66994949b57ba5e650361e98fc36b1ba"
        );
        // FIPS 180-2's 56-byte message: the padding needs a second block.
        assert_eq!(
            hex(sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn accept_key_matches_rfc_6455() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn auth_string_matches_one_computed_outside_rust() {
        // printf '%s' "$pw$salt" | openssl dgst -sha256 -binary | base64, then the same over
        // that + challenge.
        assert_eq!(
            auth_string(
                "supersecretpassword",
                "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=",
                "+IxH4CnCiqpX1rM9scsNynZzbOe4KhDeYcTNS3PDaeY="
            ),
            "1Ct943GAT+6YQUUX47Ia/ncufilbe6+oD6lY+5kaCu4="
        );
    }

    #[test]
    fn upgrade_reply_is_checked() {
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let ok =
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                  Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
        assert_eq!(check_upgrade_reply(ok.as_bytes(), key), Ok(()));
        assert_eq!(head_end(ok.as_bytes()), Some(ok.len()));
        let e = check_upgrade_reply(b"HTTP/1.1 404 Not Found\r\n\r\n", key).unwrap_err();
        assert!(e.contains("status 404"), "{e}");
        let e = check_upgrade_reply(b"SSH-2.0-x\r\n\r\n", key).unwrap_err();
        assert!(e.contains("HTTP"), "{e}");
        let wrong = ok.replace("s3pP", "AAAA");
        assert!(check_upgrade_reply(wrong.as_bytes(), key)
            .unwrap_err()
            .contains("accept key"));
        let no_upgrade = ok.replace("Upgrade: websocket\r\n", "");
        assert!(check_upgrade_reply(no_upgrade.as_bytes(), key).is_err());
        // Connection must name the upgrade token (in a list, any case).
        let no_conn = ok.replace("Connection: Upgrade\r\n", "");
        assert!(check_upgrade_reply(no_conn.as_bytes(), key)
            .unwrap_err()
            .contains("Connection"));
        let listed = ok.replace("Connection: Upgrade", "Connection: keep-alive, UPGRADE");
        assert_eq!(check_upgrade_reply(listed.as_bytes(), key), Ok(()));
        let wrong_conn = ok.replace("Connection: Upgrade", "Connection: upgraded");
        assert!(check_upgrade_reply(wrong_conn.as_bytes(), key).is_err());
        // A subprotocol, if named, must be ours; extensions are never accepted.
        let proto = ok.replace(
            "\r\n\r\n",
            "\r\nSec-WebSocket-Protocol: obswebsocket.json\r\n\r\n",
        );
        assert_eq!(check_upgrade_reply(proto.as_bytes(), key), Ok(()));
        let other = ok.replace(
            "\r\n\r\n",
            "\r\nSec-WebSocket-Protocol: obswebsocket.msgpack\r\n\r\n",
        );
        assert!(check_upgrade_reply(other.as_bytes(), key)
            .unwrap_err()
            .contains("subprotocol"));
        let ext = ok.replace(
            "\r\n\r\n",
            "\r\nSec-WebSocket-Extensions: permessage-deflate\r\n\r\n",
        );
        assert!(check_upgrade_reply(ext.as_bytes(), key)
            .unwrap_err()
            .contains("extension"));
        let req = upgrade_request("127.0.0.1", 4455, key);
        assert!(req.starts_with("GET / HTTP/1.1\r\nHost: 127.0.0.1:4455\r\n"));
        assert!(req.contains("Sec-WebSocket-Protocol: obswebsocket.json\r\n"));
        assert!(req.ends_with("\r\n\r\n"));
    }

    #[test]
    fn messages_are_read_and_written() {
        let (op, d) = parse_message(
            r#"{"op":0,"d":{"obsWebSocketVersion":"5.5.0","rpcVersion":1,
                "authentication":{"challenge":"c","salt":"s"}}}"#,
        )
        .unwrap();
        assert_eq!(op, OP_HELLO);
        assert_eq!(
            hello_challenge(&d),
            Ok(Some(Challenge {
                challenge: "c".into(),
                salt: "s".into()
            }))
        );
        let (_, d) = parse_message(r#"{"op":0,"d":{"rpcVersion":1}}"#).unwrap();
        assert_eq!(hello_challenge(&d), Ok(None));
        let (_, d) = parse_message(r#"{"op":0,"d":{"rpcVersion":2}}"#).unwrap();
        assert!(hello_challenge(&d).is_err());
        assert!(parse_message("nope").is_err());
        assert!(parse_message(r#"{"d":{}}"#).is_err());
        assert!(parse_message(r#"{"op":5}"#).is_err());

        let v: Value = serde_json::from_str(&identify(Some("abc"), EVENT_SUBSCRIPTIONS)).unwrap();
        assert_eq!(
            v,
            json!({"op": 1, "d": {"rpcVersion": 1, "eventSubscriptions": 1092, "authentication": "abc"}})
        );
        let v: Value =
            serde_json::from_str(&identify(None, EVENT_SUBSCRIPTIONS | EVENTS_INPUTS)).unwrap();
        assert_eq!(v["d"]["eventSubscriptions"], 1100);
        let v: Value = serde_json::from_str(&reidentify(1100)).unwrap();
        assert_eq!(v, json!({"op": 3, "d": {"eventSubscriptions": 1100}}));
        assert!(v["d"].get("authentication").is_none());

        let mut data = Map::new();
        data.insert("sceneName".into(), json!("Live"));
        let v: Value =
            serde_json::from_str(&request("SetCurrentProgramScene", "a1", &data)).unwrap();
        assert_eq!(
            v,
            json!({"op": 6, "d": {"requestType": "SetCurrentProgramScene", "requestId": "a1",
                                  "requestData": {"sceneName": "Live"}}})
        );
        let v: Value = serde_json::from_str(&request("ToggleStream", "a2", &Map::new())).unwrap();
        assert!(v["d"].get("requestData").is_none());

        let (_, d) = parse_message(
            r#"{"op":7,"d":{"requestType":"GetStreamStatus","requestId":"i2",
                "requestStatus":{"result":true,"code":100},"responseData":{"outputActive":true}}}"#,
        )
        .unwrap();
        let r = parse_response(&d).unwrap();
        assert_eq!(r.id, "i2");
        assert_eq!(r.result.unwrap()["outputActive"], true);
        let (_, d) = parse_message(
            r#"{"op":7,"d":{"requestId":"a3","requestStatus":{"result":false,"code":600,
                "comment":"No source was found by the name of `Mic`.\n"}}}"#,
        )
        .unwrap();
        let e = parse_response(&d).unwrap().result.unwrap_err();
        assert_eq!(
            e,
            "OBS refused the request (code 600): No source was found by the name of `Mic`."
        );
    }
}
