//! The client gateway: what applications that are not nodes (a browser, a
//! phone) talk to. One port serves a WebSocket with the node's events as
//! JSON, a few HTTP resources, chart tiles and a small web page.
//!
//! Like the rest of the node it has no thread of its own: sockets are
//! non-blocking and served from [`Gateway::poll`].
//!
//! Reading needs no token unless one is set; changing anything (the shared
//! view, display switches, objects) needs the control token. Without a
//! control token nobody can change anything.
//!
//! WebSocket, server to client, one JSON object per message, `t` names it:
//! `hello`, `view`, `display`, `nodes`, `object`, `nmea0183`, `nmea2000`,
//! `charts`.
//! Client to server: `view`, `display`, `object` (the same fields), and
//! `subscribe` with `kinds`, a list of the `t` values wanted.

mod http;
pub mod tiles;

use std::collections::HashSet;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;

use serde_json::{json, Value};
use sync_proto as proto;

use http::{Request, Response};
use tiles::Tiles;

/// A request head, or a message from a client, larger than this ends the
/// connection.
const REQUEST_MAX: usize = 16 * 1024;
const MESSAGE_MAX: usize = 1024 * 1024;
/// A client that lets this much pile up is not reading; it is dropped.
const BACKLOG_MAX: usize = 4 * 1024 * 1024;
const CLIENTS_MAX: usize = 32;
/// DNS-SD service type under which gateways are announced.
pub const SERVICE: &str = "_opencpn-sync._tcp.local.";

const PAGE: &str = include_str!("index.html");

#[derive(Debug, Clone, Default)]
pub struct GatewayConfig {
    /// 0: any free port.
    pub port: u16,
    /// Listen on this address only; `None`: on all.
    pub bind: Option<IpAddr>,
    /// Needed to change anything. Empty: nobody can.
    pub control_token: String,
    /// Needed to read. Empty: anybody can.
    pub read_token: String,
    /// MBTiles files to serve as chart tiles.
    pub tiles: Vec<PathBuf>,
    /// Announce the gateway by DNS-SD.
    pub announce: bool,
}

/// What a client asked the node to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    View(proto::View),
    Display(proto::Display),
    /// `body` is empty for a deletion.
    Object { kind: u8, guid: String, body: Vec<u8>, deleted: bool },
}

/// What the gateway needs to know about the node to answer a client.
pub trait Source {
    /// Name, id and version of the node, as fields of the `hello` message.
    fn hello(&self) -> Value;
    /// The `nodes` message.
    fn nodes(&self) -> Value;
    /// The messages that describe the present state (view, objects), sent
    /// to a client when it connects.
    fn state(&self) -> Vec<Value>;
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Access {
    Read,
    Control,
}

enum Stage {
    /// Waiting for the request head.
    Request,
    /// An HTTP answer is going out; the connection closes after it.
    Closing,
    Socket { access: Access, kinds: Option<HashSet<String>>, partial: Vec<u8> },
}

struct Client {
    stream: TcpStream,
    input: Vec<u8>,
    output: Vec<u8>,
    stage: Stage,
    dead: bool,
}

pub struct Gateway {
    cfg: GatewayConfig,
    listener: TcpListener,
    clients: Vec<Client>,
    tiles: Tiles,
    #[allow(dead_code)] // kept for as long as the announcement should last
    announcement: Option<mdns_sd::ServiceDaemon>,
    problem: Option<String>,
}

fn same(a: &str, b: &str) -> bool {
    // Compare all of it, whatever the first difference: no timing hint.
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl Gateway {
    /// `name`: the node's name, for the announcement.
    pub fn open(cfg: GatewayConfig, name: &str) -> io::Result<Gateway> {
        let address = SocketAddr::new(cfg.bind.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)), cfg.port);
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let (announcement, problem) = match cfg.announce.then(|| announce(name, port)) {
            Some(Ok(daemon)) => (Some(daemon), None),
            Some(Err(e)) => (None, Some(format!("not announced: {e}"))),
            None => (None, None),
        };
        let tiles = Tiles::open(&cfg.tiles);
        Ok(Gateway { cfg, listener, clients: Vec::new(), tiles, announcement, problem })
    }

