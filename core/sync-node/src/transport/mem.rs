//! An in-process network for tests: every transport attached to a hub
//! receives the frames the others send.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::{frames, Assembler, Class, Message, Transport};

#[derive(Default)]
struct Inner {
    queues: Vec<VecDeque<Vec<u8>>>,
    down: bool,
    isolated: Vec<usize>,
    reverse: bool,
    duplicate: bool,
    loopback: bool,
    frames_sent: usize,
}

/// One network segment.
#[derive(Clone)]
pub struct MemHub {
    inner: Arc<Mutex<Inner>>,
    frame_size: usize,
    class: Class,
    name: &'static str,
}

impl MemHub {
    pub fn new(name: &'static str, class: Class, frame_size: usize) -> Self {
        MemHub { inner: Arc::default(), frame_size, class, name }
    }

    pub fn attach(&self) -> MemTransport {
        let mut inner = self.inner.lock().unwrap();
        inner.queues.push(VecDeque::new());
        MemTransport { hub: self.clone(), port: inner.queues.len() - 1, assembler: Assembler::default() }
    }

    /// A segment that is down loses everything sent on it.
    pub fn set_down(&self, down: bool) {
        self.inner.lock().unwrap().down = down;
    }

    /// An isolated port neither sends nor receives (a node that is away).
    pub fn set_isolated(&self, port: usize, isolated: bool) {
        let mut inner = self.inner.lock().unwrap();
        inner.isolated.retain(|p| *p != port);
        if isolated {
            inner.isolated.push(port);
            inner.queues[port].clear();
        }
    }

    /// Deliver the frames of each message last-first.
    pub fn set_reverse(&self, reverse: bool) {
        self.inner.lock().unwrap().reverse = reverse;
    }

    /// Deliver every frame twice.
    pub fn set_duplicate(&self, duplicate: bool) {
        self.inner.lock().unwrap().duplicate = duplicate;
    }

    /// Senders hear their own frames, as with multicast on one host.
    pub fn set_loopback(&self, loopback: bool) {
        self.inner.lock().unwrap().loopback = loopback;
    }

    pub fn frames_sent(&self) -> usize {
        self.inner.lock().unwrap().frames_sent
    }
}

pub struct MemTransport {
    hub: MemHub,
    port: usize,
    assembler: Assembler,
}

impl MemTransport {
    pub fn port(&self) -> usize {
        self.port
    }
}

impl Transport for MemTransport {
    fn name(&self) -> &str {
        self.hub.name
    }

    fn class(&self) -> Class {
        self.hub.class
    }

    fn send(&mut self, message: &Message) {
        let mut list = frames(message, self.hub.frame_size);
        let mut inner = self.hub.inner.lock().unwrap();
        if inner.down || inner.isolated.contains(&self.port) {
            return;
        }
        if inner.reverse {
            list.reverse();
        }
        let copies = if inner.duplicate { 2 } else { 1 };
        inner.frames_sent += list.len();
        let port = self.port;
        let inner_isolated = inner.isolated.clone();
        let loopback = inner.loopback;
        for (index, queue) in inner.queues.iter_mut().enumerate() {
            if (index == port && !loopback) || inner_isolated.contains(&index) {
                continue;
            }
            for frame in &list {
                for _ in 0..copies {
                    queue.push_back(frame.clone());
                }
            }
        }
    }

    fn poll(&mut self, now_ms: u64, out: &mut Vec<Message>) {
        let pending: Vec<Vec<u8>> = self.hub.inner.lock().unwrap().queues[self.port].drain(..).collect();
        for frame in pending {
            if let Some(message) = self.assembler.push(&frame, now_ms) {
                out.push(message);
            }
        }
        self.assembler.expire(now_ms);
    }
}
