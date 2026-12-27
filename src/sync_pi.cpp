#include "sync_pi.h"

#ifdef __APPLE__
#define GL_SILENCE_DEPRECATION
#include <OpenGL/gl.h>
#elif defined(__ANDROID__)
#include <GLES2/gl2.h>
#else
#include <GL/gl.h>
#endif

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstring>
#include <random>

#include <ifaddrs.h>
#ifdef __ANDROID__
#include <sys/system_properties.h>
#endif
#include <net/if.h>
#include <arpa/inet.h>

#include <wx/checklst.h>
#include <wx/dcmemory.h>
#include <wx/dir.h>
#include <wx/fileconf.h>
#include <wx/filename.h>
#include <wx/mstream.h>
#include <wx/notebook.h>
#include <wx/statline.h>
#include <wx/tokenzr.h>

#include <rapidjson/document.h>
#include <rapidjson/stringbuffer.h>
#include <rapidjson/writer.h>

using rapidjson::Document;
using rapidjson::StringBuffer;
using rapidjson::Value;
typedef rapidjson::Writer<StringBuffer> Writer;

extern "C" DECL_EXP opencpn_plugin* create_pi(void* ppimgr) {
  return new sync_pi(ppimgr);
}

extern "C" DECL_EXP void destroy_pi(opencpn_plugin* p) { delete p; }

wxDEFINE_EVENT(EVT_SYNC_N2K, ObservedEvt);
wxDEFINE_EVENT(EVT_SYNC_TUNNEL, ObservedEvt);

namespace {

const int kTickMs = 50;

// NMEA 2000 has no "everything" subscription in the plugin API, so the PGNs
// are listed: what OpenCPN and the dashboard decode, and AIS.
const char* const kDefaultPgns =
    "126992,127245,127250,127251,127257,127258,127488,127489,127505,127508,"
    "128259,128267,128275,129025,129026,129029,129033,129038,129039,129040,"
    "129041,129283,129284,129285,129539,129540,129793,129794,129798,129802,"
    "129809,129810,130306,130310,130311,130312,130313,130314,130316,130577";

// What the keys of a control panel do unless set otherwise, key 1 first.
const char* const kDefaultKeys =
    "Zoom +=zoom_in,Zoom -=zoom_out,Ship=center,Follow=follow_ship,"
    "Sync=sync,North up=north_up";

int64_t WallMs() {
  using namespace std::chrono;
  return duration_cast<milliseconds>(system_clock::now().time_since_epoch())
      .count();
}

std::string Utf8(const wxString& s) { return std::string(s.utf8_str()); }
wxString Wx(const std::string& s) { return wxString::FromUTF8(s.c_str()); }

double Finite(double v) { return std::isfinite(v) ? v : 0.0; }

// What the tunnels are doing, without the counters: "n2k talking; 0183
// listening". The log gets a line when this changes.
std::string TunnelStates(const std::string& status) {
  std::string states;
  size_t at = 0;
  while (at < status.size()) {
    size_t end = status.find("; ", at);
    if (end == std::string::npos) end = status.size();
    std::string part = status.substr(at, end - at);
    states += (states.empty() ? "" : "; ") + part.substr(0, part.find(','));
    at = end + 2;
  }
  return states;
}

void Key(Writer& w, const char* key) { w.Key(key); }

void Str(Writer& w, const char* key, const wxString& value) {
  w.Key(key);
  w.String(Utf8(value));
}

std::string GetStr(const Value& o, const char* key) {
  auto it = o.FindMember(key);
  return (it != o.MemberEnd() && it->value.IsString())
             ? std::string(it->value.GetString(), it->value.GetStringLength())
             : std::string();
}

double GetNum(const Value& o, const char* key, double fallback = 0) {
  auto it = o.FindMember(key);
  return (it != o.MemberEnd() && it->value.IsNumber()) ? it->value.GetDouble()
                                                        : fallback;
}

int64_t GetInt(const Value& o, const char* key, int64_t fallback = 0) {
  auto it = o.FindMember(key);
  return (it != o.MemberEnd() && it->value.IsInt64()) ? it->value.GetInt64()
                                                       : fallback;
}

bool GetBool(const Value& o, const char* key, bool fallback = false) {
  auto it = o.FindMember(key);
  if (it == o.MemberEnd()) return fallback;
  if (it->value.IsBool()) return it->value.GetBool();
  if (it->value.IsNumber()) return it->value.GetDouble() != 0;
  return fallback;
}

void FreeLinks(PlugIn_Waypoint_ExV2& wp) {
  if (!wp.m_HyperlinkList) return;
  wp.m_HyperlinkList->DeleteContents(true);
  delete wp.m_HyperlinkList;
  wp.m_HyperlinkList = nullptr;
}

void WriteWaypoint(Writer& w, const PlugIn_Waypoint_ExV2& wp) {
  w.StartObject();
  Str(w, "g", wp.m_GUID);
  Key(w, "lat"); w.Double(Finite(wp.m_lat));
  Key(w, "lon"); w.Double(Finite(wp.m_lon));
  Str(w, "n", wp.m_MarkName);
  Str(w, "d", wp.m_MarkDescription);
  Str(w, "ic", wp.IconName);
  Key(w, "v"); w.Bool(wp.IsVisible);
  Key(w, "nv"); w.Bool(wp.IsNameVisible);
  Key(w, "ct");
  w.Int64(wp.m_CreateTime.IsValid() ? int64_t(wp.m_CreateTime.GetTicks()) : -1);
  Key(w, "us"); w.Bool(wp.b_useScamin);
  Key(w, "smin"); w.Double(Finite(wp.scamin));
  Key(w, "smax"); w.Double(Finite(wp.scamax));
  Key(w, "rr"); w.Int(wp.nrange_rings);
  Key(w, "rs"); w.Double(Finite(wp.RangeRingSpace));
  Key(w, "ru"); w.Int(wp.RangeRingSpaceUnits);
  Str(w, "rc", wp.RangeRingColor.IsOk()
                   ? wp.RangeRingColor.GetAsString(wxC2S_HTML_SYNTAX)
                   : wxString());
  Key(w, "sr"); w.Bool(wp.m_bShowWaypointRangeRings);
  Key(w, "ar"); w.Double(Finite(wp.m_WaypointArrivalRadius));
  Key(w, "ps"); w.Double(Finite(wp.m_PlannedSpeed));
  Key(w, "etd");
  w.Int64(wp.m_ETD.IsValid() ? int64_t(wp.m_ETD.GetTicks()) : -1);
  Str(w, "ts", wp.m_TideStation);
  Key(w, "hl");
  w.StartArray();
  if (wp.m_HyperlinkList) {
    for (Plugin_Hyperlink* link : *wp.m_HyperlinkList) {
      w.StartArray();
      w.String(Utf8(link->DescrText));
      w.String(Utf8(link->Link));
      w.String(Utf8(link->Type));
      w.EndArray();
    }
  }
  w.EndArray();
  w.EndObject();
}

void ReadWaypoint(const Value& o, PlugIn_Waypoint_ExV2& wp) {
  wp.m_GUID = Wx(GetStr(o, "g"));
  wp.m_lat = GetNum(o, "lat");
  wp.m_lon = GetNum(o, "lon");
  wp.m_MarkName = Wx(GetStr(o, "n"));
  wp.m_MarkDescription = Wx(GetStr(o, "d"));
  wp.IconName = Wx(GetStr(o, "ic"));
  wp.IsVisible = GetBool(o, "v", true);
  wp.IsNameVisible = GetBool(o, "nv");
  int64_t ct = GetInt(o, "ct", -1);
  if (ct >= 0) wp.m_CreateTime = wxDateTime(time_t(ct));
  wp.b_useScamin = GetBool(o, "us");
  wp.scamin = GetNum(o, "smin", 1e9);
  wp.scamax = GetNum(o, "smax", 1e6);
  wp.nrange_rings = int(GetInt(o, "rr"));
  wp.RangeRingSpace = GetNum(o, "rs", 1.0);
  wp.RangeRingSpaceUnits = int(GetInt(o, "ru"));
  std::string colour = GetStr(o, "rc");
  if (!colour.empty()) wp.RangeRingColor = wxColour(Wx(colour));
  wp.m_bShowWaypointRangeRings = GetBool(o, "sr");
  wp.m_WaypointArrivalRadius = GetNum(o, "ar");
  wp.m_PlannedSpeed = GetNum(o, "ps");
  int64_t etd = GetInt(o, "etd", -1);
  if (etd >= 0) wp.m_ETD = wxDateTime(time_t(etd));
  wp.m_TideStation = Wx(GetStr(o, "ts"));
  auto links = o.FindMember("hl");
  if (links != o.MemberEnd() && links->value.IsArray() &&
      links->value.Size() > 0) {
    wp.m_HyperlinkList = new Plugin_HyperlinkList;
    for (const Value& item : links->value.GetArray()) {
      if (!item.IsArray() || item.Size() != 3) continue;
      auto* link = new Plugin_Hyperlink;
      link->DescrText = Wx(item[0].IsString() ? item[0].GetString() : "");
      link->Link = Wx(item[1].IsString() ? item[1].GetString() : "");
      link->Type = Wx(item[2].IsString() ? item[2].GetString() : "");
      wp.m_HyperlinkList->Append(link);
    }
  }
}

// IPv4 interfaces that are up: name -> addresses.
std::vector<std::pair<std::string, std::string>> ListInterfaces() {
  std::vector<std::pair<std::string, std::string>> result;
  ifaddrs* list = nullptr;
  if (getifaddrs(&list) != 0) return result;
  for (ifaddrs* it = list; it; it = it->ifa_next) {
    if (!it->ifa_addr || it->ifa_addr->sa_family != AF_INET) continue;
    if (!(it->ifa_flags & IFF_UP)) continue;
    char addr[INET_ADDRSTRLEN] = "";
    inet_ntop(AF_INET, &((sockaddr_in*)it->ifa_addr)->sin_addr, addr,
              sizeof addr);
    result.emplace_back(it->ifa_name, addr);
  }
  freeifaddrs(list);
  return result;
}

// "host", "host:port" or a full Zenoh endpoint -> Zenoh endpoints.
std::string ConnectEndpoints(const wxString& text) {
  std::string result;
  wxStringTokenizer tokens(text, " ,;");
  while (tokens.HasMoreTokens()) {
    std::string item = Utf8(tokens.GetNextToken().Trim().Trim(false));
    if (item.empty()) continue;
    if (item.find('/') == std::string::npos) {
      if (item.find(':') == std::string::npos) item += ":7447";
      item = "tcp/" + item;
    }
    result += (result.empty() ? "" : ",") + item;
  }
  return result;
}

// The host's GetpPrivateApplicationDataLocation() ignores --configdir and
// always names the default directory, which every instance on this account
// shares. Each instance needs its own state, so honour the option here.
wxString StateDir() {
  wxString dir;
  if (wxTheApp) {
    for (int i = 1; i < wxTheApp->argc; i++) {
      wxString arg = wxTheApp->argv[i];
      wxString rest;
      if (arg.StartsWith("--configdir=", &rest)) dir = rest;
      else if ((arg == "--configdir" || arg == "-c") && i + 1 < wxTheApp->argc)
        dir = wxTheApp->argv[i + 1];
      else if (arg.StartsWith("-c", &rest) && !rest.IsEmpty() &&
               !arg.StartsWith("--"))
        dir = rest;
    }
  }
  if (dir.IsEmpty() || !wxDirExists(dir))
    dir = *GetpPrivateApplicationDataLocation();
  return dir;
}

}  // namespace