    pub fn port(&self) -> u16 {
        self.listener.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    /// One line for the log.
    pub fn describe(&self) -> String {
        let sockets = self.clients.iter().filter(|c| matches!(c.stage, Stage::Socket { .. })).count();
        let mut text = format!("gateway on port {}, {} clients, {} chart sets", self.port(), sockets, self.tiles.len());
        if self.cfg.control_token.is_empty() {
            text += ", read only";
        }
        if let Some(problem) = &self.problem {
            text += ", ";
            text += problem;
        }
        text
    }

    fn access(&self, request: &Request) -> Option<Access> {
        let token = request.token();
        if !self.cfg.control_token.is_empty() && same(token, &self.cfg.control_token) {
            return Some(Access::Control);
        }
        (self.cfg.read_token.is_empty() || same(token, &self.cfg.read_token)).then_some(Access::Read)
    }

    /// Replaces the chart sets served (charts come and go while the
    /// application runs) and tells the clients.
    pub fn set_tiles(&mut self, paths: &[PathBuf]) {
        self.cfg.tiles = paths.to_vec();
        self.tiles = Tiles::open(paths);
        let message = json!({ "t": "charts", "charts": self.tiles.index() });
        self.emit(&message);
    }

    /// Sends a message to every client that wants its kind.
    pub fn emit(&mut self, message: &Value) {
        let kind = message["t"].as_str().unwrap_or_default();
        let mut frame = None;
        for client in &mut self.clients {
            let Stage::Socket { kinds, .. } = &client.stage else { continue };
            if kinds.as_ref().is_some_and(|wanted| !wanted.contains(kind)) {
                continue;
            }
            let frame = frame.get_or_insert_with(|| http::text_frame(message.to_string().as_bytes()));
            client.output.extend_from_slice(frame);
        }
    }

    /// True while somebody would receive a message of this kind; saves
    /// building messages nobody reads.
    pub fn wanted(&self, kind: &str) -> bool {
        self.clients.iter().any(|client| match &client.stage {
            Stage::Socket { kinds, .. } => kinds.as_ref().is_none_or(|wanted| wanted.contains(kind)),
            _ => false,
        })
    }

    /// Accepts, reads, answers, writes. Returns what clients asked for.
    pub fn poll(&mut self, source: &dyn Source) -> Vec<Command> {
        // An error means nobody is waiting, or a failed attempt: nothing
        // to do about either.
        while let Ok((stream, _)) = self.listener.accept() {
            if self.clients.len() < CLIENTS_MAX && stream.set_nonblocking(true).is_ok() {
                let _ = stream.set_nodelay(true);
                self.clients.push(Client { stream, input: Vec::new(), output: Vec::new(), stage: Stage::Request, dead: false });
            }
        }

        let mut commands = Vec::new();
        for index in 0..self.clients.len() {
            self.clients[index].fill();
            match self.clients[index].stage {
                Stage::Request => self.serve_request(index, source),
                Stage::Socket { .. } => self.clients[index].read_messages(&mut commands),
                Stage::Closing => {}
            }
            self.clients[index].flush();
        }
        self.clients.retain(|client| !client.dead);
        commands
    }

    fn serve_request(&mut self, index: usize, source: &dyn Source) {
        let Some(end) = http::head_end(&self.clients[index].input) else {
            if self.clients[index].input.len() > REQUEST_MAX {
                self.clients[index].dead = true;
            }
            return;
        };
        let head: Vec<u8> = self.clients[index].input.drain(..end).collect();
        let Some(request) = Request::parse(&head) else {
            self.clients[index].answer(Response::status(400, "Bad Request"));
            return;
        };
        let Some(access) = self.access(&request) else {
            self.clients[index].answer(Response::status(401, "Unauthorized"));
            return;
        };
        if request.method != "GET" {
            self.clients[index].answer(Response::status(405, "Method Not Allowed"));
            return;
        }

        if request.path == "/ws" {
            let Some(accept) = request.websocket_accept() else {
                self.clients[index].answer(Response::status(400, "Bad Request"));
                return;
            };
            let client = &mut self.clients[index];
            client.output.extend_from_slice(&http::switching(&accept));
            client.stage = Stage::Socket { access, kinds: None, partial: Vec::new() };
            let mut hello = source.hello();
            hello["t"] = json!("hello");
            hello["control"] = json!(access == Access::Control);
            hello["charts"] = self.tiles.index();
            for message in std::iter::once(hello).chain(std::iter::once(source.nodes())).chain(source.state()) {
                client.output.extend_from_slice(&http::text_frame(message.to_string().as_bytes()));
            }
            return;
        }

        let response = match request.path.as_str() {
            "/" | "/index.html" => Response::ok("text/html; charset=utf-8", PAGE.as_bytes().to_vec()),
            "/api/nodes" => Response::json(&source.nodes()),
            "/api/state" => Response::json(&json!({ "node": source.hello(), "state": source.state() })),
            "/tiles" => Response::json(&self.tiles.index()),
            path => match path.strip_prefix("/tiles/").and_then(|rest| self.tiles.get(rest)) {
                Some((kind, tile)) => Response::ok(kind, tile).cached(),
                None => Response::status(404, "Not Found"),
            },
        };
        self.clients[index].answer(response);
    }
}

impl Client {
    fn fill(&mut self) {
        let mut chunk = [0u8; 8192];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    self.dead = true;
                    return;
                }
                Ok(n) => {
                    self.input.extend_from_slice(&chunk[..n]);
                    if self.input.len() > MESSAGE_MAX + REQUEST_MAX {
                        self.dead = true;
                        return;
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    self.dead = true;
                    return;
                }
            }
        }
    }

    fn flush(&mut self) {
        while !self.output.is_empty() {
            match self.stream.write(&self.output) {
                Ok(0) => {
                    self.dead = true;
                    return;
                }
                Ok(n) => {
                    self.output.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    self.dead = true;
                    return;
                }
            }
        }
        if self.output.len() > BACKLOG_MAX || (self.output.is_empty() && matches!(self.stage, Stage::Closing)) {
            self.dead = true;
        }
    }

    fn answer(&mut self, response: Response) {
        self.output.extend_from_slice(&response.encode());
        self.stage = Stage::Closing;
    }

    fn read_messages(&mut self, commands: &mut Vec<Command>) {
        loop {
            let frame = match http::read_frame(&self.input, MESSAGE_MAX) {
                Ok(Some(frame)) => frame,
                Ok(None) => return,
                Err(()) => {
                    self.dead = true;
                    return;
                }
            };
            self.input.drain(..frame.used);
            let Stage::Socket { access, kinds, partial } = &mut self.stage else { return };
            match frame.opcode {
                0x0 | 0x1 => {
                    partial.extend_from_slice(&frame.payload);
                    if partial.len() > MESSAGE_MAX {
                        self.dead = true;
                        return;
                    }
                    if frame.fin {
                        let text = std::mem::take(partial);
                        if let Ok(message) = serde_json::from_slice::<Value>(&text) {
                            if message["t"] == "subscribe" {
                                *kinds = message["kinds"]
                                    .as_array()
                                    .map(|list| list.iter().filter_map(|k| k.as_str().map(str::to_string)).collect());
                            } else if *access == Access::Control {
                                commands.extend(command(&message));
                            }
                        }
                    }
                }
                0x8 => {
                    self.output.extend_from_slice(&http::frame(0x8, &[]));
                    self.stage = Stage::Closing;
                    return;
                }
                0x9 => self.output.extend_from_slice(&http::frame(0xA, &frame.payload)),
                _ => {} // pong, binary: nothing to do with them
            }
        }
    }
}

