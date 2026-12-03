#include "sync_net.h"

#include <algorithm>
#include <cerrno>
#include <chrono>
#include <cstdlib>
#include <cstring>
#include <random>
#include <set>

#include <arpa/inet.h>
#include <fcntl.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <netdb.h>
#include <sys/socket.h>
#include <unistd.h>

#include <rapidjson/document.h>
#include <rapidjson/stringbuffer.h>
#include <rapidjson/writer.h>

namespace {

// Packet: magic(4) flags(1) sender(8) msgid(4) index(2) count(2) payload
// flags: bit 0 = sent by unicast, bits 1-4 = number of forwarding nodes passed
const char kMagic[4] = {'O', 'S', 'Y', '1'};
const size_t kHeader = 21;
const size_t kChunk = 1200;
const uint8_t kFlagUnicast = 1;
const int kMaxHops = 6;

const int64_t kBeaconMs = 5000;
const int64_t kDirectMs = 12000;   // a direct path is alive this long
const int64_t kN2kDirectMs = 70000;  // beacons are rarer on NMEA 2000
const int64_t kPeerMs = 20000;     // a discovered unicast peer is kept this long
const int64_t kAliveMs = 60000;    // a node is listed this long
const int64_t kForgetMs = 180000;
const size_t kMaxProbeAddrs = 8;
const size_t kMaxGossip = 24;
const size_t kMaxPeers = 64;
const size_t kN2kQueueBytes = 48 * 1024;

int64_t NowMs() {
  using namespace std::chrono;
  return duration_cast<milliseconds>(steady_clock::now().time_since_epoch())
      .count();
}

void Put(std::string& s, uint64_t v, int bytes) {
  for (int i = bytes - 1; i >= 0; i--) s.push_back(char((v >> (8 * i)) & 0xff));
}

uint64_t Get(const unsigned char* p, int bytes) {
  uint64_t v = 0;
  for (int i = 0; i < bytes; i++) v = (v << 8) | p[i];
  return v;
}

std::vector<std::string> BuildPackets(uint64_t sender, uint32_t msgid,
                                      const std::string& payload,
                                      uint8_t flags, size_t chunk) {
  std::vector<std::string> packets;
  size_t count = payload.empty() ? 1 : (payload.size() + chunk - 1) / chunk;
  if (count > 0xffff) return packets;  // not a sane message
  for (size_t i = 0; i < count; i++) {
    std::string packet(kMagic, 4);
    packet.push_back(char(flags));
    Put(packet, sender, 8);
    Put(packet, msgid, 4);
    Put(packet, i, 2);
    Put(packet, count, 2);
    packet.append(payload, i * chunk, chunk);
    packets.push_back(packet);
  }
  return packets;
}

// Every message of this plugin starts with {"t":"<type>"
std::string TypeOf(const std::string& payload) {
  static const char kPrefix[] = "{\"t\":\"";
  const size_t len = sizeof kPrefix - 1;
  if (payload.compare(0, len, kPrefix) != 0) return std::string();
  size_t end = payload.find('"', len);
  return end == std::string::npos ? std::string()
                                  : payload.substr(len, end - len);
}

bool IsLoopback(uint32_t addr) { return (ntohl(addr) >> 24) == 127; }

std::string AddrText(uint32_t addr) {
  char buf[INET_ADDRSTRLEN] = "";
  in_addr in;
  in.s_addr = addr;
  inet_ntop(AF_INET, &in, buf, sizeof buf);
  return buf;
}

std::string Hex(uint64_t v) {
  char buf[20];
  snprintf(buf, sizeof buf, "%016llx", (unsigned long long)v);
  return buf;
}

}  // namespace

SyncNet::SyncNet() {
  std::random_device rd;
  m_id = (uint64_t(rd()) << 32) ^ rd() ^ uint64_t(getpid());
  if (!m_id) m_id = 1;
}

SyncNet::~SyncNet() { Close(); }