// ---------------------------------------------------------------- lifecycle

void SyncTimer::Notify() { m_owner->OnTick(); }

sync_pi::sync_pi(void* ppimgr) : opencpn_plugin_120(ppimgr), m_timer(this) {
  wxFileName icon(GetPluginDataDir("sync_pi"), "sync_pi.svg");
  icon.AppendDir("data");
  m_bitmap = GetBitmapFromSVGFile(icon.GetFullPath(), 32, 32);
  if (!m_bitmap.IsOk()) m_bitmap = wxBitmap(32, 32);
}

sync_pi::~sync_pi() { CloseCore(); }

wxString sync_pi::GetShortDescription() {
  return _("Synchronise view, waypoints and routes between OpenCPN instances");
}

wxString sync_pi::GetLongDescription() {
  return _(
      "Keeps several running OpenCPN instances in step over the local\n"
      "network: chart position, zoom and rotation, display switches,\n"
      "waypoints, routes and measure-tool legs.");
}

int sync_pi::Init() {
  LoadConfig();

  wxFileName dir(GetPluginDataDir("sync_pi"), "");
  dir.AppendDir("data");
  wxString base = dir.GetFullPath();
  m_tool_id = InsertPlugInToolSVG(
      "Sync", base + "sync_pi.svg", base + "sync_pi_rollover.svg",
      base + "sync_pi_toggled.svg", wxITEM_CHECK, _("Sync view"), "", nullptr,
      -1, 0, this);
  SetToolbarItemState(m_tool_id, m_sync_view);

  m_evt.Bind(EVT_SYNC_N2K, [this](ObservedEvt& ev) { OnN2k(ev); });
  m_evt.Bind(EVT_SYNC_TUNNEL, [this](ObservedEvt& ev) { OnTunnelN2k(ev); });
  OpenCore();
  OpenNmea();
  m_timer.Start(kTickMs);

  return WANTS_TOOLBAR_CALLBACK | INSTALLS_TOOLBAR_TOOL | WANTS_PREFERENCES |
         WANTS_CONFIG | WANTS_ONPAINT_VIEWPORT | WANTS_LATE_INIT |
         WANTS_NMEA_SENTENCES | WANTS_AIS_SENTENCES | WANTS_OVERLAY_CALLBACK |
         WANTS_OPENGL_OVERLAY_CALLBACK;
}

void sync_pi::LateInit() {
  // Routes and waypoints are loaded only now; scanning earlier would see an
  // empty database and announce every known object as deleted.
  m_objects_ready = true;
}

bool sync_pi::DeInit() {
  m_timer.Stop();
  if (m_key_panel) m_key_panel->Destroy();
  m_key_panel = nullptr;
  m_n2k_listeners.clear();
  m_tunnel_listener.reset();
  SaveConfig();
  sc_chart_copy_close(m_copy);
  m_copy = nullptr;
  CloseCore();
  return true;
}

void sync_pi::LoadConfig() {
  wxFileConfig* conf = GetOCPNConfigObject();
  if (!conf) return;
  conf->SetPath("/PlugIns/Sync");
  conf->Read("SyncView", &m_sync_view, true);
  conf->Read("SyncDisplay", &m_sync_display, true);
  conf->Read("SyncObjects", &m_sync_objects, true);
  conf->Read("NodeName", &m_node_name, "");
  conf->Read("Forward", &m_forward, true);
  // Group/Port/Peers of versions up to 0.2 are deliberately not read: the
  // wire format changed, and 0.3 must not land on the old group.
  conf->Read("Udp", &m_udp, true);
  conf->Read("UdpGroup", &m_group, "239.192.77.68");
  conf->Read("UdpPort", &m_port, 27682);
  conf->Read("AllInterfaces", &m_all_ifaces, true);
  conf->Read("Interfaces", &m_ifaces, "");
  conf->Read("Zenoh", &m_zenoh, true);
  conf->Read("Namespace", &m_namespace, "default");
  conf->Read("Connect", &m_connect, "");
  conf->Read("ListenPort", &m_listen_port, 0);
  conf->Read("ShareNmea", &m_share_nmea, true);
  conf->Read("ReceiveNmea", &m_receive_nmea, true);
  conf->Read("N2kPgns", &m_n2k_pgns, kDefaultPgns);
  // WMHVD: the WMM plugin of every instance computes it for itself.
  conf->Read("NmeaExclude", &m_nmea_exclude, "WMHVD");
  conf->Read("Debug", &m_debug, false);
  conf->Read("NmeaRate", &m_nmea_rate, 300);
  conf->Read("Gateway", &m_gateway, false);
  conf->Read("GatewayPort", &m_gateway_port, 27690);
  conf->Read("GatewayToken", &m_gateway_token, "");
  conf->Read("GatewayReadToken", &m_gateway_read_token, "");
  conf->Read("GatewayAnnounce", &m_gateway_announce, true);
  conf->Read("GatewayChart", &m_gateway_chart, true);
  conf->Read("ShareCharts", &m_share_charts, false);
  conf->Read("ShareName", &m_share_name, "charts");
  conf->Read("FetchCharts", &m_fetch_from, "");
  conf->Read("FetchToken", &m_fetch_token, "");
  // The two views, as "lat lon scale rotation".
  auto read_view = [conf](const char* key, View* view) {
    wxString text;
    conf->Read(key, &text, "");
    wxArrayString f = wxStringTokenize(text, " ");
    double v[4] = {0, 0, 0, 0};
    if (f.size() != 4) return false;
    for (int i = 0; i < 4; i++)
      if (!f[i].ToCDouble(&v[i])) return false;
    if (v[2] <= 0 || std::fabs(v[0]) > 90 || std::fabs(v[1]) > 360) return false;
    view->lat = v[0];
    view->lon = v[1];
    view->ppm = v[2];
    view->rot = v[3];
    return true;
  };
  m_have_local_view = read_view("LocalView", &m_local_view);
  m_have_remote_view = read_view("SharedView", &m_remote_view);
  conf->Read("Keys", &m_keys, kDefaultKeys);
  conf->Read("KeyLabels", &m_key_labels, "");
  m_gateway_port = std::clamp(m_gateway_port, 1, 65535);
  conf->Read("TunnelN2k", &m_tunnel_n2k, 1);
  conf->Read("TunnelN2kPgn", &m_tunnel_n2k_pgn, 130816);
  conf->Read("TunnelN2kRate", &m_tunnel_n2k_rate, 400);
  conf->Read("Tunnel0183", &m_tunnel_0183, 1);
  conf->Read("Tunnel0183Rate", &m_tunnel_0183_rate, 160);
  conf->Read("TunnelNmea", &m_tunnel_nmea, false);
  // Fast-packet PGNs free for this: proprietary broadcast, 130816-131071.
  if (m_tunnel_n2k_pgn < 130816 || m_tunnel_n2k_pgn > 131071)
    m_tunnel_n2k_pgn = 130816;
  m_tunnel_n2k = std::clamp(m_tunnel_n2k, 0, 2);
  m_tunnel_0183 = std::clamp(m_tunnel_0183, 0, 2);
  m_tunnel_n2k_rate = std::clamp(m_tunnel_n2k_rate, 50, 20000);
  m_tunnel_0183_rate = std::clamp(m_tunnel_0183_rate, 20, 20000);
  m_nmea_rate = std::clamp(m_nmea_rate, 1, 1000000);
#ifdef __ANDROID__
  // Every Android device calls itself "localhost": take its model's name.
  if (m_node_name.IsEmpty() || m_node_name == "localhost") {
    char model[PROP_VALUE_MAX] = "";
    __system_property_get("ro.product.model", model);
    m_node_name = wxString::FromUTF8(model);
  }
#endif
  if (m_node_name.IsEmpty()) m_node_name = wxGetHostName().BeforeFirst('.');
}

void sync_pi::SaveConfig() {
  wxFileConfig* conf = GetOCPNConfigObject();
  if (!conf) return;
  conf->SetPath("/PlugIns/Sync");
  conf->Write("SyncView", m_sync_view);
  conf->Write("SyncDisplay", m_sync_display);
  conf->Write("SyncObjects", m_sync_objects);
  conf->Write("NodeName", m_node_name);
  conf->Write("Forward", m_forward);
  conf->Write("Udp", m_udp);
  conf->Write("UdpGroup", m_group);
  conf->Write("UdpPort", m_port);
  conf->Write("AllInterfaces", m_all_ifaces);
  conf->Write("Interfaces", m_ifaces);
  conf->Write("Zenoh", m_zenoh);
  conf->Write("Namespace", m_namespace);
  conf->Write("Connect", m_connect);
  conf->Write("ListenPort", m_listen_port);
  conf->Write("ShareNmea", m_share_nmea);
  conf->Write("ReceiveNmea", m_receive_nmea);
  conf->Write("N2kPgns", m_n2k_pgns);
  conf->Write("NmeaExclude", m_nmea_exclude);
  conf->Write("NmeaRate", m_nmea_rate);
  conf->Write("Gateway", m_gateway);
  conf->Write("GatewayPort", m_gateway_port);
  conf->Write("GatewayToken", m_gateway_token);
  conf->Write("GatewayReadToken", m_gateway_read_token);
  conf->Write("GatewayAnnounce", m_gateway_announce);
  conf->Write("GatewayChart", m_gateway_chart);
  conf->Write("ShareCharts", m_share_charts);
  conf->Write("ShareName", m_share_name);
  conf->Write("FetchCharts", m_fetch_from);
  conf->Write("FetchToken", m_fetch_token);
  auto write_view = [conf](const char* key, bool have, const View& view) {
    if (have)
      conf->Write(key, wxString::FromCDouble(view.lat, 7) + " " +
                           wxString::FromCDouble(view.lon, 7) + " " +
                           wxString::FromCDouble(view.ppm, 10) + " " +
                           wxString::FromCDouble(view.rot, 5));
  };
  write_view("LocalView", m_have_local_view, m_local_view);
  write_view("SharedView", m_have_remote_view, m_remote_view);
  conf->Write("Keys", m_keys);
  conf->Write("KeyLabels", m_key_labels);
  conf->Write("TunnelN2k", m_tunnel_n2k);
  conf->Write("TunnelN2kPgn", m_tunnel_n2k_pgn);
  conf->Write("TunnelN2kRate", m_tunnel_n2k_rate);
  conf->Write("Tunnel0183", m_tunnel_0183);
  conf->Write("Tunnel0183Rate", m_tunnel_0183_rate);
  conf->Write("TunnelNmea", m_tunnel_nmea);
}

