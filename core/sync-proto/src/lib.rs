//! Wire format of the sync network.
//!
//! Everything here works without an operating system and without a heap, so
//! the same code runs in the OpenCPN plugin, in a Linux daemon and on a small
//! microcontroller that is only an endpoint (a sensor, a display, a button).
//!
//! A *message* is one event: a header plus a payload. On the wire it travels
//! as one or more *frames* (the header repeated in front of each fragment),
//! sized for the link: about 1200 bytes on UDP, 200 on NMEA 2000.
//!
//! Messages are identified by `(origin, seq)`. Every participant drops what it
//! has already seen, which is what makes several parallel paths safe.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

/// First bytes of every frame.
pub const MAGIC: [u8; 2] = *b"OS";
/// Wire format version; frames of another version are ignored.
pub const VERSION: u8 = 2;
/// Bytes in front of every fragment.
pub const HEADER_LEN: usize = 21;
/// A message is forwarded between links at most this many times.
pub const MAX_HOPS: u8 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Output buffer too small.
    NoSpace,
    /// Input ended early or is not a frame of this protocol.
    Malformed,
    /// A frame of a wire version this code does not speak.
    Version,
    /// Message does not fit the receiver's fixed buffer.
    TooLarge,
}

pub type Result<T> = core::result::Result<T, Error>;

/// What a message carries. Values are part of the wire format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Kind {
    /// Presence: who a node is ([`Beacon`]).
    Beacon = 1,
    /// Chart centre, zoom, rotation ([`View`]).
    View = 2,
    /// Display switches ([`Display`]).
    Display = 3,
    /// A waypoint or route, or its deletion ([`ObjectHead`] + body).
    Object = 4,
    /// Hash of everything a node holds ([`Digest`]).
    Digest = 5,
    /// List of what a node holds ([`InventoryWriter`] / [`InventoryReader`]).
    Inventory = 6,
    /// Request for objects, addressed to one node ([`GetWriter`] / [`GetReader`]).
    Get = 7,
    /// An NMEA 0183 sentence seen on some bus ([`Nmea0183`]).
    Nmea0183 = 16,
    /// An NMEA 2000 message seen on some bus ([`Nmea2000`]).
    Nmea2000 = 17,
    /// A Signal K delta (UTF-8 JSON, opaque here).
    SignalK = 18,
    /// Endpoint subset: a measured value ([`Measurement`]).
    Measurement = 32,
    /// Endpoint subset: an order for an endpoint ([`Command`]).
    Command = 33,
}

impl Kind {
    pub fn from_u8(value: u8) -> Option<Kind> {
        Some(match value {
            1 => Kind::Beacon,
            2 => Kind::View,
            3 => Kind::Display,
            4 => Kind::Object,
            5 => Kind::Digest,
            6 => Kind::Inventory,
            7 => Kind::Get,
            16 => Kind::Nmea0183,
            17 => Kind::Nmea2000,
            18 => Kind::SignalK,
            32 => Kind::Measurement,
            33 => Kind::Command,
            _ => return None,
        })
    }

    /// Of these only the newest message of a sender matters; a slow link may
    /// drop the older ones still waiting.
    pub fn latest_only(self) -> bool {
        matches!(self, Kind::Beacon | Kind::View | Kind::Display | Kind::Digest)
    }
}

/// Frame header: magic(2) version(1) kind(1) hops(1) origin(8) seq(4)
/// index(2) count(2), integers big-endian.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Raw kind byte; unknown kinds are still forwarded.
    pub kind: u8,
    /// Number of forwarding nodes passed.
    pub hops: u8,
    /// Node that created the message.
    pub origin: u64,
    /// Per-origin message number.
    pub seq: u32,
    /// Fragment number and total number of fragments.
    pub index: u16,
    pub count: u16,
}

impl Header {
    pub fn new(kind: Kind, origin: u64, seq: u32) -> Header {
        Header { kind: kind as u8, hops: 0, origin, seq, index: 0, count: 1 }
    }

    pub fn encode(&self, out: &mut [u8]) -> Result<()> {
        if out.len() < HEADER_LEN {
            return Err(Error::NoSpace);
        }
        out[0..2].copy_from_slice(&MAGIC);
        out[2] = VERSION;
        out[3] = self.kind;
        out[4] = self.hops;
        out[5..13].copy_from_slice(&self.origin.to_be_bytes());
        out[13..17].copy_from_slice(&self.seq.to_be_bytes());
        out[17..19].copy_from_slice(&self.index.to_be_bytes());
        out[19..21].copy_from_slice(&self.count.to_be_bytes());
        Ok(())
    }

    /// Splits a frame into header and fragment.
    pub fn decode(frame: &[u8]) -> Result<(Header, &[u8])> {
        if frame.len() < HEADER_LEN || frame[0..2] != MAGIC {
            return Err(Error::Malformed);
        }
        if frame[2] != VERSION {
            return Err(Error::Version);
        }
        let mut origin = [0u8; 8];
        origin.copy_from_slice(&frame[5..13]);
        let header = Header {
            kind: frame[3],
            hops: frame[4],
            origin: u64::from_be_bytes(origin),
            seq: u32::from_be_bytes([frame[13], frame[14], frame[15], frame[16]]),
            index: u16::from_be_bytes([frame[17], frame[18]]),
            count: u16::from_be_bytes([frame[19], frame[20]]),
        };
        if header.count == 0 || header.index >= header.count {
            return Err(Error::Malformed);
        }
        Ok((header, &frame[HEADER_LEN..]))
    }
}

