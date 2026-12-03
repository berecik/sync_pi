#include "sync_pi.h"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <fstream>
#include <sstream>

#include <wx/checklst.h>
#include <wx/fileconf.h>
#include <wx/filename.h>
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

namespace {

const int kTickMs = 50;
const int64_t kTombstoneKeepMs = int64_t(90) * 24 * 3600 * 1000;
const size_t kOutboxPerTick = 40;

// NMEA 2000 proprietary PGNs start with manufacturer code (11 bits), two
// reserved bits and the industry group (4 = marine). 2046 is not a registered
// manufacturer; devices of real ones ignore it.
const uint8_t kN2kMfrLo = 0xFE, kN2kMfrHi = 0x9F;

wxDEFINE_EVENT(EVT_SYNC_N2K, ObservedEvt);

int64_t WallMs() {
  using namespace std::chrono;
  return duration_cast<milliseconds>(system_clock::now().time_since_epoch())
      .count();
}

uint64_t Fnv(const std::string& s) {
  uint64_t h = 1469598103934665603ULL;
  for (unsigned char c : s) {
    h ^= c;
    h *= 1099511628211ULL;
  }
  return h;
}

std::string Utf8(const wxString& s) { return std::string(s.utf8_str()); }
wxString Wx(const std::string& s) { return wxString::FromUTF8(s.c_str()); }

double Finite(double v) { return std::isfinite(v) ? v : 0.0; }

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

std::string Hex(uint64_t v) {
  char buf[20];
  snprintf(buf, sizeof buf, "%016llx", (unsigned long long)v);
  return buf;
}

}  // namespace

// ---------------------------------------------------------------- lifecycle

void SyncTimer::Notify() { m_owner->OnTick(); }

sync_pi::sync_pi(void* ppimgr) : opencpn_plugin_118(ppimgr), m_timer(this) {
  wxFileName icon(GetPluginDataDir("sync_pi"), "sync_pi.svg");
  icon.AppendDir("data");
  m_bitmap = GetBitmapFromSVGFile(icon.GetFullPath(), 32, 32);
  if (!m_bitmap.IsOk()) m_bitmap = wxBitmap(32, 32);
  m_evt.Bind(EVT_SYNC_N2K, [this](ObservedEvt& ev) { OnN2k(ev); });
}

sync_pi::~sync_pi() {}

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

  OpenNet();
  m_timer.Start(kTickMs);

  return WANTS_TOOLBAR_CALLBACK | INSTALLS_TOOLBAR_TOOL | WANTS_PREFERENCES |
         WANTS_CONFIG | WANTS_ONPAINT_VIEWPORT | WANTS_LATE_INIT;
}

void sync_pi::LateInit() {
  // Routes and waypoints are loaded only now; scanning earlier would see an
  // empty database and announce every known object as deleted.
  LoadState();
  m_objects_ready = true;
  if (m_net.IsOpen()) m_net.Send("{\"t\":\"hello\"}");
}

bool sync_pi::DeInit() {
  m_timer.Stop();
  if (m_objects_ready) SaveState();
  SaveConfig();
  m_n2k_listener.reset();
  m_mdns_svc.Close();
  m_net.Close();
  return true;
}

void sync_pi::LoadConfig() {
  wxFileConfig* conf = GetOCPNConfigObject();
  if (!conf) return;
  conf->SetPath("/PlugIns/Sync");
  conf->Read("SyncView", &m_sync_view, true);
  conf->Read("SyncDisplay", &m_sync_display, true);
  conf->Read("SyncObjects", &m_sync_objects, true);
  conf->Read("Group", &m_group, "239.192.77.67");
  conf->Read("Port", &m_port, 27672);
  conf->Read("Peers", &m_peers, "");
  conf->Read("NodeName", &m_node_name, "");
  conf->Read("AllInterfaces", &m_all_ifaces, true);
  conf->Read("Interfaces", &m_ifaces, "");
  conf->Read("Forward", &m_forward, true);
  conf->Read("Discover", &m_discover, true);
  conf->Read("Mdns", &m_mdns, true);
  conf->Read("N2k", &m_n2k, false);
  conf->Read("N2kPgn", &m_n2k_pgn, 130816);
  conf->Read("N2kRate", &m_n2k_rate, 400);
  if (m_node_name.IsEmpty()) m_node_name = wxGetHostName().BeforeFirst('.');
}

