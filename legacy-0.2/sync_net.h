// Transport for sync_pi. A message leaves on every enabled link at once and
// is de-duplicated by (sender id, message id) on arrival, so parallel paths
// add resilience instead of duplicates:
//
//  - multicast on each selected IPv4 interface (same host, LAN, USB4 link...)
//  - unicast to configured peers and to nodes found by discovery, for links
//    without multicast (VPN)
//  - NMEA 2000, through a sender hook supplied by the plugin
//
// A node with forwarding enabled passes complete messages on to its other
// links, joining networks that cannot hear each other directly.
//
// Discovery: every node sends a "node" beacon naming its addresses and the
// nodes it knows (gossip). Nodes not heard by multicast are probed by unicast
// at their advertised addresses; whoever answers becomes a unicast link.
#pragma once

#include <cstdint>
#include <deque>
#include <functional>
#include <map>
#include <string>
#include <tuple>
#include <utility>
#include <vector>

#include <netinet/in.h>

struct SyncNetConfig {
  std::string group = "239.192.77.67";
  int port = 27672;
  std::vector<std::string> peers;   // static unicast peers, "host[:port]"
  bool all_ifaces = true;           // multicast on every interface
  std::vector<std::string> ifaces;  // interface names used otherwise
  bool forward = true;              // pass messages on between links
  bool discover = true;             // probe nodes learned by gossip / mDNS
  std::string name;                 // shown in the other nodes' lists
  std::string version;
  int n2k_rate = 400;               // NMEA 2000 budget, bytes per second
};

struct SyncIface {
  std::string name;
  std::string addr;
};

struct SyncNode {
  uint64_t id = 0;
  std::string name;
  std::string version;
  std::string paths;  // how it is reached, e.g. "en0, unicast 10.0.0.2"
  int age_s = 0;      // seconds since last heard
};

class SyncNet {
public:
  using Handler =
      std::function<void(uint64_t sender, const std::string& payload)>;
  /** Puts one packet on the NMEA 2000 bus; false when there is no bus. */
  using N2kSender = std::function<bool(const std::string& packet)>;

  /** Largest packet handed to the N2kSender. */
  static constexpr size_t kN2kPacket = 221;

  SyncNet();
  ~SyncNet();

  bool Open(const SyncNetConfig& config, std::string* error);
  void Close();
  bool IsOpen() const { return m_fd >= 0; }

  uint64_t Id() const { return m_id; }

  /** Send one message to all other instances. */
  void Send(const std::string& payload);

  /**
   * Receive everything pending, call handler once per complete message and
   * do the periodic work (beacons, probes, NMEA 2000 queue).
   */
  void Poll(const Handler& handler);

  /** Enable (or, with an empty function, disable) the NMEA 2000 link. */
  void SetN2kSender(N2kSender sender);
  /** A packet received from the NMEA 2000 bus. */
  void ReceiveN2k(const std::string& packet);

  /** A node found by other means (mDNS): probe it like a gossiped one. */
  void AddCandidate(uint64_t id, const std::string& name,
                    const std::string& addr, int port);

  /** Nodes heard recently, for the preferences dialog. */
  std::vector<SyncNode> Nodes() const;
  /** Addresses of the interfaces in use. */
  std::vector<in_addr> LocalAddrs() const;
  /** One-line summary of the links in use, for the log. */
  std::string Describe() const;

  /** IPv4 interfaces of this host that are up. */
  static std::vector<SyncIface> ListInterfaces();

private:
  struct Link {  // where a packet came from / must not be sent back to
    char kind = 0;  // 0 local, 'm' multicast, 'u' unicast, 'n' NMEA 2000
    uint32_t addr = 0;  // interface address ('m') or peer address ('u')
    uint16_t port = 0;
    bool operator==(const Link& o) const {
      return kind == o.kind && addr == o.addr && port == o.port;
    }
  };
  struct Iface {
    std::string name;
    in_addr addr{}, mask{};
    bool selected = false;
    bool joined = false;
  };
  struct Peer {
    sockaddr_in addr{};
    bool fixed = false;  // from the configuration
    uint64_t node = 0;   // who answered there
    int64_t heard = 0;   // last packet received straight from it
  };
  struct Node {
    std::string name, version;
    int port = 0;
    std::vector<uint32_t> addrs;  // advertised, network byte order
    int64_t seen = 0;      // any packet of its
    int64_t known = 0;     // last mention by gossip / mDNS
    int64_t mc_seen = 0;   // straight by multicast
    uint32_t mc_iface = 0;
    int64_t uc_seen = 0;   // straight by unicast
    uint32_t uc_addr = 0;
    int64_t n2k_seen = 0;  // straight by NMEA 2000
    int64_t via_seen = 0;  // through a forwarding node
    int via_hops = 0;
  };
  struct Partial {
    std::vector<std::string> chunks;
    std::vector<bool> have;
    int64_t stamp = 0;
  };
  struct N2kItem {
    uint64_t sender = 0;
    uint32_t msgid = 0;
    int hops = 0;
    std::string type;
    std::string payload;
  };
  typedef std::pair<uint64_t, uint32_t> MsgKey;

  void RefreshInterfaces(bool force);
  const Iface* IfaceFor(uint32_t addr) const;
  uint32_t LinkAddr(const Iface& iface) const;
  bool IsOwnAddr(uint32_t addr) const;
  bool UnicastAllowed(uint32_t addr) const;
  bool DirectByMulticast(const Node& node, int64_t now) const;

  void OnPacket(const unsigned char* buf, size_t size, const Link& from);
  void Touch(uint64_t sender, const Link& from, int hops, int64_t now,
             bool fresh);
  void HandleBeacon(uint64_t sender, const std::string& payload);
  void Transmit(uint64_t sender, uint32_t msgid, const std::string& payload,
                int hops, const Link& except, bool n2k);
  void SendBeacon(bool n2k);
  void QueueN2k(N2kItem item);
  void DrainN2k(int64_t now);
  void Expire(int64_t now);

  SyncNetConfig m_cfg;
  int m_fd = -1;
  uint64_t m_id = 0;
  uint32_t m_seq = 0;
  sockaddr_in m_group{};
  std::vector<Iface> m_ifaces;
  std::vector<Peer> m_peers;
  std::map<uint64_t, Node> m_nodes;
  int64_t m_iface_stamp = 0;
  int64_t m_beacon_stamp = 0;
  int m_beacons = 0;

  std::map<std::tuple<uint64_t, uint32_t, size_t>, Partial> m_partial;
  std::map<MsgKey, int64_t> m_done;
  std::deque<std::pair<uint64_t, std::string>> m_inbox;

  N2kSender m_n2k_sender;
  std::deque<N2kItem> m_n2k_queue;
  std::deque<std::string> m_n2k_packets;  // rest of the message being sent
  size_t m_n2k_queued = 0;
  double m_n2k_budget = 0;
  int64_t m_n2k_stamp = 0;
};