/// Number of frames a payload needs on a link with the given frame size.
pub fn frame_count(payload_len: usize, frame_size: usize) -> Result<u16> {
    if frame_size <= HEADER_LEN {
        return Err(Error::NoSpace);
    }
    let chunk = frame_size - HEADER_LEN;
    let count = if payload_len == 0 { 1 } else { payload_len.div_ceil(chunk) };
    u16::try_from(count).map_err(|_| Error::TooLarge)
}

/// Writes frame number `index` of a message into `out`; returns its length.
pub fn write_frame(
    header: &Header,
    payload: &[u8],
    frame_size: usize,
    index: u16,
    out: &mut [u8],
) -> Result<usize> {
    let count = frame_count(payload.len(), frame_size)?;
    if index >= count {
        return Err(Error::Malformed);
    }
    let chunk = frame_size - HEADER_LEN;
    let start = index as usize * chunk;
    let end = (start + chunk).min(payload.len());
    let len = HEADER_LEN + (end - start);
    if out.len() < len {
        return Err(Error::NoSpace);
    }
    Header { index, count, ..*header }.encode(out)?;
    out[HEADER_LEN..len].copy_from_slice(&payload[start..end]);
    Ok(len)
}

// ------------------------------------------------------------- duplicates

/// Remembers the last `N` message ids. With several paths between two nodes
/// every message arrives several times; only the first copy passes.
pub struct Dedup<const N: usize> {
    keys: [(u64, u32); N],
    len: usize,
    next: usize,
}

impl<const N: usize> Default for Dedup<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Dedup<N> {
    pub const fn new() -> Self {
        Dedup { keys: [(0, 0); N], len: 0, next: 0 }
    }

    pub fn contains(&self, origin: u64, seq: u32) -> bool {
        self.keys[..self.len].iter().any(|key| *key == (origin, seq))
    }

    /// True the first time an id is seen.
    pub fn insert(&mut self, origin: u64, seq: u32) -> bool {
        if N == 0 || self.contains(origin, seq) {
            return false;
        }
        self.keys[self.next] = (origin, seq);
        self.next = (self.next + 1) % N;
        self.len = (self.len + 1).min(N);
        true
    }
}

// ------------------------------------------------------------- reassembly

/// Puts one fragmented message back together in a fixed buffer. Enough for an
/// endpoint, which follows one sender at a time; nodes with a heap keep one
/// of these per message in flight.
pub struct Reassembler<const BUF: usize> {
    buf: [u8; BUF],
    origin: u64,
    seq: u32,
    count: u16,
    chunk: usize,
    len: usize,
    have: u64,
    active: bool,
}

impl<const BUF: usize> Default for Reassembler<BUF> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const BUF: usize> Reassembler<BUF> {
    pub const fn new() -> Self {
        Reassembler {
            buf: [0; BUF],
            origin: 0,
            seq: 0,
            count: 0,
            chunk: 0,
            len: 0,
            have: 0,
            active: false,
        }
    }

    /// Feeds one fragment. Returns the whole payload once it is complete.
    /// A fragment of another message abandons the one in progress.
    pub fn push(&mut self, header: &Header, fragment: &[u8]) -> Result<Option<&[u8]>> {
        if header.count == 1 {
            if fragment.len() > BUF {
                return Err(Error::TooLarge);
            }
            self.active = false;
            self.buf[..fragment.len()].copy_from_slice(fragment);
            return Ok(Some(&self.buf[..fragment.len()]));
        }
        if header.count > 64 {
            return Err(Error::TooLarge);
        }
        let same = self.active
            && self.origin == header.origin
            && self.seq == header.seq
            && self.count == header.count;
        if !same {
            self.active = true;
            self.origin = header.origin;
            self.seq = header.seq;
            self.count = header.count;
            self.chunk = 0;
            self.len = 0;
            self.have = 0;
        }
        // All fragments but the last have the same size; learn it from any
        // of those.
        let last = header.index + 1 == header.count;
        if !last {
            if fragment.is_empty() || (self.chunk != 0 && self.chunk != fragment.len()) {
                self.active = false;
                return Err(Error::Malformed);
            }
            self.chunk = fragment.len();
        }
        if self.chunk == 0 {
            // Only the last fragment so far: its place is unknown yet. Wait
            // for the retransmission that anti-entropy or the next message
            // brings; endpoints do not buffer out-of-order tails.
            self.active = false;
            return Ok(None);
        }
        let start = header.index as usize * self.chunk;
        let end = start + fragment.len();
        if end > BUF || fragment.len() > self.chunk {
            self.active = false;
            return Err(Error::TooLarge);
        }
        self.buf[start..end].copy_from_slice(fragment);
        self.have |= 1u64 << header.index;
        if last {
            self.len = end;
        }
        let all = if header.count == 64 { u64::MAX } else { (1u64 << header.count) - 1 };
        if self.have == all && self.len != 0 {
            self.active = false;
            return Ok(Some(&self.buf[..self.len]));
        }
        Ok(None)
    }
}