void sync_pi::OpenCore() {
  CloseCore();
  std::string name = Utf8(m_node_name), group = Utf8(m_group);
  std::string ifaces = Utf8(m_ifaces), ns = Utf8(m_namespace);
  std::string connect = ConnectEndpoints(m_connect);
  wxFileName state_file(StateDir(), "sync_pi_state2.txt");
  std::string state = Utf8(state_file.GetFullPath());

  sc_config cfg;
  memset(&cfg, 0, sizeof cfg);
  cfg.name = name.c_str();
  cfg.version = uint16_t(SYNC_PI_VERSION_MAJOR * 256 + SYNC_PI_VERSION_MINOR);
  cfg.forward = m_forward;
  cfg.state_path = state.c_str();
  cfg.udp = m_udp;
  cfg.udp_group = group.c_str();
  cfg.udp_port = uint16_t(m_port);
  cfg.all_ifaces = m_all_ifaces;
  cfg.ifaces = ifaces.c_str();
  cfg.zenoh = m_zenoh;
  cfg.zenoh_namespace = ns.c_str();
  cfg.zenoh_connect = connect.c_str();
  cfg.zenoh_listen_port = uint16_t(m_listen_port);
  cfg.zenoh_multicast = 1;
  cfg.nmea_rate = uint32_t(m_nmea_rate);
  m_core = sc_open(&cfg);
  m_nodes_logged.clear();
  m_bus_logged.clear();

  // Links through the instrument buses. The host's connections they use
  // are looked up while running: connections come and go.
  uint32_t flags = m_tunnel_nmea ? SC_TUNNEL_NMEA : 0;
  auto calls = [](int mode) { return mode == 2 ? uint32_t(SC_TUNNEL_CALL) : 0; };
  m_core_n2k = m_core_0183 = -1;
  if (m_tunnel_n2k)
    m_core_n2k = sc_tunnel_open(m_core, SC_TUNNEL_N2K, m_tunnel_n2k_pgn,
                                m_tunnel_n2k_rate, flags | calls(m_tunnel_n2k));
  if (m_tunnel_0183)
    m_core_0183 = sc_tunnel_open(m_core, SC_TUNNEL_0183, 0, m_tunnel_0183_rate,
                                 flags | calls(m_tunnel_0183));
  m_tunnel_listener.reset();
  if (m_core_n2k >= 0)
    m_tunnel_listener =
        GetListener(NMEA2000Id(m_tunnel_n2k_pgn), EVT_SYNC_TUNNEL, &m_evt);
  m_n2k_drivers.clear();
  m_0183_drivers.clear();
  m_drivers_sought = 0;
  m_tunnels_logged.clear();
  OpenGateway();
  wxLogMessage("sync_pi %d.%d: node %016llx \"%s\": %s", SYNC_PI_VERSION_MAJOR,
               SYNC_PI_VERSION_MINOR, (unsigned long long)sc_id(m_core),
               m_node_name, sc_describe(m_core));
}

// The MBTiles charts in the host's chart directories (two levels deep),
// one path per line: what the gateway serves as tiles.
std::string sync_pi::ChartFiles() const {
  std::string charts;
  for (const wxString& dir : GetChartDBDirArrayString()) {
    wxArrayString found;
    if (wxFileName(dir).GetExt().Lower() == "mbtiles") found.Add(dir);
    if (wxDir::Exists(dir)) {
      wxDir::GetAllFiles(dir, &found, "*.mbtiles", wxDIR_FILES);
      wxDir top(dir);
      wxString name;
      for (bool more = top.GetFirst(&name, "", wxDIR_DIRS); more;
           more = top.GetNext(&name))
        wxDir::GetAllFiles(wxFileName(dir, name).GetFullPath(), &found,
                           "*.mbtiles", wxDIR_FILES);
    }
    for (const wxString& file : found) charts += Utf8(file) + "\n";
  }
  return charts;
}

// Where the copies of other hosts' chart groups are kept.
wxString sync_pi::ChartsFolder() const {
  wxFileName folder(StateDir(), "");
  folder.AppendDir("sync-charts");
  return folder.GetPath();
}

// The host's chart directories, one path per line: what another host may
// copy as files. Entries that are single files are left out, and so are the
// copies of other hosts' charts: two hosts that share and fetch would hand
// them back and forth.
std::string sync_pi::ChartDirs() const {
  std::string dirs;
  wxString copies = ChartsFolder() + wxFileName::GetPathSeparator();
  for (const wxString& dir : GetChartDBDirArrayString())
    if (wxDir::Exists(dir) && !dir.StartsWith(copies))
      dirs += Utf8(dir) + "\n";
  return dirs;
}

// Keeps a copy of the chart group named in FetchCharts
// ("address:port/group"): once the chart database is there, then every
// hour, sooner after a failure. The directories of the copy are added to
// OpenCPN's chart directories. Called every second.
void sync_pi::FetchCharts() {
  const int64_t now = WallMs();
  if (m_copy) {
    sc_chart_copy_state state;
    sc_chart_copy_poll(m_copy, &state);
    if (state.state == SC_COPY_RUNNING) return;
    // Everything of the copy is taken and the copy closed before OpenCPN
    // is asked to update its chart database below: that shows a progress
    // dialog, and timer ticks come in while it does.
    const bool done = state.state == SC_COPY_DONE;
    const bool fetched = state.fetched != 0;
    const wxString copy_folder = Wx(state.folder);
    std::string said;
    if (done) {
      said = state.fetched
                 ? Utf8(wxString::Format("%u of %u files fetched into %s",
                                         state.fetched, state.files,
                                         Wx(state.folder)))
                 : Utf8(wxString::Format("%u files, up to date", state.files));
      m_copy_next = now + 3600 * 1000;
    } else {
      said = state.message;
      m_copy_next = now + 60 * 1000;
    }
    if (said != m_copy_said) {
      m_copy_said = said;
      wxLogMessage("sync_pi: charts from %s: %s", m_fetch_from, Wx(said));
    }
    sc_chart_copy_close(m_copy);
    m_copy = nullptr;
    if (!done) return;
    // The first level of the copy is the other host's chart directories.
    wxArrayString known = GetChartDBDirArrayString();
    bool added = false;
    wxDir folder(copy_folder);
    wxString name;
    for (bool more = folder.IsOpened() && folder.GetFirst(&name, "", wxDIR_DIRS);
         more; more = folder.GetNext(&name)) {
      wxString dir = wxFileName(copy_folder, name).GetFullPath();
      if (known.Index(dir) != wxNOT_FOUND) continue;
      known.Add(dir);
      added = true;
    }
    // AddChartDirectory() and ForceChartDBUpdate() only act on an open
    // options dialog; this one updates the database now, and the database
    // keeps the directories over a restart. It takes as long as OpenCPN
    // needs to look through the new charts, and shows its progress.
    if (added || fetched) UpdateChartDBInplace(known, false, true);
    return;
  }
  // Not before OpenCPN has its chart database: it is updated at the end.
  if (m_fetch_from.IsEmpty() || now < m_copy_next ||
      m_ticks < 60000 / kTickMs)
    return;
  wxString group;
  wxString host = m_fetch_from.BeforeFirst('/', &group);
  wxFileName::Mkdir(ChartsFolder(), wxS_DIR_DEFAULT, wxPATH_MKDIR_FULL);
  m_copy = sc_chart_copy_start(Utf8(host).c_str(), Utf8(m_fetch_token).c_str(),
                               Utf8(group).c_str(), Utf8(ChartsFolder()).c_str());
  if (!m_copy) {
    m_copy_next = now + 3600 * 1000;
    wxLogMessage("sync_pi: FetchCharts is not \"address:port/group\": %s",
                 m_fetch_from);
  }
}

// Tells the gateway which chart directories to give out as files, when
// that differs from what it was last told.
void sync_pi::ShareCharts() {
  if (!m_core || !m_gateway_open) return;
  std::string name = Utf8(m_share_name);
  std::string shared = m_share_charts && !name.empty() ? ChartDirs() : "";
  if (!shared.empty()) shared = name + "\n" + shared;
  if (shared == m_shared) return;
  m_shared = shared;
  if (shared.empty()) {
    sc_gateway_share(m_core, nullptr, nullptr);
    wxLogMessage("sync_pi: chart files are not shared");
  } else {
    std::string dirs = shared.substr(name.size() + 1);
    sc_gateway_share(m_core, name.c_str(), dirs.c_str());
    wxLogMessage("sync_pi: sharing chart files as \"%s\": %d directories",
                 m_share_name,
                 int(std::count(dirs.begin(), dirs.end(), '\n')));
  }
}

void sync_pi::OpenGateway() {
  m_shared.clear();
  m_gateway_open = 0;
  if (!m_gateway) return;
  if (m_gateway_token.IsEmpty()) {
    // First use: without a control token nobody could steer.
    std::random_device random;
    for (int i = 0; i < 4; i++)
      m_gateway_token += wxString::Format("%08x", unsigned(random()));
    SaveConfig();
  }
  m_gateway_charts = ChartFiles();
  std::string control = Utf8(m_gateway_token);
  std::string read = Utf8(m_gateway_read_token);
  sc_gateway cfg;
  memset(&cfg, 0, sizeof cfg);
  cfg.port = uint16_t(m_gateway_port);
  cfg.control_token = control.c_str();
  cfg.read_token = read.c_str();
  cfg.tiles = m_gateway_charts.c_str();
  cfg.announce = m_gateway_announce;
  // The web client installed with the plugin.
  wxFileName web(GetPluginDataDir("sync_pi"), "");
  web.AppendDir("data");
  web.AppendDir("web");
  std::string web_root = Utf8(web.GetPath());
  if (web.DirExists()) cfg.web_root = web_root.c_str();
  m_gateway_open = sc_gateway_open(m_core, &cfg);
  if (m_gateway_open)
    wxLogMessage("sync_pi: %s", sc_gateway_status(m_core));
  else
    wxLogMessage("sync_pi: gateway not opened: %s", sc_describe(m_core));
  ShareCharts();
}

void sync_pi::CloseCore() {
  if (m_core && m_bus_logged != sc_bus_status(m_core))
    wxLogMessage("sync_pi: nmea: %s", sc_bus_status(m_core));
  if (m_core && !m_tunnels_logged.empty())
    wxLogMessage("sync_pi: tunnels: %s", sc_tunnel_status(m_core));
  if (m_core) sc_close(m_core);  // saves the state, closes the transports
  m_core = nullptr;
}

void sync_pi::OnToolbarToolCallback(int id) {
  if (id == m_tool_id) SetFollow(!m_sync_view);
}

// Show the shared view or this instance's own: the toolbar toggle, the
// hardware switch and a key all end here. Each view stays as it was left:
// switching to the shared one goes where the others are looking now,
// switching back returns to where this instance looked on its own.
void sync_pi::SetFollow(bool follow) {
  if (follow == m_sync_view) return;
  m_sync_view = follow;
  SetToolbarItemState(m_tool_id, m_sync_view);
  m_have_display = false;
  if (m_sync_view && m_have_remote_view) ApplyView(m_remote_view);
  if (!m_sync_view && m_have_local_view) ApplyView(m_local_view);
  SaveConfig();
}

wxString sync_pi::NodesText() {
  wxString text;
  wxStringTokenizer lines(Wx(sc_nodes(m_core)), "\n");
  while (lines.HasMoreTokens()) {
    wxArrayString f = wxStringTokenize(lines.GetNextToken(), "\t",
                                       wxTOKEN_RET_EMPTY_ALL);
    if (f.size() < 5) continue;
    wxString name = f[0].IsEmpty() ? wxString("?") : f[0];
    text += wxString::Format("%s  %s  [%s]  %s  %ss", name, f[1],
                             f[2].Right(8), f[3], f[4]);
    if (f.size() > 5 && f[5] == "1")
      text += "  " + _("(same instruments as this node)");
    text += "\n";
  }
  if (text.IsEmpty())
    text = _("No other nodes heard yet.") + "\n";
  else
    text += _("NMEA: ") + Wx(sc_bus_status(m_core)) + "\n";
  wxString clients = Wx(sc_gateway_status(m_core));
  if (!clients.IsEmpty()) text += clients + "\n";
  wxString tunnels = Wx(sc_tunnel_status(m_core));
  if (!tunnels.IsEmpty()) {
    tunnels.Replace("; ", "\n");
    text += tunnels + "\n";
    text += wxString::Format(
        _("Connections a link can transmit on: %d NMEA 2000, %d NMEA 0183"),
        int(m_n2k_drivers.size()), int(m_0183_drivers.size())) + "\n";
  }
  return text;
}

