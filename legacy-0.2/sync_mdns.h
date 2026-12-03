// DNS-SD presence for sync_pi: announces this instance as a
// "_opencpn-sync._udp" service and browses for the others, so that standard
// tools (dns-sd -B, avahi-browse) see the nodes and nodes find each other
// even where the sync multicast group is not configured alike.
//
// Speaks mDNS itself (bundled mdns.h) and needs no Avahi/Bonjour daemon. It
// uses a host name of its own ("ocpn-sync-<id>.local"), never the machine's,
// so it cannot clash with a system responder over the host name.
#pragma once

#include <cstdint>
#include <map>
#include <string>
#include <vector>

#include <netinet/in.h>

class SyncMdns {
public:
  struct Found {
    uint64_t id = 0;
    std::string name;
    std::string addr;
    int port = 0;
  };

  ~SyncMdns();

  bool Open(uint64_t id, const std::string& name, int port, std::string* error);
  void Close();
  bool IsOpen() const { return m_fd >= 0; }

  /** Interface addresses to announce on; call again when they change. */
  void SetAddrs(const std::vector<in_addr>& addrs);

  /** Answer queries, announce, browse; appends newly seen nodes to found. */
  void Poll(std::vector<Found>* found);

  /** mdns.h record callback. */
  int OnRecord(const struct sockaddr* from, int entry, uint16_t rtype,
               uint32_t ttl, const void* data, size_t size, size_t name_offset,
               size_t record_offset, size_t record_length);

private:
  struct Pending {
    uint64_t id = 0;
    std::string addr;
    int port = 0;
    bool reported = false;
  };

  void Answer(int kind, in_addr iface);
  void AnswerAll(int kind);
  void Query();

  int m_fd = -1;
  uint64_t m_id = 0;
  int m_port = 0;
  std::string m_instance;  // "<name>-<id>._opencpn-sync._udp.local."
  std::string m_host;      // "ocpn-sync-<id>.local."
  std::string m_txt_id;
  std::vector<in_addr> m_addrs;
  std::vector<in_addr> m_joined;
  int64_t m_announce_stamp = 0;
  int64_t m_query_stamp = 0;
  int64_t m_answer_stamp = 0;
  int m_announces = 0;
  std::map<std::string, Pending> m_pending;  // by instance name
};
