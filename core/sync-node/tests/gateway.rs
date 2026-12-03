//! Client applications talking to a node's gateway over real sockets on
//! this host. The node has no thread: the test polls it while it waits.
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;

use serde_json::{json, Value};
use sync_node::clock::ManualClock;
use sync_node::gateway::GatewayConfig;
use sync_node::transport::mem::MemHub;
use sync_node::transport::Class;
use sync_node::{Config, Event, Node};
use sync_proto::{Display, View, OBJ_WAYPOINT};

const VIEW: View = View { lat: 54.5, lon: 18.5, ppm: 0.004, rot: 0.0 };
const RMC: &str = "$GPRMC,120000,A,5430.000,N,01836.000,E,5.0,90.0,301126,,*1A";

struct Rig {
    clock: ManualClock,
    a: Node,
    b: Node,
    port: u16,
    /// What node a's application was asked to do.
    events: Vec<Event>,
    b_events: Vec<Event>,
}

impl Rig {
    fn new(cfg: GatewayConfig) -> Rig {
        let clock = ManualClock::default();
        let lan = MemHub::new("udp", Class::Ip, 1200);
        let node = |name: &str, id| {
            let mut node = Node::new(Config { name: name.into(), id: Some(id), ..Config::default() }, Box::new(clock.clone()));
            node.add_transport(Box::new(lan.attach()));
            node
        };
        let (mut a, b) = (node("a", 1), node("b", 2));
        let port = a.open_gateway(cfg).expect("gateway");
        let mut rig = Rig { clock, a, b, port, events: Vec::new(), b_events: Vec::new() };
        rig.pump(20);
        rig
    }

    fn pump(&mut self, rounds: usize) {
        for _ in 0..rounds {
            self.a.poll();
            self.b.poll();
            while let Some(event) = self.a.next_event() {
                if let Event::ApplyObject { guid, body, .. } = &event {
                    self.a.object_applied(guid, Some(body));
                }
                if let Event::DeleteObject { guid, .. } = &event {
                    self.a.object_applied(guid, None);
                }
                self.events.push(event);
            }
            while let Some(event) = self.b.next_event() {
                self.b_events.push(event);
            }
            self.clock.advance(50);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// One request, the whole answer: status, head, body.
    fn request(&mut self, text: &str) -> (u16, String, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.write_all(text.as_bytes()).unwrap();
        stream.set_nonblocking(true).unwrap();
        let mut answer = Vec::new();
        for _ in 0..400 {
            self.pump(1);
            let mut chunk = [0u8; 65536];
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => answer.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
        }
        let split = answer.windows(4).position(|w| w == b"\r\n\r\n").expect("an HTTP answer");
        let head = String::from_utf8(answer[..split].to_vec()).unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, head, answer[split + 4..].to_vec())
    }

    fn get(&mut self, path: &str) -> (u16, String, Vec<u8>) {
        self.request(&format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n"))
    }

    fn socket(&mut self, path: &str) -> Socket {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        write!(stream, "GET {path} HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").unwrap();
        stream.set_nonblocking(true).unwrap();
        stream.set_nodelay(true).unwrap(); // small frames must not wait for each other
        let mut socket = Socket { stream, input: Vec::new() };
        for _ in 0..200 {
            self.pump(1);
            socket.fill();
            if let Some(end) = socket.input.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8(socket.input.drain(..end + 4).collect()).unwrap();
                assert!(head.starts_with("HTTP/1.1 101"), "{head}");
                // The example of RFC 6455, section 1.3.
                assert!(head.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "{head}");
                return socket;
            }
        }
        panic!("no handshake: {}", String::from_utf8_lossy(&socket.input));
    }

    /// Everything the socket received until things went quiet.
    fn messages(&mut self, socket: &mut Socket) -> Vec<Value> {
        self.pump(6);
        socket.fill();
        let mut list = Vec::new();
        while let Some((opcode, payload)) = socket.frame() {
            if opcode == 1 {
                list.push(serde_json::from_slice(&payload).unwrap());
            }
        }
        list
    }
}

struct Socket {
    stream: TcpStream,
    input: Vec<u8>,
}

impl Socket {
    fn fill(&mut self) {
        let mut chunk = [0u8; 65536];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => self.input.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => return,
            }
        }
    }

    fn frame(&mut self) -> Option<(u8, Vec<u8>)> {
        let (first, second) = (*self.input.first()?, *self.input.get(1)?);
        assert_eq!(second & 0x80, 0, "servers do not mask");
        let (len, head) = match second {
            126 => (u16::from_be_bytes([*self.input.get(2)?, *self.input.get(3)?]) as usize, 4),
            127 => (u64::from_be_bytes(self.input.get(2..10)?.try_into().unwrap()) as usize, 10),
            len => (len as usize, 2),
        };
        if self.input.len() < head + len {
            return None;
        }
        let payload = self.input[head..head + len].to_vec();
        self.input.drain(..head + len);
        Some((first & 0x0f, payload))
    }

    fn send_frame(&mut self, first: u8, payload: &[u8]) {
        let mask = [7u8, 99, 200, 31];
        let mut frame = vec![first];
        if payload.len() < 126 {
            frame.push(0x80 | payload.len() as u8);
        } else {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().zip(mask.iter().cycle()).map(|(b, k)| b ^ k));
        self.stream.write_all(&frame).unwrap();
    }

    fn send(&mut self, message: Value) {
        self.send_frame(0x81, message.to_string().as_bytes());
    }
}

