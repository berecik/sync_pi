//! syncnode NAME [--secs N] [--hz N] [--no-udp] [--no-zenoh] [--ns NAME]
//!               [--port N] [--iface NAME]... [--connect ENDPOINT]... [--listen PORT]
//!               [--view LAT LON PPM] [--waypoint NAME LAT LON]
//!               [--sentence TEXT]... [--n2k PGN SOURCE HEXDATA]... [--repeat]
//!               [--gateway PORT] [--token TEXT] [--tiles FILE]... [--announce]
//!
//! A node without an application behind it, for testing the transports on
//! real networks: publishes a numbered value at --hz and reports the first
//! message of every other node, pauses in their streams, and who it sees.
//! --view and --waypoint make it act like an OpenCPN instance once: it moves
//! the shared view / creates a waypoint three seconds after starting.
//! --sentence and --n2k make it "hear" NMEA on instruments of its own at that
//! moment (with --repeat: every second from then on); NMEA heard by other
//! nodes is printed.
//! --gateway opens the client gateway (web page on that port); --token is the
//! control token, --tiles adds an MBTiles file, --announce turns DNS-SD on.
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sync_node::clock::SystemClock;
use sync_node::transport::udp::{UdpConfig, UdpMulticast};
use sync_node::transport::zenoh::{ZenohConfig, ZenohTransport};
use sync_node::{Config, Event, Node};
use sync_proto::{Kind, Measurement};

