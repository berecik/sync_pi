// sync_pi: keeps several running OpenCPN instances in step.
//
//  - view:     chart centre, zoom and rotation. Two are kept: the view all
//              nodes share and this instance's own; the toolbar toggle
//              "Sync view" switches between them and neither changes the
//              other
//  - display:  per-canvas display switches (grid, AIS, tides, ENC text, ...)
//  - objects:  waypoints and routes, last writer wins, deletions as tombstones
//              (the measure tool's route is an ordinary route for the plugin
//              API, so measurements travel as temporary routes)
//  - NMEA:     what this instance receives (NMEA 0183, AIS, chosen NMEA 2000
//              PGNs) is shared with the others, and what they receive is fed
//              into this instance's input: a virtual bus across all nodes
//  - clients:  a gateway (WebSocket, HTTP, chart tiles, a web page) for
//              applications that are not nodes; they also get a picture of
//              the chart as this instance draws it
//  - controls: a hardware panel (joystick, knob, keys, switch) on the
//              instrument bus moves the shared view by itself; its switch
//              and keys act on the instance it is wired next to
//  - tunnels:  nodes with no network between them talk through the instrument
//              bus they share (a proprietary NMEA 2000 PGN, a proprietary
//              NMEA 0183 sentence) over the host's own data connections
//
// This file is the OpenCPN side only: it reads and applies the above through
// the plugin API (1.20: OpenCPN 5.12 or later). Networking and the shared
// state live in the Rust core (submodule core/, interface in sync_core.h),
// which sends over UDP multicast and Zenoh at once and drops duplicates.
//
// Everything runs on the GUI thread, driven by one wxTimer.
#pragma once

#include <cstdint>
#include <memory>
#include <set>
#include <string>
#include <vector>

#include <wx/wx.h>
#include <wx/timer.h>

#include "ocpn_plugin.h"
#include "sync_core.h"

class sync_pi;

class SyncTimer : public wxTimer {
public:
  explicit SyncTimer(sync_pi* owner) : m_owner(owner) {}
  void Notify() override;

private:
  sync_pi* m_owner;
};

class sync_pi : public opencpn_plugin_120 {
public:
  explicit sync_pi(void* ppimgr);
  ~sync_pi() override;

  int Init() override;
  bool DeInit() override;
  void LateInit() override;

  int GetAPIVersionMajor() override { return 1; }
  int GetAPIVersionMinor() override { return 20; }
  int GetPlugInVersionMajor() override { return SYNC_PI_VERSION_MAJOR; }
  int GetPlugInVersionMinor() override { return SYNC_PI_VERSION_MINOR; }
  int GetPlugInVersionPatch() override { return SYNC_PI_VERSION_PATCH; }
  int GetPlugInVersionPost() override { return 0; }
  const char* GetPlugInVersionPre() override { return ""; }
  const char* GetPlugInVersionBuild() override { return ""; }
  wxBitmap* GetPlugInBitmap() override { return &m_bitmap; }
  wxString GetCommonName() override { return "Sync"; }
  wxString GetShortDescription() override;
  wxString GetLongDescription() override;

  int GetToolbarToolCount() override { return 1; }
  void OnToolbarToolCallback(int id) override;
  void ShowPreferencesDialog(wxWindow* parent) override;
  void SetCurrentViewPort(PlugIn_ViewPort& vp) override;
  void SetNMEASentence(wxString& sentence) override;
  void SetAISSentence(wxString& sentence) override;
  bool RenderOverlayMultiCanvas(wxDC& dc, PlugIn_ViewPort* vp, int canvasIndex,
                                int priority) override;
  bool RenderGLOverlayMultiCanvas(wxGLContext* pcontext, PlugIn_ViewPort* vp,
                                  int canvasIndex, int priority) override;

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

  void LoadConfig();
  void SaveConfig();
  void OpenCore();
  void CloseCore();
  wxString NodesText();

  void OnEvent(const sc_event& event);
  void SendView();
  void ApplyView(const View& view);
  Display ReadDisplay() const;
  void PollDisplay();
  void ApplyDisplay(const Display& display);

  void ScanObjects();
  bool SerialiseObject(char kind, const std::string& guid, std::string* json,
                       std::set<std::string>* route_points,
                       bool* temporary) const;
  bool ApplyObject(char kind, const std::string& guid, const std::string& json,
                   bool temporary);
  bool DeleteObject(char kind, const std::string& guid);

  void OpenNmea();
  void OnN2k(ObservedEvt& ev);
  bool FindLoopback();
  void InjectNmea0183(const sc_event& event);
  void InjectNmea2000(const sc_event& event);

  void OnTunnelN2k(ObservedEvt& ev);
  void FindDrivers();
  void PumpTunnels();
  void OpenGateway();
  bool ChartWanted(const PlugIn_ViewPort* vp, int canvas, int priority);
  void SendChart(const PlugIn_ViewPort& vp, wxImage image);
  void GrabChart();

  void SetFollow(bool follow);
  void OnCommand(const sc_event& event);
  void DoAction(const wxString& action);
  void PlaceKeyLabels();
  std::string ChartFiles() const;
  std::string ChartDirs() const;
  void ShareCharts();
  wxString ChartsFolder() const;
  void FetchCharts();

