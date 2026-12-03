//! Several nodes in one process, joined by in-memory networks. `App` plays
//! the part of the OpenCPN plugin: it owns the "database" of objects, scans
//! it for the node and carries out what the node asks.
use std::collections::{BTreeMap, HashSet};

use sync_node::clock::ManualClock;
use sync_node::transport::mem::MemHub;
use sync_node::transport::Class;
use sync_node::{Config, Event, Node};
use sync_proto::{Kind, Measurement, View, OBJ_ROUTE, OBJ_WAYPOINT};

struct App {
    node: Node,
    db: BTreeMap<String, (u8, Vec<u8>)>,
    views: Vec<View>,
    raws: Vec<(u8, u64, Vec<u8>)>,
    sentences: Vec<String>,
    n2k: Vec<(u32, u8, u8, u8, Vec<u8>)>,
    /// Hand delivered NMEA back to the node, as OpenCPN does.
    echo: bool,
    defer: HashSet<String>,
    applied: usize,
}

impl App {
    fn new(name: &str, id: u64, clock: &ManualClock) -> App {
        Self::with_config(Config { name: name.into(), id: Some(id), ..Config::default() }, clock)
    }

    fn with_config(cfg: Config, clock: &ManualClock) -> App {
        App {
            node: Node::new(cfg, Box::new(clock.clone())),
            db: BTreeMap::new(),
            views: Vec::new(),
            raws: Vec::new(),
            sentences: Vec::new(),
            n2k: Vec::new(),
            echo: false,
            defer: HashSet::new(),
            applied: 0,
        }
    }

    fn join(mut self, hub: &MemHub) -> App {
        self.node.add_transport(Box::new(hub.attach()));
        self
    }

    fn pump(&mut self) {
        self.node.poll();
        while let Some(event) = self.node.next_event() {
            match event {
                Event::View(view) => self.views.push(view),
                Event::Display(_) => {}
                Event::ApplyObject { kind, guid, body, .. } => {
                    if self.defer.contains(&guid) {
                        self.node.object_deferred(&guid);
                    } else {
                        self.db.insert(guid.clone(), (kind, body.clone()));
                        self.applied += 1;
                        self.node.object_applied(&guid, Some(&body));
                    }
                }
                Event::DeleteObject { guid, .. } => {
                    self.db.remove(&guid);
                    self.node.object_applied(&guid, None);
                }
                Event::Raw { kind, origin, payload } => self.raws.push((kind, origin, payload)),
                Event::Nmea0183 { sentence, .. } => {
                    if self.echo {
                        self.node.publish_nmea0183("", &sentence);
                    }
                    self.sentences.push(String::from_utf8(sentence).unwrap());
                }
                Event::Nmea2000 { pgn, source, destination, priority, data, .. } => {
                    if self.echo {
                        self.node.publish_nmea2000("", pgn, source, destination, priority, &data);
                    }
                    self.n2k.push((pgn, source, destination, priority, data));
                }
            }
        }
    }

    fn scan(&mut self) {
        self.node.scan_begin();
        for (guid, (kind, body)) in &self.db {
            self.node.scan_object(*kind, guid, body, false);
        }
        self.node.scan_end();
    }

    fn put(&mut self, guid: &str, body: &str) {
        self.db.insert(guid.into(), (OBJ_WAYPOINT, body.as_bytes().to_vec()));
    }

    fn body(&self, guid: &str) -> Option<&str> {
        self.db.get(guid).map(|(_, body)| std::str::from_utf8(body).unwrap())
    }
}

/// Lets `ms` of time pass in small steps, everybody scanning and polling.
fn run(apps: &mut [&mut App], clock: &ManualClock, ms: u64) {
    let mut passed = 0;
    while passed <= ms {
        for app in apps.iter_mut() {
            app.scan();
        }
        for _ in 0..3 {
            for app in apps.iter_mut() {
                app.pump();
            }
        }
        clock.advance(250);
        passed += 250;
    }
}

fn ip(name: &'static str) -> MemHub {
    MemHub::new(name, Class::Ip, 1200)
}

