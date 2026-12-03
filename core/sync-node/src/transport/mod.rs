//! Ways a message can travel. A node uses all of its transports at once.
use std::collections::HashMap;

use sync_proto::{frame_count, write_frame, Header, HEADER_LEN};

pub mod mem;
pub mod tunnel;
#[cfg(feature = "udp")]
pub mod udp;
#[cfg(feature = "zenoh")]
pub mod zenoh;

/// Decides what is passed on between transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// IP networking. All IP transports of a node are assumed to reach the
    /// same nodes, so nothing is passed on from one to another.
    Ip,
    /// A field bus (NMEA 2000, NMEA 0183): reaches nodes that may have no
    /// IP path, so messages cross between a bus and everything else.
    Bus,
}

/// One whole message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// `index`/`count` are meaningless here; transports set them per frame.
    pub header: Header,
    pub payload: Vec<u8>,
}

pub trait Transport: Send {
    /// Short name shown in the node list ("udp", "zenoh", "n2k").
    fn name(&self) -> &str;
    fn class(&self) -> Class;
    fn send(&mut self, message: &Message);
    /// Appends the messages completed since the last call.
    fn poll(&mut self, now_ms: u64, out: &mut Vec<Message>);
    /// One line for the log.
    fn describe(&self) -> String {
        self.name().to_string()
    }
}

/// Splits a message into frames of at most `frame_size` bytes.
pub fn frames(message: &Message, frame_size: usize) -> Vec<Vec<u8>> {
    let Ok(count) = frame_count(message.payload.len(), frame_size) else {
        return Vec::new(); // not a sane message
    };
    (0..count)
        .filter_map(|index| {
            let mut buf = vec![0u8; frame_size];
            let len = write_frame(&message.header, &message.payload, frame_size, index, &mut buf).ok()?;
            buf.truncate(len);
            Some(buf)
        })
        .collect()
}

struct Partial {
    chunks: Vec<Option<Vec<u8>>>,
    missing: usize,
    stamp: u64,
}

/// Rebuilds messages from frames arriving in any order, for any number of
/// senders at once.
#[derive(Default)]
pub struct Assembler {
    // Keyed by count as well: paths with different frame sizes split the
    // same message differently.
    partial: HashMap<(u64, u32, u16), Partial>,
}

impl Assembler {
    pub fn push(&mut self, frame: &[u8], now_ms: u64) -> Option<Message> {
        let (header, fragment) = Header::decode(frame).ok()?;
        if header.count == 1 {
            return Some(Message { header, payload: fragment.to_vec() });
        }
        let key = (header.origin, header.seq, header.count);
        let part = self.partial.entry(key).or_insert_with(|| Partial {
            chunks: vec![None; header.count as usize],
            missing: header.count as usize,
            stamp: now_ms,
        });
        part.stamp = now_ms;
        let slot = &mut part.chunks[header.index as usize];
        if slot.is_none() {
            *slot = Some(fragment.to_vec());
            part.missing -= 1;
        }
        if part.missing > 0 {
            return None;
        }
        let part = self.partial.remove(&key)?;
        let mut payload = Vec::with_capacity(part.chunks.len() * (frame.len() - HEADER_LEN));
        for chunk in part.chunks.into_iter().flatten() {
            payload.extend_from_slice(&chunk);
        }
        Some(Message { header: Header { index: 0, count: 1, ..header }, payload })
    }

    /// Forgets messages whose remaining frames never came.
    pub fn expire(&mut self, now_ms: u64) {
        self.partial.retain(|_, part| now_ms.saturating_sub(part.stamp) < 15_000);
    }
}
