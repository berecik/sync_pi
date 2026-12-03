/* Two nodes in one process through the C interface, over real UDP multicast
 * on this host. Proves the header matches the library. */
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include "sync_core.h"

static int failures = 0;
#define CHECK(cond) do { if (!(cond)) { printf("FAIL line %d: %s\n", __LINE__, #cond); failures++; } } while (0)

static sc_node* open_node(const char* name) {
  sc_config c;
  memset(&c, 0, sizeof c);
  c.name = name; c.version = 3; c.forward = 1;
  c.udp = 1; c.udp_port = 27699; c.all_ifaces = 1;
  return sc_open(&c);
}

/* Poll both for a while; return the first event of the wanted type seen at b. */
static int wait_event(sc_node* a, sc_node* b, int type, sc_event* out) {
  for (int i = 0; i < 100; i++) {
    sc_poll(a); sc_poll(b);
    sc_event e;
    while (sc_next_event(a, &e)) {}
    while (sc_next_event(b, &e)) if (e.type == type) { *out = e; return 1; }
    usleep(20000);
  }
  return 0;
}

int main(void) {
  sc_node* a = open_node("ffi-a");
  sc_node* b = open_node("ffi-b");
  CHECK(a && b);
  CHECK(sc_id(a) != 0 && sc_id(a) != sc_id(b));
  printf("a: %s\n", sc_describe(a));
  CHECK(strstr(sc_describe(a), "udp") != NULL);
  CHECK(strstr(sc_describe(a), "unavailable") == NULL);

  sc_event e;
  /* Let them meet, then drop the greeting traffic. */
  for (int i = 0; i < 20; i++) { sc_poll(a); sc_poll(b); while (sc_next_event(a, &e)) {} while (sc_next_event(b, &e)) {} usleep(20000); }
  CHECK(strstr(sc_nodes(b), "ffi-a") != NULL);
  CHECK(strstr(sc_nodes(b), "udp") != NULL);

  sc_publish_view(a, 54.5, 18.6, 0.004, 0.5f);
  CHECK(wait_event(a, b, SC_EVENT_VIEW, &e));
  CHECK(e.lat == 54.5 && e.lon == 18.6 && e.ppm == 0.004 && e.rot == 0.5f);

  sc_publish_display(a, 0x25, 79);
  CHECK(wait_event(a, b, SC_EVENT_DISPLAY, &e));
  CHECK(e.flags == 0x25 && e.category == 79);

  /* First scan adopts; the second announces the new waypoint. */
  sc_scan_begin(a); sc_scan_end(a);
  sc_scan_begin(b); sc_scan_end(b);
  const char* body = "{\"n\":\"test\"}";
  sc_scan_begin(a);
  sc_scan_object(a, 'w', "guid-1", (const uint8_t*)body, strlen(body), 0);
  sc_scan_end(a);
  CHECK(wait_event(a, b, SC_EVENT_APPLY, &e));
  CHECK(e.obj_kind == 'w' && strcmp(e.guid, "guid-1") == 0);
  CHECK(e.len == strlen(body) && memcmp(e.data, body, e.len) == 0);
  sc_object_applied(b, "guid-1", (const uint8_t*)body, strlen(body));

  /* Deleted on a: b is asked to delete. */
  sc_scan_begin(a); sc_scan_end(a);
  CHECK(wait_event(a, b, SC_EVENT_DELETE, &e));
  CHECK(strcmp(e.guid, "guid-1") == 0);
  sc_object_applied(b, "guid-1", NULL, 0);

  const uint8_t raw[] = {0, 7, 0, 0x41, 0x48, 0, 0};
  sc_publish_raw(a, 32, raw, sizeof raw);
  CHECK(wait_event(a, b, SC_EVENT_RAW, &e));
  CHECK(e.raw_kind == 32 && e.origin == sc_id(a) && e.len == sizeof raw);

  /* Virtual NMEA bus: delivered once, the echo is not sent back. */
  const char* rmc = "$GPRMC,120000,A,5430.000,N,01836.000,E,5.0,90.0,301126,,*1A\r\n";
  CHECK(sc_publish_nmea0183(a, NULL, (const uint8_t*)rmc, strlen(rmc)) == 1);
  CHECK(sc_publish_nmea0183(a, NULL, (const uint8_t*)rmc, strlen(rmc)) == 0);
  CHECK(wait_event(a, b, SC_EVENT_NMEA0183, &e));
  CHECK(e.origin == sc_id(a) && strcmp(e.origin_name, "ffi-a") == 0 && e.bus != 0);
  CHECK(e.len == strlen(rmc) - 2 && memcmp(e.data, rmc, e.len) == 0);
  CHECK(sc_publish_nmea0183(b, NULL, e.data, e.len) == 0);

  const uint8_t position[] = {0x10, 0x27, 0x7c, 0x20, 0x80, 0xd1, 0x16, 0x0b};
  CHECK(sc_publish_nmea2000(a, "can0", 129025, 35, 255, 2, position, sizeof position) == 1);
  CHECK(wait_event(a, b, SC_EVENT_NMEA2000, &e));
  CHECK(e.pgn == 129025 && e.n2k_source == 35 && e.n2k_destination == 255 && e.n2k_priority == 2);
  CHECK(e.len == sizeof position && memcmp(e.data, position, e.len) == 0);
  CHECK(sc_publish_nmea2000(b, NULL, e.pgn, e.n2k_source, e.n2k_destination, e.n2k_priority, e.data, e.len) == 0);
  printf("a: %s\nb: %s\n", sc_bus_status(a), sc_bus_status(b));
  CHECK(strstr(sc_bus_status(a), "heard 3 (sent 2, own echoes 0, duplicates 1), received 0") != NULL);
  CHECK(strstr(sc_bus_status(b), "heard 2 (sent 0, own echoes 2, duplicates 0), received 2 (delivered 2)") != NULL);

  /* Tunnels: two nodes with no network, the test moves the units. */
  {
    sc_config c;
    memset(&c, 0, sizeof c);
    c.name = "t1"; c.version = 3; c.forward = 1;
    sc_node* t1 = sc_open(&c);
    c.name = "t2";
    sc_node* t2 = sc_open(&c);
    int n1 = sc_tunnel_open(t1, SC_TUNNEL_N2K, 0, 0, SC_TUNNEL_CALL);
    int s1 = sc_tunnel_open(t1, SC_TUNNEL_0183, 0, 0, 0);
    int n2 = sc_tunnel_open(t2, SC_TUNNEL_N2K, 0, 0, 0);
    CHECK(n1 == 0 && s1 == 1 && n2 == 0);
    CHECK(sc_tunnel_open(t1, 9, 0, 0, 0) == -1);
    sc_publish_view(t1, 10.0, 20.0, 0.001, 0.0f);
    uint8_t unit[256];
    size_t len;
    int moved = 0, got_view = 0;
    for (int i = 0; i < 80; i++) {
      sc_poll(t1); sc_poll(t2);
      while ((len = sc_tunnel_next(t1, n1, unit, sizeof unit)) > 0) { CHECK(sc_tunnel_receive(t2, n2, unit, len) == 1); moved++; }
      while ((len = sc_tunnel_next(t2, n2, unit, sizeof unit)) > 0) { CHECK(sc_tunnel_receive(t1, n1, unit, len) == 1); moved++; }
      CHECK(sc_tunnel_next(t1, s1, unit, sizeof unit) == 0); /* nobody heard on 0183 */
      while (sc_next_event(t2, &e)) if (e.type == SC_EVENT_VIEW && e.lat == 10.0 && e.lon == 20.0) got_view = 1;
      usleep(50000);
    }
    printf("tunnels t1: %s\n", sc_tunnel_status(t1));
    printf("tunnels t2: %s\n", sc_tunnel_status(t2));
    printf("nodes at t2: %s", sc_nodes(t2));
    CHECK(moved > 4 && got_view);
    CHECK(strstr(sc_tunnel_status(t1), "n2k talking") != NULL && strstr(sc_tunnel_status(t1), "0183 listening") != NULL);
    CHECK(strstr(sc_nodes(t2), "t1\t") != NULL && strstr(sc_nodes(t2), "\tn2k\t") != NULL);
    CHECK(sc_tunnel_receive(t2, n2, (const uint8_t*)"\x01\x02\x03", 3) == 0);
    CHECK(sc_tunnel_receive(t1, s1, (const uint8_t*)"$GPRMC,1*00", 11) == 0);
    CHECK(sc_tunnel_receive(t1, s1, (const uint8_t*)"$PSYNC,AAAA*00", 14) == 0);
    CHECK(sc_tunnel_next(t1, 7, unit, sizeof unit) == 0 && sc_tunnel_next(t1, n1, unit, 10) == 0);
    sc_close(t1); sc_close(t2);
  }

  /* Gateway: opens on a free port and reports it. */
  {
    sc_gateway g;
    memset(&g, 0, sizeof g);
    g.local_only = 1; g.control_token = "t";
    int port = sc_gateway_open(a, &g);
    printf("%s\n", sc_gateway_status(a));
    CHECK(port > 0);
    CHECK(strstr(sc_gateway_status(a), "gateway on port") != NULL);
    sc_gateway_charts(a, "/nonexistent.mbtiles\n");
    CHECK(strstr(sc_gateway_status(a), "0 chart sets") != NULL);
    CHECK(sc_gateway_status(b)[0] == 0);
  }

  sc_close(a); sc_close(b);
  /* NULL is tolerated everywhere. */
  sc_poll(NULL); sc_close(NULL); CHECK(sc_next_event(NULL, &e) == 0);
  printf(failures ? "FAILED (%d)\n" : "OK\n", failures);
  return failures != 0;
}