const VIEW: View = View { lat: 54.5, lon: 18.6, ppm: 0.004, rot: 0.0 };

#[test]
fn view_reaches_the_other_node_once_and_does_not_echo() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan);
    run(&mut [&mut a, &mut b], &clock, 500);
    b.views.clear(); // a newcomer is told the current view; not under test here

    a.node.publish_view(VIEW);
    run(&mut [&mut a, &mut b], &clock, 500);
    assert_eq!(b.views, vec![VIEW]);
    assert!(a.views.is_empty());
}

#[test]
fn a_newcomer_learns_the_current_view() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let mut a = App::new("a", 1, &clock).join(&lan);
    a.node.publish_view(VIEW);
    run(&mut [&mut a], &clock, 1000);

    let mut b = App::new("b", 2, &clock).join(&lan);
    run(&mut [&mut a, &mut b], &clock, 1000);
    assert_eq!(b.views.last(), Some(&VIEW));
}

#[test]
fn objects_are_created_changed_and_deleted_everywhere() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan);
    run(&mut [&mut a, &mut b], &clock, 500);

    a.put("wp1", "first");
    run(&mut [&mut a, &mut b], &clock, 500);
    assert_eq!(b.body("wp1"), Some("first"));

    b.put("wp1", "edited on b");
    run(&mut [&mut a, &mut b], &clock, 500);
    assert_eq!(a.body("wp1"), Some("edited on b"));

    a.db.remove("wp1");
    run(&mut [&mut a, &mut b], &clock, 500);
    assert_eq!(b.body("wp1"), None);
    assert!(b.node.store().get("wp1").unwrap().deleted, "kept as a tombstone");
    // Applying a remote change must not look like a local edit and bounce.
    assert_eq!(a.applied + b.applied, 2);
}

#[test]
fn objects_that_existed_before_the_first_sync_are_merged_both_ways() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan);
    a.put("old-a", "from a");
    b.put("old-b", "from b");
    run(&mut [&mut a, &mut b], &clock, 20_000);
    assert_eq!(b.body("old-a"), Some("from a"));
    assert_eq!(a.body("old-b"), Some("from b"));
    assert_eq!(a.node.store().digest(), b.node.store().digest());
}

#[test]
fn the_later_edit_wins_after_a_partition() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan);
    a.put("wp", "original");
    run(&mut [&mut a, &mut b], &clock, 20_000);
    assert_eq!(b.body("wp"), Some("original"));

    lan.set_down(true);
    a.put("wp", "a's edit");
    run(&mut [&mut a, &mut b], &clock, 2_000);
    b.put("wp", "b's later edit");
    run(&mut [&mut a, &mut b], &clock, 2_000);
    assert_eq!(a.body("wp"), Some("a's edit"));

    lan.set_down(false);
    let b_applied = b.applied;
    run(&mut [&mut a, &mut b], &clock, 40_000);
    assert_eq!(a.body("wp"), Some("b's later edit"));
    assert_eq!(b.body("wp"), Some("b's later edit"));
    assert_eq!(b.applied, b_applied, "the older edit is never applied over the newer one");
}

#[test]
fn a_late_joiner_catches_up() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let mut a = App::new("a", 1, &clock).join(&lan);
    a.put("adopted", "was there before");
    run(&mut [&mut a], &clock, 1_000);
    a.put("new", "made later");
    a.db.insert("route".into(), (OBJ_ROUTE, b"a route".to_vec()));
    run(&mut [&mut a], &clock, 1_000);

    let mut c = App::new("c", 3, &clock).join(&lan);
    run(&mut [&mut a, &mut c], &clock, 20_000);
    assert_eq!(c.db, a.db);
}

