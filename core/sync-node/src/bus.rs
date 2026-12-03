//! The virtual NMEA bus: what every node hears on its own instruments is
//! shared with all the others, once.
//!
//! The same event shows up several times. Two nodes wired to one cable both
//! report it; a node that hands a remote sentence to its application gets it
//! back as "received" a moment later. This module decides, by content, which
//! reports are new. It keeps no opinion on transports: duplicates caused by
//! parallel network paths are already gone when a message gets here.
use std::collections::HashMap;

/// Two reports of the same content this close together are one event.
/// Short on purpose: instruments repeat unchanged values, and a longer
/// window would thin those out.
pub const WINDOW_MS: u64 = 500;
/// AIS messages do not repeat this fast, and receivers differ more in delay.
pub const AIS_WINDOW_MS: u64 = 3_000;
/// How long the application may take to hand a delivered message back.
/// While it lasts the application cannot report the same content as its
/// own: a late echo taken for news would travel round the network again.
const ECHO_MS: u64 = 3_000;
const PRUNE_MS: u64 = 1_000;

/// Counters since the node started.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BusStats {
    /// Reported by the application.
    pub captured: u64,
    /// ... of which sent to the other nodes.
    pub published: u64,
    /// ... of which were our own deliveries coming back.
    pub echoes: u64,
    /// Dropped because the same content was just seen (either direction).
    pub duplicates: u64,
    /// Arrived from other nodes.
    pub received: u64,
    /// ... of which handed to the application.
    pub delivered: u64,
    /// News held back because the application reported more than the limit.
    pub limited: u64,
}

pub(crate) enum Arrival {
    Deliver,
    /// `heard_here`: the application reported the same content first, so
    /// the sender listens to the same physical bus as this node.
    Duplicate { heard_here: bool },
}

pub(crate) struct Bus {
    /// content key -> (when seen, reported by the application)
    recent: HashMap<u64, (u64, bool)>,
    /// content key -> when it was last delivered to the application
    echoes: HashMap<u64, u64>,
    pruned_at: u64,
    /// Most news per second sent on, and what is left of it right now.
    rate: u32,
    allowance: f64,
    refilled: u64,
    pub stats: BusStats,
}

impl Bus {
    /// `rate`: most events per second sent to the network, 0 for no limit.
    /// Instruments stay far below any sane limit; it is there for the day
    /// something feeds the application a flood.
    pub fn new(rate: u32) -> Bus {
        Bus {
            recent: HashMap::new(),
            echoes: HashMap::new(),
            pruned_at: 0,
            rate,
            allowance: f64::from(rate),
            refilled: 0,
            stats: BusStats::default(),
        }
    }

    fn allowed(&mut self, now: u64) -> bool {
        if self.rate == 0 {
            return true;
        }
        let rate = f64::from(self.rate);
        self.allowance = (self.allowance + rate * now.saturating_sub(self.refilled) as f64 / 1000.0).min(rate);
        self.refilled = now;
        if self.allowance < 1.0 {
            return false;
        }
        self.allowance -= 1.0;
        true
    }

    /// The application heard something. True: it is news for the network.
    pub fn local(&mut self, key: u64, window_ms: u64, now: u64) -> bool {
        self.prune(now);
        self.stats.captured += 1;
        if self.echoes.get(&key).is_some_and(|at| now.saturating_sub(*at) <= ECHO_MS) {
            self.stats.echoes += 1;
            return false;
        }
        if self.is_recent(key, window_ms, now).is_some() {
            self.stats.duplicates += 1;
            return false;
        }
        if !self.allowed(now) {
            self.stats.limited += 1;
            return false;
        }
        self.recent.insert(key, (now, true));
        self.stats.published += 1;
        true
    }

    /// Another node reported something.
    pub fn remote(&mut self, key: u64, window_ms: u64, now: u64) -> Arrival {
        self.prune(now);
        self.stats.received += 1;
        if let Some(heard_here) = self.is_recent(key, window_ms, now) {
            self.stats.duplicates += 1;
            return Arrival::Duplicate { heard_here };
        }
        self.recent.insert(key, (now, false));
        self.echoes.insert(key, now);
        self.stats.delivered += 1;
        Arrival::Deliver
    }

    fn is_recent(&self, key: u64, window_ms: u64, now: u64) -> Option<bool> {
        let (at, local) = self.recent.get(&key)?;
        (now.saturating_sub(*at) <= window_ms).then_some(*local)
    }

    fn prune(&mut self, now: u64) {
        if now.saturating_sub(self.pruned_at) < PRUNE_MS {
            return;
        }
        self.pruned_at = now;
        self.recent.retain(|_, (at, _)| now.saturating_sub(*at) <= AIS_WINDOW_MS);
        self.echoes.retain(|_, at| now.saturating_sub(*at) <= ECHO_MS);
    }
}
