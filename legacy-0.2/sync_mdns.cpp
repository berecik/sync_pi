#include "sync_mdns.h"

#include <chrono>
#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <strings.h>

#include <arpa/inet.h>
#include <fcntl.h>
#include <sys/socket.h>
#include <unistd.h>

#include "third_party/mdns.h"

namespace {

const char kService[] = "_opencpn-sync._udp.local.";
const char kServices[] = "_services._dns-sd._udp.local.";

enum { kAnswerServices, kAnswerQuery, kAnnounce, kGoodbye };

int64_t NowMs() {
  using namespace std::chrono;
  return duration_cast<milliseconds>(steady_clock::now().time_since_epoch())
      .count();
}

mdns_string_t Str(const std::string& s) {
  mdns_string_t out;
  out.str = s.c_str();
  out.length = s.size();
  return out;
}

mdns_string_t Str(const char* s) {
  mdns_string_t out;
  out.str = s;
  out.length = strlen(s);
  return out;
}

bool Same(const mdns_string_t& a, const std::string& b) {
  return a.length == b.size() && strncasecmp(a.str, b.c_str(), b.size()) == 0;
}

bool EndsWithService(const mdns_string_t& name) {
  size_t len = sizeof kService - 1;
  return name.length > len + 1 && name.str[name.length - len - 1] == '.' &&
         strncasecmp(name.str + name.length - len, kService, len) == 0;
}

int RecordCallback(int, const struct sockaddr* from, size_t,
                   mdns_entry_type_t entry, uint16_t, uint16_t rtype, uint16_t,
                   uint32_t ttl, const void* data, size_t size,
                   size_t name_offset, size_t, size_t record_offset,
                   size_t record_length, void* user_data) {
  return static_cast<SyncMdns*>(user_data)->OnRecord(
      from, int(entry), rtype, ttl, data, size, name_offset, record_offset,
      record_length);
}

}  // namespace

SyncMdns::~SyncMdns() { Close(); }

