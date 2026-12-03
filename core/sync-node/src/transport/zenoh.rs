//! Zenoh as the transport that crosses networks.
//!
//! Every node is a Zenoh router that connects to whatever it discovers
//! (multicast scouting in a LAN, gossip elsewhere), so messages are routed
//! between nodes that are not directly connected. Between two nodes Zenoh
//! uses one link at a time and needs several seconds to notice a dead one;
//! the UDP multicast transport covers that gap.
use std::sync::mpsc::{channel, Receiver};

use zenoh::{Config, Session, Wait};

use sync_proto::{Header, HEADER_LEN};

use super::{Class, Message, Transport};

#[derive(Debug, Clone)]
pub struct ZenohConfig {
    /// Nodes with different namespaces do not see each other's data.
    pub namespace: String,
    /// Addresses to connect to where discovery cannot reach (a VPN), e.g.
    /// `tcp/192.0.2.10:7447`.
    pub connect: Vec<String>,
    /// Fixed TCP port to listen on; needed only by a node that others name in
    /// `connect`.
    pub listen_port: Option<u16>,
    /// Restrict multicast discovery to this interface.
    pub interface: Option<String>,
    pub multicast: bool,
}

impl Default for ZenohConfig {
    fn default() -> Self {
        ZenohConfig { namespace: "default".into(), connect: Vec::new(), listen_port: None, interface: None, multicast: true }
    }
}

pub struct ZenohTransport {
    session: Session,
    prefix: String,
    incoming: Receiver<Vec<u8>>,
    _subscriber: zenoh::pubsub::Subscriber<()>,
    description: String,
}

fn json_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|item| format!("{item:?}")).collect();
    format!("[{}]", quoted.join(","))
}

impl ZenohTransport {
    pub fn open(cfg: ZenohConfig) -> Result<ZenohTransport, String> {
        let mut config = Config::default();
        let mut set = |key: &str, value: &str| config.insert_json5(key, value).map_err(|e| format!("{key}: {e}"));
        set("mode", "\"router\"")?;
        let listen = format!("tcp/[::]:{}", cfg.listen_port.unwrap_or(0));
        set("listen/endpoints", &json_list(&[listen]))?;
        if !cfg.connect.is_empty() {
            set("connect/endpoints", &json_list(&cfg.connect))?;
        }
        set("scouting/multicast/enabled", if cfg.multicast { "true" } else { "false" })?;
        if let Some(interface) = &cfg.interface {
            set("scouting/multicast/interface", &format!("{interface:?}"))?;
        }
        // Routers do not look for each other by default; here they must.
        set("scouting/multicast/autoconnect", "{ router: [\"router\", \"peer\"] }")?;
        set("scouting/gossip/multihop", "true")?;
        set("scouting/gossip/autoconnect", "{ router: [\"router\", \"peer\"] }")?;
        // Notice a dead link in seconds, not tens of seconds.
        set("transport/link/tx/lease", "2000")?;
        set("transport/unicast/open_timeout", "2000")?;
        set("transport/unicast/accept_timeout", "2000")?;

        let session = zenoh::open(config).wait().map_err(|e| e.to_string())?;
        let prefix = format!("osy2/{}", cfg.namespace);
        let (sender, incoming) = channel();
        let subscriber = session
            .declare_subscriber(format!("{prefix}/**"))
            .callback(move |sample| {
                // Called on a Zenoh thread: only hand the bytes over.
                let _ = sender.send(sample.payload().to_bytes().into_owned());
            })
            .wait()
            .map_err(|e| e.to_string())?;
        let description = format!(
            "zenoh {} namespace {}{}",
            session.zid(),
            cfg.namespace,
            if cfg.connect.is_empty() { String::new() } else { format!(" connect {}", cfg.connect.join(",")) }
        );
        Ok(ZenohTransport { session, prefix, incoming, _subscriber: subscriber, description })
    }
}

impl Transport for ZenohTransport {
    fn name(&self) -> &str {
        "zenoh"
    }

    fn class(&self) -> Class {
        Class::Ip
    }

    fn send(&mut self, message: &Message) {
        // Zenoh fragments by itself: one frame per message.
        let mut frame = vec![0u8; HEADER_LEN + message.payload.len()];
        let header = Header { index: 0, count: 1, ..message.header };
        if header.encode(&mut frame).is_err() {
            return;
        }
        frame[HEADER_LEN..].copy_from_slice(&message.payload);
        let key = format!("{}/{}/{:016x}", self.prefix, header.kind, header.origin);
        let _ = self.session.put(key, frame).wait();
    }

    fn poll(&mut self, _now_ms: u64, out: &mut Vec<Message>) {
        while let Ok(frame) = self.incoming.try_recv() {
            if let Ok((header, payload)) = Header::decode(&frame) {
                if header.count == 1 {
                    out.push(Message { header, payload: payload.to_vec() });
                }
            }
        }
    }

    fn describe(&self) -> String {
        self.description.clone()
    }
}

impl Drop for ZenohTransport {
    fn drop(&mut self) {
        // Zenoh keeps threads; an open session must not outlive its owner.
        let _ = self.session.close().wait();
    }
}