// --------------------------------------------------------- byte encoding

/// Appends to a caller-supplied buffer.
pub struct Writer<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl<'a> Writer<'a> {
    pub fn new(buf: &'a mut [u8]) -> Self {
        Writer { buf, len: 0 }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn bytes(&mut self, data: &[u8]) -> Result<()> {
        let end = self.len + data.len();
        if end > self.buf.len() {
            return Err(Error::NoSpace);
        }
        self.buf[self.len..end].copy_from_slice(data);
        self.len = end;
        Ok(())
    }

    pub fn u8(&mut self, v: u8) -> Result<()> {
        self.bytes(&[v])
    }

    pub fn u16(&mut self, v: u16) -> Result<()> {
        self.bytes(&v.to_be_bytes())
    }

    pub fn u32(&mut self, v: u32) -> Result<()> {
        self.bytes(&v.to_be_bytes())
    }

    pub fn u64(&mut self, v: u64) -> Result<()> {
        self.bytes(&v.to_be_bytes())
    }

    pub fn i64(&mut self, v: i64) -> Result<()> {
        self.bytes(&v.to_be_bytes())
    }

    pub fn f32(&mut self, v: f32) -> Result<()> {
        self.bytes(&v.to_be_bytes())
    }

    pub fn f64(&mut self, v: f64) -> Result<()> {
        self.bytes(&v.to_be_bytes())
    }

    /// A byte string of at most 255 bytes, length first.
    pub fn short(&mut self, data: &[u8]) -> Result<()> {
        let len = u8::try_from(data.len()).map_err(|_| Error::TooLarge)?;
        self.u8(len)?;
        self.bytes(data)
    }
}

/// Reads what [`Writer`] wrote.
#[derive(Clone)]
pub struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf }
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Everything not read yet.
    pub fn rest(self) -> &'a [u8] {
        self.buf
    }

    pub fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        if self.buf.len() < len {
            return Err(Error::Malformed);
        }
        let (head, tail) = self.buf.split_at(len);
        self.buf = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.bytes(N)?);
        Ok(out)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    pub fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_be_bytes(self.array()?))
    }

    pub fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_be_bytes(self.array()?))
    }

    pub fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_be_bytes(self.array()?))
    }

    pub fn short(&mut self) -> Result<&'a [u8]> {
        let len = self.u8()? as usize;
        self.bytes(len)
    }

    pub fn short_str(&mut self) -> Result<&'a str> {
        core::str::from_utf8(self.short()?).map_err(|_| Error::Malformed)
    }
}

// ------------------------------------------------------------ payloads

/// Who a node is. Sent periodically; also what the node list is built from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Beacon<'a> {
    /// Version of the software, major * 256 + minor.
    pub version: u16,
    /// Bit 0: full node (keeps state, forwards). Clear: endpoint.
    pub caps: u16,
    pub name: &'a str,
}

pub const CAP_NODE: u16 = 1;

impl<'a> Beacon<'a> {
    pub fn encode(&self, out: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(out);
        w.u16(self.version)?;
        w.u16(self.caps)?;
        w.short(self.name.as_bytes())?;
        Ok(w.len())
    }

    pub fn decode(payload: &'a [u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        Ok(Beacon { version: r.u16()?, caps: r.u16()?, name: r.short_str()? })
    }
}

/// Chart centre, scale (pixels per metre) and rotation (radians).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub lat: f64,
    pub lon: f64,
    pub ppm: f64,
    pub rot: f32,
}

impl View {
    pub const LEN: usize = 28;

    pub fn encode(&self, out: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(out);
        w.f64(self.lat)?;
        w.f64(self.lon)?;
        w.f64(self.ppm)?;
        w.f32(self.rot)?;
        Ok(w.len())
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        Ok(View { lat: r.f64()?, lon: r.f64()?, ppm: r.f64()?, rot: r.f32()? })
    }
}

/// Display switches as a bit set, plus the ENC display category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    pub flags: u16,
    pub category: u8,
}

impl Display {
    pub const LEN: usize = 3;

    pub fn encode(&self, out: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(out);
        w.u16(self.flags)?;
        w.u8(self.category)?;
        Ok(w.len())
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        Ok(Display { flags: r.u16()?, category: r.u8()? })
    }
}

/// Hash over everything a node holds; equal hashes mean nothing to exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Digest {
    pub hash: u64,
    pub count: u32,
}

impl Digest {
    pub const LEN: usize = 12;

    pub fn encode(&self, out: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(out);
        w.u64(self.hash)?;
        w.u32(self.count)?;
        Ok(w.len())
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        Ok(Digest { hash: r.u64()?, count: r.u32()? })
    }
}

pub const OBJ_WAYPOINT: u8 = b'w';
pub const OBJ_ROUTE: u8 = b'r';
pub const OBJ_DELETED: u8 = 1;
/// Not to be stored in the receiver's database (measure-tool legs).
pub const OBJ_TEMPORARY: u8 = 2;