void sync_pi::ShowPreferencesDialog(wxWindow* parent) {
  wxDialog dlg(parent, wxID_ANY, _("Sync preferences"), wxDefaultPosition,
               wxDefaultSize, wxDEFAULT_DIALOG_STYLE | wxRESIZE_BORDER);
  auto* outer = new wxBoxSizer(wxVERTICAL);
  auto* book = new wxNotebook(&dlg, wxID_ANY);
  outer->Add(book, 0, wxEXPAND | wxALL, 8);
  // The controls below go to the page opened last.
  wxWindow* page = nullptr;
  wxBoxSizer* top = nullptr;
  auto tab = [&](const wxString& title) {
    page = new wxPanel(book);
    top = new wxBoxSizer(wxVERTICAL);
    page->SetSizer(top);
    book->AddPage(page, title);
  };
  auto check = [&](const wxString& label, bool value) {
    auto* box = new wxCheckBox(page, wxID_ANY, label);
    box->SetValue(value);
    top->Add(box, 0, wxLEFT | wxRIGHT | wxTOP, 8);
    return box;
  };
  auto grid_of = [&]() {
    auto* grid = new wxFlexGridSizer(2, 6, 8);
    grid->AddGrowableCol(1, 1);
    top->Add(grid, 0, wxEXPAND | wxALL, 8);
    return grid;
  };
  auto field = [&](wxFlexGridSizer* grid, const wxString& label,
                   const wxString& value) {
    auto* ctrl = new wxTextCtrl(page, wxID_ANY, value, wxDefaultPosition,
                                wxSize(320, -1));
    grid->Add(new wxStaticText(page, wxID_ANY, label), 0,
              wxALIGN_CENTER_VERTICAL);
    grid->Add(ctrl, 1, wxEXPAND);
    return ctrl;
  };
  auto choice = [&](wxFlexGridSizer* grid, const wxString& label,
                    const wxArrayString& items, int value) {
    auto* ctrl = new wxChoice(page, wxID_ANY, wxDefaultPosition, wxDefaultSize,
                              items);
    ctrl->SetSelection(value);
    grid->Add(new wxStaticText(page, wxID_ANY, label), 0,
              wxALIGN_CENTER_VERTICAL);
    grid->Add(ctrl, 0);
    return ctrl;
  };

  tab(_("Sync"));

  auto* view =
      check(_("Follow chart position, zoom and rotation"), m_sync_view);
  auto* display = check(
      _("Follow display switches (grid, AIS, tides, ENC...)"), m_sync_display);
  auto* objects = check(
      _("Synchronise waypoints, routes and measurements"), m_sync_objects);
  auto* name = field(grid_of(), _("Name of this node"), m_node_name);

  tab(_("Networks"));
  auto* forward = check(
      _("Pass messages on between networks (this node joins them)"), m_forward);
  top->AddSpacer(8);
  top->Add(new wxStaticLine(page), 0, wxEXPAND | wxLEFT | wxRIGHT, 8);

  // Local networks: multicast on the chosen interfaces. Names that are
  // configured but absent right now (an unplugged link) stay listed so that
  // saving does not drop them.
  auto* udp = check(_("Local networks (UDP multicast)"), m_udp);
  auto* udp_grid = grid_of();
  auto* group = field(udp_grid, _("Multicast group"), m_group);
  auto* port = field(udp_grid, _("UDP port"), wxString::Format("%d", m_port));
  auto* all_ifaces = check(_("Use every network interface"), m_all_ifaces);
  wxArrayString iface_names, iface_labels;
  for (const auto& iface : ListInterfaces()) {
    int at = iface_names.Index(Wx(iface.first));
    if (at == wxNOT_FOUND) {
      iface_names.Add(Wx(iface.first));
      iface_labels.Add(Wx(iface.first + "  " + iface.second));
    } else {
      iface_labels[at] += Wx(", " + iface.second);
    }
  }
  wxArrayString chosen;
  wxStringTokenizer tokens(m_ifaces, " ,;");
  while (tokens.HasMoreTokens()) {
    wxString item = tokens.GetNextToken().Trim().Trim(false);
    if (item.IsEmpty()) continue;
    chosen.Add(item);
    if (iface_names.Index(item) == wxNOT_FOUND) {
      iface_names.Add(item);
      iface_labels.Add(item + "  " + _("(not present)"));
    }
  }
  auto* ifaces = new wxCheckListBox(page, wxID_ANY, wxDefaultPosition,
                                    wxSize(-1, 100), iface_labels);
  for (size_t i = 0; i < iface_names.size(); i++)
    ifaces->Check(i, m_all_ifaces || chosen.Index(iface_names[i]) != wxNOT_FOUND);
  ifaces->Enable(!m_all_ifaces);
  all_ifaces->Bind(wxEVT_CHECKBOX, [ifaces](wxCommandEvent& ev) {
    ifaces->Enable(!ev.IsChecked());
  });
  top->Add(ifaces, 0, wxEXPAND | wxLEFT | wxRIGHT | wxTOP, 8);
  top->AddSpacer(8);
  top->Add(new wxStaticLine(page), 0, wxEXPAND | wxLEFT | wxRIGHT, 8);

  auto* zenoh = check(_("Across networks and VPN (Zenoh)"), m_zenoh);
  auto* zenoh_grid = grid_of();
  auto* ns = field(zenoh_grid, _("Network name"), m_namespace);
  auto* connect =
      field(zenoh_grid, _("Known addresses (host[:port])"), m_connect);
  auto* listen = field(zenoh_grid, _("Fixed listening port (0 = any)"),
                       wxString::Format("%d", m_listen_port));

  tab(_("NMEA"));
  auto* share = check(
      _("Share the NMEA data this OpenCPN receives with the other nodes"),
      m_share_nmea);
  auto* receive = check(
      _("Use the NMEA data the other nodes receive"), m_receive_nmea);
  auto* nmea_grid = grid_of();
  auto* pgns = field(nmea_grid, _("NMEA 2000 PGNs to share"), m_n2k_pgns);
  auto* exclude = field(nmea_grid, _("Sentences not to share (e.g. WMHVD)"),
                        m_nmea_exclude);
  top->Add(new wxStaticLine(page), 0, wxEXPAND | wxLEFT | wxRIGHT, 8);

  // Links to nodes that share an instrument bus with this one but no
  // network. They use the data connections configured in the host.
  auto* note = new wxStaticText(
      page, wxID_ANY,
      _("Nodes without a network between them can talk through an instrument\n"
        "bus both are connected to. Such a link transmits only while another\n"
        "node is heard on the bus; for two nodes to find each other, at\n"
        "least one of them has to call."));
  top->Add(note, 0, wxALL, 8);
  wxArrayString modes;
  modes.Add(_("Off"));
  modes.Add(_("Answer when another node calls"));
  modes.Add(_("Call other nodes"));
  auto* tunnel_grid = grid_of();
  auto* tunnel_n2k =
      choice(tunnel_grid, _("Link through NMEA 2000"), modes, m_tunnel_n2k);
  auto* tunnel_0183 =
      choice(tunnel_grid, _("Link through NMEA 0183"), modes, m_tunnel_0183);
  auto* tunnel_nmea = check(
      _("Send the NMEA data of other nodes through these links as well"),
      m_tunnel_nmea);
  top->Add(new wxStaticLine(page), 0, wxEXPAND | wxLEFT | wxRIGHT | wxTOP, 8);
  // A control panel on the bus: what its keys do here.
  auto* keys_grid = grid_of();
  auto* keys = field(keys_grid, _("Keys of a control panel (caption=action, ...)"), m_keys);
  wxArrayString edges;
  edges.Add(_("Not shown"));
  edges.Add(_("Left edge"));
  edges.Add(_("Right edge"));
  edges.Add(_("Top edge"));
  edges.Add(_("Bottom edge"));
  const wxString edge_names[] = {"", "left", "right", "top", "bottom"};
  int edge = 0;
  for (int i = 1; i < 5; i++)
    if (m_key_labels.IsSameAs(edge_names[i], false)) edge = i;
  auto* key_labels = choice(keys_grid, _("Captions for the keys"), edges, edge);
  top->AddSpacer(8);

  tab(_("Clients"));
  auto* gateway = check(
      _("Let browsers and phones connect to this node (client gateway)"),
      m_gateway);
  auto* gateway_grid = grid_of();
  auto* gateway_port = field(gateway_grid, _("TCP port"),
                             wxString::Format("%d", m_gateway_port));
  auto* gateway_token = field(
      gateway_grid, _("Control token (needed to steer)"), m_gateway_token);
  auto* gateway_read = field(
      gateway_grid, _("Viewing token (empty: anybody may watch)"),
      m_gateway_read_token);
  auto* announce = check(_("Announce on the local networks (DNS-SD)"),
                         m_gateway_announce);
  auto* chart = check(_("Show the chart as drawn here in the clients"),
                      m_gateway_chart);
  auto* share_files = check(
      _("Let other hosts copy the chart files of this OpenCPN"),
      m_share_charts);
  auto* share_grid = grid_of();
  auto* share_name =
      field(share_grid, _("Name of the shared chart group"), m_share_name);
  auto* fetch_from = field(
      share_grid, _("Keep a copy of the charts of (address:port/group)"),
      m_fetch_from);
  auto* fetch_token =
      field(share_grid, _("Viewing token of that host"), m_fetch_token);
  // Where to point a browser, one line per address of this host.
  wxString addresses;
  if (m_gateway_open) {
    for (const auto& iface : ListInterfaces())
      addresses += wxString::Format("http://%s:%d/?token=%s\n", Wx(iface.second),
                                    m_gateway_open, m_gateway_token);
  } else {
    addresses = m_gateway ? _("The gateway could not be opened; see the log.")
                          : _("Not running.");
  }
  auto* where = new wxTextCtrl(page, wxID_ANY, addresses, wxDefaultPosition,
                               wxSize(-1, 110), wxTE_MULTILINE | wxTE_READONLY);
  top->Add(where, 1, wxEXPAND | wxALL, 8);

  top = outer;
  top->Add(new wxStaticText(&dlg, wxID_ANY, _("Nodes heard")), 0,
           wxLEFT | wxRIGHT, 8);
  auto* nodes = new wxTextCtrl(&dlg, wxID_ANY, NodesText(), wxDefaultPosition,
                               wxSize(-1, 120), wxTE_MULTILINE | wxTE_READONLY);
  top->Add(nodes, 1, wxEXPAND | wxLEFT | wxRIGHT | wxTOP, 8);
  wxTimer refresh(&dlg);
  dlg.Bind(wxEVT_TIMER, [this, nodes](wxTimerEvent&) {
    wxString text = NodesText();
    if (text != nodes->GetValue()) nodes->ChangeValue(text);
  });
  refresh.Start(1000);

  top->Add(dlg.CreateButtonSizer(wxOK | wxCANCEL), 0, wxEXPAND | wxALL, 8);
  dlg.SetSizerAndFit(top);
  if (m_debug) {  // which page to look at, see DebugPrefs
    long shown = 0;
    if (wxFileConfig* conf = GetOCPNConfigObject())
      conf->Read("/PlugIns/Sync/DebugPrefsTab", &shown, 0);
    book->SetSelection(size_t(std::clamp(shown, 0L, 3L)));
  }

  int result = dlg.ShowModal();
  refresh.Stop();
  if (result != wxID_OK) return;

  m_sync_view = view->GetValue();
  m_sync_display = display->GetValue();
  m_sync_objects = objects->GetValue();
  m_share_nmea = share->GetValue();
  m_receive_nmea = receive->GetValue();
  m_n2k_pgns = pgns->GetValue().Trim();
  m_nmea_exclude = exclude->GetValue().Trim();
  OpenNmea();

  // Everything below changes the links: compare, then reopen once.
  auto links = [this]() {
    return wxString::Format("%s|%d|%d|%s|%d|%d|%s|%d|%s|%s|%d|%d|%d|%d",
                            m_node_name, m_forward, m_udp, m_group, m_port,
                            m_all_ifaces, m_ifaces, m_zenoh, m_namespace,
                            m_connect, m_listen_port, m_tunnel_n2k,
                            m_tunnel_0183, m_tunnel_nmea) +
           wxString::Format("|%d|%d|%s|%s|%d", m_gateway, m_gateway_port,
                            m_gateway_token, m_gateway_read_token,
                            m_gateway_announce);
  };
  wxString before = links();
  auto number = [](wxTextCtrl* ctrl, int low, int high, int* value) {
    long parsed = 0;
    if (ctrl->GetValue().ToLong(&parsed) && parsed >= low && parsed <= high)
      *value = int(parsed);
  };
  if (!name->GetValue().Trim().IsEmpty()) m_node_name = name->GetValue().Trim();
  m_forward = forward->GetValue();
  m_udp = udp->GetValue();
  m_group = group->GetValue().Trim();
  number(port, 1, 65535, &m_port);
  m_all_ifaces = all_ifaces->GetValue();
  if (!m_all_ifaces) {
    m_ifaces.Clear();
    for (size_t i = 0; i < iface_names.size(); i++)
      if (ifaces->IsChecked(i))
        m_ifaces += (m_ifaces.IsEmpty() ? "" : ",") + iface_names[i];
  }
  m_zenoh = zenoh->GetValue();
  if (!ns->GetValue().Trim().IsEmpty()) m_namespace = ns->GetValue().Trim();
  m_connect = connect->GetValue().Trim();
  number(listen, 0, 65535, &m_listen_port);
  m_tunnel_n2k = std::max(0, tunnel_n2k->GetSelection());
  m_tunnel_0183 = std::max(0, tunnel_0183->GetSelection());
  m_tunnel_nmea = tunnel_nmea->GetValue();
  m_keys = keys->GetValue().Trim();
  m_key_labels = edge_names[std::clamp(key_labels->GetSelection(), 0, 4)];
  m_gateway = gateway->GetValue();
  number(gateway_port, 1, 65535, &m_gateway_port);
  m_gateway_token = gateway_token->GetValue().Trim();
  m_gateway_read_token = gateway_read->GetValue().Trim();
  m_gateway_announce = announce->GetValue();
  m_gateway_chart = chart->GetValue();
  m_share_charts = share_files->GetValue();
  m_share_name = share_name->GetValue().Trim();
  if (m_fetch_from != fetch_from->GetValue().Trim() ||
      m_fetch_token != fetch_token->GetValue().Trim()) {
    m_fetch_from = fetch_from->GetValue().Trim();
    m_fetch_token = fetch_token->GetValue().Trim();
    m_copy_next = 0;
    m_copy_said.clear();
  }

  m_have_display = false;
  SetToolbarItemState(m_tool_id, m_sync_view);
  SaveConfig();
  if (before != links())
    OpenCore();
  else
    ShareCharts();
}

