// sync_pi: keeps several running OpenCPN instances in step.
//
//  - view:     chart centre, zoom and rotation (toolbar toggle "Sync view")
//  - display:  per-canvas display switches (grid, AIS, tides, ENC text, ...)
//  - objects:  waypoints and routes, last writer wins, deletions as tombstones
//              (the measure tool's route is an ordinary route for the plugin
//              API, so measurements travel as temporary routes)
//
// Transport (sync_net.h): multicast on the chosen interfaces, unicast peers
// found by gossip / mDNS (sync_mdns.h) or configured, optionally NMEA 2000;
// all at once, and forwarded between networks by nodes that sit on several.
//
// Everything runs on the GUI thread, driven by one wxTimer.
#pragma once

#include <cstdint>
#include <deque>
#include <map>
#include <memory>
#include <set>
#include <string>
#include <vector>

#include <wx/wx.h>
#include <wx/timer.h>

#include "ocpn_plugin.h"
#include "sync_mdns.h"
#include "sync_net.h"

class sync_pi;

class SyncTimer : public wxTimer {
public:
  explicit SyncTimer(sync_pi* owner) : m_owner(owner) {}
  void Notify() override;

private:
  sync_pi* m_owner;
};

class sync_pi : public opencpn_plugin_118 {
public:
  explicit sync_pi(void* ppimgr);
  ~sync_pi() override;

  int Init() override;
  bool DeInit() override;
  void LateInit() override;

  int GetAPIVersionMajor() override { return 1; }
  int GetAPIVersionMinor() override { return 18; }
  int GetPlugInVersionMajor() override { return SYNC_PI_VERSION_MAJOR; }
  int GetPlugInVersionMinor() override { return SYNC_PI_VERSION_MINOR; }
  wxBitmap* GetPlugInBitmap() override { return &m_bitmap; }
  wxString GetCommonName() override { return "Sync"; }
  wxString GetShortDescription() override;
  wxString GetLongDescription() override;

  int GetToolbarToolCount() override { return 1; }
  void OnToolbarToolCallback(int id) override;
  void ShowPreferencesDialog(wxWindow* parent) override;
  void SetCurrentViewPort(PlugIn_ViewPort& vp) override;

  void OnTick();

private:
  struct View {
    double lat = 0, lon = 0, ppm = 0, rot = 0;
  };
  struct Display {
    bool flag[10] = {};  // light descriptions: host has no getter
    int category = 0;
    bool operator==(const Display& o) const;
  };
  struct Entry {
    char kind = 'w';   // 'w' waypoint, 'r' route
    int64_t mtime = 0; // ms since epoch of the last change (1 = pre-existing)
    bool deleted = false;
    uint64_t sig = 0;  // hash of the serialised object as last seen locally
  };

  void LoadConfig();
  void SaveConfig();
  void OpenNet();
  void OpenN2k();
  bool SendN2k(const std::string& packet);
  void OnN2k(ObservedEvt& ev);
  wxString NodesText() const;
  void Queue(const std::string& payload);  // rate-limited send

  void OnMessage(uint64_t sender, const std::string& payload);
  void SendView();
  void ApplyView(const View& view);
  Display ReadDisplay() const;
  void PollDisplay();
  void ApplyDisplay(const Display& display);

  void ScanObjects();
  bool SerialiseObject(char kind, const std::string& guid, std::string* json,
                       std::set<std::string>* route_points) const;
  void SendObject(const std::string& guid, const Entry& entry);
  bool ApplyObject(char kind, const std::string& guid, const std::string& json,
                   bool temporary);
  bool DeleteObject(char kind, const std::string& guid);
  void HandleObject(const std::string& payload);
  void HandleDelete(const std::string& payload);
  uint64_t Digest() const;
  void SendDigest();
  void SendInventory();
  void HandleInventory(uint64_t sender, const std::string& payload);
  void HandleGet(const std::string& payload);
  void LoadState();
  void SaveState();

  wxBitmap m_bitmap;
  SyncTimer m_timer;
  SyncNet m_net;
  SyncMdns m_mdns_svc;
  wxEvtHandler m_evt;  // receives NMEA 2000 messages from the host
  std::shared_ptr<ObservableListener> m_n2k_listener;
  std::vector<std::string> m_n2k_handles;
  int64_t m_n2k_scan = 0;
  std::string m_nodes_logged;
  int m_tool_id = -1;
  int64_t m_ticks = 0;
  std::deque<std::string> m_outbox;

  // settings
  bool m_sync_view = true;
  bool m_sync_display = true;
  bool m_sync_objects = true;
  wxString m_group = "239.192.77.67";
  int m_port = 27672;
  wxString m_peers;
  wxString m_node_name;        // shown in the other nodes' lists
  bool m_all_ifaces = true;    // multicast on every interface
  wxString m_ifaces;           // otherwise: interface names, comma separated
  bool m_forward = true;       // pass messages on between networks
  bool m_discover = true;      // probe nodes learned by gossip / mDNS
  bool m_mdns = true;          // DNS-SD announce + browse
  bool m_n2k = false;          // NMEA 2000 as one more path
  int m_n2k_pgn = 130816;      // proprietary fast-packet PGN
  int m_n2k_rate = 400;        // bytes per second

  // view
  bool m_have_view = false;
  bool m_view_dirty = false;
  View m_view;
  int64_t m_view_quiet_until = 0;

  // display
  bool m_have_display = false;
  Display m_display;

  // objects
  bool m_objects_ready = false;  // nav objects loaded (LateInit seen)
  bool m_first_run = false;      // no state file yet: adopt, do not announce
  bool m_state_dirty = false;
  std::map<std::string, Entry> m_state;
  std::map<std::string, std::string> m_deferred;  // guid -> pending payload
  int64_t m_last_inventory = 0;
};
