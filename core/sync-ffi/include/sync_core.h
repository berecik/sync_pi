/* C interface of the sync node (Rust core). All calls must come from one
 * thread; nothing calls back. Strings are UTF-8, NUL terminated. */
#ifndef SYNC_CORE_H
#define SYNC_CORE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct sc_node sc_node;

typedef struct sc_config {
  const char* name;        /* shown in other nodes' lists */
  uint16_t version;        /* major * 256 + minor */
  uint8_t forward;         /* pass messages on between networks (this node joins them) */
  const char* state_path;  /* object state file, or NULL */

  uint8_t udp;             /* multicast on the local networks */
  const char* udp_group;   /* NULL: default group */
  uint16_t udp_port;       /* 0: default port */
  uint8_t all_ifaces;      /* use every interface */
  const char* ifaces;      /* otherwise: names separated by commas */

  uint8_t zenoh;           /* routed transport across networks */
  const char* zenoh_namespace; /* NULL: "default" */
  const char* zenoh_connect;   /* endpoints separated by commas, or NULL */
  uint16_t zenoh_listen_port;  /* 0: any */
  const char* zenoh_interface; /* restrict discovery to one interface, or NULL */
  uint8_t zenoh_multicast;     /* multicast discovery */

  uint32_t nmea_rate;      /* most NMEA events shared per second; 0: default (300) */
} sc_config;

enum {
  SC_EVENT_VIEW = 1,     /* lat, lon, ppm, rot */
  SC_EVENT_DISPLAY = 2,  /* flags, category */
  SC_EVENT_APPLY = 3,    /* obj_kind, guid, data/len, temporary: create or replace,
                            then sc_object_applied() or sc_object_deferred() */
  SC_EVENT_DELETE = 4,   /* obj_kind, guid: delete, then sc_object_applied(.., NULL, 0) */
  SC_EVENT_RAW = 5,      /* raw_kind, origin, data/len */
  /* The virtual NMEA bus: something another node heard and this one did
   * not. Hand it to the application's NMEA input; when the application
   * reports it back through sc_publish_nmea*() it is recognised. */
  SC_EVENT_NMEA0183 = 6, /* origin, origin_name, bus, data/len: the sentence, no line end */
  SC_EVENT_NMEA2000 = 7  /* origin, origin_name, bus, pgn, n2k_*, data/len: the message data */
};

typedef struct sc_event {
  int type;
  double lat, lon, ppm;
  float rot;
  uint16_t flags;
  uint8_t category;
  uint8_t obj_kind;   /* 'w' waypoint, 'r' route */
  uint8_t temporary;
  uint8_t raw_kind;
  uint64_t origin;
  const char* guid;   /* valid until the next sc_next_event() */
  const uint8_t* data;
  size_t len;
  uint32_t bus;       /* where the origin heard it; unique per node and bus */
  uint32_t pgn;
  uint8_t n2k_source, n2k_destination, n2k_priority;
  const char* origin_name; /* "" while unknown; valid until the next sc_next_event() */
} sc_event;

/* Never returns NULL for a valid config; transports that could not be opened
 * are reported by sc_describe(). */
sc_node* sc_open(const sc_config* config);
/* Saves the state and closes all transports. */
void sc_close(sc_node* node);

uint64_t sc_id(const sc_node* node);
/* One line about the transports in use (and what failed to open). Valid
 * until the next call on this node. */
const char* sc_describe(sc_node* node);
/* One node per line: name TAB version TAB id(hex) TAB paths TAB seconds
 * since heard TAB 1 if it hears the same instruments as this node (same
 * cable), else 0. Valid until the next call on this node. */
const char* sc_nodes(sc_node* node);

/* Receive and run timers; call every 50 ms or so. */
void sc_poll(sc_node* node);
/* 1 and fills *event while events are waiting, else 0. */
int sc_next_event(sc_node* node, sc_event* event);

void sc_publish_view(sc_node* node, double lat, double lon, double ppm, float rot);
void sc_publish_display(sc_node* node, uint16_t flags, uint8_t category);
void sc_publish_raw(sc_node* node, uint8_t kind, const uint8_t* data, size_t len);

/* The application heard this on its instruments. bus: what tells the
 * application's buses apart ("can0"), or NULL. Returns 1 if it was news and
 * went out, 0 if it was a duplicate, an echo of a delivered event, or not
 * NMEA at all. */