/// Front of an object message; the body (opaque to this layer) follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectHead<'a> {
    pub obj_kind: u8,
    pub flags: u8,
    /// Milliseconds since the epoch of the last change; the later one wins.
    pub mtime: i64,
    pub guid: &'a str,
}

impl<'a> ObjectHead<'a> {
    pub fn encode(&self, out: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(out);
        w.u8(self.obj_kind)?;
        w.u8(self.flags)?;
        w.i64(self.mtime)?;
        w.short(self.guid.as_bytes())?;
        Ok(w.len())
    }

    /// Returns the head and the body behind it.
    pub fn decode(payload: &'a [u8]) -> Result<(Self, &'a [u8])> {
        let mut r = Reader::new(payload);
        let head = ObjectHead {
            obj_kind: r.u8()?,
            flags: r.u8()?,
            mtime: r.i64()?,
            guid: r.short_str()?,
        };
        Ok((head, r.rest()))
    }

    pub fn deleted(&self) -> bool {
        self.flags & OBJ_DELETED != 0
    }
}

/// Inventory payload: repeated (guid, mtime).
pub struct InventoryWriter<'a>(Writer<'a>);

impl<'a> InventoryWriter<'a> {
    pub fn new(out: &'a mut [u8]) -> Self {
        InventoryWriter(Writer::new(out))
    }

    pub fn entry(&mut self, guid: &str, mtime: i64) -> Result<()> {
        self.0.short(guid.as_bytes())?;
        self.0.i64(mtime)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

pub struct InventoryReader<'a>(Reader<'a>);

impl<'a> InventoryReader<'a> {
    pub fn new(payload: &'a [u8]) -> Self {
        InventoryReader(Reader::new(payload))
    }
}

impl<'a> Iterator for InventoryReader<'a> {
    type Item = (&'a str, i64);

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let guid = self.0.short_str().ok()?;
        let mtime = self.0.i64().ok()?;
        Some((guid, mtime))
    }
}

/// Get payload: the node asked, then the guids wanted.
pub struct GetWriter<'a>(Writer<'a>);

impl<'a> GetWriter<'a> {
    pub fn new(out: &'a mut [u8], to: u64) -> Result<Self> {
        let mut w = Writer::new(out);
        w.u64(to)?;
        Ok(GetWriter(w))
    }

    pub fn guid(&mut self, guid: &str) -> Result<()> {
        self.0.short(guid.as_bytes())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

pub struct GetReader<'a> {
    pub to: u64,
    rest: Reader<'a>,
}

impl<'a> GetReader<'a> {
    pub fn new(payload: &'a [u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        Ok(GetReader { to: r.u64()?, rest: r })
    }
}

impl<'a> Iterator for GetReader<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        self.rest.short_str().ok()
    }
}

/// An NMEA 0183 sentence as received, with the bus it was seen on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Nmea0183<'a> {
    /// Identity of the physical bus, agreed between the nodes attached to it.
    pub bus: u32,
    pub sentence: &'a [u8],
}

impl<'a> Nmea0183<'a> {
    pub fn encode(&self, out: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(out);
        w.u32(self.bus)?;
        w.bytes(self.sentence)?;
        Ok(w.len())
    }

    pub fn decode(payload: &'a [u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        Ok(Nmea0183 { bus: r.u32()?, sentence: r.rest() })
    }
}

/// An NMEA 2000 message as received, with the bus it was seen on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Nmea2000<'a> {
    pub bus: u32,
    pub pgn: u32,
    pub source: u8,
    pub destination: u8,
    pub priority: u8,
    pub data: &'a [u8],
}

impl<'a> Nmea2000<'a> {
    pub fn encode(&self, out: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(out);
        w.u32(self.bus)?;
        w.u32(self.pgn)?;
        w.u8(self.source)?;
        w.u8(self.destination)?;
        w.u8(self.priority)?;
        w.bytes(self.data)?;
        Ok(w.len())
    }

    pub fn decode(payload: &'a [u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        Ok(Nmea2000 {
            bus: r.u32()?,
            pgn: r.u32()?,
            source: r.u8()?,
            destination: r.u8()?,
            priority: r.u8()?,
            data: r.rest(),
        })
    }
}

/// Endpoint subset: one measured value. `quantity` names what it is (a
/// registry kept with the endpoint firmware), `instance` which sensor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measurement {
    pub quantity: u16,
    pub instance: u8,
    pub value: f32,
}

impl Measurement {
    pub const LEN: usize = 7;

    pub fn encode(&self, out: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(out);
        w.u16(self.quantity)?;
        w.u8(self.instance)?;
        w.f32(self.value)?;
        Ok(w.len())
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        Ok(Measurement { quantity: r.u16()?, instance: r.u8()?, value: r.f32()? })
    }
}

/// Endpoint subset: an order for the endpoint with the given id (0 = all).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    pub target: u64,
    pub code: u16,
    pub value: i32,
}

impl Command {
    pub const LEN: usize = 14;