void sync_pi::SaveConfig() {
  wxFileConfig* conf = GetOCPNConfigObject();
  if (!conf) return;
  conf->SetPath("/PlugIns/Sync");
  conf->Write("SyncView", m_sync_view);
  conf->Write("SyncDisplay", m_sync_display);
  conf->Write("SyncObjects", m_sync_objects);
  conf->Write("Group", m_group);
  conf->Write("Port", m_port);
  conf->Write("Peers", m_peers);
  conf->Write("NodeName", m_node_name);
  conf->Write("AllInterfaces", m_all_ifaces);
  conf->Write("Interfaces", m_ifaces);
  conf->Write("Forward", m_forward);
  conf->Write("Discover", m_discover);
  conf->Write("Mdns", m_mdns);
  conf->Write("N2k", m_n2k);
  conf->Write("N2kPgn", m_n2k_pgn);
  conf->Write("N2kRate", m_n2k_rate);
}

void sync_pi::OpenNet() {
  SyncNetConfig cfg;
  cfg.group = Utf8(m_group);
  cfg.port = m_port;
  wxStringTokenizer peers(m_peers, " ,;");
  while (peers.HasMoreTokens()) {
    wxString peer = peers.GetNextToken().Trim().Trim(false);
    if (!peer.IsEmpty()) cfg.peers.push_back(Utf8(peer));
  }
  cfg.all_ifaces = m_all_ifaces;
  wxStringTokenizer ifaces(m_ifaces, " ,;");
  while (ifaces.HasMoreTokens()) {
    wxString iface = ifaces.GetNextToken().Trim().Trim(false);
    if (!iface.IsEmpty()) cfg.ifaces.push_back(Utf8(iface));
  }
  cfg.forward = m_forward;
  cfg.discover = m_discover;
  cfg.name = Utf8(m_node_name);
  cfg.version = Utf8(wxString::Format("%d.%d", SYNC_PI_VERSION_MAJOR,
                                      SYNC_PI_VERSION_MINOR));
  cfg.n2k_rate = m_n2k_rate;

  m_mdns_svc.Close();
  std::string error;
  if (!m_net.Open(cfg, &error)) {
    wxLogMessage("sync_pi: network unavailable: %s", error.c_str());
    return;
  }
  OpenN2k();
  wxLogMessage("sync_pi: instance %s \"%s\" on %s:%d, %s",
               Hex(m_net.Id()).c_str(), m_node_name, m_group, m_port,
               m_net.Describe().c_str());
  if (m_mdns && !m_mdns_svc.Open(m_net.Id(), cfg.name, m_port, &error))
    wxLogMessage("sync_pi: mDNS unavailable: %s", error.c_str());
}

// ---------------------------------------------------------------- NMEA 2000

void sync_pi::OpenN2k() {
  m_n2k_listener.reset();
  m_n2k_handles.clear();
  m_n2k_scan = 0;
  if (!m_n2k) {
    m_net.SetN2kSender(nullptr);
    return;
  }
  m_n2k_listener = GetListener(NMEA2000Id(m_n2k_pgn), EVT_SYNC_N2K, &m_evt);
  m_net.SetN2kSender(
      [this](const std::string& packet) { return SendN2k(packet); });
}

bool sync_pi::SendN2k(const std::string& packet) {
  int64_t now = WallMs();
  if (!m_n2k_scan || now - m_n2k_scan > 10000) {
    m_n2k_scan = now;
    std::vector<std::string> handles;
    for (const auto& handle : GetActiveDrivers()) {
      auto attributes = GetAttributes(handle);
      auto protocol = attributes.find("protocol");
      if (protocol == attributes.end() || protocol->second != "nmea2000")
        continue;
      handles.push_back(handle);
      if (std::find(m_n2k_handles.begin(), m_n2k_handles.end(), handle) ==
          m_n2k_handles.end()) {
        std::vector<int> pgns = {m_n2k_pgn};
        RegisterTXPGNs(handle, pgns);
        wxLogMessage("sync_pi: NMEA 2000 driver %s, PGN %d", handle.c_str(),
                     m_n2k_pgn);
      }
    }
    m_n2k_handles = handles;
  }
  if (m_n2k_handles.empty()) return false;

  auto payload = std::make_shared<std::vector<uint8_t>>();
  payload->reserve(packet.size() + 2);
  payload->push_back(kN2kMfrLo);
  payload->push_back(kN2kMfrHi);
  payload->insert(payload->end(), packet.begin(), packet.end());
  for (const auto& handle : m_n2k_handles)
    WriteCommDriverN2K(handle, m_n2k_pgn, 255, 6, payload);
  return true;
}