int sc_publish_nmea0183(sc_node* node, const char* bus, const uint8_t* sentence, size_t len);
/* data: the whole message, after fast-packet reassembly. */
int sc_publish_nmea2000(sc_node* node, const char* bus, uint32_t pgn, uint8_t source,
                        uint8_t destination, uint8_t priority, const uint8_t* data, size_t len);
/* Counters of the virtual bus as one line. Valid until the next call on
 * this node. */
const char* sc_bus_status(sc_node* node);

/* A tunnel: a link to other nodes through an instrument bus, for nodes with
 * no network between them. The application owns the bus and moves the units;
 * the node decides what is sent and when. A tunnel transmits only while
 * another node is heard on its bus. */
enum {
  SC_TUNNEL_N2K = 1,  /* unit: the data of the tunnel PGN (a fast packet,
                         broadcast, priority 6) */
  SC_TUNNEL_0183 = 2  /* unit: a "$PSYNC,..." sentence without the line end */
};
enum {
  SC_TUNNEL_CALL = 1, /* send a beacon every 30 s while nobody is heard; at
                         least one node on a bus must, or all stay silent */
  SC_TUNNEL_NMEA = 2  /* carry instrument data heard elsewhere as well, not
                         only the shared state */
};
/* pgn: 0 for the default (130816); ignored for 0183. rate: bytes per second
 * this node may put on the bus, 0 for the default (400 and 160). Returns the
 * tunnel's number, -1 for a bad kind. Open tunnels right after sc_open(). */
int sc_tunnel_open(sc_node* node, int kind, uint32_t pgn, uint32_t rate, uint32_t flags);
/* The application heard a unit on the bus. Returns 1 if it was a tunnel
 * unit, 0 if it was something else (instrument data). */
int sc_tunnel_receive(sc_node* node, int tunnel, const uint8_t* unit, size_t len);
/* The next unit to transmit, if one is due: its length, written to out, or
 * 0. cap must be at least 223. Call after sc_poll() until it returns 0; if
 * the bus cannot be written to, do not call it at all. */
size_t sc_tunnel_next(sc_node* node, int tunnel, uint8_t* out, size_t cap);
/* State and counters of the tunnels as one line. Valid until the next call
 * on this node. */
const char* sc_tunnel_status(sc_node* node);

/* The client gateway: one TCP port with a WebSocket (/ws) carrying the
 * node's events as JSON, a few HTTP resources, chart tiles and a web page,
 * for applications that are not nodes (browser, phone). Served from
 * sc_poll(). */
typedef struct sc_gateway {
  uint16_t port;              /* 0: any free port */
  uint8_t local_only;         /* listen on 127.0.0.1 only */
  const char* control_token;  /* needed to change anything; NULL or "": nobody can */
  const char* read_token;     /* needed to read; NULL or "": anybody can */
  const char* tiles;          /* MBTiles files to serve, one path per line, or NULL */
  uint8_t announce;           /* announce by DNS-SD as _opencpn-sync._tcp */
} sc_gateway;
/* Returns the port, or 0 when it could not be opened (sc_describe() says
 * why). */
int sc_gateway_open(sc_node* node, const sc_gateway* config);
/* The MBTiles files to serve from now on (one path per line), replacing the
 * previous list; connected clients are told. */
void sc_gateway_charts(sc_node* node, const char* tiles);
/* One line about the gateway, "" without one. Valid until the next call on
 * this node. */
const char* sc_gateway_status(sc_node* node);

/* Report every object the application currently has, between begin and end. */
void sc_scan_begin(sc_node* node);
void sc_scan_object(sc_node* node, uint8_t obj_kind, const char* guid,
                    const uint8_t* body, size_t len, uint8_t temporary);
/* A waypoint that travels inside a route (not an object of its own). */
void sc_scan_route_point(sc_node* node, const char* guid);
void sc_scan_end(sc_node* node);

/* The change last offered for guid was carried out. body: the object as the
 * application now serialises it (NULL after a delete). */
void sc_object_applied(sc_node* node, const char* guid, const uint8_t* body, size_t len);
/* It cannot be carried out now; offer it again after the next scan. */
void sc_object_deferred(sc_node* node, const char* guid);

#ifdef __cplusplus
}
#endif
#endif