// --------------------------------------------------------------------- tick

void sync_pi::OnTick() {
  m_ticks++;
  if (!m_core) return;

  sc_poll(m_core);
  sc_event event;
  while (sc_next_event(m_core, &event)) OnEvent(event);

  // Who is reachable, and how, belongs in the log whenever it changes.
  if (m_ticks % (5000 / kTickMs) == 0) {
    std::string nodes;
    wxStringTokenizer lines(Wx(sc_nodes(m_core)), "\n");
    while (lines.HasMoreTokens()) {
      wxArrayString f = wxStringTokenize(lines.GetNextToken(), "\t",
                                         wxTOKEN_RET_EMPTY_ALL);
      if (f.size() < 5) continue;
      nodes += (nodes.empty() ? "" : "; ") +
               Utf8(f[0].IsEmpty() ? f[2].Right(8) : f[0]) + " [" +
               Utf8(f[3]) + "]" +
               (f.size() > 5 && f[5] == "1" ? " same instruments" : "");
    }
    if (nodes != m_nodes_logged) {
      m_nodes_logged = nodes;
      wxLogMessage("sync_pi: nodes: %s", nodes.empty() ? "none" : nodes.c_str());
    }
    std::string status = sc_tunnel_status(m_core);
    std::string tunnels = TunnelStates(status);
    if (tunnels != m_tunnels_logged) {
      m_tunnels_logged = tunnels;
      wxLogMessage("sync_pi: tunnels: %s", status.c_str());
    }
  }
  PumpTunnels();
  if (m_ticks % (1000 / kTickMs) == 0) FetchCharts();
  // The host's chart list changes while it runs (and is not there yet when
  // the plugin starts with a fresh chart database).
  if (m_gateway_open && m_ticks % (30000 / kTickMs) == 100) {
    std::string charts = ChartFiles();
    if (charts != m_gateway_charts) {
      m_gateway_charts = charts;
      sc_gateway_charts(m_core, charts.c_str());
      wxLogMessage("sync_pi: %s", sc_gateway_status(m_core));
    }
    ShareCharts();
  }
  if (m_ticks % (60000 / kTickMs) == 0) {
    std::string bus = sc_bus_status(m_core);
    if (bus != m_bus_logged) {
      m_bus_logged = bus;
      wxLogMessage("sync_pi: nmea: %s", bus.c_str());
    }
  }

  // For looking at the dialog without clicking through the host's options.
  if (m_debug && m_ticks == 8000 / kTickMs) {
    bool show = false;
    if (wxFileConfig* conf = GetOCPNConfigObject())
      conf->Read("/PlugIns/Sync/DebugPrefs", &show, false);
    if (show) ShowPreferencesDialog(GetOCPNCanvasWindow());
  }

  // A chart at rest is not redrawn by the host; a client that waits for a
  // picture (it just connected, or the last one is old) gets one drawn.
  if (m_ticks % (1000 / kTickMs) == 0 && m_gateway_open && m_gateway_chart &&
      WallMs() - m_chart_sent >= 5000 && sc_gateway_wants(m_core, "chart") &&
      GetCanvasCount() > 0) {
    if (m_debug) wxLogMessage("sync_pi: asking the host to draw its chart");
    if (!m_chart_asked) m_chart_asked = WallMs();
    RequestRefresh(GetCanvasByIndex(0));
  }
  if (m_ticks % (1000 / kTickMs) == 10) GrabChart();
  if (m_ticks % (1000 / kTickMs) == 5) PlaceKeyLabels();

  if (m_ticks % 2 == 0 && m_view_dirty) SendView();
  if (m_ticks % (1000 / kTickMs) == 0) PollDisplay();
  if (m_objects_ready && m_sync_objects && m_ticks % (2000 / kTickMs) == 0)
    ScanObjects();
}

void sync_pi::OnEvent(const sc_event& event) {
  switch (event.type) {
    case SC_EVENT_VIEW: {
      View view;
      view.lat = event.lat;
      view.lon = event.lon;
      view.ppm = event.ppm;
      view.rot = event.rot;
      m_remote_view = view;
      m_have_remote_view = true;
      if (m_sync_view) ApplyView(view);
      break;
    }
    case SC_EVENT_DISPLAY: {
      if (!m_sync_view || !m_sync_display) break;
      Display display;
      for (int i = 0; i < 10; i++) display.flag[i] = event.flags & (1 << i);
      display.category = event.category;
      ApplyDisplay(display);
      break;
    }
    case SC_EVENT_APPLY: {
      std::string guid = event.guid;
      char kind = event.obj_kind == 'r' ? 'r' : 'w';
      // Replacing the route being navigated would silently deactivate it;
      // the core offers the change again after the next scan.
      bool busy = kind == 'r' && GetActiveRouteGUID() == Wx(guid);
      std::string json((const char*)event.data, event.len);
      if (!m_objects_ready || !m_sync_objects || busy ||
          !ApplyObject(kind, guid, json, event.temporary)) {
        if (m_objects_ready && m_sync_objects && !busy &&
            m_failed_logged.insert(guid).second)
          wxLogMessage("sync_pi: could not apply %c %s", kind, guid.c_str());
        sc_object_deferred(m_core, guid.c_str());
        break;
      }
      // Tell the core what the host made of it, so that the next scan does
      // not take the host's rounding for a local edit.
      std::string local;
      if (SerialiseObject(kind, guid, &local, nullptr, nullptr))
        sc_object_applied(m_core, guid.c_str(), (const uint8_t*)local.data(),
                          local.size());
      else
        sc_object_applied(m_core, guid.c_str(), event.data, event.len);
      if (GetCanvasCount() > 0) RequestRefresh(GetCanvasByIndex(0));
      break;
    }
    case SC_EVENT_DELETE: {
      std::string guid = event.guid;
      char kind = event.obj_kind == 'r' ? 'r' : 'w';
      bool busy = kind == 'r' && GetActiveRouteGUID() == Wx(guid);
      if (!m_objects_ready || !m_sync_objects || busy ||
          !DeleteObject(kind, guid)) {
        sc_object_deferred(m_core, guid.c_str());
        break;
      }
      sc_object_applied(m_core, guid.c_str(), nullptr, 0);
      if (GetCanvasCount() > 0) RequestRefresh(GetCanvasByIndex(0));
      break;
    }
    case SC_EVENT_NMEA0183:
      if (m_debug)
        wxLogMessage("sync_pi: from %s: %s", event.origin_name,
                     std::string((const char*)event.data, event.len).c_str());
      if (m_receive_nmea) InjectNmea0183(event);
      break;
    case SC_EVENT_NMEA2000:
      if (m_debug)
        wxLogMessage("sync_pi: from %s: PGN %u from %d (%d bytes)",
                     event.origin_name, event.pgn, event.n2k_source,
                     int(event.len));
      if (m_receive_nmea) InjectNmea2000(event);
      break;
    case SC_EVENT_COMMAND:
      OnCommand(event);
      break;
    default:
      break;  // endpoint messages: nothing to do with them yet
  }
}

// --------------------------------------------------------------------- NMEA
//
// Out: every sentence and listed PGN the host receives goes to the core,
// which sends on what is news. In: what other nodes heard is written to the
// host's loopback driver, i.e. treated as received on an interface named
// after the node it came from. The host then reports it back to us like any
// other input; the core recognises those and does not send them again.