void sync_pi::OnN2k(ObservedEvt& ev) {
  // 0x93: received; 13 bytes of header, data length at [12]. The host also
  // reports what we sent ourselves, marked 0x94.
  std::vector<uint8_t> msg = GetN2000Payload(NMEA2000Id(m_n2k_pgn), ev);
  if (msg.size() < 16 || msg[0] != 0x93) return;
  size_t length = msg[12];
  if (length < 2 || 13 + length > msg.size()) return;
  if (msg[13] != kN2kMfrLo || msg[14] != kN2kMfrHi) return;
  m_net.ReceiveN2k(std::string((const char*)&msg[15], length - 2));
}

void sync_pi::Queue(const std::string& payload) { m_outbox.push_back(payload); }

void sync_pi::OnToolbarToolCallback(int id) {
  if (id != m_tool_id) return;
  m_sync_view = !m_sync_view;
  SetToolbarItemState(m_tool_id, m_sync_view);
  m_have_display = false;
  SaveConfig();
  // Re-joining: ask the others where they are looking.
  if (m_sync_view && m_net.IsOpen()) m_net.Send("{\"t\":\"hello\"}");
}

wxString sync_pi::NodesText() const {
  wxString text;
  for (const auto& node : m_net.Nodes()) {
    wxString name = node.name.empty() ? wxString(_("(older sync_pi)"))
                                      : Wx(node.name);
    text += wxString::Format("%s  %s  [%s]  %s  %ds\n", name,
                             Wx(node.version), Wx(Hex(node.id).substr(8)),
                             Wx(node.paths), node.age_s);
  }
  if (text.IsEmpty()) text = _("No other nodes heard yet.");
  return text;
}

