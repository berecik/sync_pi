//! Nodes joined by an instrument bus instead of (or as well as) a network.
//! `Cable` plays the bus: what one application transmits, the applications
//! of the other nodes on it hear.
use std::collections::BTreeMap;

use sync_node::clock::ManualClock;
use sync_node::transport::mem::MemHub;
use sync_node::transport::tunnel::{Link, TunnelConfig};
use sync_node::transport::Class;
use sync_node::{Config, Event, Node};
use sync_proto::{View, OBJ_WAYPOINT};

const N2K: Link = Link::N2k { pgn: sync_proto::TUNNEL_PGN };
const VIEW: View = View { lat: 54.5, lon: 18.6, ppm: 0.004, rot: 0.0 };
const RMC: &str = "$GPRMC,120000,A,5430.000,N,01836.000,E,5.0,90.0,301126,,*1A";

struct App {
    node: Node,
    tunnel: Option<usize>,
    db: BTreeMap<String, Vec<u8>>,
    views: Vec<View>,
    sentences: Vec<String>,
}

impl App {
    fn new(name: &str, id: u64, clock: &ManualClock) -> App {
        let cfg = Config { name: name.into(), id: Some(id), ..Config::default() };
        App { node: Node::new(cfg, Box::new(clock.clone())), tunnel: None, db: BTreeMap::new(), views: Vec::new(), sentences: Vec::new() }
    }

    fn join(mut self, hub: &MemHub) -> App {
        self.node.add_transport(Box::new(hub.attach()));
        self
    }

    fn tunnel(mut self, cfg: TunnelConfig) -> App {
        self.tunnel = Some(self.node.add_tunnel(cfg));
        self
    }

    fn pump(&mut self) {
        self.node.poll();
        while let Some(event) = self.node.next_event() {
            match event {
                Event::View(view) => self.views.push(view),
                Event::ApplyObject { guid, body, .. } => {
                    self.db.insert(guid.clone(), body.clone());
                    self.node.object_applied(&guid, Some(&body));
                }
                Event::DeleteObject { guid, .. } => {
                    self.db.remove(&guid);
                    self.node.object_applied(&guid, None);
                }
                Event::Nmea0183 { sentence, .. } => self.sentences.push(String::from_utf8(sentence).unwrap()),
                _ => {}
            }
        }
    }

    fn scan(&mut self) {
        self.node.scan_begin();
        for (guid, body) in &self.db {
            self.node.scan_object(OBJ_WAYPOINT, guid, body, false);
        }
        self.node.scan_end();
    }

    fn talking(&self) -> bool {
        self.node.tunnel(self.tunnel.unwrap()).unwrap().talking()
    }

    fn path_to(&self, name: &str) -> Vec<String> {
        self.node.nodes().into_iter().find(|n| n.name == name).map(|n| n.paths).unwrap_or_default()
    }
}

#[derive(Default)]
struct Cable {
    /// (when, sender, unit) of everything transmitted.
    log: Vec<(u64, usize, Vec<u8>)>,
    cut: bool,
    /// Every transmitter hears itself (a wiring fault, or a talkative gateway).
    echo: bool,
    time: u64,
}

impl Cable {
    fn units(&self) -> usize {
        self.log.len()
    }

    fn bytes_from(&self, sender: usize, since: u64) -> usize {
        self.log.iter().filter(|(at, from, _)| *from == sender && *at >= since).map(|(_, _, unit)| unit.len()).sum()
    }