bool SyncMdns::Open(uint64_t id, const std::string& name, int port,
                    std::string* error) {
  Close();
  m_id = id;
  m_port = port;
  char hex[20];
  snprintf(hex, sizeof hex, "%016llx", (unsigned long long)id);
  m_txt_id = hex;
  std::string label = name.substr(0, 40);
  for (char& c : label)
    if (c == '.' || (unsigned char)c < 0x20) c = '-';
  if (label.empty()) label = "opencpn";
  m_instance = label + "-" + m_txt_id.substr(8) + "." + kService;
  m_host = "ocpn-sync-" + m_txt_id + ".local.";

  m_fd = socket(AF_INET, SOCK_DGRAM, 0);
  if (m_fd < 0) {
    if (error) *error = std::string("socket: ") + strerror(errno);
    return false;
  }
  int one = 1;
  setsockopt(m_fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
#ifdef SO_REUSEPORT
  setsockopt(m_fd, SOL_SOCKET, SO_REUSEPORT, &one, sizeof one);
#endif
  sockaddr_in local{};
  local.sin_family = AF_INET;
  local.sin_port = htons(MDNS_PORT);
  local.sin_addr.s_addr = htonl(INADDR_ANY);
  if (bind(m_fd, (sockaddr*)&local, sizeof local) < 0) {
    if (error) *error = std::string("bind 5353: ") + strerror(errno);
    close(m_fd);
    m_fd = -1;
    return false;
  }
  fcntl(m_fd, F_SETFL, fcntl(m_fd, F_GETFL, 0) | O_NONBLOCK);
  unsigned char loop = 1, ttl = 255;
  setsockopt(m_fd, IPPROTO_IP, IP_MULTICAST_LOOP, &loop, sizeof loop);
  setsockopt(m_fd, IPPROTO_IP, IP_MULTICAST_TTL, &ttl, sizeof ttl);
  m_announces = 0;
  m_announce_stamp = m_query_stamp = m_answer_stamp = 0;
  return true;
}

void SyncMdns::Close() {
  if (m_fd < 0) return;
  AnswerAll(kGoodbye);
  close(m_fd);
  m_fd = -1;
  m_addrs.clear();
  m_joined.clear();
  m_pending.clear();
}

void SyncMdns::SetAddrs(const std::vector<in_addr>& addrs) {
  if (m_fd < 0) return;
  std::vector<in_addr> wanted;
  for (const auto& addr : addrs)
    if ((ntohl(addr.s_addr) >> 24) != 127) wanted.push_back(addr);
  bool changed = wanted.size() != m_addrs.size();
  for (size_t i = 0; !changed && i < wanted.size(); i++)
    changed = wanted[i].s_addr != m_addrs[i].s_addr;
  if (!changed) return;
  m_addrs = wanted;
  for (const auto& addr : m_addrs) {
    bool joined = false;
    for (const auto& old : m_joined) joined |= old.s_addr == addr.s_addr;
    if (joined) continue;
    ip_mreq mreq{};
    mreq.imr_multiaddr.s_addr = htonl((224U << 24) | 251U);
    mreq.imr_interface = addr;
    if (setsockopt(m_fd, IPPROTO_IP, IP_ADD_MEMBERSHIP, &mreq, sizeof mreq) ==
            0 ||
        errno == EADDRINUSE)
      m_joined.push_back(addr);
  }
  m_announces = 0;  // tell the new networks
  m_query_stamp = 0;
}

void SyncMdns::Answer(int kind, in_addr iface) {
  uint32_t buffer[256];
  setsockopt(m_fd, IPPROTO_IP, IP_MULTICAST_IF, &iface, sizeof iface);

  if (kind == kAnswerServices) {
    mdns_record_t answer{};
    answer.name = Str(kServices);
    answer.type = MDNS_RECORDTYPE_PTR;
    answer.data.ptr.name = Str(kService);
    mdns_query_answer_multicast(m_fd, buffer, sizeof buffer, answer, nullptr, 0,
                                nullptr, 0);
    return;
  }

  mdns_record_t answer{};
  answer.name = Str(kService);
  answer.type = MDNS_RECORDTYPE_PTR;
  answer.data.ptr.name = Str(m_instance);

  mdns_record_t additional[3] = {};
  additional[0].name = Str(m_instance);
  additional[0].type = MDNS_RECORDTYPE_SRV;
  additional[0].data.srv.name = Str(m_host);
  additional[0].data.srv.port = uint16_t(m_port);
  additional[1].name = Str(m_host);
  additional[1].type = MDNS_RECORDTYPE_A;
  additional[1].data.a.addr.sin_family = AF_INET;
  additional[1].data.a.addr.sin_addr = iface;
  additional[2].name = Str(m_instance);
  additional[2].type = MDNS_RECORDTYPE_TXT;
  additional[2].data.txt.key = Str("id");
  additional[2].data.txt.value = Str(m_txt_id);

  if (kind == kGoodbye)
    mdns_goodbye_multicast(m_fd, buffer, sizeof buffer, answer, nullptr, 0,
                           additional, 3);
  else if (kind == kAnnounce)
    mdns_announce_multicast(m_fd, buffer, sizeof buffer, answer, nullptr, 0,
                            additional, 3);
  else
    mdns_query_answer_multicast(m_fd, buffer, sizeof buffer, answer, nullptr,
                                0, additional, 3);
}

void SyncMdns::AnswerAll(int kind) {
  for (const auto& addr : m_addrs) Answer(kind, addr);
}

void SyncMdns::Query() {
  uint32_t buffer[128];
  for (const auto& addr : m_addrs) {
    setsockopt(m_fd, IPPROTO_IP, IP_MULTICAST_IF, &addr, sizeof addr);
    mdns_query_send(m_fd, MDNS_RECORDTYPE_PTR, kService, sizeof kService - 1,
                    buffer, sizeof buffer, 0);
  }
}

int SyncMdns::OnRecord(const struct sockaddr* from, int entry, uint16_t rtype,
                       uint32_t ttl, const void* data, size_t size,
                       size_t name_offset, size_t record_offset,
                       size_t record_length) {
  char namebuf[256];
  size_t offset = name_offset;
  mdns_string_t name =
      mdns_string_extract(data, size, &offset, namebuf, sizeof namebuf);

  if (entry == MDNS_ENTRYTYPE_QUESTION) {
    int kind = -1;
    if (Same(name, kServices) &&
        (rtype == MDNS_RECORDTYPE_PTR || rtype == MDNS_RECORDTYPE_ANY))
      kind = kAnswerServices;
    else if (Same(name, kService) || Same(name, m_instance) ||
             Same(name, m_host))
      kind = kAnswerQuery;
    int64_t now = NowMs();
    // One answer serves everybody who asked in the same moment.
    if (kind < 0 || now - m_answer_stamp < 200) return 0;
    m_answer_stamp = now;
    AnswerAll(kind);
    return 0;
  }

  if (entry != MDNS_ENTRYTYPE_ANSWER && entry != MDNS_ENTRYTYPE_ADDITIONAL)
    return 0;
  if (!from || from->sa_family != AF_INET) return 0;
  if (!EndsWithService(name) || Same(name, m_instance)) return 0;
  std::string instance(name.str, name.length);

  if (ttl == 0) {  // goodbye
    m_pending.erase(instance);
    return 0;
  }
  if (rtype == MDNS_RECORDTYPE_SRV) {
    char hostbuf[256];
    mdns_record_srv_t srv = mdns_record_parse_srv(
        data, size, record_offset, record_length, hostbuf, sizeof hostbuf);
    if (m_pending.size() >= 256 && !m_pending.count(instance)) return 0;
    Pending& pending = m_pending[instance];
    pending.port = srv.port;
    // The address the answer came from is reachable by construction.
    char addr[INET_ADDRSTRLEN] = "";
    inet_ntop(AF_INET, &((const sockaddr_in*)from)->sin_addr, addr,
              sizeof addr);
    pending.addr = addr;
    pending.reported = false;
  } else if (rtype == MDNS_RECORDTYPE_TXT) {
    mdns_record_txt_t txt[8];
    size_t count = mdns_record_parse_txt(data, size, record_offset,
                                         record_length, txt, 8);
    for (size_t i = 0; i < count; i++) {
      if (txt[i].key.length != 2 || strncmp(txt[i].key.str, "id", 2) != 0)
        continue;
      if (m_pending.size() >= 256 && !m_pending.count(instance)) return 0;
      std::string value(txt[i].value.str, txt[i].value.length);
      Pending& pending = m_pending[instance];
      pending.id = strtoull(value.c_str(), nullptr, 16);
      pending.reported = false;
    }
  }
  return 0;
}

void SyncMdns::Poll(std::vector<Found>* found) {
  if (m_fd < 0) return;
  uint32_t buffer[512];
  for (int guard = 0; guard < 64; guard++)
    if (!mdns_socket_listen(m_fd, buffer, sizeof buffer, RecordCallback, this))
      break;

  int64_t now = NowMs();
  if (!m_addrs.empty()) {
    // Announce twice at start-up, then refresh before the records expire.
    if (now - m_announce_stamp > (m_announces < 2 ? 1000 : 45000)) {
      m_announce_stamp = now;
      m_announces++;
      AnswerAll(kAnnounce);
    }
    if (now - m_query_stamp > 30000) {
      m_query_stamp = now;
      Query();
    }
  }

  for (auto& item : m_pending) {
    Pending& pending = item.second;
    if (pending.reported || !pending.id || pending.id == m_id ||
        pending.port <= 0 || pending.addr.empty())
      continue;
    pending.reported = true;
    if (!found) continue;
    Found out;
    out.id = pending.id;
    out.name = item.first.substr(0, item.first.find('.'));
    out.addr = pending.addr;
    out.port = pending.port;
    found->push_back(out);
  }
}