void sync_pi::ShowPreferencesDialog(wxWindow* parent) {
  wxDialog dlg(parent, wxID_ANY, _("Sync preferences"), wxDefaultPosition,
               wxDefaultSize, wxDEFAULT_DIALOG_STYLE | wxRESIZE_BORDER);
  auto* top = new wxBoxSizer(wxVERTICAL);
  auto check = [&](const wxString& label, bool value) {
    auto* box = new wxCheckBox(&dlg, wxID_ANY, label);
    box->SetValue(value);
    top->Add(box, 0, wxLEFT | wxRIGHT | wxTOP, 8);
    return box;
  };
  auto* view =
      check(_("Follow chart position, zoom and rotation"), m_sync_view);
  auto* display = check(
      _("Follow display switches (grid, AIS, tides, ENC...)"), m_sync_display);
  auto* objects = check(
      _("Synchronise waypoints, routes and measurements"), m_sync_objects);
  top->AddSpacer(8);
  top->Add(new wxStaticLine(&dlg), 0, wxEXPAND | wxLEFT | wxRIGHT, 8);

  auto* grid = new wxFlexGridSizer(2, 6, 8);
  grid->AddGrowableCol(1, 1);
  auto field = [&](const wxString& label, const wxString& value) {
    auto* ctrl = new wxTextCtrl(&dlg, wxID_ANY, value, wxDefaultPosition,
                                wxSize(320, -1));
    grid->Add(new wxStaticText(&dlg, wxID_ANY, label), 0,
              wxALIGN_CENTER_VERTICAL);
    grid->Add(ctrl, 1, wxEXPAND);
    return ctrl;
  };
  auto* name = field(_("Name of this node"), m_node_name);
  auto* group = field(_("Multicast group"), m_group);
  auto* port = field(_("UDP port"), wxString::Format("%d", m_port));
  auto* peers = field(_("Extra peers (host[:port])"), m_peers);
  top->Add(grid, 0, wxEXPAND | wxALL, 8);

  // Networks to announce on. Names that are configured but absent right now
  // (an unplugged link) stay listed so that saving does not drop them.
  auto* all_ifaces = check(_("Use every network interface"), m_all_ifaces);
  wxArrayString iface_names, iface_labels;
  for (const auto& iface : SyncNet::ListInterfaces()) {
    int at = iface_names.Index(Wx(iface.name));
    if (at == wxNOT_FOUND) {
      iface_names.Add(Wx(iface.name));
      iface_labels.Add(Wx(iface.name + "  " + iface.addr));
    } else {
      iface_labels[at] += Wx(", " + iface.addr);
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
  auto* ifaces = new wxCheckListBox(&dlg, wxID_ANY, wxDefaultPosition,
                                    wxSize(-1, 110), iface_labels);
  for (size_t i = 0; i < iface_names.size(); i++)
    ifaces->Check(i, m_all_ifaces || chosen.Index(iface_names[i]) != wxNOT_FOUND);
  ifaces->Enable(!m_all_ifaces);
  all_ifaces->Bind(wxEVT_CHECKBOX, [ifaces](wxCommandEvent& ev) {
    ifaces->Enable(!ev.IsChecked());
  });
  top->Add(ifaces, 0, wxEXPAND | wxLEFT | wxRIGHT | wxTOP, 8);

  auto* forward = check(
      _("Pass messages on between networks (this node joins them)"), m_forward);
  auto* discover = check(
      _("Connect to nodes found on other networks automatically"), m_discover);
  auto* mdns = check(_("Announce and look for nodes with mDNS / DNS-SD"), m_mdns);
  auto* n2k = check(_("Synchronise over NMEA 2000 as well"), m_n2k);

  auto* n2k_grid = new wxFlexGridSizer(4, 6, 8);
  auto* n2k_pgn = new wxTextCtrl(&dlg, wxID_ANY,
                                 wxString::Format("%d", m_n2k_pgn));
  auto* n2k_rate = new wxTextCtrl(&dlg, wxID_ANY,
                                  wxString::Format("%d", m_n2k_rate));
  n2k_grid->Add(new wxStaticText(&dlg, wxID_ANY, _("PGN")), 0,
                wxALIGN_CENTER_VERTICAL);
  n2k_grid->Add(n2k_pgn);
  n2k_grid->Add(new wxStaticText(&dlg, wxID_ANY, _("Bytes per second")), 0,
                wxALIGN_CENTER_VERTICAL);
  n2k_grid->Add(n2k_rate);
  top->Add(n2k_grid, 0, wxLEFT | wxRIGHT | wxTOP, 8);

  top->Add(new wxStaticText(&dlg, wxID_ANY, _("Nodes heard")), 0,
           wxLEFT | wxRIGHT | wxTOP, 8);
  auto* nodes = new wxTextCtrl(&dlg, wxID_ANY, NodesText(), wxDefaultPosition,
                               wxSize(-1, 110), wxTE_MULTILINE | wxTE_READONLY);
  top->Add(nodes, 1, wxEXPAND | wxLEFT | wxRIGHT | wxTOP, 8);
  wxTimer refresh(&dlg);
  dlg.Bind(wxEVT_TIMER, [this, nodes](wxTimerEvent&) {
    wxString text = NodesText();
    if (text != nodes->GetValue()) nodes->ChangeValue(text);
  });
  refresh.Start(1000);

  top->Add(dlg.CreateButtonSizer(wxOK | wxCANCEL), 0, wxEXPAND | wxALL, 8);
  dlg.SetSizerAndFit(top);

  int result = dlg.ShowModal();
  refresh.Stop();
  if (result != wxID_OK) return;

  m_sync_view = view->GetValue();
  m_sync_display = display->GetValue();
  m_sync_objects = objects->GetValue();

  // Everything below changes the links: compare, then reopen once.
  wxString before = wxString::Format(
      "%s|%s|%d|%s|%d|%s|%d|%d|%d|%d|%d|%d", m_node_name, m_group, m_port,
      m_peers, m_all_ifaces, m_ifaces, m_forward, m_discover, m_mdns, m_n2k,
      m_n2k_pgn, m_n2k_rate);
  auto number = [](wxTextCtrl* ctrl, int low, int high, int* value) {
    long parsed = 0;
    if (ctrl->GetValue().ToLong(&parsed) && parsed >= low && parsed <= high)
      *value = int(parsed);
  };
  if (!name->GetValue().Trim().IsEmpty()) m_node_name = name->GetValue().Trim();
  m_group = group->GetValue();
  number(port, 1, 65535, &m_port);
  m_peers = peers->GetValue();
  m_all_ifaces = all_ifaces->GetValue();
  if (!m_all_ifaces) {
    m_ifaces.Clear();
    for (size_t i = 0; i < iface_names.size(); i++)
      if (ifaces->IsChecked(i))
        m_ifaces += (m_ifaces.IsEmpty() ? "" : ",") + iface_names[i];
  }
  m_forward = forward->GetValue();
  m_discover = discover->GetValue();
  m_mdns = mdns->GetValue();
  m_n2k = n2k->GetValue();
  // Fast-packet PGNs: proprietary addressed 126720, broadcast 130816-131071.
  number(n2k_pgn, 126720, 131071, &m_n2k_pgn);
  number(n2k_rate, 50, 20000, &m_n2k_rate);
  wxString after = wxString::Format(
      "%s|%s|%d|%s|%d|%s|%d|%d|%d|%d|%d|%d", m_node_name, m_group, m_port,
      m_peers, m_all_ifaces, m_ifaces, m_forward, m_discover, m_mdns, m_n2k,
      m_n2k_pgn, m_n2k_rate);

  m_have_display = false;
  SetToolbarItemState(m_tool_id, m_sync_view);
  SaveConfig();
  if (before != after) OpenNet();
}

// --------------------------------------------------------------------- tick

void sync_pi::OnTick() {
  m_ticks++;
  if (!m_net.IsOpen()) {
    if (m_ticks % (10000 / kTickMs) == 0) OpenNet();
    return;
  }

  m_net.Poll([this](uint64_t sender, const std::string& payload) {
    OnMessage(sender, payload);
  });

  if (m_mdns_svc.IsOpen() && m_ticks % 4 == 0) {
    if (m_ticks % (5000 / kTickMs) < 4) m_mdns_svc.SetAddrs(m_net.LocalAddrs());
    std::vector<SyncMdns::Found> found;
    m_mdns_svc.Poll(&found);
    for (const auto& node : found)
      m_net.AddCandidate(node.id, node.name, node.addr, node.port);
  }

  // Who is reachable, and how, belongs in the log whenever it changes.
  if (m_ticks % (5000 / kTickMs) == 0) {
    std::string nodes;
    for (const auto& node : m_net.Nodes())
      nodes += (nodes.empty() ? "" : "; ") +
               (node.name.empty() ? Hex(node.id).substr(8) : node.name) + " [" +
               node.paths + "]";
    if (nodes != m_nodes_logged) {
      m_nodes_logged = nodes;
      wxLogMessage("sync_pi: nodes: %s", nodes.empty() ? "none" : nodes.c_str());
    }
  }

  if (m_ticks % 2 == 0 && m_view_dirty) SendView();
  if (m_ticks % (1000 / kTickMs) == 0) PollDisplay();

  if (m_objects_ready && m_sync_objects) {
    if (m_ticks % (2000 / kTickMs) == 0) ScanObjects();
    if (m_ticks % (15000 / kTickMs) == (2000 / kTickMs)) SendDigest();
    if (m_ticks % (5000 / kTickMs) == 0 && m_state_dirty) SaveState();
  }

  for (size_t sent = 0; sent < kOutboxPerTick && !m_outbox.empty(); sent++) {
    m_net.Send(m_outbox.front());
    m_outbox.pop_front();
  }
}

void sync_pi::OnMessage(uint64_t sender, const std::string& payload) {
  Document doc;
  doc.Parse(payload.data(), payload.size());
  if (doc.HasParseError() || !doc.IsObject()) return;
  std::string type = GetStr(doc, "t");

  if (type == "view") {
    if (!m_sync_view) return;
    View view;
    view.lat = GetNum(doc, "lat");
    view.lon = GetNum(doc, "lon");
    view.ppm = GetNum(doc, "ppm");
    view.rot = GetNum(doc, "rot");
    if (view.ppm > 0 && std::fabs(view.lat) <= 90) ApplyView(view);
  } else if (type == "disp") {
    if (!m_sync_view || !m_sync_display) return;
    auto flags = doc.FindMember("f");
    if (flags == doc.MemberEnd() || !flags->value.IsArray() ||
        flags->value.Size() != 10)
      return;
    Display display;
    for (int i = 0; i < 10; i++)
      display.flag[i] = flags->value[i].IsBool() && flags->value[i].GetBool();
    display.category = int(GetInt(doc, "cat"));
    ApplyDisplay(display);
  } else if (type == "hello") {
    if (m_sync_view && m_have_view) m_view_dirty = true;
    if (m_objects_ready && m_sync_objects) SendDigest();
  } else if (!m_objects_ready || !m_sync_objects) {
    return;
  } else if (type == "obj") {
    HandleObject(payload);
  } else if (type == "del") {
    HandleDelete(payload);
  } else if (type == "dig") {
    uint64_t theirs = strtoull(GetStr(doc, "h").c_str(), nullptr, 16);
    if (theirs != Digest() && WallMs() - m_last_inventory > 4000)
      SendInventory();
  } else if (type == "inv") {
    HandleInventory(sender, payload);
  } else if (type == "get") {
    if (GetStr(doc, "to") == Hex(m_net.Id())) HandleGet(payload);
  }
}

// --------------------------------------------------------------------- view

void sync_pi::SetCurrentViewPort(PlugIn_ViewPort& vp) {
  if (!vp.bValid || vp.view_scale_ppm <= 0) return;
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
  // A change we caused by applying a remote view is not ours to announce.
  if (first || !m_sync_view || WallMs() < m_view_quiet_until) return;
  m_view_dirty = true;
}

void sync_pi::SendView() {
  m_view_dirty = false;
  if (!m_sync_view || !m_have_view) return;
  StringBuffer buf;
  Writer w(buf);
  w.StartObject();
  Key(w, "t"); w.String("view");
  Key(w, "lat"); w.Double(Finite(m_view.lat));
  Key(w, "lon"); w.Double(Finite(m_view.lon));
  Key(w, "ppm"); w.Double(Finite(m_view.ppm));
  Key(w, "rot"); w.Double(Finite(m_view.rot));
  w.EndObject();
  m_net.Send(std::string(buf.GetString(), buf.GetSize()));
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
  StringBuffer buf;
  Writer w(buf);
  w.StartObject();
  Key(w, "t"); w.String("disp");
  Key(w, "f");
  w.StartArray();
  for (bool flag : now.flag) w.Bool(flag);
  w.EndArray();
  Key(w, "cat"); w.Int(now.category);
  w.EndObject();
  m_net.Send(std::string(buf.GetString(), buf.GetSize()));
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
                              std::set<std::string>* route_points) const {
  StringBuffer buf;
  Writer w(buf);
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
    bool temporary = route->m_NameString.IsEmpty();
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
      temporary &= wp->IconName == "circle";
      FreeLinks(*wp);
    }
    w.EndArray();
    Key(w, "tmp"); w.Bool(temporary);
    w.EndObject();
  }
  if (json) json->assign(buf.GetString(), buf.GetSize());
  return true;
}

