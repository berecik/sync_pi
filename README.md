# sync_pi

OpenCPN plugin that keeps several running OpenCPN instances in step, on one
boat or across networks:

- **view**: chart centre, zoom and rotation (toolbar toggle "Sync view");
- **display switches**: grid, AIS, tides, ENC text and the like;
- **waypoints and routes**: last writer wins, deletions travel as tombstones;
  the measure tool's legs travel as temporary routes;
- **NMEA**: what one instance receives (NMEA 0183, AIS, listed NMEA 2000
  PGNs) is fed into the input of the others, each event once: a virtual bus
  across all nodes;
- **tunnels**: nodes with no network between them talk through an instrument
  bus they share (a proprietary NMEA 2000 PGN, `$PSYNC` sentences);
- **clients**: a gateway for browsers and phones (WebSocket with the node's
  events, chart tiles from MBTiles files, a small web page); see
  `docs/GATEWAY.md`.

Nodes find each other without configuration. Every message goes out over all
links at once (UDP multicast on the local networks, Zenoh across networks and
VPNs, the tunnels) and is accepted once, so losing a link costs nothing while
another one works.

## Layout

| Path | What |
|---|---|
| `src/` | the OpenCPN side: plugin API (1.18) and the preferences dialog, C++ |
| `core/sync-proto` | wire format, duplicate detection, tunnel encoding; `no_std`, no heap |
| `core/sync-node` | the node: transports, shared state, virtual NMEA bus, client gateway; test tool `syncnode` |
| `core/sync-ffi` | the node behind a C interface (`include/sync_core.h`) |
| `core/zgate` | lab tool used to examine Zenoh's behaviour |
| `docs/` | roadmap and per-stage results (in Polish) |
| `legacy-0.2/` | the C++ network code of version 0.2, kept for reference |

## Building

Needs a Rust toolchain, CMake, wxWidgets 3.2, RapidJSON and the OpenCPN
source tree (only `include/ocpn_plugin.h` is used).

    cmake -S . -B build -DOCPN_SRC_DIR=/path/to/OpenCPN
    cmake --build build
    cmake --install build

On macOS re-sign the application bundle after installing into it
(`codesign --force --deep --sign - OpenCPN.app`). Do not replace the plugin
while OpenCPN is running.

`scripts/deploy-remote.sh` builds and installs on another host; where and
how is read from `deploy.conf` (see `deploy.conf.example`).

## Tests

    cd core
    cargo test                                             # protocol, node, tunnels, gateway
    cargo build -p sync-proto --target thumbv6m-none-eabi  # stays no_std
    sh sync-ffi/tests/run.sh                               # C interface

## Settings

The preferences dialog covers the common ones; all of them are keys in
`[PlugIns/Sync]` of `opencpn.conf`. A tunnel transmits on an instrument bus
only while it hears another node there, and by default it only answers: on
each bus one node has to be set to "Call other nodes".

The client gateway is off by default. Turned on (tab "Clients"), it serves
`http://<host>:27690/`; steering needs the control token shown there, and
there is no TLS, so keep it to a trusted network or a VPN.

OpenCPN forwards every NMEA 0183 sentence it receives to all of its outputs.
Two instances wired output to input both ways need an output filter on that
connection, or everything loops; the filter does not stop the tunnel.

## Status

0.6. Tested between macOS (arm64) and Linux (x86-64) hosts and on simulated
buses; not yet on real NMEA 2000 or serial hardware. See
`docs/PLAN-rust-zenoh.md` for what is done and what comes next.

## Licence

GPL-2.0-or-later. `legacy-0.2/third_party/mdns.h` is public domain.
