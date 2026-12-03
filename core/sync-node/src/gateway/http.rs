//! As much HTTP/1.1 and WebSocket (RFC 6455) as the gateway needs.
use std::collections::HashMap;

use base64::Engine;
use sha1::{Digest, Sha1};

pub struct Request {
    pub method: String,
    pub path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
}

/// Where the request head ends (after the empty line), once it is all there.
pub fn head_end(input: &[u8]) -> Option<usize> {
    input.windows(4).position(|w| w == b"\r\n\r\n").map(|at| at + 4)
}

fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |i: usize| bytes.get(i).and_then(|b| (*b as char).to_digit(16));
        match (bytes[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
            }
            (b'+', ..) => {
                out.push(b' ');
                at += 1;
            }
            (byte, ..) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Request {
    pub fn parse(head: &[u8]) -> Option<Request> {
        let text = std::str::from_utf8(head).ok()?;
        let mut lines = text.split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, target, version) = (first.next()?, first.next()?, first.next()?);
        if !version.starts_with("HTTP/1.") {
            return None;
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let query = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(key, value)| (unescape(key), unescape(value)))
            .collect();
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        Some(Request { method: method.to_string(), path: unescape(path), query, headers })
    }

    /// The token the client presents: `?token=` or a bearer authorization.
    pub fn token(&self) -> &str {
        if let Some(token) = self.query.get("token") {
            return token;
        }
        self.headers.get("authorization").and_then(|value| value.strip_prefix("Bearer ")).unwrap_or("")
    }

    /// The `Sec-WebSocket-Accept` value, if this is a WebSocket upgrade.
    pub fn websocket_accept(&self) -> Option<String> {
        let upgrade = self.headers.get("upgrade")?;
        let key = self.headers.get("sec-websocket-key")?;
        if !upgrade.eq_ignore_ascii_case("websocket") {
            return None;
        }
        let mut hash = Sha1::new();
        hash.update(key.as_bytes());
        hash.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        Some(base64::engine::general_purpose::STANDARD.encode(hash.finalize()))
    }
}

pub fn switching(accept: &str) -> Vec<u8> {
    format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").into_bytes()
}

pub struct Response {
    status: u16,
    reason: &'static str,
    kind: &'static str,
    body: Vec<u8>,
    cached: bool,
}

impl Response {
    pub fn ok(kind: &'static str, body: Vec<u8>) -> Response {
        Response { status: 200, reason: "OK", kind, body, cached: false }
    }

    pub fn json(value: &serde_json::Value) -> Response {
        Response::ok("application/json", value.to_string().into_bytes())
    }

    pub fn status(status: u16, reason: &'static str) -> Response {
        Response { status, reason, kind: "text/plain", body: reason.as_bytes().to_vec(), cached: false }
    }

    /// The content never changes under this address (chart tiles).
    pub fn cached(mut self) -> Response {
        self.cached = true;
        self
    }

    pub fn encode(&self) -> Vec<u8> {
        let cache = if self.cached { "max-age=86400" } else { "no-store" };
        let mut out = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
            self.status,
            self.reason,
            self.kind,
            self.body.len()
        )
        .into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

/// A WebSocket frame as a server sends it (not masked).
pub fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 10);
    out.push(0x80 | opcode);
    match payload.len() {
        len if len < 126 => out.push(len as u8),
        len if len <= 0xffff => {
            out.push(126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        }
        len => {
            out.push(127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
    out
}

pub fn text_frame(payload: &[u8]) -> Vec<u8> {
    frame(0x1, payload)
}

pub struct Frame {
    pub fin: bool,
    pub opcode: u8,
    pub payload: Vec<u8>,
    /// Bytes of input the frame took.
    pub used: usize,
}

/// The first frame in `input`, as a client sends it (masked). `Ok(None)`:
/// not all there yet. `Err`: not something to go on with.
pub fn read_frame(input: &[u8], max: usize) -> Result<Option<Frame>, ()> {
    let [first, second, rest @ ..] = input else { return Ok(None) };
    if first & 0x70 != 0 || second & 0x80 == 0 {
        return Err(()); // extensions we did not agree to, or an unmasked frame
    }
    let (len, rest) = match second & 0x7f {
        126 => {
            let [a, b, rest @ ..] = rest else { return Ok(None) };
            (u16::from_be_bytes([*a, *b]) as usize, rest)
        }
        127 => {
            let Some((len, rest)) = rest.split_first_chunk::<8>() else { return Ok(None) };
            (usize::try_from(u64::from_be_bytes(*len)).map_err(|_| ())?, rest)
        }
        len => (len as usize, rest),
    };
    if len > max {
        return Err(());
    }
    let Some((mask, rest)) = rest.split_first_chunk::<4>() else { return Ok(None) };
    if rest.len() < len {
        return Ok(None);
    }
    let payload = rest[..len].iter().zip(mask.iter().cycle()).map(|(byte, key)| byte ^ key).collect();
    Ok(Some(Frame { fin: first & 0x80 != 0, opcode: first & 0x0f, payload, used: input.len() - rest.len() + len }))
}
