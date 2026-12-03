# Client gateway

For applications that are not nodes: a browser, a phone. One TCP port per
node (plugin setting, off by default), announced by DNS-SD as
`_opencpn-sync._tcp`.

No TLS: use it on a trusted network or through a VPN.

## Access

A token goes in the address (`?token=...`) or in `Authorization: Bearer ...`.

- Control token: needed to change anything. Not set: nobody can.
- Viewing token: needed to read. Not set: anybody who reaches the port can.

## HTTP

| Address | Answer |
|---|---|
| `/` | the built-in web page |
| `/ws` | the WebSocket |
| `/api/nodes` | the `nodes` message |
| `/api/state` | `{"node": {...}, "state": [messages]}`: view, display, objects |
| `/tiles` | list of chart sets |
| `/tiles/<set>/<z>/<x>/<y>[.ext]` | one tile (XYZ numbering, `y` from the north) |

Chart sets are the MBTiles files of the node; each entry of the list has
`name`, `title`, `format`, `minzoom`, `maxzoom`, `bounds` (west, south, east,
north, or null).

## WebSocket

Text messages, one JSON object each; `t` names the kind.

### Node to client

On connecting: `hello`, `nodes`, then the present state (`view`, `display`,
one `object` per waypoint and route). Afterwards whatever changes.

| `t` | Fields |
|---|---|
| `hello` | `name`, `id`, `version` of the node; `control` (true when the token allows changes); `charts` (as `/tiles`) |
| `nodes` | `nodes`: list of `name`, `id`, `version`, `age` (s since heard), `paths`, `same_bus`; every 5 s |
| `view` | `lat`, `lon`, `ppm` (pixels per metre at the equator: `256 * 2^zoom / 40075016.686`), `rot` (radians) |
| `display` | `flags`, `category` |
| `object` | `kind` (`w` waypoint, `r` route), `guid`, `deleted`, `temporary`, `mtime` (ms), `body` |
| `nmea0183` | `s`: the sentence; `from`: node that heard it, null for this node's own instruments |
| `nmea2000` | `pgn`, `src`, `dst`, `prio`, `data` (hex), `from` as above |
| `charts` | `charts`: the list changed |

Every NMEA event comes once, whichever node heard it.

A waypoint body: `g` (guid), `lat`, `lon`, `n` (name), `d` (description),
`ic` (icon), `v` (visible), `nv` (name visible), and optional fields the
plugin writes (`src/sync_pi.cpp`, `WriteWaypoint`). A route body: `n`, `s`,
`e`, `d`, `v` and `p`, the list of its waypoints.

### Client to node

| `t` | Fields | Needs |
|---|---|---|
| `subscribe` | `kinds`: list of `t` values wanted from now on (null: all) | |
| `view` | as above | control |
| `display` | as above | control |
| `object` | `kind`, `guid`, and `body` (an object) or `deleted: true` | control |

A change is carried out like the same change arriving from another node and
passed on to all nodes; the client sees the result as ordinary messages.
What is not understood or not allowed is ignored.
