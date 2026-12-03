//! UDP multicast on every chosen IPv4 interface at once.
//!
//! This is the path without a single point of failure inside a host or a LAN:
//! each message leaves on all interfaces, so losing one of two links between
//! two nodes loses nothing. It does not cross routers; that is what the Zenoh
//! transport is for.
//!
//! A host on several networks passes messages on from one interface to the
//! others (once per message, with a hop limit), so the same holds along a
//! chain of hosts without waiting for Zenoh to re-route.
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};

use socket2::{Domain, Protocol, SockRef, Socket, Type};

use sync_proto::{Dedup, Header, MAX_HOPS};

use super::{frames, Assembler, Class, Message, Transport};

/// Keeps a datagram inside one unfragmented Ethernet/Wi-Fi packet.
const FRAME_SIZE: usize = 1200;

#[derive(Debug, Clone)]
pub struct UdpConfig {
    pub group: Ipv4Addr,
    pub port: u16,
    /// Use every interface that is up.
    pub all_ifaces: bool,
    /// Interface names used otherwise.
    pub ifaces: Vec<String>,
    /// Pass messages on between the interfaces.
    pub forward: bool,
}

impl Default for UdpConfig {
    fn default() -> Self {
        UdpConfig { group: Ipv4Addr::new(239, 192, 77, 68), port: 27682, all_ifaces: true, ifaces: Vec::new(), forward: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Iface {
    name: String,
    addr: Ipv4Addr,
    mask: Ipv4Addr,
    selected: bool,
    joined: bool,
}

pub struct UdpMulticast {
    cfg: UdpConfig,
    socket: UdpSocket,
    ifaces: Vec<Iface>,
    refreshed: u64,
    assembler: Assembler,
    /// Messages already sent or passed on: each crosses this host once.
    passed: Box<Dedup<1024>>,
}

impl UdpMulticast {
    pub fn open(cfg: UdpConfig) -> io::Result<UdpMulticast> {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_reuse_address(true)?;
        #[cfg(unix)]
        socket.set_reuse_port(true)?;
        socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, cfg.port).into())?;
        socket.set_nonblocking(true)?;
        let _ = socket.set_recv_buffer_size(4 << 20);
        socket.set_multicast_loop_v4(true)?; // other instances on this host
        socket.set_multicast_ttl_v4(2)?;
        let mut transport = UdpMulticast {
            cfg,
            socket: socket.into(),
            ifaces: Vec::new(),
            refreshed: 0,
            assembler: Assembler::default(),
            passed: Box::new(Dedup::new()),
        };
        transport.refresh_interfaces();
        Ok(transport)
    }

    /// Interfaces come and go (a cable, a VPN): look again now and then.
    fn refresh_interfaces(&mut self) {
        let mut found = Vec::new();
        for iface in if_addrs::get_if_addrs().unwrap_or_default() {
            let if_addrs::IfAddr::V4(v4) = &iface.addr else { continue };
            let selected = self.cfg.all_ifaces || self.cfg.ifaces.iter().any(|name| *name == iface.name);
            let joined = self
                .ifaces
                .iter()
                .any(|old| old.joined && old.name == iface.name && old.addr == v4.ip);
            found.push(Iface { name: iface.name.clone(), addr: v4.ip, mask: v4.netmask, selected, joined });
        }
        let socket = SockRef::from(&self.socket);
        for iface in found.iter_mut().filter(|i| i.selected && !i.joined) {
            iface.joined = match socket.join_multicast_v4(&self.cfg.group, &iface.addr) {
                Ok(()) => true,
                // Already joined through another name of the same address.
                Err(e) => e.kind() == io::ErrorKind::AddrInUse,
            };
        }
        self.ifaces = found;
    }

    /// The interface a source address belongs to: one in use if any matches,
    /// then the most specific network.
    fn iface_for(&self, addr: Ipv4Addr) -> Option<&Iface> {
        let addr = u32::from(addr);
        let mut best: Option<&Iface> = None;
        for iface in &self.ifaces {
            let mask = u32::from(iface.mask);
            if addr & mask != u32::from(iface.addr) & mask {
                continue;
            }
            let better = match best {
                None => true,
                Some(b) => (iface.selected && !b.selected) || (iface.selected == b.selected && mask > u32::from(b.mask)),
            };
            if better {
                best = Some(iface);
            }
        }
        best
    }

    /// An interface with several addresses is one link: use its first.
    fn link_addrs(&self) -> Vec<Ipv4Addr> {
        let mut names: Vec<&str> = Vec::new();
        let mut addrs = Vec::new();
        for iface in self.ifaces.iter().filter(|i| i.selected) {
            if !names.contains(&iface.name.as_str()) && !addrs.contains(&iface.addr) {
                names.push(&iface.name);
                addrs.push(iface.addr);
            }
        }
        addrs
    }
}

impl UdpMulticast {
    /// Sends on every link but the one the message came in on.
    fn send_except(&self, message: &Message, except: Option<Ipv4Addr>) {
        let list = frames(message, FRAME_SIZE);
        let to = SocketAddrV4::new(self.cfg.group, self.cfg.port);
        let socket = SockRef::from(&self.socket);
        for addr in self.link_addrs() {
            if Some(addr) == except || socket.set_multicast_if_v4(&addr).is_err() {
                continue;
            }
            for frame in &list {
                let _ = self.socket.send_to(frame, to);
            }
        }
    }

    /// The address naming the link an interface belongs to.
    fn link_of(&self, iface: &Iface) -> Ipv4Addr {
        self.ifaces.iter().find(|other| other.name == iface.name).map_or(iface.addr, |first| first.addr)
    }
}

impl Transport for UdpMulticast {
    fn name(&self) -> &str {
        "udp"
    }

    fn class(&self) -> Class {
        Class::Ip
    }

    fn send(&mut self, message: &Message) {
        self.passed.insert(message.header.origin, message.header.seq);
        self.send_except(message, None);
    }

    fn poll(&mut self, now_ms: u64, out: &mut Vec<Message>) {
        if now_ms.saturating_sub(self.refreshed) >= 10_000 {
            self.refreshed = now_ms;
            self.refresh_interfaces();
        }
        let mut buf = [0u8; 2048];
        for _ in 0..2000 {
            let Ok((len, from)) = self.socket.recv_from(&mut buf) else { break };
            let std::net::SocketAddr::V4(from) = from else { continue };
            // Not ours to listen to: an interface the user left out.
            let (wanted, link) = match self.iface_for(*from.ip()) {
                Some(iface) => (iface.selected, Some(self.link_of(iface))),
                None => (self.cfg.all_ifaces, None),
            };
            if !wanted {
                continue;
            }
            if let Some(message) = self.assembler.push(&buf[..len], now_ms) {
                let header = message.header;
                if self.cfg.forward && header.hops < MAX_HOPS && self.passed.insert(header.origin, header.seq) {
                    let onward = Message { header: Header { hops: header.hops + 1, ..header }, payload: message.payload.clone() };
                    self.send_except(&onward, link);
                }
                out.push(message);
            }
        }
        self.assembler.expire(now_ms);
    }

    fn describe(&self) -> String {
        let mut text = format!("udp {}:{} on", self.cfg.group, self.cfg.port);
        let mut used = 0;
        for iface in self.ifaces.iter().filter(|i| i.selected) {
            text += &format!("{} {} {}", if used > 0 { "," } else { "" }, iface.name, iface.addr);
            used += 1;
        }
        if used == 0 {
            text += " no interface";
        }
        text
    }
}