void sync_pi::ScanObjects() {
  int64_t now = WallMs();
  int64_t stamp = m_first_run ? 1 : now;
  std::set<std::string> seen, route_points;
  std::vector<std::string> changed;

  auto visit = [&](char kind, const std::string& guid) {
    if (guid.empty()) return;
    std::string json;
    if (!SerialiseObject(kind, guid, &json, &route_points)) return;
    seen.insert(guid);
    uint64_t sig = Fnv(json);
    auto it = m_state.find(guid);
    if (it != m_state.end() && !it->second.deleted &&
        it->second.kind == kind && it->second.sig == sig)
      return;
    Entry entry;
    entry.kind = kind;
    entry.mtime = (it != m_state.end() && it->second.mtime >= stamp)
                      ? it->second.mtime + 1
                      : stamp;
    entry.sig = sig;
    m_state[guid] = entry;
    m_state_dirty = true;
    changed.push_back(guid);
  };

  for (const wxString& guid : GetRouteGUIDArray(OBJECTS_NO_LAYERS))
    visit('r', Utf8(guid));
  for (const wxString& guid : GetWaypointGUIDArray(OBJECTS_NO_LAYERS)) {
    std::string id = Utf8(guid);
    if (route_points.count(id)) continue;  // travels inside its route
    visit('w', id);
  }

  for (auto it = m_state.begin(); it != m_state.end();) {
    Entry& entry = it->second;
    if (entry.deleted) {
      it = (now - entry.mtime > kTombstoneKeepMs) ? m_state.erase(it)
                                                  : std::next(it);
      continue;
    }
    if (seen.count(it->first)) {
      ++it;
      continue;
    }
    m_state_dirty = true;
    if (entry.kind == 'w' && route_points.count(it->first)) {
      it = m_state.erase(it);  // became a route point: not a deletion
      continue;
    }
    entry.deleted = true;
    entry.mtime = entry.mtime >= now ? entry.mtime + 1 : now;
    changed.push_back(it->first);
    ++it;
  }

  if (!m_first_run)
    for (const auto& guid : changed) SendObject(guid, m_state[guid]);
  m_first_run = false;

  // Remote changes that had to wait for the active route to be released.
  if (!m_deferred.empty()) {
    auto pending = std::move(m_deferred);
    m_deferred.clear();
    for (const auto& item : pending) HandleObject(item.second);
  }
}