    /// Lets `ms` pass in steps of 50: everybody polls, then the bus carries
    /// what is due.
    fn run(&mut self, apps: &mut [&mut App], clock: &ManualClock, ms: u64) {
        for step in 0..ms / 50 {
            if (self.time / 50 + step) % 40 == 0 {
                apps.iter_mut().for_each(|app| app.scan());
            }
            for _ in 0..2 {
                apps.iter_mut().for_each(|app| app.pump());
            }
            for sender in 0..apps.len() {
                let Some(tunnel) = apps[sender].tunnel else { continue };
                while let Some(unit) = apps[sender].node.tunnel_next(tunnel) {
                    for (receiver, app) in apps.iter_mut().enumerate() {
                        if let (Some(port), true) = (app.tunnel, !self.cut && (receiver != sender || self.echo)) {
                            assert!(app.node.tunnel_receive(port, &unit));
                        }
                    }
                    self.log.push((self.time + step * 50, sender, unit));
                }
            }
            clock.advance(50);
        }
        self.time += ms;
    }
}

fn calling(link: Link) -> TunnelConfig {
    TunnelConfig { call: true, ..TunnelConfig::new(link) }
}

#[test]
fn two_nodes_with_only_a_bus_between_them_stay_in_step() {
    let clock = ManualClock::default();
    let mut cable = Cable::default();
    let mut a = App::new("a", 1, &clock).tunnel(calling(N2K));
    let mut b = App::new("b", 2, &clock).tunnel(TunnelConfig::new(N2K));
    a.db.insert("wp-a".into(), b"from a".to_vec());
    b.db.insert("wp-b".into(), b"from b".to_vec());
    a.node.publish_view(VIEW);

    cable.run(&mut [&mut a, &mut b], &clock, 30_000);
    assert!(a.talking() && b.talking());
    assert_eq!(a.path_to("b"), vec!["n2k"]);
    assert_eq!(b.path_to("a"), vec!["n2k"]);
    assert_eq!(b.views.last(), Some(&VIEW));
    assert_eq!(a.db, b.db);
    assert_eq!(a.db.len(), 2);

    b.db.remove("wp-a");
    b.node.publish_view(View { lat: -33.0, ..VIEW });
    cable.run(&mut [&mut a, &mut b], &clock, 10_000);
    assert_eq!(a.views.last().map(|v| v.lat), Some(-33.0));
    assert_eq!(a.db.keys().collect::<Vec<_>>(), vec!["wp-b"]);
}

#[test]
fn nobody_transmits_until_somebody_is_told_to_call() {
    let clock = ManualClock::default();
    let mut cable = Cable::default();
    let mut a = App::new("a", 1, &clock).tunnel(TunnelConfig::new(N2K));
    let mut b = App::new("b", 2, &clock).tunnel(TunnelConfig::new(N2K));
    a.db.insert("wp".into(), b"x".to_vec());
    a.node.publish_view(VIEW);
    cable.run(&mut [&mut a, &mut b], &clock, 300_000);
    assert_eq!(cable.units(), 0);
    assert!(!a.talking() && !b.talking());
}

#[test]
fn a_caller_alone_on_the_bus_sends_only_a_rare_beacon() {
    let clock = ManualClock::default();
    let mut cable = Cable::default();
    let mut a = App::new("a", 1, &clock).tunnel(calling(N2K));
    a.db.insert("wp".into(), "long body ".repeat(200).into_bytes());
    for second in 0..300 {
        a.node.publish_view(View { lat: second as f64 / 10.0, ..VIEW });
        cable.run(&mut [&mut a], &clock, 1_000);
    }
    // One beacon per 30 s, each a single unit.
    assert!((9..=11).contains(&cable.units()), "{} units", cable.units());
    assert!(cable.log.iter().all(|(_, _, unit)| unit.len() < 60));
}

#[test]
fn hearing_itself_does_not_make_a_node_talk() {
    let clock = ManualClock::default();
    let mut cable = Cable { echo: true, ..Cable::default() };
    let mut a = App::new("a", 1, &clock).tunnel(calling(N2K));
    a.node.publish_view(VIEW);
    cable.run(&mut [&mut a], &clock, 120_000);
    assert!(!a.talking());
    assert!(cable.units() <= 5);
}

