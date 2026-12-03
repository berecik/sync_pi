//! C interface of the node; see `include/sync_core.h`.
use std::ffi::{c_char, c_int, CStr, CString};

use sync_node::clock::SystemClock;
use sync_node::gateway::GatewayConfig;
use sync_node::transport::tunnel::{Link, TunnelConfig};
use sync_node::transport::udp::{UdpConfig, UdpMulticast};
use sync_node::transport::zenoh::{ZenohConfig, ZenohTransport};
use sync_node::{Config, Event, Node};
use sync_proto::{Display, Kind, View};

#[repr(C)]
pub struct ScConfig {
    name: *const c_char,
    version: u16,
    forward: u8,
    state_path: *const c_char,
    udp: u8,
    udp_group: *const c_char,
    udp_port: u16,
    all_ifaces: u8,
    ifaces: *const c_char,
    zenoh: u8,
    zenoh_namespace: *const c_char,
    zenoh_connect: *const c_char,
    zenoh_listen_port: u16,
    zenoh_interface: *const c_char,
    zenoh_multicast: u8,
    nmea_rate: u32,
}

#[repr(C)]
pub struct ScEvent {
    kind: c_int,
    lat: f64,
    lon: f64,
    ppm: f64,
    rot: f32,
    flags: u16,
    category: u8,
    obj_kind: u8,
    temporary: u8,
    raw_kind: u8,
    origin: u64,
    guid: *const c_char,
    data: *const u8,
    len: usize,
    bus: u32,
    pgn: u32,
    n2k_source: u8,
    n2k_destination: u8,
    n2k_priority: u8,
    origin_name: *const c_char,
}

pub struct ScNode {
    node: Node,
    problems: Vec<String>,
    // Storage behind the pointers handed out.
    text: CString,
    guid: CString,
    data: Vec<u8>,
}

/// # Safety
/// `ptr` is NULL or a NUL-terminated string.
unsafe fn text(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let value = CStr::from_ptr(ptr).to_string_lossy().into_owned();
    (!value.is_empty()).then_some(value)
}

fn list(value: Option<String>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split([',', ';', ' '])
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// # Safety
/// `data` is NULL or points to `len` readable bytes.
unsafe fn bytes<'a>(data: *const u8, len: usize) -> &'a [u8] {
    if data.is_null() || len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(data, len)
    }
}

/// # Safety
/// `config` points to a valid `sc_config`.
#[no_mangle]
pub unsafe extern "C" fn sc_open(config: *const ScConfig) -> *mut ScNode {
    let Some(c) = config.as_ref() else { return std::ptr::null_mut() };
    let cfg = Config {
        name: text(c.name).unwrap_or_default(),
        version: c.version,
        forward: c.forward != 0,
        state_path: text(c.state_path).map(Into::into),
        id: None,
        nmea_rate: if c.nmea_rate == 0 { Config::default().nmea_rate } else { c.nmea_rate },
    };
    let mut node = Node::new(cfg, Box::new(SystemClock::default()));
    let mut problems = Vec::new();

    if c.udp != 0 {
        let mut udp = UdpConfig {
            all_ifaces: c.all_ifaces != 0,
            ifaces: list(text(c.ifaces)),
            forward: c.forward != 0,
            ..UdpConfig::default()
        };
        if let Some(group) = text(c.udp_group) {
            match group.parse() {
                Ok(group) => udp.group = group,
                Err(_) => problems.push(format!("bad multicast group {group}")),
            }
        }
        if c.udp_port != 0 {
            udp.port = c.udp_port;
        }
        match UdpMulticast::open(udp) {
            Ok(transport) => node.add_transport(Box::new(transport)),
            Err(e) => problems.push(format!("udp unavailable: {e}")),
        }
    }
    if c.zenoh != 0 {
        let zenoh = ZenohConfig {
            namespace: text(c.zenoh_namespace).unwrap_or_else(|| "default".into()),
            connect: list(text(c.zenoh_connect)),
            listen_port: (c.zenoh_listen_port != 0).then_some(c.zenoh_listen_port),
            interface: text(c.zenoh_interface),
            multicast: c.zenoh_multicast != 0,
        };
        match ZenohTransport::open(zenoh) {
            Ok(transport) => node.add_transport(Box::new(transport)),
            Err(e) => problems.push(format!("zenoh unavailable: {e}")),
        }
    }
    Box::into_raw(Box::new(ScNode { node, problems, text: CString::default(), guid: CString::default(), data: Vec::new() }))
}

