//! A node of the sync network.
//!
//! The application (the OpenCPN plugin, a daemon) tells the node what changed
//! locally and drains [`Event`]s describing what changed elsewhere. The node
//! sends every message over all of its transports at once and accepts each
//! message once, whichever path delivers it first; a path that dies costs
//! nothing as long as another one works.
//!
//! Nothing here touches a GUI or a thread of its own: the application calls
//! [`Node::poll`] from its timer.

pub mod bus;
pub mod clock;
#[cfg(feature = "gateway")]
pub mod gateway;
pub mod state;
pub mod transport;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use sync_proto as proto;
use sync_proto::{Dedup, Header, Kind};

use bus::{Arrival, Bus, BusStats};
use clock::Clock;
use state::Store;
use transport::tunnel::{self, Link, TunnelConfig, TunnelPort};
use transport::{Class, Message, Transport};

const BEACON_MS: u64 = 5_000;
const DIGEST_MS: u64 = 15_000;
const INVENTORY_MIN_MS: u64 = 4_000;
const SAVE_MS: u64 = 5_000;
/// A node is listed this long after it was last heard.
const ALIVE_MS: u64 = 60_000;
/// A path is listed this long after it last delivered something.
const PATH_MS: u64 = 20_000;
/// A node counts as sharing a physical bus with this one after this many
/// events both heard, the last of them this recently.
const SAME_BUS_HITS: u32 = 3;
const SAME_BUS_MS: u64 = 60_000;
/// Clients are told who is reachable this often.
#[cfg(feature = "gateway")]
const CLIENT_NODES_MS: u64 = 5_000;
/// How many passed-on messages are remembered, to know them when they come
/// back (a few seconds' worth on a busy network).
const FORWARDED: usize = 512;
/// Longest NMEA 0183 sentence accepted (AIS with a tag block is the longest
/// seen in practice, well below this).
const SENTENCE_MAX: usize = 1024;
/// Longest NMEA 2000 message (fast packet).
const N2K_MAX: usize = 223;

pub struct Config {
    /// Shown in the other nodes' lists.
    pub name: String,
    /// major * 256 + minor.
    pub version: u16,
    /// Pass messages on between a field bus and the other transports.
    pub forward: bool,
    /// Where the object state is kept between runs.
    pub state_path: Option<PathBuf>,
    /// Fixed id, for tests; random otherwise.
    pub id: Option<u64>,
    /// Most NMEA events per second this node shares (0: no limit).
    pub nmea_rate: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config { name: String::new(), version: 3, forward: true, state_path: None, id: None, nmea_rate: 300 }
    }
}