#[test]
fn a_node_falls_silent_when_the_other_one_goes_away() {
    let clock = ManualClock::default();
    let mut cable = Cable::default();
    let mut a = App::new("a", 1, &clock).tunnel(calling(N2K));
    let mut b = App::new("b", 2, &clock).tunnel(TunnelConfig::new(N2K));
    cable.run(&mut [&mut a, &mut b], &clock, 20_000);
    assert!(b.talking());

    cable.cut = true;
    cable.run(&mut [&mut a, &mut b], &clock, 100_000);
    assert!(!a.talking() && !b.talking());
    let (before, since) = (cable.units(), cable.time);
    b.db.insert("wp".into(), "long body ".repeat(200).into_bytes());
    cable.run(&mut [&mut a, &mut b], &clock, 120_000);
    assert_eq!(cable.bytes_from(1, since), 0, "the quiet one says nothing");
    assert!(cable.units() - before <= 5, "the caller only calls");

    // Mended: they find each other again and catch up.
    cable.cut = false;
    cable.run(&mut [&mut a, &mut b], &clock, 60_000);
    assert!(a.talking() && b.talking());
    assert_eq!(a.db, b.db);
}

#[test]
fn a_large_object_takes_its_time_and_never_more_than_the_allowed_rate() {
    let clock = ManualClock::default();
    let mut cable = Cable::default();
    let rate = 400;
    let mut a = App::new("a", 1, &clock).tunnel(TunnelConfig { rate, ..calling(N2K) });
    let mut b = App::new("b", 2, &clock).tunnel(TunnelConfig { rate, ..TunnelConfig::new(N2K) });
    cable.run(&mut [&mut a, &mut b], &clock, 20_000);

    let start = cable.time;
    a.db.insert("route".into(), "0123456789".repeat(800).into_bytes());
    cable.run(&mut [&mut a, &mut b], &clock, 10_000);
    assert!(!b.db.contains_key("route"), "8000 bytes cannot cross in 10 s at 400 bytes/s");
    // A change of view does not wait behind the object.
    a.node.publish_view(VIEW);
    cable.run(&mut [&mut a, &mut b], &clock, 2_000);
    assert_eq!(b.views.last(), Some(&VIEW));
    cable.run(&mut [&mut a, &mut b], &clock, 28_000);
    assert_eq!(a.db, b.db);

    // In any 5 s the sender stays within rate plus the allowed burst.
    for from in (start..cable.time).step_by(1_000) {
        let bytes: usize = cable.log.iter().filter(|(at, who, _)| *who == 0 && (from..from + 5_000).contains(at)).map(|(_, _, u)| u.len()).sum();
        assert!(bytes <= 5 * rate as usize + 2 * 223, "{bytes} bytes in 5 s from {from}");
    }
}

#[test]
fn of_many_changes_of_view_a_slow_bus_carries_the_last() {
    let clock = ManualClock::default();
    let mut cable = Cable::default();
    let slow = |cfg| TunnelConfig { rate: 60, ..cfg };
    let mut a = App::new("a", 1, &clock).tunnel(slow(calling(N2K)));
    let mut b = App::new("b", 2, &clock).tunnel(slow(TunnelConfig::new(N2K)));
    cable.run(&mut [&mut a, &mut b], &clock, 60_000);
    b.views.clear();

    for step in 1..=100 {
        a.node.publish_view(View { lat: step as f64 / 10.0, ..VIEW });
        cable.run(&mut [&mut a, &mut b], &clock, 50);
    }
    cable.run(&mut [&mut a, &mut b], &clock, 5_000);
    assert_eq!(b.views.last().map(|v| v.lat), Some(10.0));
    assert!(b.views.len() < 20, "{} views crossed", b.views.len());
}