fn of_kind<'a>(messages: &'a [Value], kind: &str) -> Vec<&'a Value> {
    messages.iter().filter(|m| m["t"] == kind).collect()
}

fn controlled() -> GatewayConfig {
    GatewayConfig { control_token: "secret".into(), ..GatewayConfig::default() }
}

#[test]
fn the_page_and_the_resources_are_served() {
    let mut rig = Rig::new(GatewayConfig::default());
    let (status, head, body) = rig.get("/");
    assert_eq!(status, 200);
    assert!(head.contains("text/html"));
    assert!(String::from_utf8(body).unwrap().contains("<!doctype html>"));

    let (status, _, body) = rig.get("/api/nodes");
    assert_eq!(status, 200);
    let nodes: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(nodes["nodes"][0]["name"], "b");
    assert_eq!(nodes["nodes"][0]["paths"], json!(["udp"]));

    assert_eq!(rig.get("/nothing").0, 404);
    assert_eq!(rig.get("/tiles/none/1/0/0.png").0, 404);
    assert_eq!(rig.request("POST / HTTP/1.1\r\nHost: x\r\n\r\n").0, 405);
    assert_eq!(rig.request("nonsense\r\n\r\n").0, 400);
    assert_eq!(rig.request("GET /ws HTTP/1.1\r\nHost: x\r\n\r\n").0, 400);
    assert!(rig.a.gateway_status().starts_with(&format!("gateway on port {}, 0 clients", rig.port)));
}