fn now() -> String {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("{:02}:{:02}.{:03}", (d.as_secs() / 60) % 60, d.as_secs() % 60, d.subsec_millis())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let name = args.next().expect("node name");
    let (mut secs, mut hz, mut use_udp, mut use_zenoh) = (20u64, 1u64, true, true);
    let mut udp = UdpConfig::default();
    let mut zenoh = ZenohConfig::default();
    let mut view: Option<sync_proto::View> = None;
    let mut waypoint: Option<(String, f64, f64)> = None;
    let mut sentences: Vec<String> = Vec::new();
    let mut n2k: Vec<(u32, u8, Vec<u8>)> = Vec::new();
    let mut repeat = false;
    let mut gateway: Option<sync_node::gateway::GatewayConfig> = None;
    while let Some(arg) = args.next() {
        let mut value = || args.next().expect("value");
        match arg.as_str() {
            "--secs" => secs = value().parse().unwrap(),
            "--hz" => hz = value().parse().unwrap(),
            "--no-udp" => use_udp = false,
            "--no-zenoh" => use_zenoh = false,
            "--ns" => zenoh.namespace = value(),
            "--port" => udp.port = value().parse().unwrap(),
            "--iface" => {
                udp.all_ifaces = false;
                udp.ifaces.push(value());
            }
            "--connect" => zenoh.connect.push(value()),
            "--listen" => zenoh.listen_port = Some(value().parse().unwrap()),
            "--view" => {
                let (lat, lon, ppm) = (value().parse().unwrap(), value().parse().unwrap(), value().parse().unwrap());
                view = Some(sync_proto::View { lat, lon, ppm, rot: 0.0 });
            }
            "--waypoint" => waypoint = Some((value(), value().parse().unwrap(), value().parse().unwrap())),
            "--sentence" => sentences.push(value()),
            "--n2k" => {
                let (pgn, source, hex) = (value().parse().unwrap(), value().parse().unwrap(), value());
                let hex: Vec<char> = hex.chars().filter(|c| c.is_ascii_hexdigit()).collect();
                let data = hex.chunks(2).map(|pair| u8::from_str_radix(&pair.iter().collect::<String>(), 16).unwrap()).collect();
                n2k.push((pgn, source, data));
            }
            "--repeat" => repeat = true,
            "--gateway" => gateway.get_or_insert_with(Default::default).port = value().parse().unwrap(),
            "--token" => gateway.get_or_insert_with(Default::default).control_token = value(),
            "--tiles" => gateway.get_or_insert_with(Default::default).tiles.push(value().into()),
            "--announce" => gateway.get_or_insert_with(Default::default).announce = true,
            other => panic!("unknown argument {other}"),
        }
    }

    let mut node = Node::new(Config { name: name.clone(), ..Config::default() }, Box::new(SystemClock::default()));
    if use_udp {
        match UdpMulticast::open(udp) {
            Ok(t) => node.add_transport(Box::new(t)),
            Err(e) => println!("{} [{name}] udp unavailable: {e}", now()),
        }
    }
    if use_zenoh {
        match ZenohTransport::open(zenoh) {
            Ok(t) => node.add_transport(Box::new(t)),
            Err(e) => println!("{} [{name}] zenoh unavailable: {e}", now()),
        }
    }
    println!("{} [{name}] {:016x}: {}", now(), node.id(), node.describe());
    if let Some(cfg) = gateway {
        match node.open_gateway(cfg) {
            Ok(_) => println!("{} [{name}] {}", now(), node.gateway_status()),
            Err(e) => println!("{} [{name}] gateway unavailable: {e}", now()),
        }
    }

    let period = Duration::from_millis(1000 / hz.max(1));
    let names = |node: &Node| -> HashMap<u64, String> { node.nodes().into_iter().map(|n| (n.id, n.name)).collect() };
    // origin -> (last seen, messages, last value)
    let mut seen: HashMap<u64, (Instant, u64, u64)> = HashMap::new();
    let start = Instant::now();
    let (mut next_send, mut next_report, mut seq) = (Instant::now(), Instant::now() + Duration::from_secs(5), 0u64);
    let mut acted = false;
    let mut next_nmea = Instant::now() + Duration::from_secs(3);
    node.scan_begin();
    node.scan_end(); // nothing here before the first sync
    while start.elapsed() < Duration::from_secs(secs) {
        node.poll();
        if !acted && start.elapsed() >= Duration::from_secs(3) {
            acted = true;
            if let Some(view) = view {
                node.publish_view(view);
                println!("{} [{name}] published view {} {}", now(), view.lat, view.lon);
            }
            if let Some((wp, lat, lon)) = &waypoint {
                let guid = format!("syncnode-{wp}");
                let body = format!(
                    "{{\"g\":\"{guid}\",\"lat\":{lat},\"lon\":{lon},\"n\":\"{wp}\",\"d\":\"\",\"ic\":\"diamond\",\"v\":true,\"nv\":true}}"
                );
                node.scan_begin();
                node.scan_object(sync_proto::OBJ_WAYPOINT, &guid, body.as_bytes(), false);
                node.scan_end();
                println!("{} [{name}] created waypoint {guid}", now());
            }
        }
        if Instant::now() >= next_nmea {
            next_nmea += if repeat { Duration::from_secs(1) } else { Duration::from_secs(1_000_000) };
            for sentence in &sentences {
                let news = node.publish_nmea0183("", sentence.as_bytes());
                println!("{} [{name}] heard {sentence}: {}", now(), if news { "sent" } else { "not news" });
            }
            for (pgn, source, data) in &n2k {
                let news = node.publish_nmea2000("", *pgn, *source, 255, 2, data);
                println!("{} [{name}] heard PGN {pgn} from {source}: {}", now(), if news { "sent" } else { "not news" });
            }
        }
        while let Some(event) = node.next_event() {
            match &event {
                Event::Nmea0183 { origin, sentence, .. } => {
                    let who = node.node_name(*origin).unwrap_or("?").to_string();
                    println!("{} [{name}] nmea0183 from {who}: {}", now(), String::from_utf8_lossy(sentence));
                }
                Event::Nmea2000 { origin, pgn, source, data, .. } => {
                    let who = node.node_name(*origin).unwrap_or("?").to_string();
                    let hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
                    println!("{} [{name}] nmea2000 from {who}: PGN {pgn} src {source} {hex}", now());
                }
                Event::View(v) => println!("{} [{name}] view {:.4} {:.4} ppm {}", now(), v.lat, v.lon, v.ppm),
                Event::ApplyObject { guid, body, .. } => {
                    println!("{} [{name}] object {guid} ({} bytes)", now(), body.len());
                    node.object_applied(guid, None);
                }
                Event::DeleteObject { guid, .. } => {
                    println!("{} [{name}] delete {guid}", now());
                    node.object_applied(guid, None);
                }
                _ => {}
            }
            let Event::Raw { kind, origin, payload } = event else { continue };
            if kind != Kind::Measurement as u8 {
                continue;
            }
            let Ok(m) = Measurement::decode(&payload) else { continue };
            let value = m.value as u64;
            let at = Instant::now();
            let who = names(&node).get(&origin).cloned().filter(|n| !n.is_empty()).unwrap_or_else(|| format!("{origin:016x}"));
            match seen.get_mut(&origin) {
                None => {
                    println!("{} [{name}] first from {who} (seq {value})", now());
                    seen.insert(origin, (at, 1, value));
                }
                Some(entry) => {
                    let gap = at.duration_since(entry.0);
                    if gap > period * 3 {
                        println!("{} [{name}] GAP from {who}: {} ms, lost {}", now(), gap.as_millis(), value.saturating_sub(entry.2 + 1));
                    }
                    *entry = (at, entry.1 + 1, value);
                }
            }
        }
        if Instant::now() >= next_send {
            next_send += period;
            seq += 1;
            let mut buf = [0u8; Measurement::LEN];
            let _ = Measurement { quantity: 1, instance: 0, value: seq as f32 }.encode(&mut buf);
            node.publish_raw(Kind::Measurement, &buf);
        }
        if Instant::now() >= next_report {
            next_report += Duration::from_secs(5);
            let list: Vec<String> = node.nodes().iter().map(|n| format!("{} [{}]", n.name, n.paths.join(", "))).collect();
            println!("{} [{name}] nodes: {}", now(), if list.is_empty() { "none".into() } else { list.join("; ") });
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let who = names(&node);
    let mut total: Vec<String> = seen.iter().map(|(id, e)| format!("{}:{}", who.get(id).cloned().unwrap_or_default(), e.1)).collect();
    total.sort();
    println!("{} [{name}] END sent={seq} received={total:?}", now());
}