void sync_pi::SetNMEASentence(wxString& sentence) {
  if (!m_core) return;
  if (m_core_0183 >= 0 && sentence.StartsWith("$P")) {
    // Another node talking through the instrument bus?
    std::string unit = Utf8(sentence);
    if (sc_tunnel_receive(m_core, m_core_0183, (const uint8_t*)unit.data(),
                          unit.size()))
      return;
  }
  if (!m_share_nmea) return;
  wxStringTokenizer excluded(m_nmea_exclude, " ,;");
  while (excluded.HasMoreTokens()) {
    wxString id = excluded.GetNextToken();
    if (!id.IsEmpty() && sentence.Mid(1).StartsWith(id)) return;
  }
  std::string text = Utf8(sentence);
  int news = sc_publish_nmea0183(m_core, nullptr, (const uint8_t*)text.data(),
                                 text.size());
  if (m_debug)
    wxLogMessage("sync_pi: heard %s: %s", sentence.Strip(wxString::both),
                 news ? "sent" : "known");
}

void sync_pi::SetAISSentence(wxString& sentence) { SetNMEASentence(sentence); }

void sync_pi::OpenNmea() {
  m_n2k_listeners.clear();
  if (!m_share_nmea) return;
  std::set<long> seen;
  wxStringTokenizer tokens(m_n2k_pgns, " ,;");
  while (tokens.HasMoreTokens()) {
    long pgn = 0;
    if (!tokens.GetNextToken().ToLong(&pgn) || pgn <= 0 || pgn > 0x1ffff)
      continue;
    if (!seen.insert(pgn).second) continue;
    m_n2k_listeners.push_back(
        GetListener(NMEA2000Id(int(pgn)), EVT_SYNC_N2K, &m_evt));
  }
}

void sync_pi::OnN2k(ObservedEvt& ev) {
  if (!m_core || !m_share_nmea) return;
  // 0x93: received (0x94 is what the host sent itself); 13 bytes of header
  // with priority, PGN, destination and source, then the data length.
  std::vector<uint8_t> msg = GetN2000Payload(NMEA2000Id(0), ev);
  if (msg.size() < 13 || msg[0] != 0x93) return;
  size_t length = msg[12];
  if (13 + length > msg.size()) return;
  uint32_t pgn = msg[3] | (msg[4] << 8) | (msg[5] << 16);
  int news = sc_publish_nmea2000(m_core, nullptr, pgn, msg[7], msg[6], msg[2],
                                 msg.data() + 13, length);
  if (m_debug)
    wxLogMessage("sync_pi: heard PGN %u from %d (%d bytes): %s", pgn, msg[7],
                 int(length), news ? "sent" : "known");
}

bool sync_pi::FindLoopback() {
  if (!m_loopback.empty()) return true;
  int64_t now = WallMs();
  if (m_loopback_sought && now - m_loopback_sought < 10000) return false;
  m_loopback_sought = now;
  for (const auto& handle : GetActiveDrivers()) {
    auto attributes = GetAttributes(handle);
    auto protocol = attributes.find("protocol");
    if (protocol != attributes.end() && protocol->second == "loopback") {
      m_loopback = handle;
      return true;
    }
  }
  wxLogMessage("sync_pi: this OpenCPN has no loopback driver; NMEA 2000 from "
               "other nodes cannot be used");
  return false;
}

namespace {

// Interface name under which the host sees data of another node; shows up
// in the host's data monitor and priority lists.
std::string SourceName(const sc_event& event) {
  std::string name = "sync-";
  for (const char* c = event.origin_name; *c; c++)
    name += (isalnum((unsigned char)*c) || *c == '-' || *c == '_') ? *c : '_';
  if (name.size() == 5) {
    char id[20];
    snprintf(id, sizeof id, "%08x", unsigned(event.origin & 0xffffffff));
    name += id;
  }
  return name;
}

void WriteLoopback(const std::string& handle, const std::string& line) {
  WriteCommDriver(handle, std::make_shared<std::vector<uint8_t>>(
                              line.begin(), line.end()));
}

}  // namespace

void sync_pi::InjectNmea0183(const sc_event& event) {
  std::string sentence((const char*)event.data, event.len);
  if (sentence.size() < 6) return;
  sentence += "\r\n";
  if (!FindLoopback()) {
    PushNMEABuffer(Wx(sentence));
    return;
  }
  // The host files sentences under talker + type, e.g. GPRMC.
  WriteLoopback(m_loopback, "nmea0183 " + SourceName(event) + " " +
                                sentence.substr(1, 5) + " " + sentence);
}

void sync_pi::InjectNmea2000(const sc_event& event) {
  if (event.len > 223 || !FindLoopback()) return;
  // The layout the host's drivers deliver; see OnN2k().
  std::vector<uint8_t> msg = {0x93,
                              0x13,
                              event.n2k_priority,
                              uint8_t(event.pgn),
                              uint8_t(event.pgn >> 8),
                              uint8_t(event.pgn >> 16),
                              event.n2k_destination,
                              event.n2k_source,
                              0xff,
                              0xff,
                              0xff,
                              0xff,
                              uint8_t(event.len)};
  msg.insert(msg.end(), event.data, event.data + event.len);
  msg.push_back(0x55);  // checksum position; the host does not look at it
  std::string line =
      "nmea2000 " + SourceName(event) + " " + std::to_string(event.pgn);
  char hex[4];
  for (uint8_t byte : msg) {
    snprintf(hex, sizeof hex, " %02x", byte);
    line += hex;
  }
  WriteLoopback(m_loopback, line);
}

// ----------------------------------------------------------------- controls
//
// A control panel is a small device on the instrument bus (see the firmware
// repository). Its joystick and knob move the shared view by themselves,
// like any node would. Its switch and keys are orders for the instance the
// panel is wired next to; the core says which orders are meant for us.

void sync_pi::OnCommand(const sc_event& event) {
  if (m_debug)
    wxLogMessage("sync_pi: order %d value %d from %016llx%s", event.command_code,
                 event.command_value, (unsigned long long)event.origin,
                 event.direct ? "" : " (not for this instance)");
  if (!event.direct) return;
  if (event.command_code == SC_COMMAND_FOLLOW) {
    SetFollow(event.command_value == 2 ? !m_sync_view : event.command_value != 0);
  } else if (event.command_code == SC_COMMAND_KEY && event.command_value >= 1) {
    wxArrayString keys = wxStringTokenize(m_keys, ",");
    if (size_t(event.command_value) > keys.size()) return;
    DoAction(keys[event.command_value - 1].AfterLast('=').Trim().Trim(false));
  }
}

// One action of a key. Most go through the plugin API; "key:F9" and the
// like press that key in the chart window, for everything the host has a
// keyboard shortcut for.
void sync_pi::DoAction(const wxString& action) {
  if (GetCanvasCount() < 1) return;
  if (action == "zoom_in") {
    PluginZoomCanvas(0, 2.0);
  } else if (action == "zoom_out") {
    PluginZoomCanvas(0, 0.5);
  } else if (action == "center") {
    PluginCenterOwnship(0);
  } else if (action == "follow_ship") {
    PluginSetFollowMode(0, !PluginGetFollowMode(0));
  } else if (action == "sync") {
    SetFollow(!m_sync_view);
  } else if (action == "north_up") {
    SetNavigationMode(PI_NORTH_UP_MODE, 0);
  } else if (action == "course_up") {
    SetNavigationMode(PI_COURSE_UP_MODE, 0);
  } else if (action == "head_up") {
    SetNavigationMode(PI_HEAD_UP_MODE, 0);
  } else if (action == "day") {
    SetAppColorScheme(PI_GLOBAL_COLOR_SCHEME_DAY);
  } else if (action == "dusk") {
    SetAppColorScheme(PI_GLOBAL_COLOR_SCHEME_DUSK);
  } else if (action == "night") {
    SetAppColorScheme(PI_GLOBAL_COLOR_SCHEME_NIGHT);
  } else if (action.StartsWith("key:")) {
    // "key:F9", "key:ctrl+space", "key:m"
    wxString name = action.Mid(4).Lower();
    wxKeyEvent press(wxEVT_KEY_DOWN);
    while (name.Contains("+")) {
      wxString modifier = name.BeforeFirst('+');
      name = name.AfterFirst('+');
      if (modifier == "ctrl") press.SetControlDown(true);
      if (modifier == "shift") press.SetShiftDown(true);
      if (modifier == "alt") press.SetAltDown(true);
    }
    long number = 0;
    if (name.StartsWith("f") && name.Mid(1).ToLong(&number) && number >= 1 &&
        number <= 12)
      press.m_keyCode = WXK_F1 + number - 1;
    else if (name == "space")
      press.m_keyCode = WXK_SPACE;
    else if (name == "esc")
      press.m_keyCode = WXK_ESCAPE;
    else if (name.length() == 1)
      press.m_keyCode = wxToupper(name[0]);
    else
      return;
    wxWindow* canvas = GetCanvasByIndex(0);
    press.SetEventObject(canvas);
    canvas->GetEventHandler()->AddPendingEvent(press);
  } else if (m_debug) {
    wxLogMessage("sync_pi: unknown action \"%s\"", action);
  }
}

// Captions for the keys along one edge of the chart window, next to where
// the hardware keys sit: key 1 first, from the top or from the left.
void sync_pi::PlaceKeyLabels() {
  wxWindow* canvas = GetCanvasCount() > 0 ? GetCanvasByIndex(0) : nullptr;
  wxString wanted = m_key_labels.Lower() + "|" + m_keys;
  bool edge_known = m_key_labels.IsSameAs("left", false) || m_key_labels.IsSameAs("right", false) ||
                    m_key_labels.IsSameAs("top", false) || m_key_labels.IsSameAs("bottom", false);
  if (!canvas || !edge_known) {
    if (m_key_panel) m_key_panel->Destroy();
    m_key_panel = nullptr;
    m_key_panel_made.clear();
    return;
  }
  wxSize size = canvas->GetClientSize();
  if (m_key_panel && wanted == m_key_panel_made && size == m_key_panel_canvas) return;
  if (m_key_panel) m_key_panel->Destroy();
  m_key_panel_made = wanted;
  m_key_panel_canvas = size;

  bool along_side = m_key_labels.IsSameAs("left", false) || m_key_labels.IsSameAs("right", false);
  m_key_panel = new wxPanel(canvas);
  m_key_panel->SetBackgroundColour(wxColour(24, 32, 40));
  auto* sizer = new wxBoxSizer(along_side ? wxVERTICAL : wxHORIZONTAL);
  for (const wxString& key : wxStringTokenize(m_keys, ",")) {
    wxString caption = key.Contains("=") ? key.BeforeFirst('=') : key;
    auto* text = new wxStaticText(m_key_panel, wxID_ANY, caption.Trim().Trim(false),
                                  wxDefaultPosition, wxDefaultSize, wxALIGN_CENTRE_HORIZONTAL);
    wxFont font = text->GetFont();
    font.MakeBold();
    text->SetFont(font);
    // Charts come in every colour: light text on a dark plate reads on all.
    text->SetBackgroundColour(wxColour(24, 32, 40));
    text->SetForegroundColour(*wxWHITE);
    // Each caption takes an equal share of the edge, like the keys do.
    sizer->Add(text, 1, wxALIGN_CENTER | wxALL, 4);
  }
  m_key_panel->SetSizer(sizer);
  wxSize best = m_key_panel->GetBestSize();
  int thickness = along_side ? best.x + 8 : best.y + 8;
  if (m_key_labels.IsSameAs("left", false)) m_key_panel->SetSize(0, 0, thickness, size.y);
  if (m_key_labels.IsSameAs("right", false)) m_key_panel->SetSize(size.x - thickness, 0, thickness, size.y);
  if (m_key_labels.IsSameAs("top", false)) m_key_panel->SetSize(0, 0, size.x, thickness);
  if (m_key_labels.IsSameAs("bottom", false)) m_key_panel->SetSize(0, size.y - thickness, size.x, thickness);
  m_key_panel->Layout();
  m_key_panel->Raise();
}