    pub fn encode(&self, out: &mut [u8]) -> Result<usize> {
        let mut w = Writer::new(out);
        w.u64(self.target)?;
        w.u16(self.code)?;
        w.bytes(&self.value.to_be_bytes())?;
        Ok(w.len())
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut r = Reader::new(payload);
        let target = r.u64()?;
        let code = r.u16()?;
        let mut value = [0u8; 4];
        value.copy_from_slice(r.bytes(4)?);
        Ok(Command { target, code, value: i32::from_be_bytes(value) })
    }
}

/// FNV-1a, the hash used for object signatures and digests.
pub fn fnv1a(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in data {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}


// ------------------------------------------------- NMEA content identity
//
// The same physical event reaches the network several times: two nodes on
// one cable both report it, and a node that hands a remote sentence to its
// application gets it back as "received". These keys say when two reports
// are the same event, whoever made them.

fn hash_more(mut hash: u64, data: &[u8]) -> u64 {
    for byte in data {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The sentence without a leading tag block (`\...\`) and without the
/// whitespace and line ends around it.
pub fn nmea0183_trim(sentence: &[u8]) -> &[u8] {
    let mut s = sentence;
    while let [first, rest @ ..] = s {
        if first.is_ascii_whitespace() { s = rest } else { break }
    }
    if s.first() == Some(&b'\\') {
        if let Some(end) = s[1..].iter().position(|b| *b == b'\\') {
            s = &s[end + 2..];
        }
    }
    while let [rest @ .., last] = s {
        if last.is_ascii_whitespace() { s = rest } else { break }
    }
    s
}

/// True for AIS sentences (`!..VDM`, `!..VDO`).
pub fn nmea0183_is_ais(sentence: &[u8]) -> bool {
    let s = nmea0183_trim(sentence);
    s.len() > 6 && s[0] == b'!' && (&s[3..6] == b"VDM" || &s[3..6] == b"VDO")
}

/// Identity of an NMEA 0183 sentence. AIS is keyed by the radio message
/// (kind, fragment numbers, payload): two receivers report the same message
/// with different talkers and sequence numbers. Everything else is keyed by
/// its text.
pub fn nmea0183_key(sentence: &[u8]) -> u64 {
    let s = nmea0183_trim(sentence);
    if nmea0183_is_ais(s) {
        let mut fields = s.split(|b| *b == b',');
        let _tag = fields.next();
        let (total, number) = (fields.next(), fields.next());
        let (_sequence, _channel) = (fields.next(), fields.next());
        if let (Some(total), Some(number), Some(payload)) = (total, number, fields.next()) {
            let mut hash = hash_more(fnv1a(&s[3..6]), total);
            hash = hash_more(hash, b",");
            hash = hash_more(hash, number);
            hash = hash_more(hash, b",");
            return hash_more(hash, payload);
        }
    }
    fnv1a(s)
}

/// Identity of an NMEA 2000 message: what was said and which device said it.
pub fn nmea2000_key(pgn: u32, source: u8, data: &[u8]) -> u64 {
    let mut hash = hash_more(fnv1a(b"n2k"), &pgn.to_be_bytes());
    hash = hash_more(hash, &[source]);
    hash_more(hash, data)
}

// ------------------------------------------------------------ NMEA tunnels
//
// Nodes joined only by an instrument bus talk through it: frames (header and
// fragment, as on any other link) travel inside a proprietary NMEA 2000
// message or a proprietary NMEA 0183 sentence.

/// Default PGN of the NMEA 2000 tunnel: proprietary, fast packet, broadcast.
pub const TUNNEL_PGN: u32 = 130816;
/// A proprietary PGN starts with manufacturer code and industry group
/// (2046, marine); together with the frame magic they mark it as ours.
pub const TUNNEL_N2K_MARK: [u8; 2] = [0xFE, 0x9F];
/// Largest frame that fits one NMEA 2000 fast packet.
pub const TUNNEL_N2K_FRAME: usize = 223 - TUNNEL_N2K_MARK.len();
/// How a tunnel sentence starts.
pub const TUNNEL_0183_TAG: &[u8] = b"$PSYNC,";
/// Largest frame that fits one sentence of 82 characters with its line end.
pub const TUNNEL_0183_FRAME: usize = 52;
/// Longest tunnel sentence, without the line end.
pub const TUNNEL_0183_MAX: usize = 80;

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Wraps a frame as the data of a tunnel PGN; returns the length.
pub fn tunnel_n2k_encode(frame: &[u8], out: &mut [u8]) -> Result<usize> {
    let mut w = Writer::new(out);
    w.bytes(&TUNNEL_N2K_MARK)?;
    w.bytes(frame)?;
    Ok(w.len())
}

/// The frame inside the data of a tunnel PGN; `None` when it is not ours.
pub fn tunnel_n2k_decode(data: &[u8]) -> Option<&[u8]> {
    data.strip_prefix(&TUNNEL_N2K_MARK[..])
}

/// True for a tunnel sentence, valid or not: never instrument data.
pub fn tunnel0183_is(sentence: &[u8]) -> bool {
    nmea0183_trim(sentence).starts_with(TUNNEL_0183_TAG)
}

fn checksum0183(body: &[u8]) -> u8 {
    body.iter().fold(0, |sum, byte| sum ^ byte)
}

/// Writes a frame as one sentence, without the line end; returns the length.
pub fn tunnel0183_encode(frame: &[u8], out: &mut [u8]) -> Result<usize> {
    if frame.len() > TUNNEL_0183_FRAME {
        return Err(Error::TooLarge);
    }
    let mut w = Writer::new(out);
    w.bytes(TUNNEL_0183_TAG)?;
    for chunk in frame.chunks(3) {
        let mut group = [0u8; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for index in 0..=chunk.len() {
            w.u8(BASE64[(bits >> (18 - 6 * index) & 63) as usize])?;
        }
    }
    let len = w.len();
    let sum = checksum0183(&out[1..len]);
    let mut w = Writer::new(&mut out[len..]);
    w.bytes(&[b'*', HEX[(sum >> 4) as usize], HEX[(sum & 15) as usize]])?;
    Ok(len + 3)
}

/// Reads the frame out of a tunnel sentence; returns its length.
pub fn tunnel0183_decode(sentence: &[u8], out: &mut [u8]) -> Result<usize> {
    let s = nmea0183_trim(sentence);
    let body = s.strip_prefix(TUNNEL_0183_TAG).ok_or(Error::Malformed)?;
    let [text @ .., b'*', high, low] = body else { return Err(Error::Malformed) };
    let digit = |c: &u8| (*c as char).to_digit(16).ok_or(Error::Malformed);
    let sum = (digit(high)? << 4 | digit(low)?) as u8;
    if sum != checksum0183(&s[1..s.len() - 3]) || text.len() % 4 == 1 {
        return Err(Error::Malformed);
    }
    let mut w = Writer::new(out);
    for chunk in text.chunks(4) {
        let mut bits = 0u32;
        for index in 0..4 {
            let value = match chunk.get(index) {
                Some(c) => BASE64.iter().position(|b| b == c).ok_or(Error::Malformed)? as u32,
                None => 0,
            };
            bits = bits << 6 | value;
        }
        w.bytes(&bits.to_be_bytes()[1..chunk.len()])?;
    }
    Ok(w.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip() {
        let header = Header { kind: Kind::View as u8, hops: 3, origin: 0x1122_3344_5566_7788, seq: 42, index: 2, count: 5 };
        let mut buf = [0u8; 64];
        header.encode(&mut buf).unwrap();
        buf[HEADER_LEN..HEADER_LEN + 3].copy_from_slice(b"abc");
        let (back, rest) = Header::decode(&buf[..HEADER_LEN + 3]).unwrap();
        assert_eq!(back, header);
        assert_eq!(rest, b"abc");
    }

    #[test]
    fn header_rejects_foreign_frames() {
        let mut buf = [0u8; HEADER_LEN];
        Header::new(Kind::View, 1, 1).encode(&mut buf).unwrap();
        assert_eq!(Header::decode(&buf[..10]), Err(Error::Malformed));
        let mut other = buf;
        other[0] = b'X';
        assert_eq!(Header::decode(&other), Err(Error::Malformed));
        let mut newer = buf;
        newer[2] = VERSION + 1;
        assert_eq!(Header::decode(&newer), Err(Error::Version));
        let mut bad_index = buf;
        bad_index[18] = 1; // index 1 of count 1
        assert_eq!(Header::decode(&bad_index), Err(Error::Malformed));
    }

    #[test]
    fn fragments_and_reassembles_in_any_order() {
        let payload: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let header = Header::new(Kind::Object, 7, 9);
        let size = 221; // NMEA 2000 sized frames
        let count = frame_count(payload.len(), size).unwrap();
        assert_eq!(count, 5);
        let mut frames = Vec::new();
        for index in 0..count {
            let mut buf = [0u8; 256];
            let len = write_frame(&header, &payload, size, index, &mut buf).unwrap();
            assert!(len <= size);
            frames.push(buf[..len].to_vec());
        }
        // Out of order, with a duplicate; the tail arrives after a full one.
        let order = [1usize, 0, 1, 3, 4, 2];
        let mut reassembler = Reassembler::<1024>::new();
        let mut done = None;
        for i in order {
            let (h, fragment) = Header::decode(&frames[i]).unwrap();
            if let Some(whole) = reassembler.push(&h, fragment).unwrap() {
                done = Some(whole.to_vec());
            }
        }
        assert_eq!(done.as_deref(), Some(&payload[..]));
    }

    #[test]
    fn reassembler_refuses_what_does_not_fit() {
        let payload = [7u8; 300];
        let header = Header::new(Kind::Object, 1, 1);
        let mut small = Reassembler::<128>::new();
        let mut result = Ok(None::<usize>);
        for index in 0..frame_count(payload.len(), 121).unwrap() {
            let mut buf = [0u8; 121];
            let len = write_frame(&header, &payload, 121, index, &mut buf).unwrap();
            let (h, fragment) = Header::decode(&buf[..len]).unwrap();
            match small.push(&h, fragment) {
                Ok(done) => result = Ok(done.map(|d| d.len())),
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        assert_eq!(result, Err(Error::TooLarge));
    }

    #[test]
    fn empty_payload_is_one_frame() {
        let header = Header::new(Kind::Digest, 1, 1);
        let mut buf = [0u8; 64];
        assert_eq!(frame_count(0, 64).unwrap(), 1);
        assert_eq!(write_frame(&header, &[], 64, 0, &mut buf).unwrap(), HEADER_LEN);
    }

    #[test]
    fn dedup_passes_each_id_once_and_forgets_old_ones() {
        let mut dedup = Dedup::<4>::new();
        assert!(dedup.insert(1, 1));
        assert!(!dedup.insert(1, 1));
        assert!(dedup.insert(2, 1));
        for seq in 2..=5 {
            assert!(dedup.insert(1, seq));
        }
        // (1, 1) fell out of the window of four.
        assert!(dedup.insert(1, 1));
    }

    #[test]
    fn payloads_round_trip() {
        let mut buf = [0u8; 128];

        let view = View { lat: 54.5, lon: 18.6, ppm: 0.004, rot: 0.25 };
        let len = view.encode(&mut buf).unwrap();
        assert_eq!(len, View::LEN);
        assert_eq!(View::decode(&buf[..len]).unwrap(), view);

        let display = Display { flags: 0b10_0101, category: 79 };
        let len = display.encode(&mut buf).unwrap();
        assert_eq!(Display::decode(&buf[..len]).unwrap(), display);

        let beacon = Beacon { version: 3, caps: CAP_NODE, name: "boat" };
        let len = beacon.encode(&mut buf).unwrap();
        assert_eq!(Beacon::decode(&buf[..len]).unwrap(), beacon);

        let measurement = Measurement { quantity: 12, instance: 1, value: 3.5 };
        let len = measurement.encode(&mut buf).unwrap();
        assert_eq!(len, Measurement::LEN);
        assert_eq!(Measurement::decode(&buf[..len]).unwrap(), measurement);

        let command = Command { target: 99, code: 4, value: -7 };
        let len = command.encode(&mut buf).unwrap();
        assert_eq!(Command::decode(&buf[..len]).unwrap(), command);

        let n2k = Nmea2000 { bus: 5, pgn: 129025, source: 35, destination: 255, priority: 2, data: &[1, 2, 3, 4, 5, 6, 7, 8] };
        let len = n2k.encode(&mut buf).unwrap();
        assert_eq!(Nmea2000::decode(&buf[..len]).unwrap(), n2k);

        let n0183 = Nmea0183 { bus: 5, sentence: b"$GPRMC,1,2*00" };
        let len = n0183.encode(&mut buf).unwrap();
        assert_eq!(Nmea0183::decode(&buf[..len]).unwrap(), n0183);
    }

    #[test]
    fn object_head_keeps_the_body_behind_it() {
        let mut buf = [0u8; 128];
        let head = ObjectHead { obj_kind: OBJ_ROUTE, flags: OBJ_TEMPORARY, mtime: 1_764_000_000_123, guid: "abc-123" };
        let len = head.encode(&mut buf).unwrap();
        buf[len..len + 4].copy_from_slice(b"body");
        let (back, body) = ObjectHead::decode(&buf[..len + 4]).unwrap();
        assert_eq!(back, head);
        assert_eq!(body, b"body");
        assert!(!back.deleted());
    }

    #[test]
    fn inventory_and_get_lists() {
        let mut buf = [0u8; 128];
        let mut w = InventoryWriter::new(&mut buf);
        w.entry("a", 10).unwrap();
        w.entry("bb", -1).unwrap();
        let len = w.len();
        let entries: Vec<_> = InventoryReader::new(&buf[..len]).collect();
        assert_eq!(entries, vec![("a", 10), ("bb", -1)]);

        let mut w = GetWriter::new(&mut buf, 77).unwrap();
        w.guid("a").unwrap();
        w.guid("bb").unwrap();
        let len = w.len();
        let reader = GetReader::new(&buf[..len]).unwrap();
        assert_eq!(reader.to, 77);
        assert_eq!(reader.collect::<Vec<_>>(), vec!["a", "bb"]);
    }

    #[test]
    fn an_endpoint_message_fits_one_small_frame() {
        // Header + measurement must fit an NMEA 2000 fast packet (223 bytes
        // minus 2 for the manufacturer code) with room to spare.
        assert!(HEADER_LEN + Measurement::LEN <= 221);
        assert!(HEADER_LEN + Command::LEN <= 221);
    }

    #[test]
    fn writer_reports_a_full_buffer() {
        let mut buf = [0u8; 3];
        let mut w = Writer::new(&mut buf);
        w.u16(1).unwrap();
        assert_eq!(w.u16(2), Err(Error::NoSpace));
    }
    #[test]
    fn nmea0183_identity_ignores_framing_but_not_content() {
        let plain = b"$GPRMC,120000,A,5430.0,N,01836.0,E,5.0,90.0,301126,,*1A";
        assert_eq!(nmea0183_key(plain), nmea0183_key(b"  $GPRMC,120000,A,5430.0,N,01836.0,E,5.0,90.0,301126,,*1A\r\n"));
        assert_eq!(nmea0183_key(plain), nmea0183_key(b"\\s:gps,c:1764000000*11\\$GPRMC,120000,A,5430.0,N,01836.0,E,5.0,90.0,301126,,*1A\r\n"));
        assert_ne!(nmea0183_key(plain), nmea0183_key(b"$GPRMC,120001,A,5430.0,N,01836.0,E,5.0,90.0,301126,,*1B"));
        // Another talker is another device: not the same event.
        assert_ne!(nmea0183_key(b"$GPGLL,1*00"), nmea0183_key(b"$GNGLL,1*00"));
        assert!(!nmea0183_is_ais(plain));
    }

    #[test]
    fn ais_identity_is_the_radio_message() {
        let a = b"!AIVDM,2,1,3,B,55P5TL01VIaAL@7WKO@mBplU@<PDhh000000001S;AJ::4A80?4i@E53,0*3E";
        let b = b"!BSVDM,2,1,7,B,55P5TL01VIaAL@7WKO@mBplU@<PDhh000000001S;AJ::4A80?4i@E53,0*00\r\n";
        assert!(nmea0183_is_ais(a));
        assert_eq!(nmea0183_key(a), nmea0183_key(b));
        // Second fragment, own-ship report, other payload: all different.
        assert_ne!(nmea0183_key(a), nmea0183_key(b"!AIVDM,2,2,3,B,55P5TL01VIaAL@7WKO@mBplU@<PDhh000000001S;AJ::4A80?4i@E53,0*3E"));
        assert_ne!(nmea0183_key(a), nmea0183_key(b"!AIVDO,2,1,3,B,55P5TL01VIaAL@7WKO@mBplU@<PDhh000000001S;AJ::4A80?4i@E53,0*3E"));
        assert_ne!(nmea0183_key(a), nmea0183_key(b"!AIVDM,2,1,3,B,15P5TL01VIaAL@7WKO@mBplU@<PDhh000000001S;AJ::4A80?4i@E53,0*3E"));
    }

    #[test]
    fn nmea2000_identity_is_content_and_sender() {
        let data = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(nmea2000_key(129025, 35, &data), nmea2000_key(129025, 35, &data));
        assert_ne!(nmea2000_key(129025, 35, &data), nmea2000_key(129025, 36, &data));
        assert_ne!(nmea2000_key(129025, 35, &data), nmea2000_key(129026, 35, &data));
        assert_ne!(nmea2000_key(129025, 35, &data), nmea2000_key(129025, 35, &data[..7]));
    }

    #[test]
    fn tunnel_sentences_carry_frames_of_every_length() {
        for len in 0..=TUNNEL_0183_FRAME {
            let frame: Vec<u8> = (0..len).map(|i| (i * 37 + len) as u8).collect();
            let mut sentence = [0u8; TUNNEL_0183_MAX];
            let n = tunnel0183_encode(&frame, &mut sentence).unwrap();
            assert!(n <= TUNNEL_0183_MAX);
            assert!(tunnel0183_is(&sentence[..n]));
            assert!(sentence[..n].iter().all(|c| c.is_ascii_graphic()));
            let mut back = [0u8; TUNNEL_0183_FRAME];
            let m = tunnel0183_decode(&sentence[..n], &mut back).unwrap();
            assert_eq!(&back[..m], &frame[..]);
        }
        let mut sentence = [0u8; 128];
        assert_eq!(tunnel0183_encode(&[0; TUNNEL_0183_FRAME + 1], &mut sentence), Err(Error::TooLarge));
    }

    #[test]
    fn a_damaged_tunnel_sentence_is_refused() {
        let mut sentence = [0u8; TUNNEL_0183_MAX];
        let n = tunnel0183_encode(b"hello, world", &mut sentence).unwrap();
        let mut back = [0u8; TUNNEL_0183_FRAME];
        assert_eq!(tunnel0183_decode(b"$PSYNC,aGVsbG8*00", &mut back), Err(Error::Malformed));
        assert_eq!(tunnel0183_decode(b"$GPRMC,1*00", &mut back), Err(Error::Malformed));
        assert_eq!(tunnel0183_decode(b"$PSYNC,", &mut back), Err(Error::Malformed));
        assert!(tunnel0183_is(b"$PSYNC,"));
        assert!(!tunnel0183_is(b"$GPRMC,1*00"));
        let mut damaged = sentence;
        damaged[9] ^= 1;
        assert_eq!(tunnel0183_decode(&damaged[..n], &mut back), Err(Error::Malformed));
        // With a line end and a tag block, as a receiver may hand it over.
        let mut framed = b"\\s:x*00\\".to_vec();
        framed.extend_from_slice(&sentence[..n]);
        framed.extend_from_slice(b"\r\n");
        let m = tunnel0183_decode(&framed, &mut back).unwrap();
        assert_eq!(&back[..m], b"hello, world");
    }

    #[test]
    fn tunnel_pgn_data_is_marked() {
        let mut data = [0u8; 223];
        let n = tunnel_n2k_encode(&[7; TUNNEL_N2K_FRAME], &mut data).unwrap();
        assert_eq!(n, 223);
        assert_eq!(tunnel_n2k_decode(&data[..n]), Some(&[7u8; TUNNEL_N2K_FRAME][..]));
        assert_eq!(tunnel_n2k_decode(&[1, 2, 3]), None);
        assert!(tunnel_n2k_encode(&[7; TUNNEL_N2K_FRAME + 1], &mut data).is_err());
    }
}
