//! A link through an instrument bus: frames ride in a proprietary NMEA 2000
//! message or NMEA 0183 sentence, for nodes with no network between them.
//!
//! The node does not own the bus. The application hands over what it hears
//! ([`TunnelPort::receive`]) and asks what to transmit ([`TunnelPort::next`]);
//! pacing, queueing and the decision whether to speak at all are made here.
//!
//! The bus belongs to the instruments, so a tunnel is quiet by default: it
//! transmits only while another node is heard on the same bus. A tunnel told
//! to call also sends a rare beacon into the silence, which is what the
//! quiet ones answer.
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use sync_proto as proto;
use sync_proto::{Header, Kind};

use super::{frames, Assembler, Class, Message, Transport};

/// The other side counts as present this long after its last frame.
const HEARD_MS: u64 = 90_000;
/// How often a calling tunnel sends a beacon into the silence.
const CALL_MS: u64 = 30_000;
/// A node whose own frames came this recently speaks here for itself.
const DIRECT_MS: u64 = 20_000;
/// How many recent arrivals are remembered, and how many copies of one
/// message mean a loop: every node on the bus that also has a network may
/// relay a message once, so a few copies are normal.
const ARRIVALS: usize = 64;
const LOOP_COPIES: u32 = 8;
/// Most that may wait for the bus; beyond it the oldest messages are
/// dropped, and the periodic digest exchange repairs what that loses.
const QUEUE_BYTES: usize = 48 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// The unit is the data of this (proprietary, fast packet) PGN.
    N2k { pgn: u32 },
    /// The unit is a `$PSYNC` sentence, without the line end.
    Nmea0183,
}

#[derive(Debug, Clone, Copy)]
pub struct TunnelConfig {
    pub link: Link,
    /// Bytes per second this node may put on the bus (0: the default).
    pub rate: u32,
    /// Send a beacon now and then while nobody is heard. Without it the
    /// tunnel stays silent until another node speaks.
    pub call: bool,
    /// Carry instrument data heard elsewhere as well; by default only the
    /// shared state (view, display, objects) and endpoint messages cross.
    pub carry_nmea: bool,
}

impl TunnelConfig {
    pub fn new(link: Link) -> Self {
        TunnelConfig { link, rate: 0, call: false, carry_nmea: false }
    }
}