// ------------------------------------------------------------ chart picture
//
// Clients of the gateway can draw tiles of MBTiles charts only. For every
// other kind of chart they get a picture: the host calls the plugin while it
// draws its chart window, and at that moment what is drawn so far (charts,
// routes, waypoints, grid; not yet the ship, AIS targets and the controls)
// is copied, made smaller, and handed to the gateway with the place it
// shows. Only while a client is connected, and not more often than needed.

bool sync_pi::ChartWanted(const PlugIn_ViewPort* vp, int canvas, int priority) {
  if (!m_core || !m_gateway_open || !m_gateway_chart) return false;
  if (canvas != 0 || priority != OVERLAY_LEGACY || !vp || !vp->bValid) return false;
  if (vp->pix_width <= 0 || vp->pix_height <= 0 || vp->view_scale_ppm <= 0)
    return false;
  int64_t now = WallMs();
  bool moved = vp->clat != m_chart_view.lat || vp->clon != m_chart_view.lon ||
               vp->view_scale_ppm != m_chart_view.ppm ||
               vp->rotation != m_chart_view.rot ||
               vp->pix_width != m_chart_width;
  // While the chart moves a picture goes out a little more than once a
  // second; a chart at rest is shown again now and then (tides, layers).
  if (now - m_chart_sent < (moved ? 700 : 5000)) return false;
  return sc_gateway_wants(m_core, "chart") != 0;
}

void sync_pi::SendChart(const PlugIn_ViewPort& vp, wxImage image) {
  if (!image.IsOk()) return;
  // A phone has no use for every pixel of a large screen.
  // On a high-density display the host draws several pixels per point;
  // one per point is what a client can show at the same scale anyway.
  wxWindow* canvas = GetOCPNCanvasWindow();
  double density = canvas ? canvas->GetContentScaleFactor() : 1.0;
  if (density < 1.0) density = 1.0;
  int factor = std::max(int(density), (image.GetWidth() + 2399) / 2400);
  if (factor > 1)
    image = image.Scale(image.GetWidth() / factor, image.GetHeight() / factor,
                        wxIMAGE_QUALITY_BILINEAR);
  if (!wxImage::FindHandler(wxBITMAP_TYPE_JPEG))
    wxImage::AddHandler(new wxJPEGHandler);
  image.SetOption(wxIMAGE_OPTION_QUALITY, 70);
  wxMemoryOutputStream out;
  if (!image.SaveFile(out, wxBITMAP_TYPE_JPEG)) return;
  if (m_debug)
    wxLogMessage("sync_pi: chart picture %dx%d, %d bytes", image.GetWidth(),
                 image.GetHeight(), int(out.GetSize()));
  std::vector<uint8_t> jpeg(out.GetSize());
  out.CopyTo(jpeg.data(), jpeg.size());
  sc_gateway_chart(m_core, vp.clat, vp.clon, vp.view_scale_ppm,
                   float(vp.rotation), uint32_t(vp.pix_width),
                   uint32_t(vp.pix_height), float(density), jpeg.data(),
                   jpeg.size());
  m_chart_sent = WallMs();
  m_chart_view.lat = vp.clat;
  m_chart_view.lon = vp.clon;
  m_chart_view.ppm = vp.view_scale_ppm;
  m_chart_view.rot = vp.rotation;
  m_chart_width = vp.pix_width;
}

// Where the host does not call for overlays while it draws (seen without
// OpenGL), the chart window is copied as it stands on the screen: the same
// picture with the ship, targets and controls on it. Only once the host was
// asked to draw and did not call: a window that is not on a screen (a remote
// display nobody looks at) holds no picture worth copying, while the host
// still draws it when asked.
void sync_pi::GrabChart() {
  if (!m_chart_asked || !m_have_viewport) return;
  if (m_overlay_seen >= m_chart_asked) {  // the host answered
    m_chart_asked = 0;
    return;
  }
  if (WallMs() - m_chart_asked < 1000) return;
  m_chart_asked = 0;
  if (!ChartWanted(&m_viewport, 0, OVERLAY_LEGACY) || GetCanvasCount() < 1) return;
  wxWindow* canvas = GetCanvasByIndex(0);
  wxSize size = canvas ? canvas->GetClientSize() : wxSize();
  if (size.x <= 0 || size.y <= 0) return;
  wxBitmap bitmap(size.x, size.y);
  wxMemoryDC memory(bitmap);
  wxClientDC window(canvas);
  bool copied = memory.Blit(0, 0, size.x, size.y, &window, 0, 0);
  memory.SelectObject(wxNullBitmap);
  if (m_debug)
    wxLogMessage("sync_pi: chart picture from the window %dx%d: %s", size.x,
                 size.y, copied ? "copied" : "not copied");
  if (copied) SendChart(m_viewport, bitmap.ConvertToImage());
}

bool sync_pi::RenderOverlayMultiCanvas(wxDC& dc, PlugIn_ViewPort* vp,
                                       int canvasIndex, int priority) {
  m_overlay_seen = WallMs();
  if (m_debug && WallMs() - m_chart_logged > 2000) {
    m_chart_logged = WallMs();
    wxLogMessage("sync_pi: overlay call: priority %d, canvas %d, valid %d, %dx%d, wanted %d",
                 priority, canvasIndex, vp ? int(vp->bValid) : -1, vp ? vp->pix_width : 0,
                 vp ? vp->pix_height : 0,
                 m_core ? sc_gateway_wants(m_core, "chart") : -1);
  }
  if (!ChartWanted(vp, canvasIndex, priority)) return false;
  wxBitmap bitmap(vp->pix_width, vp->pix_height);
  wxMemoryDC memory(bitmap);
  bool copied = memory.Blit(0, 0, vp->pix_width, vp->pix_height, &dc, 0, 0);
  memory.SelectObject(wxNullBitmap);
  if (m_debug)
    wxLogMessage("sync_pi: chart picture from the device context %dx%d: %s",
                 vp->pix_width, vp->pix_height, copied ? "copied" : "not copied");
  if (copied) SendChart(*vp, bitmap.ConvertToImage());
  return false;  // nothing of ours is drawn
}

bool sync_pi::RenderGLOverlayMultiCanvas(wxGLContext*, PlugIn_ViewPort* vp,
                                         int canvasIndex, int priority) {
  m_overlay_seen = WallMs();
  if (!ChartWanted(vp, canvasIndex, priority)) return false;
  GLint box[4] = {0, 0, 0, 0};
  glGetIntegerv(GL_VIEWPORT, box);
  int width = box[2], height = box[3];
  if (width <= 0 || height <= 0 || width > 16384 || height > 16384) return false;
  // wxImage takes the buffer over and frees it.
  auto* pixels = static_cast<unsigned char*>(malloc(size_t(width) * height * 3));
  if (!pixels) return false;
  GLint alignment = 4;
  glGetIntegerv(GL_PACK_ALIGNMENT, &alignment);
  glPixelStorei(GL_PACK_ALIGNMENT, 1);
#ifdef __ANDROID__
  // OpenGL ES promises only RGBA here.
  std::vector<unsigned char> rgba(size_t(width) * height * 4);
  glReadPixels(box[0], box[1], width, height, GL_RGBA, GL_UNSIGNED_BYTE, rgba.data());
  for (size_t i = 0, n = size_t(width) * height; i < n; i++)
    memcpy(pixels + i * 3, rgba.data() + i * 4, 3);
#else
  glReadPixels(box[0], box[1], width, height, GL_RGB, GL_UNSIGNED_BYTE, pixels);
#endif
  glPixelStorei(GL_PACK_ALIGNMENT, alignment);
  wxImage image(width, height, pixels);
  SendChart(*vp, image.Mirror(false));  // OpenGL counts rows from the bottom
  return false;
}

// ------------------------------------------------------------------ tunnels
//
// A tunnel is a link to nodes that share an instrument bus with this one.
// The core decides what is sent and when; here its units are moved between
// the core and the host's data connections. Nothing is configured: every
// NMEA 2000 connection and every NMEA 0183 connection the host may write to
// is used, and the core keeps quiet on them until it hears another node.

void sync_pi::OnTunnelN2k(ObservedEvt& ev) {
  if (!m_core || m_core_n2k < 0) return;
  // Layout as in OnN2k(); 0x94 would be our own transmission.
  std::vector<uint8_t> msg = GetN2000Payload(NMEA2000Id(0), ev);
  if (msg.size() < 13 || msg[0] != 0x93) return;
  size_t length = msg[12];
  if (13 + length > msg.size()) return;
  sc_tunnel_receive(m_core, m_core_n2k, msg.data() + 13, length);
}

void sync_pi::FindDrivers() {
  std::vector<std::string> n2k, n0183;
  for (const auto& handle : GetActiveDrivers()) {
    auto attributes = GetAttributes(handle);
    auto protocol = attributes.find("protocol");
    auto direction = attributes.find("ioDirection");
    if (protocol == attributes.end() || direction == attributes.end()) continue;
    if (direction->second.find("OUT") == std::string::npos) continue;
    if (protocol->second == "nmea2000" && m_core_n2k >= 0) {
      if (std::find(m_n2k_drivers.begin(), m_n2k_drivers.end(), handle) ==
          m_n2k_drivers.end()) {
        std::vector<int> pgns = {m_tunnel_n2k_pgn};
        RegisterTXPGNs(handle, pgns);
      }
      n2k.push_back(handle);
    } else if (protocol->second == "nmea0183" && m_core_0183 >= 0) {
      n0183.push_back(handle);
    }
  }
  if (n2k != m_n2k_drivers || n0183 != m_0183_drivers)
    wxLogMessage("sync_pi: tunnels can transmit on %d NMEA 2000 and %d NMEA "
                 "0183 connections", int(n2k.size()), int(n0183.size()));
  m_n2k_drivers = n2k;
  m_0183_drivers = n0183;
}

void sync_pi::PumpTunnels() {
  if (m_core_n2k < 0 && m_core_0183 < 0) return;
  int64_t now = WallMs();
  if (!m_drivers_sought || now - m_drivers_sought > 10000) {
    m_drivers_sought = now;
    FindDrivers();
  }
  // A few units per tick at most: some of the host's drivers write from
  // this thread.
  uint8_t unit[256];
  for (int n = 0; n < 4 && !m_n2k_drivers.empty(); n++) {
    size_t len = sc_tunnel_next(m_core, m_core_n2k, unit, sizeof unit);
    if (!len) break;
    auto payload = std::make_shared<std::vector<uint8_t>>(unit, unit + len);
    for (const auto& handle : m_n2k_drivers)
      WriteCommDriverN2K(handle, m_tunnel_n2k_pgn, 255, 6, payload);
  }
  for (int n = 0; n < 4 && !m_0183_drivers.empty(); n++) {
    size_t len = sc_tunnel_next(m_core, m_core_0183, unit, sizeof unit - 2);
    if (!len) break;
    unit[len] = '\r';
    unit[len + 1] = '\n';
    auto payload = std::make_shared<std::vector<uint8_t>>(unit, unit + len + 2);
    for (const auto& handle : m_0183_drivers) WriteCommDriver(handle, payload);
  }
}