#[test]
fn the_0183_tunnel_speaks_in_valid_short_sentences() {
    let clock = ManualClock::default();
    let mut cable = Cable::default();
    let mut a = App::new("a", 1, &clock).tunnel(calling(Link::Nmea0183));
    let mut b = App::new("b", 2, &clock).tunnel(TunnelConfig::new(Link::Nmea0183));
    a.db.insert("wp".into(), "a waypoint with a body of some length ".repeat(6).into_bytes());
    a.node.publish_view(VIEW);
    cable.run(&mut [&mut a, &mut b], &clock, 90_000);
    assert_eq!(b.views.last(), Some(&VIEW));
    assert_eq!(a.db, b.db);
    assert_eq!(b.path_to("a"), vec!["0183"]);

    assert!(cable.units() > 10);
    for (_, _, unit) in &cable.log {
        let text = std::str::from_utf8(unit).unwrap();
        assert!(text.starts_with("$PSYNC,") && text.len() <= 80, "{text}");
        let (body, sum) = text[1..].split_once('*').unwrap();
        assert_eq!(format!("{:02X}", body.bytes().fold(0, |x, b| x ^ b)), sum);
    }
    // What a node hears of the tunnel is not instrument data.
    let sentence = cable.log[0].2.clone();
    assert!(!b.node.publish_nmea0183("", &sentence));
    assert_eq!(b.node.bus_stats().published, 0);
}

/// a: network only. b and c: network and bus. d: bus only.
fn bridged(clock: &ManualClock, carry_nmea: bool) -> (Cable, [App; 4]) {
    let lan = MemHub::new("udp", Class::Ip, 1200);
    let on_bus = |call| TunnelConfig { call, carry_nmea, ..TunnelConfig::new(N2K) };
    let mut apps = [
        App::new("a", 1, clock).join(&lan),
        App::new("b", 2, clock).join(&lan).tunnel(on_bus(true)),
        App::new("c", 3, clock).join(&lan).tunnel(on_bus(false)),
        App::new("d", 4, clock).tunnel(on_bus(false)),
    ];
    let mut cable = Cable::default();
    let [a, b, c, d] = &mut apps;
    cable.run(&mut [a, b, c, d], clock, 30_000);
    (cable, apps)
}

#[test]
fn a_node_with_only_a_bus_reaches_the_network_through_its_neighbours() {
    let clock = ManualClock::default();
    let (mut cable, [mut a, mut b, mut c, mut d]) = bridged(&clock, false);
    assert_eq!(d.path_to("a"), vec!["n2k (relayed 1)"]);
    assert_eq!(a.path_to("d"), vec!["udp (relayed 1)"]);
    assert_eq!(b.path_to("c"), vec!["n2k", "udp"]);

    a.db.insert("wp-a".into(), b"from the network".to_vec());
    d.db.insert("wp-d".into(), b"from the bus".to_vec());
    d.node.publish_view(VIEW);
    cable.run(&mut [&mut a, &mut b, &mut c, &mut d], &clock, 20_000);
    assert_eq!(a.views.last(), Some(&VIEW));
    assert_eq!(a.db, d.db);
    assert_eq!(a.db.len(), 2);
}

#[test]
fn what_a_node_on_the_bus_says_is_not_repeated_onto_the_bus() {
    let clock = ManualClock::default();
    let (mut cable, [mut a, mut b, mut c, mut d]) = bridged(&clock, false);
    cable.run(&mut [&mut a, &mut b, &mut c, &mut d], &clock, 20_000);

    // b's own view: b puts it on the bus; c, which got it over the network
    // first, must not put it there a second time.
    let before = cable.units();
    let since = cable.time;
    b.node.publish_view(VIEW);
    cable.run(&mut [&mut a, &mut b, &mut c, &mut d], &clock, 400);
    assert_eq!(d.views.last(), Some(&VIEW));
    let views: Vec<usize> = cable.log[before..].iter().filter(|(_, _, unit)| unit.len() == 2 + 21 + View::LEN).map(|(_, who, _)| *who).collect();
    assert_eq!(views, vec![1], "at {since}: only b sends its view");
}

