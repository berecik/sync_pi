//! zgate NAME [--secs N] [--hz N] [--quiet] [--file CONFIG.json5] [--cfg KEY=JSON5]...
//!
//! Opens a Zenoh session with the given config overrides, publishes
//! "gate/NAME" at --hz, subscribes to "gate/**" and prints:
//!   - the first message from every other node, then one line per --secs/…;
//!   - GAP lines when a node's stream pauses for more than 3 intervals;
//!   - every 5 s: who it is connected to.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zenoh::{Config, Wait};

fn now() -> String {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("{:02}:{:02}.{:03}", (d.as_secs() / 60) % 60, d.as_secs() % 60, d.subsec_millis())
}

fn main() {
    let mut args = std::env::args().skip(1);
    let name = args.next().expect("node name");
    let (mut secs, mut hz, mut quiet) = (20u64, 1u64, false);
    let mut config = Config::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--secs" => secs = args.next().unwrap().parse().unwrap(),
            "--hz" => hz = args.next().unwrap().parse().unwrap(),
            "--quiet" => quiet = true,
            "--file" => config = Config::from_file(args.next().unwrap()).expect("config file"),
            "--cfg" => {
                let kv = args.next().unwrap();
                let (key, value) = kv.split_once('=').expect("KEY=JSON5");
                config.insert_json5(key, value).unwrap_or_else(|e| panic!("{key}: {e}"));
            }
            other => panic!("unknown argument {other}"),
        }
    }
    let period = Duration::from_millis(1000 / hz.max(1));

    let session = zenoh::open(config).wait().expect("open");
    println!("{} [{name}] id {}", now(), session.zid());

    // name -> (last seen, messages, last seq)
    let seen: Arc<Mutex<HashMap<String, (Instant, u64, u64)>>> = Arc::default();
    let (me, seen_cb) = (name.clone(), seen.clone());
    let _sub = session
        .declare_subscriber("gate/**")
        .callback(move |sample| {
            let from = sample.key_expr().as_str().trim_start_matches("gate/").to_string();
            if from == me {
                return;
            }
            let seq: u64 = String::from_utf8_lossy(&sample.payload().to_bytes()).parse().unwrap_or(0);
            let mut seen = seen_cb.lock().unwrap();
            let at = Instant::now();
            match seen.get_mut(&from) {
                None => {
                    println!("{} [{me}] first from {from} (seq {seq})", now());
                    seen.insert(from, (at, 1, seq));
                }
                Some(entry) => {
                    let gap = at.duration_since(entry.0);
                    if gap > period * 3 {
                        println!(
                            "{} [{me}] GAP from {from}: {} ms, lost {}",
                            now(),
                            gap.as_millis(),
                            seq.saturating_sub(entry.2 + 1)
                        );
                    }
                    *entry = (at, entry.1 + 1, seq);
                }
            }
        })
        .wait()
        .expect("subscribe");

    let start = Instant::now();
    let mut seq = 0u64;
    let mut report = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        seq += 1;
        let _ = session.put(format!("gate/{name}"), seq.to_string()).wait();
        if !quiet && report.elapsed() >= Duration::from_secs(5) {
            report = Instant::now();
            let info = session.info();
            let peers: Vec<String> = info.peers_zid().wait().map(|z| z.to_string()[..6].to_string()).collect();
            let routers: Vec<String> = info.routers_zid().wait().map(|z| z.to_string()[..6].to_string()).collect();
            let seen = seen.lock().unwrap();
            let mut heard: Vec<String> = seen
                .iter()
                .map(|(n, e)| format!("{n}:{}{}", e.1, if e.0.elapsed() > period * 3 { "(stale)" } else { "" }))
                .collect();
            heard.sort();
            println!("{} [{name}] links peers={peers:?} routers={routers:?} heard={heard:?}", now());
        }
        std::thread::sleep(period);
    }
    let seen = seen.lock().unwrap();
    let mut total: Vec<String> = seen.iter().map(|(n, e)| format!("{n}:{}", e.1)).collect();
    total.sort();
    println!("{} [{name}] END sent={seq} received={total:?}", now());
    drop(seen);
    session.close().wait().ok();
}
