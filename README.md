# Sync: an OpenCPN plugin

Keeps several running OpenCPN instances in step, on one boat or across
networks:

- **view**: chart centre, zoom and rotation. Each instance keeps two views
  apart: the one all instances share and its own. The toolbar toggle "Sync
  view" switches between them; moving the chart changes only the one being
  shown, and both are remembered across restarts;
- **display switches**: grid, AIS, tides, ENC text and the like;
- **waypoints and routes**: last writer wins, deletions travel as tombstones;
  the measure tool's legs travel as temporary routes;
- **NMEA**: what one instance receives (NMEA 0183, AIS, listed NMEA 2000
  PGNs) is fed into the input of the others, each event once: a virtual bus
  across all nodes;
- **tunnels**: instances with no network between them talk through an
  instrument bus they share (a proprietary NMEA 2000 PGN, `$PSYNC`
  sentences);
- **controls**: a hardware panel on the instrument bus (joystick, knob,
  keys, switch; see
  [opencpn-sync-firmware](https://github.com/berecik/opencpn-sync-firmware))
  moves the shared view; its switch turns following on and off and its keys
  trigger actions in the OpenCPN it is wired next to, with captions along an
  edge of the chart window;
- **clients**: a gateway for browsers and phones with a map, the own ship,
  AIS targets and the shared view. Clients see the chart as this OpenCPN
  draws it, whatever kind of chart it is.

Instances find each other without configuration. Every message goes out over
all links at once (UDP multicast on the local networks, Zenoh across networks
and VPNs, the tunnels) and is accepted once, so losing a link costs nothing
while another one works.

**Experimental.** It has been run between macOS and Linux hosts and on
simulated buses, not yet on real NMEA 2000 or serial hardware. It feeds
navigation data from other instances into OpenCPN: do not rely on it for
navigation.

## Requirements

OpenCPN 5.12 or later (plugin API 1.20). Using NMEA 2000 data of other
instances needs OpenCPN 5.14.

Packages exist for macOS (Apple silicon and Intel), the Flatpak OpenCPN on
x86-64, and Debian 12 / Ubuntu 24.04 on x86-64. A tarball for OpenCPN on
Android (arm64) can be built and was run on one tablet (OpenCPN 5.14.2,
Android 15); there the plugin manager shows "Import plugin..." only with
`CatalogExpert=1` in `[PlugIns]` of `opencpn.conf`. Not yet: Windows, arm64
Linux (Raspberry Pi).

## Installing

In OpenCPN: Options → Plugins → "Update Plugin Catalog" with the catalog set
to **Alpha**, then install "Sync" and enable it.

Or download the tarball for your system from the
[releases](https://github.com/berecik/sync_pi/releases) and use "Import
plugin..." on the same page.

Install it in every OpenCPN that should take part. On the same network they
see each other at once; the list is in the plugin's preferences.

## Settings

Options → Plugins → Sync → Preferences. Everything is also a key in
`[PlugIns/Sync]` of `opencpn.conf`.

- **Sync**: what to follow, and the name this instance shows to the others.
- **Networks**: which interfaces to use; the Zenoh network name (instances
  of another name are strangers) and known addresses for links that discovery
  cannot cross (VPN).
- **NMEA**: sharing of received data, the NMEA 2000 PGNs to share, and the
  links through instrument buses.
- **Clients**: the gateway for browsers and phones, whether other hosts may
  copy the chart files of this OpenCPN (off by default), and the host whose
  charts this OpenCPN keeps a copy of.

### Keys of a control panel

`Keys` lists what key 1, 2, ... do, as `caption=action`. Actions: `zoom_in`,
`zoom_out`, `center` (on the ship), `follow_ship`, `sync` (follow the shared
view or not), `north_up`, `course_up`, `head_up`, `day`, `dusk`, `night`, and
`key:<name>` for anything OpenCPN has a keyboard shortcut for (`key:F9`,
`key:ctrl+space`). `KeyLabels` (`left`, `right`, `top`, `bottom`) shows the
captions along that edge of the chart window, to sit next to the keys.

### What to know before turning things on

- **Position from another instance moves your ship.** Received NMEA data of
  other instances enters OpenCPN like any other input, as interface
  `sync-<name>`. Switch off "Use the NMEA data the other nodes receive" where
  that is not wanted.
- **OpenCPN forwards what it receives.** Every NMEA 0183 sentence OpenCPN
  receives, also from this plugin, goes to all its outputs unless their
  output filters say otherwise. An autopilot on one instance can so get data
  from another.
- **Links through an instrument bus are silent by default.** A link
  transmits only while it hears another instance on the bus, and by default
  it only answers. On each bus set one instance to "Call other nodes".
- **Two OpenCPNs wired NMEA 0183 output to input both ways** need an output
  filter on that connection, or every sentence loops between them. The filter
  does not stop the link, and the plugin reports such a loop.
- **The client gateway is off by default and has no TLS.** Steering needs
  the control token shown in the Clients tab; viewing is open to whoever can
  reach the port unless a viewing token is set. Keep it to a trusted network
  or a VPN.
- **Sharing chart files gives out every chart directory of this OpenCPN**
  to whoever may view at the gateway (`ShareCharts`, group name `ShareName`).
  Share only charts whose licence allows a copy on another device.
- **Keeping a copy of another host's charts** (`FetchCharts`, as
  `address:port/group`, with `FetchToken` if that host has a viewing token):
  the files go to `sync-charts/<group>` in OpenCPN's data directory, are
  looked at again every hour, and their directories are added to OpenCPN's
  chart directories. A directory the other host stops sharing loses its
  files here but stays in OpenCPN's list; remove it in the options. Like
  everything at the gateway the files and the token travel unencrypted and
  the other host is not proven to be who it says: use it on a trusted
  network or a VPN.

## Building

    git clone --recurse-submodules https://github.com/berecik/sync_pi
    cmake -S sync_pi -B build && cmake --build build

Needs a Rust toolchain, CMake, wxWidgets 3.2 and git. `cmake --install build`
puts the plugin where a source-built OpenCPN on this machine finds it (see
`CMakeLists.txt`); on macOS re-sign the application bundle afterwards. Do not
replace the plugin while OpenCPN is running.

Tarballs and their catalog entries:

    ci/package.sh darwin-wx32 10 "arm64;x86_64" -DCMAKE_OSX_ARCHITECTURES="arm64;x86_64"
    ci/flatpak-build.sh                # inside the Flatpak OpenCPN's SDK
    # Debian: see ci/debian.Dockerfile
    ci/android-build.sh                # Android arm64; needs the NDK

`scripts/deploy-remote.sh` builds and installs on another host; where and how
is read from `deploy.conf` (see `deploy.conf.example`).

## Layout

| Path | What |
|---|---|
| `src/` | the OpenCPN side: plugin API and the preferences dialog |
| `core/` | submodule [opencpn-sync-core](https://github.com/berecik/opencpn-sync-core): protocol, node, C interface (Rust); its tests cover the network behaviour |
| `client/` | submodule [opencpn-sync-client](https://github.com/berecik/opencpn-sync-client): the web page the gateway serves |
| `opencpn-api/` | `ocpn_plugin.h` of OpenCPN 5.12, the oldest version supported |
| `ci/` | packaging |

The whole project, with the roadmap, is
[opencpn-sync](https://github.com/berecik/opencpn-sync).

## Licence

GPL-2.0-or-later. `opencpn-api/ocpn_plugin.h` is part of OpenCPN (GPL-2.0-or-later).