  wxBitmap m_bitmap;
  SyncTimer m_timer;
  sc_node* m_core = nullptr;
  int m_tool_id = -1;
  int64_t m_ticks = 0;
  std::string m_nodes_logged;
  std::set<std::string> m_failed_logged;  // objects whose failure is in the log

  // settings
  bool m_sync_view = true;
  bool m_sync_display = true;
  bool m_sync_objects = true;
  wxString m_node_name;        // shown in the other nodes' lists
  bool m_forward = true;       // pass messages on between networks
  bool m_udp = true;           // multicast on the local networks
  wxString m_group = "239.192.77.68";
  int m_port = 27682;
  bool m_all_ifaces = true;    // multicast on every interface
  wxString m_ifaces;           // otherwise: interface names, comma separated
  bool m_zenoh = true;         // routed transport across networks
  wxString m_namespace = "default";  // nodes of another namespace are strangers
  wxString m_connect;          // addresses where discovery cannot reach (VPN)
  int m_listen_port = 0;       // fixed port for nodes named in others' Connect

  // NMEA
  bool m_share_nmea = true;    // tell the others what this instance receives
  bool m_receive_nmea = true;  // feed what the others receive into this one
  wxString m_n2k_pgns;         // NMEA 2000 PGNs to share, comma separated
  wxString m_nmea_exclude;     // sentences not to share, by talker + type
  wxEvtHandler m_evt;          // receives NMEA 2000 messages from the host
  std::vector<std::shared_ptr<ObservableListener>> m_n2k_listeners;
  std::string m_loopback;      // host driver that takes messages as received
  int64_t m_loopback_sought = 0;
  std::string m_bus_logged;
  bool m_debug = false;        // log every NMEA message passed either way
  int m_nmea_rate = 300;       // most NMEA events shared per second

  // tunnels: 0 off, 1 answer when another node is heard, 2 call as well
  int m_tunnel_n2k = 1;
  int m_tunnel_n2k_pgn = 130816;  // proprietary fast-packet PGN
  int m_tunnel_n2k_rate = 400;    // bytes per second
  int m_tunnel_0183 = 1;
  int m_tunnel_0183_rate = 160;
  bool m_tunnel_nmea = false;  // instrument data crosses tunnels as well
  int m_core_n2k = -1;         // the core's numbers for the two tunnels
  int m_core_0183 = -1;
  std::shared_ptr<ObservableListener> m_tunnel_listener;
  std::vector<std::string> m_n2k_drivers;   // host connections to transmit on
  std::vector<std::string> m_0183_drivers;
  int64_t m_drivers_sought = 0;
  std::string m_tunnels_logged;

  // gateway for client applications (browser, phone)
  bool m_gateway = false;
  int m_gateway_port = 27690;
  wxString m_gateway_token;       // control; generated when first enabled
  wxString m_gateway_read_token;  // empty: anybody on the network may watch
  bool m_gateway_announce = true; // DNS-SD
  int m_gateway_open = 0;         // port in use, 0: closed
  std::string m_gateway_charts;   // MBTiles files being served
  bool m_gateway_chart = true;    // clients see the chart as drawn here
  bool m_share_charts = false;    // other hosts may copy the chart files
  wxString m_share_name;          // the name of the group they see
  std::string m_shared;           // name and directories last told to the gateway
  wxString m_fetch_from;          // "address:port/group": charts to keep a copy of
  wxString m_fetch_token;         // that host's viewing token
  sc_chart_copy* m_copy = nullptr;  // the copy under way
  int64_t m_copy_next = 0;        // when to look at the other host again
  std::string m_copy_said;        // the last outcome logged
  int64_t m_chart_sent = 0;       // when the last picture went out
  View m_chart_view;              // ... and of which view
  int m_chart_width = 0;
  int64_t m_chart_logged = 0;     // debug: when the overlay call was last logged
  int64_t m_overlay_seen = 0;     // when the host last called for overlays
  int64_t m_chart_asked = 0;      // when the host was asked to draw, 0: not waiting
  bool m_have_viewport = false;
  PlugIn_ViewPort m_viewport;     // what the host shows now

  // hardware keys (a control panel on the instrument bus next to this
  // instance): what key 1, 2, ... do, and captions for them on the screen
  wxString m_keys;             // actions, comma separated; "caption=action"
  wxString m_key_labels;       // edge to show the captions at: "", left, right, top, bottom
  wxPanel* m_key_panel = nullptr;
  wxString m_key_panel_made;   // what the panel was built for
  wxSize m_key_panel_canvas;

  // view
  bool m_have_view = false;
  bool m_view_dirty = false;
  View m_view;
  int64_t m_view_quiet_until = 0;
  // Two views are kept apart: the one all nodes share and this instance's
  // own. The toolbar toggle (or a hardware switch) says which one the chart
  // shows; the other one waits untouched, also across restarts.
  bool m_have_remote_view = false;  // the shared view, as last told or set here
  View m_remote_view;
  bool m_have_local_view = false;   // where this instance looked on its own
  View m_local_view;

  // display
  bool m_have_display = false;
  Display m_display;

  // objects
  bool m_objects_ready = false;  // nav objects loaded (LateInit seen)
};