// --------------------------------------------------------------------- view

void sync_pi::SetCurrentViewPort(PlugIn_ViewPort& vp) {
  if (!vp.bValid || vp.view_scale_ppm <= 0) return;
  m_viewport = vp;
  m_have_viewport = true;
  View now;
  now.lat = vp.clat;
  now.lon = vp.clon;
  now.ppm = vp.view_scale_ppm;
  now.rot = vp.rotation;

  bool first = !m_have_view;
  // Movement of at least half a pixel, 0.1 % zoom or ~0.06 deg rotation.
  double metres_lat = (now.lat - m_view.lat) * 111320.0;
  double metres_lon = (now.lon - m_view.lon) * 111320.0 *
                      std::cos(now.lat * M_PI / 180.0);
  bool moved =
      first || std::hypot(metres_lat, metres_lon) * now.ppm > 0.5 ||
      std::fabs(now.ppm / m_view.ppm - 1.0) > 1e-3 ||
      std::fabs(now.rot - m_view.rot) > 1e-3;
  if (!moved) return;

  m_view = now;
  m_have_view = true;
  if (!m_sync_view) {
    // Looking around alone: this is the instance's own view, nobody else's.
    m_local_view = now;
    m_have_local_view = true;
  }
  // A change we caused by applying a remote view is not ours to announce.
  if (first || !m_sync_view || WallMs() < m_view_quiet_until) return;
  m_view_dirty = true;
}

void sync_pi::SendView() {
  m_view_dirty = false;
  if (!m_sync_view || !m_have_view) return;
  sc_publish_view(m_core, Finite(m_view.lat), Finite(m_view.lon),
                  Finite(m_view.ppm), float(Finite(m_view.rot)));
  // What was moved here while following is the shared view now.
  m_remote_view = m_view;
  m_have_remote_view = true;
}

void sync_pi::ApplyView(const View& view) {
  if (GetCanvasCount() < 1) return;
  m_view_quiet_until = WallMs() + 800;
  m_view_dirty = false;
  bool rotate = !m_have_view || std::fabs(view.rot - m_view.rot) > 1e-3;
  m_view = view;
  m_have_view = true;
  CanvasJumpToPosition(GetCanvasByIndex(0), view.lat, view.lon, view.ppm);
  if (rotate) SetCanvasRotation(view.rot);
}

// ------------------------------------------------------------------ display

bool sync_pi::Display::operator==(const Display& o) const {
  for (int i = 0; i < 10; i++)
    if (flag[i] != o.flag[i]) return false;
  return category == o.category;
}

sync_pi::Display sync_pi::ReadDisplay() const {
  Display d;
  d.flag[0] = GetEnableLatLonGrid(0);
  d.flag[1] = GetEnableChartOutlines(0);
  d.flag[2] = GetEnableDepthUnitDisplay(0);
  d.flag[3] = GetEnableAisTargetDisplay(0);
  d.flag[4] = GetEnableTideStationsDisplay(0);
  d.flag[5] = GetEnableCurrentStationsDisplay(0);
  d.flag[6] = GetEnableENCTextDisplay(0);
  d.flag[7] = GetEnableENCDepthSoundingsDisplay(0);
  d.flag[8] = GetEnableBuoyLightLabelsDisplay(0);
  d.flag[9] = GetEnableLightsDisplay(0);
  d.category = int(GetENCDisplayCategory(0));
  return d;
}

void sync_pi::PollDisplay() {
  if (!m_sync_view || !m_sync_display || GetCanvasCount() < 1) return;
  Display now = ReadDisplay();
  if (!m_have_display) {
    m_display = now;
    m_have_display = true;
    return;
  }
  if (now == m_display) return;
  m_display = now;
  uint16_t flags = 0;
  for (int i = 0; i < 10; i++)
    if (now.flag[i]) flags |= uint16_t(1 << i);
  sc_publish_display(m_core, flags, uint8_t(now.category));
}

void sync_pi::ApplyDisplay(const Display& d) {
  if (GetCanvasCount() < 1) return;
  Display now = ReadDisplay();
  if (now == d) return;
  if (now.flag[0] != d.flag[0]) EnableLatLonGrid(d.flag[0], 0);
  if (now.flag[1] != d.flag[1]) EnableChartOutlines(d.flag[1], 0);
  if (now.flag[2] != d.flag[2]) EnableDepthUnitDisplay(d.flag[2], 0);
  if (now.flag[3] != d.flag[3]) EnableAisTargetDisplay(d.flag[3], 0);
  if (now.flag[4] != d.flag[4]) EnableTideStationsDisplay(d.flag[4], 0);
  if (now.flag[5] != d.flag[5]) EnableCurrentStationsDisplay(d.flag[5], 0);
  if (now.flag[6] != d.flag[6]) EnableENCTextDisplay(d.flag[6], 0);
  if (now.flag[7] != d.flag[7]) EnableENCDepthSoundingsDisplay(d.flag[7], 0);
  if (now.flag[8] != d.flag[8]) EnableBuoyLightLabelsDisplay(d.flag[8], 0);
  if (now.flag[9] != d.flag[9]) EnableLightsDisplay(d.flag[9], 0);
  if (now.category != d.category)
    SetENCDisplayCategory(PI_DisCat(d.category), 0);
  // Remember what the host actually accepted, so it is not sent back.
  m_display = ReadDisplay();
  m_have_display = true;
  RequestRefresh(GetCanvasByIndex(0));
}

// ------------------------------------------------------------------ objects

bool sync_pi::SerialiseObject(char kind, const std::string& guid,
                              std::string* json,
                              std::set<std::string>* route_points,
                              bool* temporary) const {
  StringBuffer buf;
  Writer w(buf);
  if (temporary) *temporary = false;
  if (kind == 'w') {
    PlugIn_Waypoint_ExV2 wp;
    if (!GetSingleWaypointExV2(Wx(guid), &wp)) return false;
    WriteWaypoint(w, wp);
    FreeLinks(wp);
  } else {
    std::unique_ptr<PlugIn_Route_ExV2> route = GetRouteExV2_Plugin(Wx(guid));
    if (!route) return false;
    // The measure tool keeps its legs in an unnamed route of "circle"
    // points; receivers must not store that in their database.
    bool measure = route->m_NameString.IsEmpty();
    w.StartObject();
    Str(w, "n", route->m_NameString);
    Str(w, "s", route->m_StartString);
    Str(w, "e", route->m_EndString);
    Str(w, "d", route->m_Description);
    Key(w, "v"); w.Bool(route->m_isVisible);
    Key(w, "p");
    w.StartArray();
    for (PlugIn_Waypoint_ExV2* wp : *route->pWaypointList) {
      WriteWaypoint(w, *wp);
      if (route_points) route_points->insert(Utf8(wp->m_GUID));
      measure &= wp->IconName == "circle";
      FreeLinks(*wp);
    }
    w.EndArray();
    w.EndObject();
    if (temporary) *temporary = measure;
  }
  if (json) json->assign(buf.GetString(), buf.GetSize());
  return true;
}

// Hands the core everything the host holds; the core works out what changed
// and what disappeared.
void sync_pi::ScanObjects() {
  std::set<std::string> route_points;
  sc_scan_begin(m_core);
  auto visit = [&](char kind, const std::string& guid) {
    if (guid.empty()) return;
    std::string json;
    bool temporary = false;
    if (!SerialiseObject(kind, guid, &json, &route_points, &temporary)) return;
    sc_scan_object(m_core, uint8_t(kind), guid.c_str(),
                   (const uint8_t*)json.data(), json.size(), temporary);
  };
  for (const wxString& guid : GetRouteGUIDArray(OBJECTS_NO_LAYERS))
    visit('r', Utf8(guid));
  for (const wxString& guid : GetWaypointGUIDArray(OBJECTS_NO_LAYERS)) {
    std::string id = Utf8(guid);
    if (route_points.count(id)) continue;  // travels inside its route
    visit('w', id);
  }
  for (const auto& guid : route_points)
    sc_scan_route_point(m_core, guid.c_str());
  sc_scan_end(m_core);
}

bool sync_pi::ApplyObject(char kind, const std::string& guid,
                          const std::string& json, bool temporary) {
  Document doc;
  doc.Parse(json.data(), json.size());
  if (doc.HasParseError() || !doc.IsObject()) return false;
  wxString wxguid = Wx(guid);

  if (kind == 'w') {
    PlugIn_Waypoint_ExV2 wp, existing;
    ReadWaypoint(doc, wp);
    wp.m_GUID = wxguid;
    bool exists = GetSingleWaypointExV2(wxguid, &existing);
    FreeLinks(existing);
    bool ok = exists ? UpdateSingleWaypointExV2(&wp)
                     : AddSingleWaypointExV2(&wp, true);
    FreeLinks(wp);
    return ok;
  }

  auto points = doc.FindMember("p");
  if (points == doc.MemberEnd() || !points->value.IsArray()) return false;
  PlugIn_Route_ExV2 route;
  route.m_GUID = wxguid;
  route.m_NameString = Wx(GetStr(doc, "n"));
  route.m_StartString = Wx(GetStr(doc, "s"));
  route.m_EndString = Wx(GetStr(doc, "e"));
  route.m_Description = Wx(GetStr(doc, "d"));
  route.m_isVisible = GetBool(doc, "v", true);
  for (const Value& item : points->value.GetArray()) {
    if (!item.IsObject()) continue;
    auto* wp = new PlugIn_Waypoint_ExV2;
    ReadWaypoint(item, *wp);
    if (wp->m_GUID.IsEmpty()) {
      delete wp;
      continue;
    }
    // The host re-uses a point it already knows by GUID as it is, so bring
    // that one up to date first.
    PlugIn_Waypoint_ExV2 existing;
    if (GetSingleWaypointExV2(wp->m_GUID, &existing))
      UpdateSingleWaypointExV2(wp);
    FreeLinks(existing);
    route.pWaypointList->Append(wp);
  }
  bool exists = GetRouteExV2_Plugin(wxguid) != nullptr;
  bool ok = exists ? UpdatePlugInRouteExV2(&route)
                   : AddPlugInRouteExV2(&route, !temporary);
  for (PlugIn_Waypoint_ExV2* wp : *route.pWaypointList) FreeLinks(*wp);
  return ok;
}

bool sync_pi::DeleteObject(char kind, const std::string& guid) {
  wxString wxguid = Wx(guid);
  if (kind == 'r') {
    if (!GetRouteExV2_Plugin(wxguid)) return true;
    return DeletePlugInRoute(wxguid);
  }
  PlugIn_Waypoint_ExV2 existing;
  bool exists = GetSingleWaypointExV2(wxguid, &existing);
  FreeLinks(existing);
  return exists ? DeleteSingleWaypoint(wxguid) : true;
}