bool SyncNet::Open(const SyncNetConfig& config, std::string* error) {
  Close();
  m_cfg = config;
  auto fail = [&](const char* what) {
    if (error) *error = std::string(what) + ": " + strerror(errno);
    Close();
    return false;
  };

  memset(&m_group, 0, sizeof m_group);
  m_group.sin_family = AF_INET;
  m_group.sin_port = htons(m_cfg.port);
  if (inet_pton(AF_INET, m_cfg.group.c_str(), &m_group.sin_addr) != 1) {
    if (error) *error = "bad multicast group " + m_cfg.group;
    return false;
  }

  m_fd = socket(AF_INET, SOCK_DGRAM, 0);
  if (m_fd < 0) return fail("socket");
  int one = 1;
  setsockopt(m_fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
#ifdef SO_REUSEPORT
  setsockopt(m_fd, SOL_SOCKET, SO_REUSEPORT, &one, sizeof one);
#endif
  sockaddr_in local{};
  local.sin_family = AF_INET;
  local.sin_port = htons(m_cfg.port);
  local.sin_addr.s_addr = htonl(INADDR_ANY);
  if (bind(m_fd, (sockaddr*)&local, sizeof local) < 0) return fail("bind");
  fcntl(m_fd, F_SETFL, fcntl(m_fd, F_GETFL, 0) | O_NONBLOCK);
  int rcvbuf = 4 << 20;
  setsockopt(m_fd, SOL_SOCKET, SO_RCVBUF, &rcvbuf, sizeof rcvbuf);
  unsigned char loop = 1, ttl = 2;
  setsockopt(m_fd, IPPROTO_IP, IP_MULTICAST_LOOP, &loop, sizeof loop);
  setsockopt(m_fd, IPPROTO_IP, IP_MULTICAST_TTL, &ttl, sizeof ttl);

  for (const auto& peer : m_cfg.peers) {
    std::string host = peer, service = std::to_string(m_cfg.port);
    auto colon = peer.rfind(':');
    if (colon != std::string::npos) {
      host = peer.substr(0, colon);
      service = peer.substr(colon + 1);
    }
    if (host.empty()) continue;
    addrinfo hints{}, *res = nullptr;
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_DGRAM;
    if (getaddrinfo(host.c_str(), service.c_str(), &hints, &res) == 0 && res) {
      Peer entry;
      entry.addr = *(sockaddr_in*)res->ai_addr;
      entry.fixed = true;
      m_peers.push_back(entry);
      freeaddrinfo(res);
    }
  }

  RefreshInterfaces(true);
  return true;
}

void SyncNet::Close() {
  if (m_fd >= 0) close(m_fd);
  m_fd = -1;
  m_ifaces.clear();
  m_peers.clear();
  m_nodes.clear();
  m_partial.clear();
  m_done.clear();
  m_inbox.clear();
  m_n2k_queue.clear();
  m_n2k_packets.clear();
  m_n2k_queued = 0;
  m_iface_stamp = m_beacon_stamp = 0;
  m_beacons = 0;
}

// --------------------------------------------------------------- interfaces

std::vector<SyncIface> SyncNet::ListInterfaces() {
  std::vector<SyncIface> result;
  ifaddrs* list = nullptr;
  if (getifaddrs(&list) != 0) return result;
  for (ifaddrs* it = list; it; it = it->ifa_next) {
    if (!it->ifa_addr || it->ifa_addr->sa_family != AF_INET) continue;
    if (!(it->ifa_flags & IFF_UP)) continue;
    SyncIface iface;
    iface.name = it->ifa_name;
    iface.addr = AddrText(((sockaddr_in*)it->ifa_addr)->sin_addr.s_addr);
    result.push_back(iface);
  }
  freeifaddrs(list);
  return result;
}

void SyncNet::RefreshInterfaces(bool force) {
  int64_t now = NowMs();
  if (!force && now - m_iface_stamp < 10000) return;
  m_iface_stamp = now;

  std::vector<Iface> found;
  ifaddrs* list = nullptr;
  if (getifaddrs(&list) == 0) {
    for (ifaddrs* it = list; it; it = it->ifa_next) {
      if (!it->ifa_addr || it->ifa_addr->sa_family != AF_INET) continue;
      if (!(it->ifa_flags & IFF_UP)) continue;
      Iface iface;
      iface.name = it->ifa_name;
      iface.addr = ((sockaddr_in*)it->ifa_addr)->sin_addr;
      iface.mask.s_addr = it->ifa_netmask
                              ? ((sockaddr_in*)it->ifa_netmask)->sin_addr.s_addr
                              : 0xffffffffu;
      iface.selected =
          m_cfg.all_ifaces ||
          std::find(m_cfg.ifaces.begin(), m_cfg.ifaces.end(), iface.name) !=
              m_cfg.ifaces.end();
      for (const auto& old : m_ifaces)
        if (old.name == iface.name && old.addr.s_addr == iface.addr.s_addr)
          iface.joined = old.joined;
      found.push_back(iface);
    }
    freeifaddrs(list);
  }
  for (auto& iface : found) {
    if (!iface.selected || iface.joined) continue;
    ip_mreq mreq{};
    mreq.imr_multiaddr = m_group.sin_addr;
    mreq.imr_interface = iface.addr;
    // EADDRINUSE: already joined through another name of the same address.
    iface.joined = setsockopt(m_fd, IPPROTO_IP, IP_ADD_MEMBERSHIP, &mreq,
                              sizeof mreq) == 0 ||
                   errno == EADDRINUSE;
  }
  m_ifaces = found;
}

// The interface a source address belongs to: prefer one that is in use,
// then the most specific network.
const SyncNet::Iface* SyncNet::IfaceFor(uint32_t addr) const {
  const Iface* best = nullptr;
  for (const auto& iface : m_ifaces) {
    uint32_t mask = iface.mask.s_addr;
    if ((addr & mask) != (iface.addr.s_addr & mask)) continue;
    if (!best || (iface.selected && !best->selected) ||
        (iface.selected == best->selected &&
         ntohl(mask) > ntohl(best->mask.s_addr)))
      best = &iface;
  }
  return best;
}

// An interface with several addresses is still one link: name it by the
// first of them.
uint32_t SyncNet::LinkAddr(const Iface& iface) const {
  for (const auto& other : m_ifaces)
    if (other.name == iface.name) return other.addr.s_addr;
  return iface.addr.s_addr;
}

bool SyncNet::IsOwnAddr(uint32_t addr) const {
  for (const auto& iface : m_ifaces)
    if (iface.addr.s_addr == addr) return true;
  return false;
}

// Unicast follows the routing table; keep it off the networks the user
// excluded. Addresses on no local network (routed, VPN) are allowed, and so
// is a peer the user configured by hand.
bool SyncNet::UnicastAllowed(uint32_t addr) const {
  if (m_cfg.all_ifaces) return true;
  for (const auto& peer : m_peers)
    if (peer.fixed && peer.addr.sin_addr.s_addr == addr) return true;
  const Iface* iface = IfaceFor(addr);
  return !iface || iface->selected;
}

bool SyncNet::DirectByMulticast(const Node& node, int64_t now) const {
  return node.mc_seen && now - node.mc_seen < kDirectMs;
}

std::vector<in_addr> SyncNet::LocalAddrs() const {
  std::vector<in_addr> addrs;
  for (const auto& iface : m_ifaces) {
    if (!iface.selected) continue;
    bool known = false;
    for (const auto& a : addrs) known |= a.s_addr == iface.addr.s_addr;
    if (!known) addrs.push_back(iface.addr);
  }
  return addrs;
}

std::string SyncNet::Describe() const {
  std::string text = "multicast on";
  size_t used = 0;
  for (const auto& iface : m_ifaces) {
    if (!iface.selected) continue;
    text += (used++ ? ", " : " ") + iface.name + " " +
            AddrText(iface.addr.s_addr);
  }
  if (!used) text += " no interface";
  size_t fixed = 0;
  for (const auto& peer : m_peers) fixed += peer.fixed;
  text += "; " + std::to_string(fixed) + " configured peer(s)";
  text += m_cfg.forward ? "; forwarding" : "; not forwarding";
  if (m_cfg.discover) text += "; discovery";
  if (m_n2k_sender) text += "; NMEA 2000";
  return text;
}

// ------------------------------------------------------------------ sending

void SyncNet::Transmit(uint64_t sender, uint32_t msgid,
                       const std::string& payload, int hops,
                       const Link& except, bool n2k) {
  if (m_fd < 0) return;
  uint8_t flags = uint8_t((hops & 0x0f) << 1);
  std::vector<std::string> packets =
      BuildPackets(sender, msgid, payload, flags, kChunk);
  if (packets.empty()) return;
  int64_t now = NowMs();

  std::set<uint32_t> used;
  for (const auto& iface : m_ifaces) {
    if (!iface.selected) continue;
    in_addr link;
    link.s_addr = LinkAddr(iface);
    if (except.kind == 'm' && except.addr == link.s_addr) continue;
    if (!used.insert(link.s_addr).second) continue;
    setsockopt(m_fd, IPPROTO_IP, IP_MULTICAST_IF, &link, sizeof link);
    for (const auto& packet : packets)
      sendto(m_fd, packet.data(), packet.size(), 0, (sockaddr*)&m_group,
             sizeof m_group);
  }

  bool flagged = false;
  for (const auto& peer : m_peers) {
    uint32_t addr = peer.addr.sin_addr.s_addr;
    if (except.kind == 'u' && except.addr == addr &&
        except.port == peer.addr.sin_port)
      continue;
    if (!peer.fixed) {
      if (now - peer.heard > kPeerMs || !UnicastAllowed(addr)) continue;
      // Multicast reaches it already; the unicast path is the fallback.
      auto node = m_nodes.find(peer.node);
      if (node != m_nodes.end() && DirectByMulticast(node->second, now))
        continue;
    }
    if (!flagged) {
      for (auto& packet : packets) packet[4] = char(packet[4] | kFlagUnicast);
      flagged = true;
    }
    for (const auto& packet : packets)
      sendto(m_fd, packet.data(), packet.size(), 0, (sockaddr*)&peer.addr,
             sizeof peer.addr);
  }

  if (n2k && m_n2k_sender && except.kind != 'n') {
    N2kItem item;
    item.sender = sender;
    item.msgid = msgid;
    item.hops = hops;
    item.type = TypeOf(payload);
    item.payload = payload;
    QueueN2k(std::move(item));
  }
}

void SyncNet::Send(const std::string& payload) {
  Transmit(m_id, ++m_seq, payload, 0, Link(), true);
}

void SyncNet::SendBeacon(bool n2k) {
  using rapidjson::StringBuffer;
  int64_t now = NowMs();
  m_beacon_stamp = now;

  StringBuffer buf;
  rapidjson::Writer<StringBuffer> w(buf);
  w.StartObject();
  w.Key("t"); w.String("node");
  w.Key("n"); w.String(m_cfg.name);
  w.Key("v"); w.String(m_cfg.version);
  w.Key("p"); w.Int(m_cfg.port);
  w.Key("a");
  w.StartArray();
  for (const auto& addr : LocalAddrs())
    if (!IsLoopback(addr.s_addr)) w.String(AddrText(addr.s_addr));
  w.EndArray();
  // Gossip: who else is around and where, so that nodes which cannot hear
  // each other by multicast find a unicast path.
  w.Key("k");
  w.StartArray();
  size_t listed = 0;
  for (const auto& item : m_nodes) {
    const Node& node = item.second;
    if (now - node.seen > kAliveMs || node.port <= 0) continue;
    std::vector<uint32_t> addrs = node.addrs;
    if (node.uc_seen && now - node.uc_seen < kDirectMs &&
        std::find(addrs.begin(), addrs.end(), node.uc_addr) == addrs.end())
      addrs.push_back(node.uc_addr);
    if (addrs.empty() || listed++ >= kMaxGossip) continue;
    w.StartArray();
    w.String(Hex(item.first));
    w.Int(node.port);
    w.StartArray();
    for (uint32_t addr : addrs) w.String(AddrText(addr));
    w.EndArray();
    w.EndArray();
  }
  w.EndArray();
  w.EndObject();
  std::string payload(buf.GetString(), buf.GetSize());

  uint32_t msgid = ++m_seq;
  Transmit(m_id, msgid, payload, 0, Link(), n2k);
  if (!m_cfg.discover) return;

  // Probe the nodes we know of but do not hear directly.
  std::vector<std::string> packets =
      BuildPackets(m_id, msgid, payload, kFlagUnicast, kChunk);
  for (const auto& item : m_nodes) {
    const Node& node = item.second;
    if (node.port <= 0 || DirectByMulticast(node, now)) continue;
    if (node.uc_seen && now - node.uc_seen < kDirectMs) continue;
    size_t tried = 0;
    for (uint32_t addr : node.addrs) {
      if (tried >= kMaxProbeAddrs) break;
      if (IsLoopback(addr) || IsOwnAddr(addr) || !UnicastAllowed(addr))
        continue;
      tried++;
      sockaddr_in to{};
      to.sin_family = AF_INET;
      to.sin_addr.s_addr = addr;
      to.sin_port = htons(node.port);
      for (const auto& packet : packets)
        sendto(m_fd, packet.data(), packet.size(), 0, (sockaddr*)&to,
               sizeof to);
    }
  }
}

// ---------------------------------------------------------------- receiving

void SyncNet::Touch(uint64_t sender, const Link& from, int hops, int64_t now,
                    bool fresh) {
  Node& node = m_nodes[sender];
  node.seen = now;

  if (from.kind == 'u') {
    // Whoever sends to us by unicast can be answered the same way; this is
    // how a peer configured on one side only becomes a two-way link.
    Peer* peer = nullptr;
    for (auto& p : m_peers)
      if (p.addr.sin_addr.s_addr == from.addr && p.addr.sin_port == from.port)
        peer = &p;
    if (!peer && hops == 0 && m_peers.size() < kMaxPeers) {
      Peer entry;
      entry.addr.sin_family = AF_INET;
      entry.addr.sin_addr.s_addr = from.addr;
      entry.addr.sin_port = from.port;
      m_peers.push_back(entry);
      peer = &m_peers.back();
    }
    if (peer) {
      peer->heard = now;
      if (hops == 0) peer->node = sender;
    }
  }

  if (hops > 0) {
    // Only a message not had yet shows a path in use; copies of what we got
    // directly (our own forwarding looped back among them) do not.
    if (!fresh) return;
    if (now - node.via_seen > kDirectMs || hops < node.via_hops)
      node.via_hops = hops;
    node.via_seen = now;
  } else if (from.kind == 'm') {
    node.mc_seen = now;
    node.mc_iface = from.addr;
  } else if (from.kind == 'u') {
    node.uc_seen = now;
    node.uc_addr = from.addr;
  } else if (from.kind == 'n') {
    node.n2k_seen = now;
  }
}

void SyncNet::HandleBeacon(uint64_t sender, const std::string& payload) {
  rapidjson::Document doc;
  doc.Parse(payload.data(), payload.size());
  if (doc.HasParseError() || !doc.IsObject()) return;
  int64_t now = NowMs();

  auto text = [](const rapidjson::Value& o, const char* key) {
    auto it = o.FindMember(key);
    return (it != o.MemberEnd() && it->value.IsString())
               ? std::string(it->value.GetString(), it->value.GetStringLength())
               : std::string();
  };
  auto addrs = [](const rapidjson::Value& list) {
    std::vector<uint32_t> result;
    if (!list.IsArray()) return result;
    for (const auto& item : list.GetArray()) {
      in_addr addr;
      if (item.IsString() && inet_pton(AF_INET, item.GetString(), &addr) == 1 &&
          result.size() < 16)
        result.push_back(addr.s_addr);
    }
    return result;
  };

  Node& node = m_nodes[sender];
  node.name = text(doc, "n").substr(0, 64);
  node.version = text(doc, "v").substr(0, 32);
  auto port = doc.FindMember("p");
  if (port != doc.MemberEnd() && port->value.IsInt() &&
      port->value.GetInt() > 0 && port->value.GetInt() < 65536)
    node.port = port->value.GetInt();
  auto own = doc.FindMember("a");
  if (own != doc.MemberEnd()) node.addrs = addrs(own->value);

  auto known = doc.FindMember("k");
  if (known == doc.MemberEnd() || !known->value.IsArray()) return;
  for (const auto& item : known->value.GetArray()) {
    if (!item.IsArray() || item.Size() != 3 || !item[0].IsString() ||
        !item[1].IsInt())
      continue;
    uint64_t id = strtoull(item[0].GetString(), nullptr, 16);
    if (!id || id == m_id || id == sender) continue;
    if (!m_nodes.count(id) && m_nodes.size() >= 256) continue;
    Node& other = m_nodes[id];
    other.known = now;
    // First-hand information (its own beacon) wins while it is fresh.
    if (other.addrs.empty() || now - other.seen > kAliveMs / 2) {
      other.addrs = addrs(item[2]);
      other.port = item[1].GetInt();
    }
  }
}

void SyncNet::AddCandidate(uint64_t id, const std::string& name,
                           const std::string& addr, int port) {
  in_addr in;
  if (!id || id == m_id || port <= 0 || port > 65535 ||
      inet_pton(AF_INET, addr.c_str(), &in) != 1)
    return;
  int64_t now = NowMs();
  Node& node = m_nodes[id];
  node.known = now;
  if (node.name.empty()) node.name = name;
  if (now - node.seen > kAliveMs / 2 || node.port <= 0) node.port = port;
  if (std::find(node.addrs.begin(), node.addrs.end(), in.s_addr) ==
          node.addrs.end() &&
      node.addrs.size() < 16)
    node.addrs.push_back(in.s_addr);
}

void SyncNet::OnPacket(const unsigned char* buf, size_t size,
                       const Link& from) {
  if (size < kHeader || memcmp(buf, kMagic, 4) != 0) return;
  uint8_t flags = buf[4];
  uint64_t sender = Get(buf + 5, 8);
  uint32_t msgid = uint32_t(Get(buf + 13, 4));
  size_t index = size_t(Get(buf + 17, 2));
  size_t count = size_t(Get(buf + 19, 2));
  if (sender == m_id || count == 0 || index >= count) return;
  int hops = (flags >> 1) & 0x0f;
  int64_t now = NowMs();
  MsgKey key(sender, msgid);
  bool fresh = !m_done.count(key);
  Touch(sender, from, hops, now, fresh);
  if (!fresh) return;  // came by another path already
  // Paths with different packet sizes split a message differently.
  Partial& part = m_partial[std::make_tuple(sender, msgid, count)];
  if (part.chunks.empty()) {
    part.chunks.resize(count);
    part.have.assign(count, false);
  }
  if (part.have[index]) return;
  part.have[index] = true;
  part.chunks[index].assign((const char*)buf + kHeader, size - kHeader);
  part.stamp = now;
  for (bool have : part.have)
    if (!have) return;

  std::string payload;
  for (const auto& chunk : part.chunks) payload += chunk;
  auto first = m_partial.lower_bound(std::make_tuple(sender, msgid, size_t(0)));
  while (first != m_partial.end() && std::get<0>(first->first) == sender &&
         std::get<1>(first->first) == msgid)
    first = m_partial.erase(first);
  m_done[key] = now;

  bool beacon = TypeOf(payload) == "node";
  if (beacon) HandleBeacon(sender, payload);
  // Pass it on to the links it did not come from. Beacons stay off the
  // NMEA 2000 bus: every node there announces itself.
  if (m_cfg.forward && hops < kMaxHops)
    Transmit(sender, msgid, payload, hops + 1, from, !beacon);
  if (!beacon) m_inbox.emplace_back(sender, std::move(payload));
}

void SyncNet::Expire(int64_t now) {
  for (auto it = m_partial.begin(); it != m_partial.end();)
    it = (now - it->second.stamp > 15000) ? m_partial.erase(it) : std::next(it);
  for (auto it = m_done.begin(); it != m_done.end();)
    it = (now - it->second > 120000) ? m_done.erase(it) : std::next(it);
  for (auto it = m_nodes.begin(); it != m_nodes.end();)
    it = (now - std::max(it->second.seen, it->second.known) > kForgetMs)
             ? m_nodes.erase(it)
             : std::next(it);
  for (auto it = m_peers.begin(); it != m_peers.end();)
    it = (!it->fixed && now - it->heard > kForgetMs) ? m_peers.erase(it)
                                                     : std::next(it);
}

void SyncNet::Poll(const Handler& handler) {
  if (m_fd < 0) return;
  int64_t now = NowMs();
  unsigned char buf[2048];
  for (int guard = 0; guard < 2000; guard++) {
    sockaddr_in src{};
    socklen_t len = sizeof src;
    ssize_t n = recvfrom(m_fd, buf, sizeof buf, 0, (sockaddr*)&src, &len);
    if (n < 0) break;
    if (size_t(n) < kHeader) continue;
    uint32_t addr = src.sin_addr.s_addr;
    Link from;
    if (buf[4] & kFlagUnicast) {
      if (!UnicastAllowed(addr)) continue;
      from.kind = 'u';
      from.addr = addr;
      from.port = src.sin_port;
    } else {
      const Iface* iface = IfaceFor(addr);
      // Not ours to listen to: an interface the user left out.
      if (iface ? !iface->selected : !m_cfg.all_ifaces) continue;
      from.kind = 'm';
      from.addr = iface ? LinkAddr(*iface) : 0;
    }
    OnPacket(buf, size_t(n), from);
  }

  RefreshInterfaces(false);
  if (now - m_beacon_stamp >= kBeaconMs) SendBeacon(m_beacons++ % 6 == 0);
  DrainN2k(now);
  Expire(now);

  while (!m_inbox.empty()) {
    auto item = std::move(m_inbox.front());
    m_inbox.pop_front();
    handler(item.first, item.second);
  }
}

// ---------------------------------------------------------------- NMEA 2000

void SyncNet::SetN2kSender(N2kSender sender) {
  m_n2k_sender = std::move(sender);
  m_n2k_queue.clear();
  m_n2k_packets.clear();
  m_n2k_queued = 0;
  m_n2k_budget = 0;
  m_n2k_stamp = NowMs();
}

void SyncNet::ReceiveN2k(const std::string& packet) {
  if (m_fd < 0 || !m_n2k_sender) return;
  Link from;
  from.kind = 'n';
  OnPacket((const unsigned char*)packet.data(), packet.size(), from);
}

void SyncNet::QueueN2k(N2kItem item) {
  // The bus is slow: of the messages that describe a current state only the
  // newest one per sender is worth sending.
  static const char* const kLatestOnly[] = {"view", "disp", "dig", "node",
                                            "hello"};
  bool latest_only = false;
  for (const char* type : kLatestOnly) latest_only |= item.type == type;
  if (latest_only) {
    for (auto it = m_n2k_queue.begin(); it != m_n2k_queue.end();) {
      if (it->sender == item.sender && it->type == item.type) {
        m_n2k_queued -= it->payload.size();
        it = m_n2k_queue.erase(it);
      } else {
        ++it;
      }
    }
  }
  m_n2k_queued += item.payload.size();
  m_n2k_queue.push_back(std::move(item));
  // Overflow: drop the oldest; the periodic digest exchange repairs it.
  while (m_n2k_queued > kN2kQueueBytes && m_n2k_queue.size() > 1) {
    m_n2k_queued -= m_n2k_queue.front().payload.size();
    m_n2k_queue.pop_front();
  }
}

void SyncNet::DrainN2k(int64_t now) {
  if (!m_n2k_sender) return;
  double burst = 2.0 * kN2kPacket;
  m_n2k_budget = std::min(
      burst, m_n2k_budget + m_cfg.n2k_rate * double(now - m_n2k_stamp) / 1000);
  m_n2k_stamp = now;
  for (int sent = 0; sent < 2; sent++) {
    if (m_n2k_packets.empty()) {
      if (m_n2k_queue.empty()) return;
      N2kItem item = std::move(m_n2k_queue.front());
      m_n2k_queue.pop_front();
      m_n2k_queued -= item.payload.size();
      for (auto& packet :
           BuildPackets(item.sender, item.msgid, item.payload,
                        uint8_t((item.hops & 0x0f) << 1), kN2kPacket - kHeader))
        m_n2k_packets.push_back(std::move(packet));
      if (m_n2k_packets.empty()) continue;
    }
    if (m_n2k_budget < double(m_n2k_packets.front().size())) return;
    if (!m_n2k_sender(m_n2k_packets.front())) {  // no bus right now
      m_n2k_packets.clear();
      m_n2k_queue.clear();
      m_n2k_queued = 0;
      return;
    }
    m_n2k_budget -= double(m_n2k_packets.front().size());
    m_n2k_packets.pop_front();
  }
}

// -------------------------------------------------------------------- nodes

std::vector<SyncNode> SyncNet::Nodes() const {
  std::vector<SyncNode> result;
  int64_t now = NowMs();
  for (const auto& item : m_nodes) {
    const Node& node = item.second;
    if (!node.seen || now - node.seen > kAliveMs) continue;
    SyncNode out;
    out.id = item.first;
    out.name = node.name;
    out.version = node.version;
    out.age_s = int((now - node.seen) / 1000);
    auto add = [&out](const std::string& path) {
      out.paths += (out.paths.empty() ? "" : ", ") + path;
    };
    // Listed a little longer than relied upon: version 0.1 nodes speak only
    // every 15 s.
    if (node.mc_seen && now - node.mc_seen < kPeerMs) {
      std::string name = "multicast";
      for (const auto& iface : m_ifaces)
        if (iface.selected && LinkAddr(iface) == node.mc_iface) {
          name = iface.name;
          break;
        }
      add(name);
    }
    if (node.uc_seen && now - node.uc_seen < kDirectMs)
      add("unicast " + AddrText(node.uc_addr));
    if (node.n2k_seen && now - node.n2k_seen < kN2kDirectMs) add("NMEA 2000");
    if (node.via_seen && now - node.via_seen < kDirectMs)
      add("relayed (" + std::to_string(node.via_hops) + ")");
    if (out.paths.empty()) out.paths = "quiet";
    result.push_back(out);
  }
  return result;
}