#[test]
fn a_deletion_made_while_a_node_was_away_is_not_undone() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan);
    let c_link = lan.attach();
    let c_port = c_link.port();
    let mut c = App::new("c", 3, &clock);
    c.node.add_transport(Box::new(c_link));
    run(&mut [&mut a, &mut b, &mut c], &clock, 500);
    a.put("wp", "x");
    run(&mut [&mut a, &mut b, &mut c], &clock, 1_000);
    assert_eq!(c.body("wp"), Some("x"));

    lan.set_isolated(c_port, true);
    a.db.remove("wp");
    run(&mut [&mut a, &mut b, &mut c], &clock, 2_000);
    assert_eq!(b.body("wp"), None);
    assert_eq!(c.body("wp"), Some("x"));

    lan.set_isolated(c_port, false);
    run(&mut [&mut a, &mut b, &mut c], &clock, 40_000);
    assert_eq!(c.body("wp"), None, "the tombstone wins");
    assert_eq!(a.body("wp"), None);
    assert_eq!(b.body("wp"), None);
}

#[test]
fn two_paths_deliver_one_copy_and_survive_the_loss_of_either() {
    let clock = ManualClock::default();
    let (udp, zenoh) = (ip("udp"), ip("zenoh"));
    let mut a = App::new("a", 1, &clock).join(&udp).join(&zenoh);
    let mut b = App::new("b", 2, &clock).join(&udp).join(&zenoh);
    run(&mut [&mut a, &mut b], &clock, 500);
    b.views.clear();

    a.node.publish_view(VIEW);
    run(&mut [&mut a, &mut b], &clock, 250);
    assert_eq!(b.views.len(), 1, "duplicate from the second path dropped");
    let nodes = b.node.nodes();
    assert_eq!(nodes[0].name, "a");
    assert_eq!(nodes[0].paths, vec!["udp".to_string(), "zenoh".to_string()]);

    // Either path alone carries the next message with no delay.
    for down in [&udp, &zenoh] {
        down.set_down(true);
        b.views.clear();
        a.node.publish_view(View { lat: 10.0, ..VIEW });
        a.pump();
        b.pump();
        assert_eq!(b.views.len(), 1);
        down.set_down(false);
    }
}

#[test]
fn a_node_on_a_bus_joins_nodes_that_share_no_network() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let n2k = MemHub::new("n2k", Class::Bus, 221);
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan).join(&n2k);
    let mut c = App::new("c", 3, &clock).join(&n2k);
    run(&mut [&mut a, &mut b, &mut c], &clock, 500);
    c.views.clear();
    a.views.clear();

    a.node.publish_view(VIEW);
    run(&mut [&mut a, &mut b, &mut c], &clock, 500);
    assert_eq!(c.views, vec![VIEW]);

    c.node.publish_view(View { lat: -33.0, ..VIEW });
    run(&mut [&mut a, &mut b, &mut c], &clock, 500);
    assert_eq!(a.views.last().map(|v| v.lat), Some(-33.0));

    let seen_by_c = c.node.nodes();
    let a_info = seen_by_c.iter().find(|n| n.name == "a").expect("c knows a");
    assert_eq!(a_info.paths, vec!["n2k (relayed 1)".to_string()]);

    // Objects cross the bus as well, in bus-sized frames.
    a.put("wp", &"long body ".repeat(80));
    run(&mut [&mut a, &mut b, &mut c], &clock, 1_000);
    assert_eq!(c.body("wp"), a.body("wp"));
}

#[test]
fn forwarding_can_be_switched_off() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let n2k = MemHub::new("n2k", Class::Bus, 221);
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::with_config(Config { name: "b".into(), id: Some(2), forward: false, ..Config::default() }, &clock)
        .join(&lan)
        .join(&n2k);
    let mut c = App::new("c", 3, &clock).join(&n2k);
    run(&mut [&mut a, &mut b, &mut c], &clock, 500);
    c.views.clear();
    a.node.publish_view(VIEW);
    run(&mut [&mut a, &mut b, &mut c], &clock, 500);
    assert!(c.views.is_empty());
}