fn command(message: &Value) -> Option<Command> {
    let number = |key: &str| message[key].as_f64().filter(|v| v.is_finite());
    match message["t"].as_str()? {
        "view" => {
            let view = proto::View { lat: number("lat")?, lon: number("lon")?, ppm: number("ppm")?, rot: number("rot").unwrap_or(0.0) as f32 };
            (view.ppm > 0.0 && view.lat.abs() <= 90.0 && view.lon.abs() <= 360.0).then_some(Command::View(view))
        }
        "display" => {
            let flags = message["flags"].as_u64().and_then(|v| u16::try_from(v).ok())?;
            let category = message["category"].as_u64().and_then(|v| u8::try_from(v).ok())?;
            Some(Command::Display(proto::Display { flags, category }))
        }
        "object" => {
            let kind = match message["kind"].as_str()? {
                "w" => proto::OBJ_WAYPOINT,
                "r" => proto::OBJ_ROUTE,
                _ => return None,
            };
            let guid = message["guid"].as_str().filter(|g| !g.is_empty() && g.len() <= 255)?.to_string();
            let deleted = message["deleted"].as_bool().unwrap_or(false);
            let body = if deleted { Vec::new() } else { message.get("body").filter(|b| b.is_object())?.to_string().into_bytes() };
            Some(Command::Object { kind, guid, body, deleted })
        }
        _ => None,
    }
}

fn announce(name: &str, port: u16) -> Result<mdns_sd::ServiceDaemon, mdns_sd::Error> {
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let label: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let label = if label.is_empty() { "node".to_string() } else { label };
    let instance = if name.is_empty() { "OpenCPN Sync" } else { name };
    let info = mdns_sd::ServiceInfo::new(SERVICE, instance, &format!("{label}-sync.local."), "", port, &[("path", "/"), ("ws", "/ws")][..])?
        .enable_addr_auto();
    daemon.register(info)?;
    Ok(daemon)
}