#[test]
fn a_client_learns_the_state_and_then_what_changes() {
    let mut rig = Rig::new(GatewayConfig::default());
    rig.a.publish_view(VIEW);
    rig.a.scan_begin();
    rig.a.scan_object(OBJ_WAYPOINT, "wp-1", br#"{"g":"wp-1","lat":1.5,"lon":2.5,"n":"one"}"#, false);
    rig.a.scan_end();
    rig.pump(4);

    let mut socket = rig.socket("/ws");
    let first = rig.messages(&mut socket);
    assert_eq!(first[0]["t"], "hello");
    assert_eq!((&first[0]["name"], &first[0]["control"]), (&json!("a"), &json!(false)));
    assert_eq!(of_kind(&first, "nodes")[0]["nodes"][0]["name"], "b");
    assert_eq!(of_kind(&first, "view")[0]["lat"], 54.5);
    let objects = of_kind(&first, "object");
    assert_eq!(objects.len(), 1);
    assert_eq!((&objects[0]["guid"], &objects[0]["kind"], &objects[0]["body"]["n"]), (&json!("wp-1"), &json!("w"), &json!("one")));

    // This node's application moves the view; another node moves it; both
    // hear instruments; an object is deleted here.
    rig.a.publish_view(View { lat: 10.0, ..VIEW });
    rig.b.publish_view(View { lat: 20.0, ..VIEW });
    rig.b.publish_display(Display { flags: 5, category: 2 });
    assert!(rig.a.publish_nmea0183("", RMC.as_bytes()));
    assert!(rig.b.publish_nmea2000("", 129025, 7, 255, 2, &[1, 2, 3, 4, 5, 6, 7, 8]));
    rig.a.scan_begin();
    rig.a.scan_end();
    let then = rig.messages(&mut socket);
    let lats: Vec<f64> = of_kind(&then, "view").iter().map(|m| m["lat"].as_f64().unwrap()).collect();
    assert_eq!(lats, vec![10.0, 20.0]);
    assert_eq!(of_kind(&then, "display")[0]["flags"], 5);
    assert_eq!(of_kind(&then, "nmea0183"), vec![&json!({ "t": "nmea0183", "from": null, "s": RMC })]);
    assert_eq!(
        of_kind(&then, "nmea2000"),
        vec![&json!({ "t": "nmea2000", "from": "b", "pgn": 129025, "src": 7, "dst": 255, "prio": 2, "data": "0102030405060708" })]
    );
    let gone = of_kind(&then, "object");
    assert_eq!((&gone[0]["guid"], &gone[0]["deleted"]), (&json!("wp-1"), &json!(true)));
    assert!(rig.a.gateway_status().contains(", 1 clients"));
}

#[test]
fn a_client_with_the_control_token_changes_things_everywhere() {
    let mut rig = Rig::new(controlled());
    let mut socket = rig.socket("/ws?token=secret");
    let mut watcher = rig.socket("/ws");
    let hello = rig.messages(&mut socket);
    assert_eq!(hello[0]["control"], true);
    rig.messages(&mut watcher);
    rig.events.clear();
    rig.b_events.clear();

    socket.send(json!({ "t": "view", "lat": -33.5, "lon": 151.25, "ppm": 0.01 }));
    socket.send(json!({ "t": "display", "flags": 3, "category": 1 }));
    socket.send(json!({ "t": "object", "kind": "w", "guid": "wp-9", "body": { "g": "wp-9", "lat": 3.0, "lon": 4.0, "n": "nine" } }));
    rig.pump(10);
    let view = View { lat: -33.5, lon: 151.25, ppm: 0.01, rot: 0.0 };
    for events in [&rig.events, &rig.b_events] {
        assert!(events.contains(&Event::View(view)), "{events:?}");
        assert!(events.contains(&Event::Display(Display { flags: 3, category: 1 })));
        assert!(events.iter().any(|e| matches!(e, Event::ApplyObject { guid, kind: OBJ_WAYPOINT, .. } if guid == "wp-9")), "{events:?}");
    }
    // The other client sees the result.
    let seen = rig.messages(&mut watcher);
    assert_eq!(of_kind(&seen, "view")[0]["lat"], -33.5);
    assert_eq!(of_kind(&seen, "object")[0]["body"]["n"], "nine");

    socket.send(json!({ "t": "object", "kind": "w", "guid": "wp-9", "deleted": true }));
    rig.pump(10);
    assert!(rig.events.iter().any(|e| matches!(e, Event::DeleteObject { guid, .. } if guid == "wp-9")));
    assert_eq!(of_kind(&rig.messages(&mut watcher), "object")[0]["deleted"], true);
}

#[test]
fn without_the_control_token_a_client_only_watches() {
    for path in ["/ws", "/ws?token=wrong"] {
        let mut rig = Rig::new(controlled());
        let mut socket = rig.socket(path);
        assert_eq!(rig.messages(&mut socket)[0]["control"], false);
        rig.events.clear();
        socket.send(json!({ "t": "view", "lat": 1.0, "lon": 1.0, "ppm": 0.01 }));
        socket.send(json!({ "t": "object", "kind": "w", "guid": "x", "body": { "g": "x" } }));
        rig.pump(10);
        assert!(rig.events.is_empty() && rig.b_events.is_empty());
    }
    // No control token configured: nobody controls, whatever they present.
    let mut rig = Rig::new(GatewayConfig::default());
    let mut socket = rig.socket("/ws?token=");
    assert_eq!(rig.messages(&mut socket)[0]["control"], false);
}

#[test]
fn a_read_token_keeps_strangers_out() {
    let mut rig = Rig::new(GatewayConfig { read_token: "look".into(), control_token: "secret".into(), ..GatewayConfig::default() });
    assert_eq!(rig.get("/").0, 401);
    assert_eq!(rig.get("/api/nodes?token=nope").0, 401);
    assert_eq!(rig.request("GET /ws HTTP/1.1\r\nUpgrade: websocket\r\nSec-WebSocket-Key: x\r\n\r\n").0, 401);
    assert_eq!(rig.get("/?token=look").0, 200);
    assert_eq!(rig.request("GET /api/nodes HTTP/1.1\r\nAuthorization: Bearer look\r\n\r\n").0, 200);
    let mut socket = rig.socket("/ws?token=look");
    assert_eq!(rig.messages(&mut socket)[0]["control"], false);
    let mut socket = rig.socket("/ws?token=secret");
    assert_eq!(rig.messages(&mut socket)[0]["control"], true);
}

#[test]
fn a_client_gets_only_the_kinds_it_asked_for() {
    let mut rig = Rig::new(GatewayConfig::default());
    let mut socket = rig.socket("/ws");
    rig.messages(&mut socket);
    let mut other = rig.socket("/ws");
    rig.messages(&mut other);
    socket.send(json!({ "t": "subscribe", "kinds": ["view"] }));
    rig.pump(4);
    rig.a.publish_view(VIEW);
    rig.a.publish_nmea0183("", RMC.as_bytes());
    rig.clock.advance(6_000);
    let kinds = |list: Vec<Value>| list.iter().map(|m| m["t"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(kinds(rig.messages(&mut socket)), vec!["view"]);
    assert_eq!(kinds(rig.messages(&mut other)), vec!["view", "nmea0183", "nodes"]);
}

#[test]
fn bad_input_on_the_socket_does_no_harm() {
    let mut rig = Rig::new(controlled());
    let mut socket = rig.socket("/ws?token=secret");
    rig.messages(&mut socket);
    rig.events.clear();
    for text in ["not json", "{}", r#"{"t":"view","lat":"x"}"#, r#"{"t":"view","lat":95,"lon":0,"ppm":1}"#, r#"{"t":"view","lat":1,"lon":0,"ppm":0}"#,
        r#"{"t":"object","kind":"q","guid":"g","body":{}}"#, r#"{"t":"object","kind":"w","guid":"","body":{}}"#, r#"{"t":"object","kind":"w","guid":"g","body":"text"}"#] {
        socket.send_frame(0x81, text.as_bytes());
    }
    // A message in two fragments, a ping in between.
    let text = json!({ "t": "view", "lat": 5.0, "lon": 6.0, "ppm": 0.02 }).to_string();
    socket.send_frame(0x01, &text.as_bytes()[..10]);
    socket.send_frame(0x89, b"hi");
    socket.send_frame(0x80, &text.as_bytes()[10..]);
    rig.pump(10);
    assert_eq!(rig.events, vec![Event::View(View { lat: 5.0, lon: 6.0, ppm: 0.02, rot: 0.0 })]);
    socket.fill();
    let mut pong = false;
    while let Some((opcode, payload)) = socket.frame() {
        pong |= opcode == 0xA && payload == b"hi";
    }
    assert!(pong);

    // An unmasked frame is a protocol error: the connection goes.
    socket.stream.write_all(&[0x81, 2, b'h', b'i']).unwrap();
    rig.pump(10);
    assert!(rig.a.gateway_status().contains(", 0 clients"));
}

fn chart(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("Test Chart 1.mbtiles");
    let _ = std::fs::remove_file(&path);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE metadata (name TEXT, value TEXT);
         CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data BLOB);
         INSERT INTO metadata VALUES ('name', 'Zatoka'), ('format', 'png'), ('bounds', '18.0,54.0,19.5,55.0');",
    )
    .unwrap();
    // z 3: column 4, row 5 counted from the south = y 2 from the north.
    db.execute("INSERT INTO tiles VALUES (3, 4, 5, ?1)", [&b"\x89PNG tile-3-4-2"[..]]).unwrap();
    db.execute("INSERT INTO tiles VALUES (5, 17, 21, ?1)", [&b"\xff\xd8 jpeg"[..]]).unwrap();
    path
}

#[test]
fn chart_tiles_come_out_of_mbtiles_files() {
    let dir = std::env::temp_dir().join(format!("sync-gateway-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = chart(&dir);
    let missing = dir.join("missing.mbtiles");
    let mut rig = Rig::new(GatewayConfig { tiles: vec![path, missing], ..GatewayConfig::default() });

    let (status, _, body) = rig.get("/tiles");
    assert_eq!(status, 200);
    let index: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        index,
        json!([{ "name": "Test_Chart_1", "title": "Zatoka", "format": "png", "minzoom": 3, "maxzoom": 5, "bounds": [18.0, 54.0, 19.5, 55.0] }])
    );
    let (status, head, body) = rig.get("/tiles/Test_Chart_1/3/4/2.png");
    assert_eq!((status, &body[..]), (200, &b"\x89PNG tile-3-4-2"[..]));
    assert!(head.contains("image/png") && head.contains("max-age"));
    let (status, head, _) = rig.get("/tiles/Test_Chart_1/5/17/10");
    assert_eq!(status, 200);
    assert!(head.contains("image/jpeg"));
    for path in ["/tiles/Test_Chart_1/3/4/5.png", "/tiles/Test_Chart_1/3/4", "/tiles/Test_Chart_1/3/4/2/1", "/tiles/Test_Chart_1/40/0/0", "/tiles/Test_Chart_1/3/9/99", "/tiles/../3/4/2"] {
        assert_eq!(rig.get(path).0, 404, "{path}");
    }
    let mut socket = rig.socket("/ws");
    assert_eq!(rig.messages(&mut socket)[0]["charts"][0]["name"], "Test_Chart_1");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn charts_can_be_replaced_while_clients_are_connected() {
    let dir = std::env::temp_dir().join(format!("sync-gateway-test2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = chart(&dir);
    let mut rig = Rig::new(GatewayConfig::default());
    let mut socket = rig.socket("/ws");
    assert_eq!(rig.messages(&mut socket)[0]["charts"], json!([]));
    assert_eq!(rig.get("/tiles/Test_Chart_1/3/4/2.png").0, 404);

    rig.a.gateway_charts(&[path]);
    let told = rig.messages(&mut socket);
    assert_eq!(of_kind(&told, "charts")[0]["charts"][0]["title"], "Zatoka");
    assert_eq!(rig.get("/tiles/Test_Chart_1/3/4/2.png").0, 200);
    rig.a.gateway_charts(&[]);
    assert_eq!(rig.get("/tiles/Test_Chart_1/3/4/2.png").0, 404);
    std::fs::remove_dir_all(&dir).unwrap();
}