#[test]
fn ip_networks_are_not_bridged_by_the_node() {
    // Crossing IP networks is done inside the IP transports (Zenoh routes,
    // UDP multicast passes on between its interfaces); doing it between
    // transports too would multiply every message by the number of nodes.
    let clock = ManualClock::default();
    let (x, y) = (ip("x"), ip("y"));
    let mut a = App::new("a", 1, &clock).join(&x);
    let mut b = App::new("b", 2, &clock).join(&x).join(&y);
    let mut c = App::new("c", 3, &clock).join(&y);
    run(&mut [&mut a, &mut b, &mut c], &clock, 500);
    let before = y.frames_sent();
    c.views.clear();
    a.node.publish_view(VIEW);
    a.pump();
    b.pump();
    c.pump();
    assert!(c.views.is_empty());
    assert_eq!(y.frames_sent(), before);
}

#[test]
fn a_large_object_survives_reordered_and_duplicated_frames() {
    let clock = ManualClock::default();
    let bus = MemHub::new("n2k", Class::Bus, 221);
    bus.set_reverse(true);
    bus.set_duplicate(true);
    let mut a = App::new("a", 1, &clock).join(&bus);
    let mut b = App::new("b", 2, &clock).join(&bus);
    run(&mut [&mut a, &mut b], &clock, 500);
    let body: String = (0..5000).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    a.put("big", &body);
    run(&mut [&mut a, &mut b], &clock, 1_000);
    assert_eq!(b.body("big"), Some(body.as_str()));
    assert_eq!(b.applied, 1);
}

#[test]
fn a_change_the_application_cannot_take_now_is_offered_again() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan);
    run(&mut [&mut a, &mut b], &clock, 500);
    b.defer.insert("route".into());
    a.db.insert("route".into(), (OBJ_ROUTE, b"v1".to_vec()));
    run(&mut [&mut a, &mut b], &clock, 2_000);
    assert_eq!(b.body("route"), None);

    b.defer.clear();
    run(&mut [&mut a, &mut b], &clock, 500);
    assert_eq!(b.body("route"), Some("v1"));
}

#[test]
fn state_survives_a_restart_and_deletions_made_meanwhile_are_announced() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let dir = std::env::temp_dir().join(format!("sync-node-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state");
    let cfg = || Config { name: "a".into(), id: Some(1), state_path: Some(path.clone()), ..Config::default() };

    let mut b = App::new("b", 2, &clock).join(&lan);
    {
        let mut a = App::with_config(cfg(), &clock).join(&lan);
        run(&mut [&mut a, &mut b], &clock, 500);
        a.put("keep", "k");
        a.put("gone", "g");
        run(&mut [&mut a, &mut b], &clock, 1_000);
        a.node.save();
    }
    assert_eq!(b.body("gone"), Some("g"));

    // Restarted with one object deleted while it was not running.
    let mut a = App::with_config(Config { id: Some(11), ..cfg() }, &clock).join(&lan);
    a.put("keep", "k");
    run(&mut [&mut a, &mut b], &clock, 2_000);
    assert_eq!(b.body("gone"), None);
    assert_eq!(b.body("keep"), Some("k"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn other_kinds_pass_through_untouched() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan);
    run(&mut [&mut a, &mut b], &clock, 250);

    let mut buf = [0u8; Measurement::LEN];
    let sent = Measurement { quantity: 7, instance: 0, value: 12.5 };
    sent.encode(&mut buf).unwrap();
    a.node.publish_raw(Kind::Measurement, &buf);
    run(&mut [&mut a, &mut b], &clock, 250);
    let (kind, origin, payload) = b.raws.last().expect("measurement delivered");
    assert_eq!((*kind, *origin), (Kind::Measurement as u8, 1));
    assert_eq!(Measurement::decode(payload).unwrap(), sent);
}

#[test]
fn an_older_edit_arriving_late_does_not_overwrite_a_newer_one() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan);
    run(&mut [&mut a, &mut b], &clock, 500);
    a.put("wp", "original");
    run(&mut [&mut a, &mut b], &clock, 1_000);
    let b_applied = b.applied;

    // a's edit is on its way while b edits the same object a second later.
    a.put("wp", "a's edit");
    a.scan();
    a.pump();
    clock.advance(1_000);
    b.put("wp", "b's later edit");
    b.scan();
    b.pump(); // a's older edit arrives only now
    assert_eq!(b.body("wp"), Some("b's later edit"));
    assert_eq!(b.applied, b_applied);

    run(&mut [&mut a, &mut b], &clock, 1_000);
    assert_eq!(a.body("wp"), Some("b's later edit"));
}