#[test]
fn instrument_data_stays_off_the_bus_unless_asked_for() {
    let clock = ManualClock::default();
    let (mut cable, [mut a, mut b, mut c, mut d]) = bridged(&clock, false);
    assert!(a.node.publish_nmea0183("", RMC.as_bytes()));
    cable.run(&mut [&mut a, &mut b, &mut c, &mut d], &clock, 5_000);
    assert_eq!(b.sentences, vec![RMC]);
    assert!(d.sentences.is_empty());

    let (mut cable, [mut a, mut b, mut c, mut d]) = bridged(&clock, true);
    assert!(a.node.publish_nmea0183("", RMC.as_bytes()));
    cable.run(&mut [&mut a, &mut b, &mut c, &mut d], &clock, 5_000);
    assert_eq!(d.sentences, vec![RMC]);
}

#[test]
fn a_flood_of_instrument_data_is_capped() {
    let clock = ManualClock::default();
    let lan = MemHub::new("udp", Class::Ip, 1200);
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan);
    let mut cable = Cable::default();
    cable.run(&mut [&mut a, &mut b], &clock, 1_000);

    // 100 different sentences every 50 ms for 5 s: 2000 a second.
    for round in 0..100 {
        for n in 0..100 {
            a.node.publish_nmea0183("", format!("$IIMTW,{round}.{n},C").as_bytes());
        }
        cable.run(&mut [&mut a, &mut b], &clock, 50);
    }
    let stats = a.node.bus_stats();
    assert_eq!(stats.captured, 10_000);
    assert!((1_500..=1_900).contains(&stats.published), "{} sent", stats.published);
    assert_eq!(stats.limited, stats.captured - stats.published);
    assert_eq!(b.sentences.len() as u64, stats.published);

    // Back to normal: nothing is held back any more.
    cable.run(&mut [&mut a, &mut b], &clock, 2_000);
    assert!(a.node.publish_nmea0183("", RMC.as_bytes()));
}

#[test]
fn a_stream_of_small_changes_does_not_starve_a_waiting_object() {
    let clock = ManualClock::default();
    let mut cable = Cable::default();
    let mut a = App::new("a", 1, &clock).tunnel(calling(N2K));
    let mut b = App::new("b", 2, &clock).tunnel(TunnelConfig::new(N2K));
    cable.run(&mut [&mut a, &mut b], &clock, 20_000);

    a.db.insert("route".into(), "0123456789".repeat(300).into_bytes());
    for step in 1..=1200 {
        a.node.publish_view(View { lat: step as f64 / 100.0, ..VIEW });
        cable.run(&mut [&mut a, &mut b], &clock, 50);
    }
    assert_eq!(a.db, b.db);
    cable.run(&mut [&mut a, &mut b], &clock, 2_000);
    assert_eq!(b.views.last().map(|v| v.lat), Some(12.0));
}

#[test]
fn what_a_node_passed_on_and_hears_back_is_not_a_path() {
    let clock = ManualClock::default();
    let (lan_a, lan_b) = (MemHub::new("udp", Class::Ip, 1200), MemHub::new("udp", Class::Ip, 1200));
    lan_a.set_loopback(true);
    lan_b.set_loopback(true);
    let mut a = App::new("a", 1, &clock).join(&lan_a).tunnel(calling(N2K));
    let mut b = App::new("b", 2, &clock).join(&lan_b).tunnel(TunnelConfig::new(N2K));
    let mut x = App::new("x", 3, &clock).join(&lan_a);
    let mut cable = Cable::default();
    cable.run(&mut [&mut a, &mut b, &mut x], &clock, 30_000);
    assert_eq!(a.path_to("b"), vec!["n2k"]);
    assert_eq!(b.path_to("a"), vec!["n2k"]);
    assert_eq!(b.path_to("x"), vec!["n2k (relayed 1)"]);
    assert_eq!(x.path_to("b"), vec!["udp (relayed 1)"]);
}