/// # Safety
/// `node` came from `sc_open` and is not used afterwards.
#[no_mangle]
pub unsafe extern "C" fn sc_close(node: *mut ScNode) {
    if !node.is_null() {
        let mut node = Box::from_raw(node);
        node.node.save();
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_id(node: *const ScNode) -> u64 {
    node.as_ref().map_or(0, |n| n.node.id())
}

fn keep(slot: &mut CString, value: String) -> *const c_char {
    *slot = CString::new(value.replace('\0', " ")).unwrap_or_default();
    slot.as_ptr()
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_describe(node: *mut ScNode) -> *const c_char {
    let Some(n) = node.as_mut() else { return c"".as_ptr() };
    let mut value = n.node.describe();
    for problem in &n.problems {
        value += "; ";
        value += problem;
    }
    keep(&mut n.text, value)
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_nodes(node: *mut ScNode) -> *const c_char {
    let Some(n) = node.as_mut() else { return c"".as_ptr() };
    let mut value = String::new();
    for info in n.node.nodes() {
        value += &format!(
            "{}\t{}.{}\t{:016x}\t{}\t{}\t{}\n",
            info.name.replace(['\t', '\n'], " "),
            info.version >> 8,
            info.version & 0xff,
            info.id,
            info.paths.join(", "),
            info.age_s,
            info.same_bus as u8
        );
    }
    keep(&mut n.text, value)
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_poll(node: *mut ScNode) {
    if let Some(n) = node.as_mut() {
        n.node.poll();
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `event` points to an `sc_event`.
#[no_mangle]
pub unsafe extern "C" fn sc_next_event(node: *mut ScNode, event: *mut ScEvent) -> c_int {
    let (Some(n), Some(out)) = (node.as_mut(), event.as_mut()) else { return 0 };
    let Some(next) = n.node.next_event() else { return 0 };
    *out = ScEvent {
        kind: 0,
        lat: 0.0,
        lon: 0.0,
        ppm: 0.0,
        rot: 0.0,
        flags: 0,
        category: 0,
        obj_kind: 0,
        temporary: 0,
        raw_kind: 0,
        origin: 0,
        guid: c"".as_ptr(),
        data: std::ptr::null(),
        len: 0,
        bus: 0,
        pgn: 0,
        n2k_source: 0,
        n2k_destination: 0,
        n2k_priority: 0,
        origin_name: c"".as_ptr(),
    };
    match next {
        Event::View(view) => {
            out.kind = 1;
            (out.lat, out.lon, out.ppm, out.rot) = (view.lat, view.lon, view.ppm, view.rot);
        }
        Event::Display(display) => {
            out.kind = 2;
            (out.flags, out.category) = (display.flags, display.category);
        }
        Event::ApplyObject { kind, guid, body, temporary } => {
            out.kind = 3;
            out.obj_kind = kind;
            out.temporary = temporary as u8;
            out.guid = keep(&mut n.guid, guid);
            n.data = body;
        }
        Event::DeleteObject { kind, guid } => {
            out.kind = 4;
            out.obj_kind = kind;
            out.guid = keep(&mut n.guid, guid);
            n.data.clear();
        }
        Event::Raw { kind, origin, payload } => {
            out.kind = 5;
            out.raw_kind = kind;
            out.origin = origin;
            n.data = payload;
        }
        Event::Nmea0183 { origin, bus, sentence } => {
            out.kind = 6;
            (out.origin, out.bus) = (origin, bus);
            n.data = sentence;
        }
        Event::Nmea2000 { origin, bus, pgn, source, destination, priority, data } => {
            out.kind = 7;
            (out.origin, out.bus, out.pgn) = (origin, bus, pgn);
            (out.n2k_source, out.n2k_destination, out.n2k_priority) = (source, destination, priority);
            n.data = data;
        }
    }
    if matches!(out.kind, 6 | 7) {
        let name = n.node.node_name(out.origin).unwrap_or_default().to_string();
        out.origin_name = keep(&mut n.guid, name);
    }
    if matches!(out.kind, 3 | 5 | 6 | 7) {
        out.data = n.data.as_ptr();
        out.len = n.data.len();
    }
    1
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_publish_view(node: *mut ScNode, lat: f64, lon: f64, ppm: f64, rot: f32) {
    if let Some(n) = node.as_mut() {
        n.node.publish_view(View { lat, lon, ppm, rot });
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_publish_display(node: *mut ScNode, flags: u16, category: u8) {
    if let Some(n) = node.as_mut() {
        n.node.publish_display(Display { flags, category });
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `data` points to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_publish_raw(node: *mut ScNode, kind: u8, data: *const u8, len: usize) {
    if let (Some(n), Some(kind)) = (node.as_mut(), Kind::from_u8(kind)) {
        n.node.publish_raw(kind, bytes(data, len));
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `bus` is NULL or a string;
/// `sentence` points to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_publish_nmea0183(node: *mut ScNode, bus: *const c_char, sentence: *const u8, len: usize) -> c_int {
    let Some(n) = node.as_mut() else { return 0 };
    n.node.publish_nmea0183(&text(bus).unwrap_or_default(), bytes(sentence, len)) as c_int
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `bus` is NULL or a string; `data`
/// points to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_publish_nmea2000(
    node: *mut ScNode,
    bus: *const c_char,
    pgn: u32,
    source: u8,
    destination: u8,
    priority: u8,
    data: *const u8,
    len: usize,
) -> c_int {
    let Some(n) = node.as_mut() else { return 0 };
    n.node.publish_nmea2000(&text(bus).unwrap_or_default(), pgn, source, destination, priority, bytes(data, len)) as c_int
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_bus_status(node: *mut ScNode) -> *const c_char {
    let Some(n) = node.as_mut() else { return c"".as_ptr() };
    let s = n.node.bus_stats();
    let value = format!(
        "heard {} (sent {}, own echoes {}, duplicates {}{}), received {} (delivered {})",
        s.captured,
        s.published,
        s.echoes,
        s.duplicates.saturating_sub(s.received - s.delivered),
        if s.limited == 0 { String::new() } else { format!(", over the limit {}", s.limited) },
        s.received,
        s.delivered
    );
    keep(&mut n.text, value)
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_tunnel_open(node: *mut ScNode, kind: c_int, pgn: u32, rate: u32, flags: u32) -> c_int {
    let Some(n) = node.as_mut() else { return -1 };
    let link = match kind {
        1 => Link::N2k { pgn: if pgn == 0 { sync_proto::TUNNEL_PGN } else { pgn } },
        2 => Link::Nmea0183,
        _ => return -1,
    };
    n.node.add_tunnel(TunnelConfig { link, rate, call: flags & 1 != 0, carry_nmea: flags & 2 != 0 }) as c_int
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `unit` points to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_tunnel_receive(node: *mut ScNode, tunnel: c_int, unit: *const u8, len: usize) -> c_int {
    let (Some(n), Ok(tunnel)) = (node.as_mut(), usize::try_from(tunnel)) else { return 0 };
    n.node.tunnel_receive(tunnel, bytes(unit, len)) as c_int
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `out` points to `cap` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_tunnel_next(node: *mut ScNode, tunnel: c_int, out: *mut u8, cap: usize) -> usize {
    let (Some(n), Ok(tunnel)) = (node.as_mut(), usize::try_from(tunnel)) else { return 0 };
    if out.is_null() || cap < 223 {
        return 0;
    }
    let Some(unit) = n.node.tunnel_next(tunnel) else { return 0 };
    std::ptr::copy_nonoverlapping(unit.as_ptr(), out, unit.len());
    unit.len()
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_tunnel_status(node: *mut ScNode) -> *const c_char {
    let Some(n) = node.as_mut() else { return c"".as_ptr() };
    let value = n.node.tunnel_status();
    keep(&mut n.text, value)
}

#[repr(C)]
pub struct ScGateway {
    port: u16,
    local_only: u8,
    control_token: *const c_char,
    read_token: *const c_char,
    tiles: *const c_char,
    announce: u8,
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `config` points to an `sc_gateway`.
#[no_mangle]
pub unsafe extern "C" fn sc_gateway_open(node: *mut ScNode, config: *const ScGateway) -> c_int {
    let (Some(n), Some(c)) = (node.as_mut(), config.as_ref()) else { return 0 };
    let cfg = GatewayConfig {
        port: c.port,
        bind: (c.local_only != 0).then_some(std::net::Ipv4Addr::LOCALHOST.into()),
        control_token: text(c.control_token).unwrap_or_default(),
        read_token: text(c.read_token).unwrap_or_default(),
        tiles: text(c.tiles).unwrap_or_default().lines().filter(|line| !line.is_empty()).map(Into::into).collect(),
        announce: c.announce != 0,
    };
    match n.node.open_gateway(cfg) {
        Ok(port) => c_int::from(port),
        Err(e) => {
            n.problems.push(format!("gateway unavailable: {e}"));
            0
        }
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `tiles` is NULL or a string.
#[no_mangle]
pub unsafe extern "C" fn sc_gateway_charts(node: *mut ScNode, tiles: *const c_char) {
    if let Some(n) = node.as_mut() {
        let paths: Vec<std::path::PathBuf> = text(tiles).unwrap_or_default().lines().filter(|line| !line.is_empty()).map(Into::into).collect();
        n.node.gateway_charts(&paths);
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_gateway_status(node: *mut ScNode) -> *const c_char {
    let Some(n) = node.as_mut() else { return c"".as_ptr() };
    let value = n.node.gateway_status();
    keep(&mut n.text, value)
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_scan_begin(node: *mut ScNode) {
    if let Some(n) = node.as_mut() {
        n.node.scan_begin();
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `guid` is a string, `body` points
/// to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_scan_object(node: *mut ScNode, obj_kind: u8, guid: *const c_char, body: *const u8, len: usize, temporary: u8) {
    if let (Some(n), Some(guid)) = (node.as_mut(), text(guid)) {
        n.node.scan_object(obj_kind, &guid, bytes(body, len), temporary != 0);
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `guid` is a string.
#[no_mangle]
pub unsafe extern "C" fn sc_scan_route_point(node: *mut ScNode, guid: *const c_char) {
    if let (Some(n), Some(guid)) = (node.as_mut(), text(guid)) {
        n.node.scan_route_point(&guid);
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`.
#[no_mangle]
pub unsafe extern "C" fn sc_scan_end(node: *mut ScNode) {
    if let Some(n) = node.as_mut() {
        n.node.scan_end();
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `guid` is a string; `body` is NULL
/// or points to `len` bytes.
#[no_mangle]
pub unsafe extern "C" fn sc_object_applied(node: *mut ScNode, guid: *const c_char, body: *const u8, len: usize) {
    if let (Some(n), Some(guid)) = (node.as_mut(), text(guid)) {
        let body = (!body.is_null()).then(|| bytes(body, len));
        n.node.object_applied(&guid, body);
    }
}

/// # Safety
/// `node` is NULL or came from `sc_open`; `guid` is a string.
#[no_mangle]
pub unsafe extern "C" fn sc_object_deferred(node: *mut ScNode, guid: *const c_char) {
    if let (Some(n), Some(guid)) = (node.as_mut(), text(guid)) {
        n.node.object_deferred(&guid);
    }
}