/// Something that happened elsewhere and concerns the application.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    View(proto::View),
    Display(proto::Display),
    /// Create or replace this object, then call [`Node::object_applied`] (or
    /// [`Node::object_deferred`] when it cannot be done right now).
    ApplyObject { kind: u8, guid: String, body: Vec<u8>, temporary: bool },
    /// Delete this object, then call [`Node::object_applied`].
    DeleteObject { kind: u8, guid: String },
    /// An NMEA 0183 sentence another node heard and this one did not.
    /// `bus` identifies where it was heard (see [`Node::bus_id`]).
    Nmea0183 { origin: u64, bus: u32, sentence: Vec<u8> },
    /// An NMEA 2000 message another node heard and this one did not.
    Nmea2000 { origin: u64, bus: u32, pgn: u32, source: u8, destination: u8, priority: u8, data: Vec<u8> },
    /// Any other message (endpoint values), passed through as is.
    Raw { kind: u8, origin: u64, payload: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInfo {
    pub id: u64,
    pub name: String,
    pub version: u16,
    /// Seconds since it was last heard.
    pub age_s: u32,
    /// How it is reached right now, e.g. `["udp", "zenoh"]` or
    /// `["n2k (relayed 1)"]`.
    pub paths: Vec<String>,
    /// It hears the same instruments as this node (same cable).
    pub same_bus: bool,
}

struct Peer {
    name: String,
    version: u16,
    seen: u64,
    /// transport name -> (last delivery, fewest hops seen recently)
    paths: HashMap<String, (u64, u8)>,
    /// Events this node heard on its own bus as well: (last, how many).
    same_bus: (u64, u32),
}

/// A remote change handed to the application and not confirmed yet.
struct Pending {
    kind: u8,
    mtime: i64,
    deleted: bool,
    temporary: bool,
    body: Vec<u8>,
    deferred: bool,
}

pub struct Node {
    cfg: Config,
    id: u64,
    seq: u32,
    clock: Box<dyn Clock>,
    transports: Vec<Box<dyn Transport>>,
    /// The application's side of the transports that are tunnels.
    tunnels: Vec<TunnelPort>,
    #[cfg(feature = "gateway")]
    gateway: Option<gateway::Gateway>,
    #[cfg(feature = "gateway")]
    nodes_told_at: u64,
    dedup: Box<Dedup<2048>>,
    /// (origin, seq, hops) of what this node passed on lately. Multicast and
    /// Zenoh hand a node its own transmissions back; taken for arrivals they
    /// would show a path to the origin that does not exist.
    forwarded: VecDeque<(u64, u32, u8)>,
    store: Store,
    bus: Bus,
    pending: HashMap<String, Pending>,
    peers: HashMap<u64, Peer>,
    events: VecDeque<Event>,
    last_view: Option<proto::View>,
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    last_display: Option<proto::Display>,
    /// A node appeared: tell it where we look and what we hold.
    greet: bool,
    beacon_at: u64,
    digest_at: u64,
    inventory_at: u64,
    save_at: u64,
    started: bool,
}

impl Node {
    pub fn new(cfg: Config, clock: Box<dyn Clock>) -> Node {
        let id = cfg.id.unwrap_or_else(random_id);
        let store = Store::load(cfg.state_path.as_deref());
        let nmea_rate = cfg.nmea_rate;
        Node {
            cfg,
            id,
            seq: 0,
            clock,
            transports: Vec::new(),
            tunnels: Vec::new(),
            #[cfg(feature = "gateway")]
            gateway: None,
            #[cfg(feature = "gateway")]
            nodes_told_at: 0,
            dedup: Box::new(Dedup::new()),
            forwarded: VecDeque::new(),
            store,
            bus: Bus::new(nmea_rate),
            pending: HashMap::new(),
            peers: HashMap::new(),
            events: VecDeque::new(),
            last_view: None,
            last_display: None,
            greet: false,
            beacon_at: 0,
            digest_at: 0,
            inventory_at: 0,
            save_at: 0,
            started: false,
        }
    }

    pub fn add_transport(&mut self, transport: Box<dyn Transport>) {
        self.transports.push(transport);
    }

    /// Adds a link through an instrument bus and returns its number. The
    /// application moves the units: what it hears on the bus goes to
    /// [`Node::tunnel_receive`], what [`Node::tunnel_next`] returns goes out.
    pub fn add_tunnel(&mut self, cfg: TunnelConfig) -> usize {
        let (transport, port) = tunnel::open(cfg, self.id);
        self.transports.push(Box::new(transport));
        self.tunnels.push(port);
        self.tunnels.len() - 1
    }

    /// The application heard a tunnel unit (the data of the tunnel PGN, or
    /// a sentence). False when it is none.
    pub fn tunnel_receive(&mut self, tunnel: usize, unit: &[u8]) -> bool {
        self.tunnels.get(tunnel).is_some_and(|port| port.receive(unit))
    }

    /// The next unit to transmit on the tunnel's bus, if one is due.
    pub fn tunnel_next(&mut self, tunnel: usize) -> Option<Vec<u8>> {
        self.tunnels.get(tunnel)?.next()
    }

    pub fn tunnel(&self, tunnel: usize) -> Option<&TunnelPort> {
        self.tunnels.get(tunnel)
    }

    /// State and counters of every tunnel, for the log.
    pub fn tunnel_status(&self) -> String {
        let list: Vec<String> = self.tunnels.iter().map(TunnelPort::status).collect();
        list.join("; ")
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// One line per transport, for the log.
    pub fn describe(&self) -> String {
        let list: Vec<String> = self.transports.iter().map(|t| t.describe()).collect();
        if list.is_empty() {
            "no transport".to_string()
        } else {
            list.join("; ")
        }
    }

    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    // ---------------------------------------------------------- sending

    fn send(&mut self, kind: Kind, payload: Vec<u8>) {
        self.seq = self.seq.wrapping_add(1);
        let message = Message { header: Header::new(kind, self.id, self.seq), payload };
        for transport in &mut self.transports {
            transport.send(&message);
        }
    }

    pub fn publish_view(&mut self, view: proto::View) {
        self.last_view = Some(view);
        self.send_view(view);
        #[cfg(feature = "gateway")]
        self.tell_clients("view", |_| tell::view(&view));
    }

    fn send_view(&mut self, view: proto::View) {
        let mut buf = [0u8; proto::View::LEN];
        if view.encode(&mut buf).is_ok() {
            self.send(Kind::View, buf.to_vec());
        }
    }

    pub fn publish_display(&mut self, display: proto::Display) {
        let mut buf = [0u8; proto::Display::LEN];
        if display.encode(&mut buf).is_ok() {
            self.send(Kind::Display, buf.to_vec());
        }
        self.last_display = Some(display);
        #[cfg(feature = "gateway")]
        self.tell_clients("display", |_| tell::display(&display));
    }

    // -------------------------------------------------------------- NMEA

    /// Number that names one of this node's buses on the network. `name` is
    /// whatever tells the node's buses apart ("can0", a serial port); empty
    /// when the application cannot tell.
    pub fn bus_id(&self, name: &str) -> u32 {
        let hash = proto::fnv1a(&[&self.id.to_be_bytes()[..], name.as_bytes()].concat());
        ((hash >> 32) ^ hash) as u32
    }

    /// The application heard an NMEA 0183 sentence. Returns whether it was
    /// news (and went out); false for duplicates and for sentences that
    /// this node delivered to the application itself.
    pub fn publish_nmea0183(&mut self, bus: &str, sentence: &[u8]) -> bool {
        let sentence = proto::nmea0183_trim(sentence);
        if sentence.len() > SENTENCE_MAX || !matches!(sentence.first(), Some(b'$' | b'!')) {
            return false;
        }
        if proto::tunnel0183_is(sentence) {
            return false; // a link between nodes, not something an instrument said
        }
        let window = if proto::nmea0183_is_ais(sentence) { bus::AIS_WINDOW_MS } else { bus::WINDOW_MS };
        if !self.bus.local(proto::nmea0183_key(sentence), window, self.clock.mono_ms()) {
            return false;
        }
        let message = proto::Nmea0183 { bus: self.bus_id(bus), sentence };
        let mut payload = vec![0u8; 4 + sentence.len()];
        if message.encode(&mut payload).is_ok() {
            self.send(Kind::Nmea0183, payload);
        }
        #[cfg(feature = "gateway")]
        self.tell_clients("nmea0183", |_| tell::nmea0183(None, sentence));
        true
    }

    /// The application heard an NMEA 2000 message (whole, after fast-packet
    /// reassembly). Returns as [`Node::publish_nmea0183`].
    pub fn publish_nmea2000(&mut self, bus: &str, pgn: u32, source: u8, destination: u8, priority: u8, data: &[u8]) -> bool {
        if data.len() > N2K_MAX {
            return false;
        }
        if self.tunnels.iter().any(|port| port.link() == Link::N2k { pgn }) {
            return false;
        }
        if !self.bus.local(proto::nmea2000_key(pgn, source, data), bus::WINDOW_MS, self.clock.mono_ms()) {
            return false;
        }
        let message = proto::Nmea2000 { bus: self.bus_id(bus), pgn, source, destination, priority, data };
        let mut payload = vec![0u8; 11 + data.len()];
        if message.encode(&mut payload).is_ok() {
            self.send(Kind::Nmea2000, payload);
        }
        #[cfg(feature = "gateway")]
        self.tell_clients("nmea2000", |_| tell::nmea2000(None, &message));
        true
    }

    pub fn bus_stats(&self) -> BusStats {
        self.bus.stats
    }

    fn arrived(&mut self, origin: u64, key: u64, window: u64) -> bool {
        let now = self.clock.mono_ms();
        match self.bus.remote(key, window, now) {
            Arrival::Deliver => true,
            Arrival::Duplicate { heard_here } => {
                if let (true, Some(peer)) = (heard_here, self.peers.get_mut(&origin)) {
                    let fresh = now.saturating_sub(peer.same_bus.0) <= SAME_BUS_MS;
                    peer.same_bus = (now, if fresh { peer.same_bus.1.saturating_add(1) } else { 1 });
                }
                false
            }
        }
    }

    /// Sends a message of any other kind unchanged (endpoint values).
    pub fn publish_raw(&mut self, kind: Kind, payload: &[u8]) {
        self.send(kind, payload.to_vec());
    }

    fn send_beacon(&mut self) {
        let mut buf = [0u8; 300];
        let name = truncate(&self.cfg.name, 200);
        let beacon = proto::Beacon { version: self.cfg.version, caps: proto::CAP_NODE, name };
        if let Ok(len) = beacon.encode(&mut buf) {
            self.send(Kind::Beacon, buf[..len].to_vec());
        }
    }

    fn send_digest(&mut self) {
        let digest = proto::Digest { hash: self.store.digest(), count: self.store.len() as u32 };
        let mut buf = [0u8; proto::Digest::LEN];
        if digest.encode(&mut buf).is_ok() {
            self.send(Kind::Digest, buf.to_vec());
        }
    }

    fn send_object(&mut self, guid: &str) {
        let Some(entry) = self.store.get(guid) else { return };
        // Known only from the state file so far: the next scan brings the
        // body, and the digest exchange brings the request again.
        if !entry.deleted && entry.body.is_none() {
            return;
        }
        let mut flags = 0;
        if entry.deleted {
            flags |= proto::OBJ_DELETED;
        }
        if entry.temporary {
            flags |= proto::OBJ_TEMPORARY;
        }
        let head = proto::ObjectHead { obj_kind: entry.kind, flags, mtime: entry.mtime, guid };
        let body = entry.body.as_deref().unwrap_or(&[]);
        let mut payload = vec![0u8; guid.len() + 16 + body.len()];
        let Ok(len) = head.encode(&mut payload) else { return };
        payload.truncate(len);
        payload.extend_from_slice(body);
        self.send(Kind::Object, payload);
    }

    fn send_inventory(&mut self) {
        self.inventory_at = self.clock.mono_ms();
        let size: usize = self.store.iter().map(|(guid, _)| guid.len() + 9).sum();
        let mut payload = vec![0u8; size];
        let mut writer = proto::InventoryWriter::new(&mut payload);
        for (guid, entry) in self.store.iter() {
            if guid.len() <= 255 {
                let _ = writer.entry(guid, entry.mtime);
            }
        }
        let len = writer.len();
        payload.truncate(len);
        self.send(Kind::Inventory, payload);
    }

    // ---------------------------------------------------------- objects

    pub fn scan_begin(&mut self) {
        self.store.scan_begin();
    }

    pub fn scan_object(&mut self, kind: u8, guid: &str, body: &[u8], temporary: bool) {
        self.store.scan_object(kind, guid, body, temporary);
    }

    pub fn scan_route_point(&mut self, guid: &str) {
        self.store.scan_route_point(guid);
    }

    /// Ends a scan of the application's objects: announces what changed
    /// locally and offers again the remote changes that had to wait.
    pub fn scan_end(&mut self) {
        let now = self.clock.wall_ms();
        for guid in self.store.scan_end(now) {
            self.send_object(&guid);
            #[cfg(feature = "gateway")]
            self.tell_clients("object", |node| tell::object(&guid, node.store.get(&guid)));
        }
        let waiting: Vec<String> =
            self.pending.iter().filter(|(_, p)| p.deferred).map(|(guid, _)| guid.clone()).collect();
        for guid in waiting {
            if let Some(pending) = self.pending.get_mut(&guid) {
                pending.deferred = false;
            }
            self.offer(&guid);
        }
    }

    /// The application carried out the change last offered for `guid`.
    /// `local_body` is the object as the application now serialises it.
    pub fn object_applied(&mut self, guid: &str, local_body: Option<&[u8]>) {
        let Some(pending) = self.pending.remove(guid) else { return };
        let body = if pending.deleted { None } else { Some(local_body.unwrap_or(&pending.body).to_vec()) };
        self.store.applied(guid, pending.kind, pending.mtime, pending.deleted, pending.temporary, body);
        #[cfg(feature = "gateway")]
        self.tell_clients("object", |node| tell::object(guid, node.store.get(guid)));
    }

    /// The application cannot carry out the change now (the route is being
    /// navigated, say). It is offered again after the next scan.
    pub fn object_deferred(&mut self, guid: &str) {
        if let Some(pending) = self.pending.get_mut(guid) {
            pending.deferred = true;
        }
    }

    fn offer(&mut self, guid: &str) {
        let Some(pending) = self.pending.get(guid) else { return };
        self.events.push_back(if pending.deleted {
            Event::DeleteObject { kind: pending.kind, guid: guid.to_string() }
        } else {
            Event::ApplyObject {
                kind: pending.kind,
                guid: guid.to_string(),
                body: pending.body.clone(),
                temporary: pending.temporary,
            }
        });
    }

    fn handle_object(&mut self, payload: &[u8]) {
        let Ok((head, body)) = proto::ObjectHead::decode(payload) else { return };
        if head.guid.is_empty() || head.mtime <= 0 {
            return;
        }
        if !self.store.is_newer(head.guid, head.mtime) {
            return;
        }
        if self.pending.get(head.guid).is_some_and(|p| p.mtime >= head.mtime) {
            return; // already with the application
        }
        self.pending.insert(
            head.guid.to_string(),
            Pending {
                kind: head.obj_kind,
                mtime: head.mtime,
                deleted: head.deleted(),
                temporary: head.flags & proto::OBJ_TEMPORARY != 0,
                body: body.to_vec(),
                deferred: false,
            },
        );
        self.offer(head.guid);
    }

    fn handle_inventory(&mut self, origin: u64, payload: &[u8]) {
        let theirs: HashMap<&str, i64> = proto::InventoryReader::new(payload).collect();

        // What they lack or hold in an older version: push it.
        let push: Vec<String> = self
            .store
            .iter()
            .filter(|(guid, mine)| theirs.get(guid.as_str()).map_or(true, |t| *t < mine.mtime))
            .map(|(guid, _)| guid.clone())
            .collect();
        for guid in push {
            self.send_object(&guid);
        }

        // What we lack or hold in an older version: ask for it.
        let wanted: Vec<&str> = theirs
            .iter()
            .filter(|(guid, mtime)| self.store.is_newer(guid, **mtime))
            .map(|(guid, _)| *guid)
            .collect();
        if wanted.is_empty() {
            return;
        }
        let size = 8 + wanted.iter().map(|g| g.len() + 1).sum::<usize>();
        let mut buf = vec![0u8; size];
        let Ok(mut writer) = proto::GetWriter::new(&mut buf, origin) else { return };
        for guid in &wanted {
            let _ = writer.guid(guid);
        }
        let len = writer.len();
        buf.truncate(len);
        self.send(Kind::Get, buf);
    }

    // -------------------------------------------------------- receiving

    fn touch(&mut self, origin: u64, transport: &str, hops: u8, now: u64) {
        let known = self.peers.contains_key(&origin);
        let peer = self.peers.entry(origin).or_insert_with(|| Peer {
            name: String::new(),
            version: 0,
            seen: now,
            paths: HashMap::new(),
            same_bus: (0, 0),
        });
        if !known || now.saturating_sub(peer.seen) > ALIVE_MS {
            self.greet = true; // new, or back after a silence
        }
        peer.seen = now;
        let path = peer.paths.entry(transport.to_string()).or_insert((now, hops));
        if now.saturating_sub(path.0) > PATH_MS || hops < path.1 {
            path.1 = hops;
        }
        path.0 = now;
    }

    fn handle(&mut self, message: Message) {
        let origin = message.header.origin;
        let payload = message.payload;
        match Kind::from_u8(message.header.kind) {
            Some(Kind::Beacon) => {
                if let (Ok(beacon), Some(peer)) = (proto::Beacon::decode(&payload), self.peers.get_mut(&origin)) {
                    peer.name = beacon.name.to_string();
                    peer.version = beacon.version;
                }
            }
            Some(Kind::View) => {
                if let Ok(view) = proto::View::decode(&payload) {
                    if view.ppm > 0.0 && view.lat.abs() <= 90.0 {
                        // What we would tell a newcomer is where everybody looks now.
                        self.last_view = Some(view);
                        self.events.push_back(Event::View(view));
                        #[cfg(feature = "gateway")]
                        self.tell_clients("view", |_| tell::view(&view));
                    }
                }
            }
            Some(Kind::Display) => {
                if let Ok(display) = proto::Display::decode(&payload) {
                    self.last_display = Some(display);
                    self.events.push_back(Event::Display(display));
                    #[cfg(feature = "gateway")]
                    self.tell_clients("display", |_| tell::display(&display));
                }
            }
            Some(Kind::Object) => self.handle_object(&payload),
            Some(Kind::Digest) => {
                if let Ok(digest) = proto::Digest::decode(&payload) {
                    let now = self.clock.mono_ms();
                    let waited = self.inventory_at == 0 || now.saturating_sub(self.inventory_at) > INVENTORY_MIN_MS;
                    if digest.hash != self.store.digest() && waited {
                        self.send_inventory();
                    }
                }
            }
            Some(Kind::Inventory) => self.handle_inventory(origin, &payload),
            Some(Kind::Get) => {
                if let Ok(get) = proto::GetReader::new(&payload) {
                    if get.to == self.id {
                        let guids: Vec<String> = get.map(str::to_string).collect();
                        for guid in guids {
                            self.send_object(&guid);
                        }
                    }
                }
            }
            Some(Kind::Nmea0183) => {
                let Ok(message) = proto::Nmea0183::decode(&payload) else { return };
                let sentence = proto::nmea0183_trim(message.sentence);
                if sentence.len() > SENTENCE_MAX || !matches!(sentence.first(), Some(b'$' | b'!')) {
                    return;
                }
                let window = if proto::nmea0183_is_ais(sentence) { bus::AIS_WINDOW_MS } else { bus::WINDOW_MS };
                if self.arrived(origin, proto::nmea0183_key(sentence), window) {
                    #[cfg(feature = "gateway")]
                    self.tell_clients("nmea0183", |node| tell::nmea0183(Some(node.origin_label(origin)), sentence));
                    self.events.push_back(Event::Nmea0183 { origin, bus: message.bus, sentence: sentence.to_vec() });
                }
            }
            Some(Kind::Nmea2000) => {
                let Ok(m) = proto::Nmea2000::decode(&payload) else { return };
                if m.data.len() > N2K_MAX {
                    return;
                }
                if self.arrived(origin, proto::nmea2000_key(m.pgn, m.source, m.data), bus::WINDOW_MS) {
                    #[cfg(feature = "gateway")]
                    self.tell_clients("nmea2000", |node| tell::nmea2000(Some(node.origin_label(origin)), &m));
                    self.events.push_back(Event::Nmea2000 {
                        origin,
                        bus: m.bus,
                        pgn: m.pgn,
                        source: m.source,
                        destination: m.destination,
                        priority: m.priority,
                        data: m.data.to_vec(),
                    });
                }
            }
            _ => self.events.push_back(Event::Raw { kind: message.header.kind, origin, payload }),
        }
    }

    /// Receives, forwards, runs the timers. Call often (every 50 ms or so).
    pub fn poll(&mut self) {
        let now = self.clock.mono_ms();
        let mut incoming = Vec::new();
        for index in 0..self.transports.len() {
            incoming.clear();
            self.transports[index].poll(now, &mut incoming);
            let from_class = self.transports[index].class();
            let from_name = self.transports[index].name().to_string();
            for message in incoming.drain(..) {
                let header = message.header;
                if header.origin == self.id || self.forwarded.contains(&(header.origin, header.seq, header.hops)) {
                    continue;
                }
                self.touch(header.origin, &from_name, header.hops, now);
                if !self.dedup.insert(header.origin, header.seq) {
                    continue; // another path was faster
                }
                if self.cfg.forward && header.hops < proto::MAX_HOPS {
                    let onward = Message { header: Header { hops: header.hops + 1, ..header }, payload: message.payload.clone() };
                    let mut sent = false;
                    for (other, transport) in self.transports.iter_mut().enumerate() {
                        // IP transports reach the same nodes; only a field
                        // bus adds reach, in either direction.
                        let crosses = from_class == Class::Bus || transport.class() == Class::Bus;
                        if other != index && crosses {
                            transport.send(&onward);
                            sent = true;
                        }
                    }
                    if sent {
                        if self.forwarded.len() == FORWARDED {
                            self.forwarded.pop_front();
                        }
                        self.forwarded.push_back((header.origin, header.seq, header.hops + 1));
                    }
                }
                self.handle(message);
            }
        }

        if !self.started || now.saturating_sub(self.beacon_at) >= BEACON_MS {
            self.beacon_at = now;
            self.send_beacon();
        }
        if !self.started {
            self.started = true;
            self.digest_at = now;
            self.save_at = now;
        }
        if self.greet {
            self.greet = false;
            self.send_beacon();
            if let Some(view) = self.last_view {
                self.send_view(view);
            }
            self.send_digest();
            self.digest_at = now;
        }
        if now.saturating_sub(self.digest_at) >= DIGEST_MS {
            self.digest_at = now;
            self.send_digest();
        }
        if self.store.is_dirty() && now.saturating_sub(self.save_at) >= SAVE_MS {
            self.save_at = now;
            let _ = self.store.save();
        }
        self.peers.retain(|_, peer| now.saturating_sub(peer.seen) < 3 * ALIVE_MS);
        self.serve_clients(now);
    }

    // ---------------------------------------------------------- clients

    /// Opens the gateway for client applications; returns its port.
    #[cfg(feature = "gateway")]
    pub fn open_gateway(&mut self, cfg: gateway::GatewayConfig) -> std::io::Result<u16> {
        let gateway = gateway::Gateway::open(cfg, &self.cfg.name)?;
        let port = gateway.port();
        self.gateway = Some(gateway);
        Ok(port)
    }

    /// The MBTiles files the gateway serves as chart tiles from now on.
    #[cfg(feature = "gateway")]
    pub fn gateway_charts(&mut self, paths: &[PathBuf]) {
        if let Some(gateway) = &mut self.gateway {
            gateway.set_tiles(paths);
        }
    }

    /// One line about the gateway for the log; empty without one.
    #[cfg(feature = "gateway")]
    pub fn gateway_status(&self) -> String {
        self.gateway.as_ref().map(gateway::Gateway::describe).unwrap_or_default()
    }

    /// Sends a message to the clients, if any wants its kind.
    #[cfg(feature = "gateway")]
    fn tell_clients(&mut self, kind: &str, message: impl FnOnce(&Node) -> serde_json::Value) {
        if self.gateway.as_ref().is_some_and(|gateway| gateway.wanted(kind)) {
            let message = message(self);
            if let Some(gateway) = &mut self.gateway {
                gateway.emit(&message);
            }
        }
    }

    #[cfg(not(feature = "gateway"))]
    fn serve_clients(&mut self, _now: u64) {}

    #[cfg(feature = "gateway")]
    fn serve_clients(&mut self, now: u64) {
        let Some(mut gateway) = self.gateway.take() else { return };
        let commands = gateway.poll(&*self);
        self.gateway = Some(gateway);
        for command in commands {
            self.obey(command);
        }
        if now.saturating_sub(self.nodes_told_at) >= CLIENT_NODES_MS {
            self.nodes_told_at = now;
            #[cfg(feature = "gateway")]
            self.tell_clients("nodes", gateway::Source::nodes);
        }
    }

    /// A client with the control token asked for this. It is carried out
    /// like the same change arriving from another node, and passed on.
    #[cfg(feature = "gateway")]
    fn obey(&mut self, command: gateway::Command) {
        match command {
            gateway::Command::View(view) => {
                self.publish_view(view);
                self.events.push_back(Event::View(view));
            }
            gateway::Command::Display(display) => {
                self.publish_display(display);
                self.events.push_back(Event::Display(display));
            }
            gateway::Command::Object { kind, guid, body, deleted } => {
                let flags = if deleted { proto::OBJ_DELETED } else { 0 };
                let head = proto::ObjectHead { obj_kind: kind, flags, mtime: self.clock.wall_ms(), guid: &guid };
                let mut payload = vec![0u8; guid.len() + 16 + body.len()];
                let Ok(len) = head.encode(&mut payload) else { return };
                payload.truncate(len);
                payload.extend_from_slice(&body);
                self.handle_object(&payload);
                self.send(Kind::Object, payload);
            }
        }
    }

    /// How clients are told where data came from.
    #[cfg(feature = "gateway")]
    fn origin_label(&self, origin: u64) -> String {
        self.node_name(origin).map(str::to_string).unwrap_or_else(|| format!("{origin:016x}"))
    }

    /// Writes the object state now (call before shutting down).
    pub fn save(&mut self) {
        let _ = self.store.save();
    }

    // ------------------------------------------------------------ nodes

    pub fn nodes(&self) -> Vec<NodeInfo> {
        let now = self.clock.mono_ms();
        let mut list: Vec<NodeInfo> = self
            .peers
            .iter()
            .filter(|(_, peer)| now.saturating_sub(peer.seen) < ALIVE_MS)
            .map(|(id, peer)| {
                let mut paths: Vec<String> = peer
                    .paths
                    .iter()
                    .filter(|(_, (seen, _))| now.saturating_sub(*seen) < PATH_MS)
                    .map(|(name, (_, hops))| {
                        if *hops == 0 {
                            name.clone()
                        } else {
                            format!("{name} (relayed {hops})")
                        }
                    })
                    .collect();
                paths.sort();
                NodeInfo {
                    id: *id,
                    name: peer.name.clone(),
                    version: peer.version,
                    age_s: (now.saturating_sub(peer.seen) / 1000) as u32,
                    paths,
                    same_bus: peer.same_bus.1 >= SAME_BUS_HITS && now.saturating_sub(peer.same_bus.0) <= SAME_BUS_MS,
                }
            })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        list
    }

    /// Name a node announced, if it is known (yet).
    pub fn node_name(&self, id: u64) -> Option<&str> {
        self.peers.get(&id).map(|peer| peer.name.as_str()).filter(|name| !name.is_empty())
    }

    /// The object store, for tests and diagnostics.
    pub fn store(&self) -> &Store {
        &self.store
    }
}

fn truncate(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn random_id() -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    // Two independently seeded hashers and the process id: no extra
    // dependency just for one random number.
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    let high = hasher.finish();
    let low = RandomState::new().build_hasher().finish();
    let id = high.rotate_left(32) ^ low;
    if id == 0 {
        1
    } else {
        id
    }
}

/// The node's events as the JSON messages clients get.
#[cfg(feature = "gateway")]
mod tell {
    use serde_json::{json, Value};

    use super::{proto, state};

    pub fn view(view: &proto::View) -> Value {
        json!({ "t": "view", "lat": view.lat, "lon": view.lon, "ppm": view.ppm, "rot": view.rot })
    }

    pub fn display(display: &proto::Display) -> Value {
        json!({ "t": "display", "flags": display.flags, "category": display.category })
    }

    /// `from`: the node that heard it; `None` for this node's own instruments.
    pub fn nmea0183(from: Option<String>, sentence: &[u8]) -> Value {
        json!({ "t": "nmea0183", "from": from, "s": String::from_utf8_lossy(sentence) })
    }

    pub fn nmea2000(from: Option<String>, m: &proto::Nmea2000) -> Value {
        let data: String = m.data.iter().map(|byte| format!("{byte:02x}")).collect();
        json!({ "t": "nmea2000", "from": from, "pgn": m.pgn, "src": m.source, "dst": m.destination, "prio": m.priority, "data": data })
    }

    pub fn object(guid: &str, entry: Option<&state::Entry>) -> Value {
        let Some(entry) = entry else { return json!({ "t": "object", "guid": guid, "deleted": true }) };
        // Bodies are JSON as the application writes them; pass them as such.
        let body = entry.body.as_deref().and_then(|body| serde_json::from_slice::<Value>(body).ok());
        json!({
            "t": "object",
            "kind": (entry.kind as char).to_string(),
            "guid": guid,
            "deleted": entry.deleted,
            "temporary": entry.temporary,
            "mtime": entry.mtime,
            "body": body,
        })
    }
}

#[cfg(feature = "gateway")]
impl gateway::Source for Node {
    fn hello(&self) -> serde_json::Value {
        serde_json::json!({
            "name": self.cfg.name,
            "id": format!("{:016x}", self.id),
            "version": format!("{}.{}", self.cfg.version >> 8, self.cfg.version & 0xff),
        })
    }

    fn nodes(&self) -> serde_json::Value {
        let nodes: Vec<serde_json::Value> = self
            .nodes()
            .into_iter()
            .map(|n| {
                serde_json::json!({
                    "name": n.name,
                    "id": format!("{:016x}", n.id),
                    "version": format!("{}.{}", n.version >> 8, n.version & 0xff),
                    "age": n.age_s,
                    "paths": n.paths,
                    "same_bus": n.same_bus,
                })
            })
            .collect();
        serde_json::json!({ "t": "nodes", "nodes": nodes })
    }

    fn state(&self) -> Vec<serde_json::Value> {
        let mut list: Vec<serde_json::Value> = Vec::new();
        list.extend(self.last_view.as_ref().map(tell::view));
        list.extend(self.last_display.as_ref().map(tell::display));
        // Deletions are news only while a client is connected.
        list.extend(self.store.iter().filter(|(_, entry)| !entry.deleted).map(|(guid, entry)| tell::object(guid, Some(entry))));
        list
    }
}