void sync_pi::SendObject(const std::string& guid, const Entry& entry) {
  StringBuffer buf;
  Writer w(buf);
  w.StartObject();
  Key(w, "t"); w.String(entry.deleted ? "del" : "obj");
  Key(w, "k"); w.String(entry.kind == 'r' ? "r" : "w");
  Key(w, "g"); w.String(guid);
  Key(w, "m"); w.Int64(entry.mtime);
  if (!entry.deleted) {
    std::string json;
    if (!SerialiseObject(entry.kind, guid, &json, nullptr)) return;
    Key(w, "o");
    w.RawValue(json.data(), json.size(), rapidjson::kObjectType);
  }
  w.EndObject();
  Queue(std::string(buf.GetString(), buf.GetSize()));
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

void sync_pi::HandleObject(const std::string& payload) {
  Document doc;
  doc.Parse(payload.data(), payload.size());
  if (doc.HasParseError() || !doc.IsObject()) return;
  std::string guid = GetStr(doc, "g");
  char kind = GetStr(doc, "k") == "r" ? 'r' : 'w';
  int64_t mtime = GetInt(doc, "m");
  auto object = doc.FindMember("o");
  if (guid.empty() || mtime <= 0 || object == doc.MemberEnd() ||
      !object->value.IsObject())
    return;

  auto known = m_state.find(guid);
  if (known != m_state.end() && known->second.mtime >= mtime) return;

  // Replacing the route being navigated would silently deactivate it.
  if (kind == 'r' && GetActiveRouteGUID() == Wx(guid)) {
    m_deferred[guid] = payload;
    return;
  }

  StringBuffer buf;
  Writer w(buf);
  object->value.Accept(w);
  bool temporary = GetBool(object->value, "tmp");
  if (!ApplyObject(kind, guid, std::string(buf.GetString(), buf.GetSize()),
                   temporary)) {
    wxLogMessage("sync_pi: could not apply %c %s", kind, guid.c_str());
    return;
  }

  std::string local;
  Entry entry;
  entry.kind = kind;
  entry.mtime = mtime;
  entry.sig = SerialiseObject(kind, guid, &local, nullptr) ? Fnv(local) : 0;
  m_state[guid] = entry;
  m_state_dirty = true;
  if (GetCanvasCount() > 0) RequestRefresh(GetCanvasByIndex(0));
}

void sync_pi::HandleDelete(const std::string& payload) {
  Document doc;
  doc.Parse(payload.data(), payload.size());
  if (doc.HasParseError() || !doc.IsObject()) return;
  std::string guid = GetStr(doc, "g");
  char kind = GetStr(doc, "k") == "r" ? 'r' : 'w';
  int64_t mtime = GetInt(doc, "m");
  if (guid.empty() || mtime <= 0) return;

  auto known = m_state.find(guid);
  if (known != m_state.end() && known->second.mtime >= mtime) return;
  if (kind == 'r' && GetActiveRouteGUID() == Wx(guid)) return;  // retried later
  if (!DeleteObject(kind, guid)) return;

  Entry entry;
  entry.kind = kind;
  entry.mtime = mtime;
  entry.deleted = true;
  m_state[guid] = entry;
  m_state_dirty = true;
  if (GetCanvasCount() > 0) RequestRefresh(GetCanvasByIndex(0));
}

// ------------------------------------------------------------- anti-entropy

uint64_t sync_pi::Digest() const {
  uint64_t digest = 0;
  for (const auto& item : m_state)
    digest ^= Fnv(item.first + "|" + std::to_string(item.second.mtime) +
                  (item.second.deleted ? "|d" : "|l"));
  return digest;
}

void sync_pi::SendDigest() {
  Queue("{\"t\":\"dig\",\"h\":\"" + Hex(Digest()) + "\"}");
}

void sync_pi::SendInventory() {
  m_last_inventory = WallMs();
  StringBuffer buf;
  Writer w(buf);
  w.StartObject();
  Key(w, "t"); w.String("inv");
  Key(w, "e");
  w.StartArray();
  for (const auto& item : m_state) {
    w.StartArray();
    w.String(item.first);
    w.Int64(item.second.mtime);
    w.EndArray();
  }
  w.EndArray();
  w.EndObject();
  Queue(std::string(buf.GetString(), buf.GetSize()));
}

void sync_pi::HandleInventory(uint64_t sender, const std::string& payload) {
  Document doc;
  doc.Parse(payload.data(), payload.size());
  if (doc.HasParseError() || !doc.IsObject()) return;
  auto entries = doc.FindMember("e");
  if (entries == doc.MemberEnd() || !entries->value.IsArray()) return;

  std::map<std::string, int64_t> theirs;
  for (const Value& item : entries->value.GetArray())
    if (item.IsArray() && item.Size() == 2 && item[0].IsString() &&
        item[1].IsInt64())
      theirs[item[0].GetString()] = item[1].GetInt64();

  // What they lack or hold in an older version: push it.
  for (const auto& mine : m_state) {
    auto it = theirs.find(mine.first);
    if (it == theirs.end() || it->second < mine.second.mtime)
      SendObject(mine.first, mine.second);
  }

  // What we lack or hold in an older version: ask for it.
  StringBuffer buf;
  Writer w(buf);
  w.StartObject();
  Key(w, "t"); w.String("get");
  Key(w, "to"); w.String(Hex(sender));
  Key(w, "g");
  w.StartArray();
  size_t wanted = 0;
  for (const auto& item : theirs) {
    auto it = m_state.find(item.first);
    if (it == m_state.end() || it->second.mtime < item.second) {
      w.String(item.first);
      wanted++;
    }
  }
  w.EndArray();
  w.EndObject();
  if (wanted) Queue(std::string(buf.GetString(), buf.GetSize()));
}

void sync_pi::HandleGet(const std::string& payload) {
  Document doc;
  doc.Parse(payload.data(), payload.size());
  if (doc.HasParseError() || !doc.IsObject()) return;
  auto guids = doc.FindMember("g");
  if (guids == doc.MemberEnd() || !guids->value.IsArray()) return;
  for (const Value& item : guids->value.GetArray()) {
    if (!item.IsString()) continue;
    auto it = m_state.find(item.GetString());
    if (it != m_state.end()) SendObject(it->first, it->second);
  }
}

// -------------------------------------------------------------------- state

// The host's GetpPrivateApplicationDataLocation() ignores --configdir and
// always names the default directory, which every instance on this account
// shares. Each instance needs its own state, so honour the option here.
static wxString StateDir() {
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

static wxString StatePath() {
  wxFileName file(StateDir(), "sync_pi_state.json");
  return file.GetFullPath();
}

void sync_pi::LoadState() {
  m_state.clear();
  std::ifstream in(StatePath().mb_str());
  if (!in) {
    m_first_run = true;  // adopt what is there without announcing it
    return;
  }
  std::stringstream text;
  text << in.rdbuf();
  Document doc;
  doc.Parse(text.str().c_str());
  if (doc.HasParseError() || !doc.IsObject()) {
    m_first_run = true;
    return;
  }
  for (auto it = doc.MemberBegin(); it != doc.MemberEnd(); ++it) {
    const Value& v = it->value;
    if (!v.IsArray() || v.Size() != 4 || !v[0].IsString() || !v[1].IsInt64() ||
        !v[2].IsBool() || !v[3].IsString())
      continue;
    Entry entry;
    entry.kind = v[0].GetString()[0] == 'r' ? 'r' : 'w';
    entry.mtime = v[1].GetInt64();
    entry.deleted = v[2].GetBool();
    entry.sig = strtoull(v[3].GetString(), nullptr, 16);
    m_state[it->name.GetString()] = entry;
  }
}

void sync_pi::SaveState() {
  StringBuffer buf;
  Writer w(buf);
  w.StartObject();
  for (const auto& item : m_state) {
    w.Key(item.first.c_str());
    w.StartArray();
    w.String(item.second.kind == 'r' ? "r" : "w");
    w.Int64(item.second.mtime);
    w.Bool(item.second.deleted);
    w.String(Hex(item.second.sig));
    w.EndArray();
  }
  w.EndObject();
  wxString path = StatePath();
  wxString tmp = path + ".tmp";
  {
    std::ofstream out(tmp.mb_str(), std::ios::trunc);
    if (!out) return;
    out.write(buf.GetString(), buf.GetSize());
  }
  wxRenameFile(tmp, path, true);
  m_state_dirty = false;
}