impl Link {
    fn name(self) -> &'static str {
        match self {
            Link::N2k { .. } => "n2k",
            Link::Nmea0183 => "0183",
        }
    }

    fn frame_size(self) -> usize {
        match self {
            Link::N2k { .. } => proto::TUNNEL_N2K_FRAME,
            Link::Nmea0183 => proto::TUNNEL_0183_FRAME,
        }
    }

    /// Size of the largest unit on the wire, with its line end.
    fn unit_max(self) -> usize {
        match self {
            Link::N2k { .. } => 223,
            Link::Nmea0183 => proto::TUNNEL_0183_MAX + 2,
        }
    }

    /// NMEA 2000 at 250 kbit/s carries some 1800 fast packets' worth of
    /// bytes a second for everybody; NMEA 0183 at 4800 baud carries 480.
    fn default_rate(self) -> u32 {
        match self {
            Link::N2k { .. } => 400,
            Link::Nmea0183 => 160,
        }
    }

    fn wrap(self, frame: &[u8]) -> Option<Vec<u8>> {
        let mut unit = vec![0u8; self.unit_max()];
        let len = match self {
            Link::N2k { .. } => proto::tunnel_n2k_encode(frame, &mut unit),
            Link::Nmea0183 => proto::tunnel0183_encode(frame, &mut unit),
        }
        .ok()?;
        unit.truncate(len);
        Some(unit)
    }

    fn unwrap(self, unit: &[u8]) -> Option<Vec<u8>> {
        match self {
            Link::N2k { .. } => proto::tunnel_n2k_decode(unit).map(<[u8]>::to_vec),
            Link::Nmea0183 => {
                let mut frame = vec![0u8; proto::TUNNEL_0183_FRAME];
                let len = proto::tunnel0183_decode(unit, &mut frame).ok()?;
                frame.truncate(len);
                Some(frame)
            }
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TunnelStats {
    /// Units put on the bus and taken from it.
    pub sent: u64,
    pub received: u64,
    /// Messages given up because the bus is too slow for them.
    pub dropped: u64,
    /// Messages that arrived more often than any number of relays explains:
    /// something on the bus repeats what it hears (a multiplexer that sends
    /// its input back out, a ring in the wiring).
    pub looped: u64,
}

/// A message on its way out: its id and the units not transmitted yet.
#[derive(Default)]
struct Sending {
    id: (u64, u32),
    units: VecDeque<Vec<u8>>,
}

struct Inner {
    cfg: TunnelConfig,
    own: u64,
    now: u64,
    inbox: Vec<Vec<u8>>,
    assembler: Assembler,
    queue: VecDeque<Message>,
    queued: usize,
    /// The rest of the large message being transmitted, and of the small
    /// current one that goes in between its units.
    units: Sending,
    urgent: Sending,
    /// The last unit sent was an urgent one; a waiting large message gets
    /// the next, so that a stream of small ones cannot starve it.
    yielded: bool,
    budget: f64,
    stamp: u64,
    heard: Option<u64>,
    called: Option<u64>,
    talking: bool,
    /// origin -> when a frame of its own last came straight from it
    direct: HashMap<u64, u64>,
    /// The messages completed last and how often each one came.
    arrivals: VecDeque<((u64, u32), u32)>,
    stats: TunnelStats,
}

impl Inner {
    fn rate(&self) -> f64 {
        f64::from(if self.cfg.rate == 0 { self.cfg.link.default_rate() } else { self.cfg.rate })
    }

    fn burst(&self) -> f64 {
        2.0 * self.cfg.link.unit_max() as f64
    }

    fn cost(&self, unit: &[u8]) -> f64 {
        match self.cfg.link {
            Link::N2k { .. } => unit.len() as f64,
            Link::Nmea0183 => unit.len() as f64 + 2.0, // line end
        }
    }

    fn accepts(&mut self, message: &Message) -> bool {
        let header = &message.header;
        let kind = Kind::from_u8(header.kind);
        let nmea = matches!(kind, Some(Kind::Nmea0183 | Kind::Nmea2000 | Kind::SignalK));
        if nmea && !self.cfg.carry_nmea {
            return false;
        }
        if !self.talking {
            // Nobody to talk to. A calling tunnel still shows itself.
            let due = self.called.is_none_or(|at| self.now.saturating_sub(at) >= CALL_MS);
            let call = self.cfg.call && kind == Some(Kind::Beacon) && header.origin == self.own && due;
            if call {
                self.called = Some(self.now);
            }
            return call;
        }
        // Its origin is on this bus and has said it here itself, or will.
        let direct = self.direct.get(&header.origin).is_some_and(|at| self.now.saturating_sub(*at) <= DIRECT_MS);
        header.origin == self.own || !direct
    }

    fn enqueue(&mut self, message: &Message) {
        let header = message.header;
        if Kind::from_u8(header.kind).is_some_and(Kind::latest_only) {
            // The bus is slow: of what describes a current state only the
            // newest per sender is worth the time.
            self.remove(|m| m.header.origin == header.origin && m.header.kind == header.kind);
        }
        if self.queue.iter().any(|m| same_object(m, message)) {
            return; // several holders offer the same object; once is enough
        }
        self.queued += message.payload.len();
        self.queue.push_back(message.clone());
        while self.queued > QUEUE_BYTES && self.queue.len() > 1 {
            if let Some(oldest) = self.queue.pop_front() {
                self.queued -= oldest.payload.len();
                self.stats.dropped += 1;
            }
        }
    }

    fn remove(&mut self, mut what: impl FnMut(&Message) -> bool) {
        self.queue.retain(|m| !what(m));
        self.queued = self.queue.iter().map(|m| m.payload.len()).sum();
    }

    fn take(&mut self, urgent: bool) -> Sending {
        let wanted = |m: &Message| Kind::from_u8(m.header.kind).is_some_and(Kind::latest_only) == urgent;
        let Some(message) = self.queue.iter().position(wanted).and_then(|at| self.queue.remove(at)) else {
            return Sending::default();
        };
        self.queued -= message.payload.len();
        let link = self.cfg.link;
        Sending {
            id: (message.header.origin, message.header.seq),
            units: frames(&message, link.frame_size()).iter().filter_map(|frame| link.wrap(frame)).collect(),
        }
    }

    fn next(&mut self) -> Option<Vec<u8>> {
        // Small and current goes before large and patient, also between
        // the units of a large message: frames say where they belong.
        if self.urgent.units.is_empty() {
            self.urgent = self.take(true);
        }
        if self.units.units.is_empty() {
            self.units = self.take(false);
        }
        let urgent = !self.urgent.units.is_empty() && (!self.yielded || self.units.units.is_empty());
        let from = if urgent { &self.urgent } else { &self.units };
        let cost = self.cost(from.units.front()?);
        if self.budget < cost {
            return None;
        }
        self.budget -= cost;
        self.stats.sent += 1;
        self.yielded = urgent;
        let from = if urgent { &mut self.urgent } else { &mut self.units };
        from.units.pop_front()
    }

    fn poll(&mut self, now: u64, out: &mut Vec<Message>) {
        self.budget = (self.budget + self.rate() * now.saturating_sub(self.stamp) as f64 / 1000.0).min(self.burst());
        self.stamp = now;
        self.now = now;
        for frame in std::mem::take(&mut self.inbox) {
            let Ok((header, _)) = Header::decode(&frame) else { continue };
            if header.origin == self.own {
                continue; // our own transmission, back through the wiring
            }
            self.stats.received += 1;
            self.heard = Some(now);
            if header.hops == 0 {
                self.direct.insert(header.origin, now);
            }
            if let Some(message) = self.assembler.push(&frame, now) {
                // Another node put it on the bus first; ours need not follow.
                let id = (message.header.origin, message.header.seq);
                match self.arrivals.iter_mut().find(|(seen, _)| *seen == id) {
                    Some((_, times)) => {
                        *times += 1;
                        if *times == LOOP_COPIES {
                            self.stats.looped += 1;
                        }
                    }
                    None => {
                        if self.arrivals.len() == ARRIVALS {
                            self.arrivals.pop_front();
                        }
                        self.arrivals.push_back((id, 1));
                    }
                }
                self.remove(|m| (m.header.origin, m.header.seq) == id || same_object(m, &message));
                for sending in [&mut self.units, &mut self.urgent] {
                    if sending.id == id {
                        sending.units.clear();
                    }
                }
                out.push(message);
            }
        }
        self.assembler.expire(now);
        self.direct.retain(|_, at| now.saturating_sub(*at) <= DIRECT_MS);

        let talking = self.heard.is_some_and(|at| now.saturating_sub(at) <= HEARD_MS);
        if self.talking && !talking {
            // Alone again: what was waiting has nobody to go to.
            self.queue.clear();
            self.units.units.clear();
            self.urgent.units.clear();
            self.queued = 0;
        }
        self.talking = talking;
    }

    fn status(&self) -> String {
        let state = match (self.talking, self.cfg.call) {
            (true, _) => "talking",
            (false, true) => "calling",
            (false, false) => "listening",
        };
        let looped = if self.stats.looped == 0 { "" } else { " (LOOP: the bus repeats what it hears)" };
        format!(
            "{} {state}{looped}, sent {}, received {}, waiting {} bytes, dropped {}",
            self.cfg.link.name(),
            self.stats.sent,
            self.stats.received,
            self.queued + self.units.units.iter().chain(&self.urgent.units).map(Vec::len).sum::<usize>(),
            self.stats.dropped
        )
    }
}

/// Two messages carrying the same version of the same object, whoever sent
/// them: after a reunion every node that holds an object offers it.
fn same_object(a: &Message, b: &Message) -> bool {
    a.header.kind == Kind::Object as u8 && b.header.kind == a.header.kind && a.payload == b.payload
}

/// The node's side of a tunnel.
pub struct Tunnel(Arc<Mutex<Inner>>, Link);

/// The application's side of a tunnel.
#[derive(Clone)]
pub struct TunnelPort(Arc<Mutex<Inner>>, Link);

/// `own`: id of the node, to recognise its own frames coming back.
pub fn open(cfg: TunnelConfig, own: u64) -> (Tunnel, TunnelPort) {
    let inner = Arc::new(Mutex::new(Inner {
        cfg,
        own,
        now: 0,
        inbox: Vec::new(),
        assembler: Assembler::default(),
        queue: VecDeque::new(),
        queued: 0,
        units: Sending::default(),
        urgent: Sending::default(),
        yielded: false,
        budget: 0.0,
        stamp: 0,
        heard: None,
        called: None,
        talking: false,
        direct: HashMap::new(),
        arrivals: VecDeque::new(),
        stats: TunnelStats::default(),
    }));
    (Tunnel(inner.clone(), cfg.link), TunnelPort(inner, cfg.link))
}

impl TunnelPort {
    pub fn link(&self) -> Link {
        self.1
    }

    /// The application heard this unit on the bus. False when it is not a
    /// tunnel unit at all.
    pub fn receive(&self, unit: &[u8]) -> bool {
        let Some(frame) = self.1.unwrap(unit) else { return false };
        self.0.lock().unwrap().inbox.push(frame);
        true
    }

    /// The next unit to put on the bus, if one is due. Call until `None`,
    /// a few times a second or more often.
    pub fn next(&self) -> Option<Vec<u8>> {
        self.0.lock().unwrap().next()
    }

    pub fn stats(&self) -> TunnelStats {
        self.0.lock().unwrap().stats
    }

    /// Another node is heard on the bus, so this one transmits.
    pub fn talking(&self) -> bool {
        self.0.lock().unwrap().talking
    }

    pub fn status(&self) -> String {
        self.0.lock().unwrap().status()
    }
}

impl Transport for Tunnel {
    fn name(&self) -> &str {
        self.1.name()
    }

    fn class(&self) -> Class {
        Class::Bus
    }

    fn send(&mut self, message: &Message) {
        let mut inner = self.0.lock().unwrap();
        if inner.accepts(message) {
            inner.enqueue(message);
        }
    }

    fn poll(&mut self, now_ms: u64, out: &mut Vec<Message>) {
        self.0.lock().unwrap().poll(now_ms, out);
    }

    fn describe(&self) -> String {
        format!("{} tunnel", self.1.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_another_node_carried_first_is_not_sent_again() {
        let link = Link::N2k { pgn: proto::TUNNEL_PGN };
        let (mut tunnel, port) = open(TunnelConfig { rate: 100, ..TunnelConfig::new(link) }, 1);
        let message = |seq| Message { header: Header::new(Kind::Object, 7, seq), payload: vec![seq as u8; 150] };
        let on_bus = |m: &Message| link.wrap(&frames(m, link.frame_size())[0]).unwrap();
        let mut out = Vec::new();

        // Node 2 is heard, so the tunnel talks; four messages of node 7
        // (known from the network) wait for the slow bus.
        port.receive(&on_bus(&Message { header: Header { hops: 1, ..Header::new(Kind::Beacon, 2, 1) }, payload: vec![] }));
        tunnel.poll(2_000, &mut out);
        for seq in 1..=4 {
            tunnel.send(&message(seq));
        }
        assert_eq!(port.next(), Some(on_bus(&message(1))));
        assert_eq!(port.next(), None, "the rate allows no more yet");

        // Node 2 relays the second one (already picked to go next) and the
        // fourth (still waiting) meanwhile.
        for seq in [2, 4] {
            port.receive(&on_bus(&Message { header: Header { hops: 1, ..message(seq).header }, payload: message(seq).payload }));
        }
        tunnel.poll(10_000, &mut out);
        assert_eq!(port.next(), Some(on_bus(&message(3))));
        tunnel.poll(20_000, &mut out);
        assert_eq!(port.next(), None);
        assert_eq!(port.stats(), TunnelStats { sent: 2, received: 3, dropped: 0, looped: 0 });
    }

    #[test]
    fn a_bus_that_repeats_what_it_hears_is_reported() {
        let link = Link::Nmea0183;
        let (mut tunnel, port) = open(TunnelConfig::new(link), 1);
        let beacon = |seq| Message { header: Header::new(Kind::Beacon, 2, seq), payload: vec![] };
        let on_bus = |m: &Message| link.wrap(&frames(m, link.frame_size())[0]).unwrap();
        let mut out = Vec::new();
        // Three relays' worth of copies: normal.
        for seq in 1..=20 {
            for _ in 0..4 {
                port.receive(&on_bus(&beacon(seq)));
            }
        }
        tunnel.poll(1_000, &mut out);
        assert_eq!(port.stats().looped, 0);
        assert!(!port.status().contains("LOOP"));
        // The same message over and over: a loop.
        for _ in 0..50 {
            port.receive(&on_bus(&beacon(21)));
        }
        tunnel.poll(2_000, &mut out);
        assert_eq!(port.stats().looped, 1);
        assert!(port.status().starts_with("0183 talking (LOOP"), "{}", port.status());
    }

    #[test]
    fn an_object_offered_by_several_holders_crosses_once() {
        let link = Link::N2k { pgn: proto::TUNNEL_PGN };
        let (mut tunnel, port) = open(TunnelConfig::new(link), 1);
        let object = |origin, body: u8| Message { header: Header::new(Kind::Object, origin, 5), payload: vec![body; 100] };
        let on_bus = |m: &Message| link.wrap(&frames(m, link.frame_size())[0]).unwrap();
        let mut out = Vec::new();
        port.receive(&on_bus(&Message { header: Header::new(Kind::Beacon, 2, 1), payload: vec![] }));
        tunnel.poll(5_000, &mut out);

        // Nodes 7 and 8 (on the network) both offer object A; 7 also B and C.
        for message in [object(7, b'A'), object(8, b'A'), object(7, b'B'), object(7, b'C')] {
            tunnel.send(&message);
        }
        // Node 2, on the bus, offers B itself.
        port.receive(&on_bus(&object(2, b'B')));
        tunnel.poll(60_000, &mut out);
        assert_eq!(port.next(), Some(on_bus(&object(7, b'A'))));
        assert_eq!(port.next(), Some(on_bus(&object(7, b'C'))));
        assert_eq!(port.next(), None);
        // The same bytes under another kind are another message.
        let raw = Message { header: Header::new(Kind::Measurement, 7, 6), payload: vec![b'B'; 100] };
        tunnel.send(&raw);
        tunnel.send(&Message { header: Header::new(Kind::Measurement, 8, 6), ..raw.clone() });
        tunnel.poll(120_000, &mut out);
        assert!(port.next().is_some() && port.next().is_some());
    }
}