// ------------------------------------------------------ virtual NMEA bus

const RMC: &str = "$GPRMC,120000,A,5430.000,N,01836.000,E,5.0,90.0,301126,,*1A";

/// Everybody polls a few times; `ms` pass afterwards.
fn step(apps: &mut [&mut App], clock: &ManualClock, ms: u64) {
    for _ in 0..3 {
        for app in apps.iter_mut() {
            app.pump();
        }
    }
    clock.advance(ms);
}

fn three(clock: &ManualClock) -> (App, App, App) {
    let lan = ip("lan");
    let mut a = App::new("a", 1, clock).join(&lan);
    let mut b = App::new("b", 2, clock).join(&lan);
    let mut c = App::new("c", 3, clock).join(&lan);
    run(&mut [&mut a, &mut b, &mut c], clock, 500);
    (a, b, c)
}

#[test]
fn a_sentence_heard_by_one_node_reaches_the_others_once() {
    let clock = ManualClock::default();
    let (mut a, mut b, mut c) = three(&clock);
    b.echo = true; // b's application reports what it was given, like OpenCPN

    assert!(a.node.publish_nmea0183("", format!("{RMC}\r\n").as_bytes()));
    for _ in 0..4 {
        step(&mut [&mut a, &mut b, &mut c], &clock, 50);
    }
    assert_eq!(b.sentences, vec![RMC]);
    assert_eq!(c.sentences, vec![RMC]);
    assert!(a.sentences.is_empty());
    let stats = b.node.bus_stats();
    assert_eq!((stats.delivered, stats.echoes, stats.published), (1, 1, 0));
}

#[test]
fn an_echo_that_comes_back_late_is_still_not_news() {
    let clock = ManualClock::default();
    let (mut a, mut b, mut c) = three(&clock);
    a.node.publish_nmea0183("", RMC.as_bytes());
    step(&mut [&mut a, &mut b, &mut c], &clock, 2_000);
    assert_eq!(b.sentences.len(), 1);
    // b's application was busy for two seconds before reporting it.
    assert!(!b.node.publish_nmea0183("", RMC.as_bytes()));
    step(&mut [&mut a, &mut b, &mut c], &clock, 50);
    assert!(a.sentences.is_empty());
    assert_eq!(c.sentences.len(), 1);
}

#[test]
fn nodes_on_one_cable_report_an_event_once_and_recognise_each_other() {
    let clock = ManualClock::default();
    let (mut a, mut b, mut c) = three(&clock);
    for second in 0..4 {
        let sentence = format!("$GPRMC,12000{second},A,5430.000,N,01836.000,E,5.0,90.0,301126,,*00");
        // Both hear the cable before either hears the other.
        assert!(a.node.publish_nmea0183("", sentence.as_bytes()));
        assert!(b.node.publish_nmea0183("", sentence.as_bytes()));
        step(&mut [&mut a, &mut b, &mut c], &clock, 1_000);
    }
    assert_eq!(c.sentences.len(), 4);
    assert!(a.sentences.is_empty() && b.sentences.is_empty());
    let same_bus = |app: &App, name: &str| app.node.nodes().iter().find(|n| n.name == name).unwrap().same_bus;
    assert!(same_bus(&a, "b") && same_bus(&b, "a"));
    assert!(!same_bus(&a, "c") && !same_bus(&c, "a") && !same_bus(&c, "b"));
}

#[test]
fn the_slower_node_on_a_cable_does_not_repeat_what_the_faster_one_sent() {
    let clock = ManualClock::default();
    let (mut a, mut b, mut c) = three(&clock);
    b.echo = true;
    assert!(a.node.publish_nmea0183("", RMC.as_bytes()));
    step(&mut [&mut a, &mut b, &mut c], &clock, 20); // b is handed a's report (and echoes it)...
    assert!(!b.node.publish_nmea0183("", RMC.as_bytes())); // ...before its own instrument input
    step(&mut [&mut a, &mut b, &mut c], &clock, 20);
    assert_eq!(c.sentences.len(), 1);
    assert!(a.sentences.is_empty());
}

