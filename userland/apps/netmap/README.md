# tairix-netmap

The network map and inventory, `netmap.app` (`plans/NETMAP.md`,
`docs/src/desktop/netmap.md`). Stability tier: **experimental**.

The package is the host-tested map engine and the bundle's `Run` binary. The
binary is thin glue over `tairix-rt`: it reads the network and keeps discovery
current on workers and draws what the engine produces, so the tested code and
the shipped code are the same code.

## What it provides

- `model` — the bounded, idempotent map graph: `Map`, `Node`/`NodeKind`,
  `Edge`/`EdgeKind`, content-derived `NodeKey` identities, and each node's
  `Classification` (device class and OS family, each with its confidence) with
  the `Evidence` it rests on. Every count and length is a fixed containment
  bound; an exceeded bound sets `Map::truncated`, which the window states.
- `source` — `Snapshot`, one refresh's reads through the System Information
  API, each read whole or refused (a refusal becomes a stated notice), and the
  organisation each neighbour's hardware address names, from the bundled OUI
  table.
- `discover` — the pure `Discovery` engine over discovery-v1: service types,
  browses, resolves, host lookups and link-local reverse names, each bounded.
- `infer` — device-class and OS inference from the routing role, the hardware
  maker, the advertised service types and the TXT model, and from the reply hop
  limit and open well-known ports the probe found.
- `probe` — the pure reachability engine. A `Survey` says which hosts lie on a
  link this machine is attached to; `Probe` works through them in passes with a
  rest between, echoing each and checking the well-known TCP ports of those that
  answer, and says what to send and when to wake. One token bucket paces echoes
  and connects alike, and every rate, concurrency and target limit is a fixed
  containment bound. `Reachability` holds what the passes found.
- `settings` — the `passive`/`polite`/`thorough` probe posture, persisted in the
  app's own store through the shared config engine and read at start, a stored
  choice that cannot be read counting as `passive`; plus the settings window's
  content.
- `ingest` — `Inventory`, the source of truth: `Inventory::survey`, what may be
  probed, and `Inventory::build`, which projects interfaces, subnets,
  neighbours, routers, the gateway and services into a fresh `Map` and
  classifies every host. The addresses that share a hardware address on a link
  are one node, unless two of them are IPv4. An address that resolved to no
  hardware address and answered no probe is not a host.
- `layout` — the page: `Arrangement` sorts a map into links, and lays it out at
  any width as a panel for each, its header running from the interface to the
  routers, its hosts below in titled groups of equal cards, and what lies past
  the routers over it. Pure, and the same whatever order the nodes were found in.
- `viewport` — the `Viewport` onto the page: fit, anchor-holding zoom, and a
  scroll that keeps the page in the window.
- `look` — the glyph, hue and emblem a node is drawn with.
- `view` — `MapView`: scrolling by drag, wheel, two fingers, bars and keys,
  `Ctrl`+wheel and pinch zoom, selection with its details panel, a click listing
  a host's services beside its card (unrolled at the theme's pace) and folding
  them again, the tooltip line for what is under the pointer, and the frame. One
  placement says where every card and listed service is; drawing, hit-testing
  and the tooltip all read it.
- `menu` — the context menu a secondary press opens, built as the desktop's
  menu model: show or hide a host's services, copy its address, name or
  hardware address, a service's `host:port` or web URL, a network, open the
  probe-settings window, fit the map, and return it to its own size. A URL is built only from parts valid
  in one.

Copying uses the desktop clipboard from the map's window. *Open in Browser*
waits on a web browser and a desktop URL hand-off (`plans/NETMAP.md` NM2e).

## Capabilities

`CAP_CONSOLE_WRITE`, `CAP_SHM`, `CAP_FS_ACCESS` (the bundled OUI table and the
app's own settings store), `CAP_SYSINFO_GLOBAL` (interface state, routes),
`CAP_SYSINFO_HW` (hardware addresses, the neighbour cache), `CAP_NET` (reverse
DNS and the probe's TCP connects), `CAP_NET_DISCOVER_ALL` (every advertised
service type), `CAP_NET_RAW` (the probe's ICMP echoes, without which nothing is
probed) and `CAP_LOG_EMIT` (the system log's record of each pass). The `SYSINFO`
pair, `CAP_NET_DISCOVER_ALL` and `CAP_NET_RAW` are administrative; under a
narrower ceiling the map draws what it may and states the rest.

## Security

Everything drawn was read from capability-checked system services or the
bundle's own vetted table. Text a peer authored — service instance names, TXT
strings, host names — is escaped before it reaches the model, so nothing
invisible or reordering can make one name pass for another. An address a peer
advertised is probed only where it is a host on a link this machine is attached
to, so nothing on the wire can aim the probe elsewhere. An inferred
classification is never asserted as fact: the panel shows its confidence and
its evidence.

## Tests

Host tests cover interning and the containment bounds; the projection of
interfaces, subnets, neighbours, routers, the gateway and services; one node
per device, by either family, on each link, and as the cache lets go of it; the
survey's target set (named hosts first, the link each is
reached over, nothing off the attached links, the sweep skipping network and
broadcast, no IPv6 sweep, the caps); the engine's pacing, concurrency bounds,
attribution, expiry, passes, rests, retries and changes of brief; the
reachability folded into liveness, facts and inference; the posture round-trip
and the settings pane; the discovery walk and its bounds; every inference rule
table, its
matching boundaries, the combination of evidence and ties, and that every
maker rule names an organisation the committed registry lists; maker naming
and its notice; over networks of many shapes and widths, that no two nodes
overlap, none leaves the page, no title covers one and no line crosses a host;
the layout's determinism, grouping and fitting width; the viewport's round trip,
fit, anchor-holding zoom, scroll bounds and slow drags; every gesture, key and
scroll bar; the map opening at its own size with every card in sight named, the
fit, and what is being read staying put; the selection across a rebuild; folded
services, their list's geometry, animation and its interruption, reduced motion,
hit-testing what is drawn, and what covers the page; the details panel's place
and scrolling; tooltip lines and their bound; every context menu, its commands,
and URL composition from hostile parts; each card's lines; the glyphs, hues,
emblems and count; notices clear of the page; and views of any size.

The `netmap_qemu_aarch64` vertical opens the map from the program library on a
booted desktop whose NIC has autoconfigured against a router-advertising peer,
asserts its interface, subnet and gateway tiers are drawn, and holds the run to
a pass that reached a host with no probe refused. It then chooses another
posture in *Probe Settings*, quits, and opens the map again, which must probe
with the posture chosen. `tests/fuzz_probe.rs` fuzzes the engine against
arbitrary networks, briefs, refusals and answers.