#[test]
fn an_unchanged_value_is_passed_on_again_after_the_window() {
    let clock = ManualClock::default();
    let (mut a, mut b, mut c) = three(&clock);
    let hdt = b"$HCHDT,90.0,T*00";
    assert!(a.node.publish_nmea0183("", hdt));
    step(&mut [&mut a, &mut b, &mut c], &clock, 100);
    assert!(!a.node.publish_nmea0183("", hdt)); // 10 Hz, same value
    step(&mut [&mut a, &mut b, &mut c], &clock, 500);
    assert!(a.node.publish_nmea0183("", hdt));
    step(&mut [&mut a, &mut b, &mut c], &clock, 100);
    assert_eq!(b.sentences.len(), 2);
}

#[test]
fn one_ais_message_from_two_receivers_is_one_target_report() {
    let clock = ManualClock::default();
    let (mut a, mut b, mut c) = three(&clock);
    assert!(a.node.publish_nmea0183("", b"!AIVDM,1,1,,A,13u?etPv2;0n:dDPwUM1U1Cb069D,0*24"));
    step(&mut [&mut a, &mut b, &mut c], &clock, 1_500);
    // b's receiver is another make and b reports it late.
    assert!(!b.node.publish_nmea0183("", b"!BSVDM,1,1,4,A,13u?etPv2;0n:dDPwUM1U1Cb069D,0*00"));
    step(&mut [&mut a, &mut b, &mut c], &clock, 50);
    assert_eq!(c.sentences.len(), 1);
    assert_eq!(b.sentences.len(), 1);
}

#[test]
fn nmea_2000_messages_travel_with_their_addressing() {
    let clock = ManualClock::default();
    let (mut a, mut b, mut c) = three(&clock);
    b.echo = true;
    let data = [0x10, 0x27, 0x7c, 0x20, 0x80, 0xd1, 0x16, 0x0b];
    assert!(a.node.publish_nmea2000("can0", 129025, 35, 255, 2, &data));
    assert!(!a.node.publish_nmea2000("can0", 129025, 35, 255, 2, &data));
    for _ in 0..3 {
        step(&mut [&mut a, &mut b, &mut c], &clock, 50);
    }
    assert_eq!(b.n2k, vec![(129025, 35, 255, 2, data.to_vec())]);
    assert_eq!(c.n2k.len(), 1);
    assert!(a.n2k.is_empty());
    // The same reading from another device is another event.
    assert!(a.node.publish_nmea2000("can0", 129025, 36, 255, 2, &data));
}

#[test]
fn what_is_not_nmea_is_not_sent() {
    let clock = ManualClock::default();
    let (mut a, mut b, mut c) = three(&clock);
    assert!(!a.node.publish_nmea0183("", b"hello"));
    assert!(!a.node.publish_nmea0183("", b""));
    assert!(!a.node.publish_nmea0183("", format!("${}", "x".repeat(2000)).as_bytes()));
    assert!(!a.node.publish_nmea2000("", 129025, 1, 255, 2, &[0u8; 300]));
    step(&mut [&mut a, &mut b, &mut c], &clock, 50);
    assert!(b.sentences.is_empty() && b.n2k.is_empty());
}

#[test]
fn nmea_crosses_from_an_ip_network_to_a_field_bus() {
    let clock = ManualClock::default();
    let lan = ip("lan");
    let can = MemHub::new("n2k", Class::Bus, 221);
    let mut a = App::new("a", 1, &clock).join(&lan);
    let mut b = App::new("b", 2, &clock).join(&lan).join(&can);
    let mut c = App::new("c", 3, &clock).join(&can);
    run(&mut [&mut a, &mut b, &mut c], &clock, 500);
    a.node.publish_nmea0183("", RMC.as_bytes());
    for _ in 0..3 {
        step(&mut [&mut a, &mut b, &mut c], &clock, 50);
    }
    assert_eq!(c.sentences, vec![RMC]);
    assert_eq!(b.sentences, vec![RMC]);
}
