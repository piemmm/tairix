# Network Map

`netmap.app` (`userland/apps/netmap`, `plans/NETMAP.md`) is a scrolling,
zoomable map of the networks this machine is on: its interfaces, the subnets
they are on, the hosts its neighbour cache has seen, the routers its routes go
through and the networks behind them, the default gateway that leads beyond the
local network, and the services the hosts on the local link advertise.

## What it reads

Every source is capability-checked. The reads below ask the stack and the
discovery service what they already hold; the map itself puts packets on the
wire only for reverse DNS and for the reachability probe, which is
administrative and bounded (below).

| Source | Through | Capability |
|---|---|---|
| Interface facts (MAC, MTU, kind) | `NET_INTERFACE_FACTS` | `CAP_SYSINFO_HW` |
| Interface state (link, addresses) | `NET_INTERFACE_STATE` | `CAP_SYSINFO_GLOBAL` |
| Neighbour cache (ARP and ND) | `NET_NEIGHBORS` | `CAP_SYSINFO_HW` |
| Routes and IPv6 default routers | `NET_ROUTES` | `CAP_SYSINFO_GLOBAL` |
| Advertised services and link-local names | the discovery service (discovery-v1) | `CAP_NET_DISCOVER_ALL` |
| Host names | reverse DNS through `lib/resolver` | `CAP_NET` |
| Hardware makers | the bundle's IEEE MA-L table, `Resources/oui.ids.bin` (`lib/devids`) | `CAP_FS_ACCESS` |
| Reachability (liveness, open ports) | ICMP echo + TCP connect (`lib/rt::net`) | `CAP_NET_RAW` + `CAP_LOG_EMIT` |

Each source is read whole or refused, and each read is held to the map's node
bound, so a segment of hostile size cannot grow it without limit. A refused
source is an answer, not a failure: the window states what it cannot show and
why, and draws the rest. Every read runs on a worker thread, so the window
answers within a frame whatever the stack is doing; where the system grants
no thread, the read — a handful of calls — runs on the window's own.

The neighbour cache and the routes change with no event to wake on, so while a
window is open the map is read again on a one-shot deadline five seconds after
the last read landed. With no window open nothing is read and no timer is
armed.

Until the first read lands the window is titled *Network Map — Reading…*, so a
window opened on an empty map says it is still gathering rather than reading as
blank. It takes the title *Network Map* only after presenting the frame that
carries that read: the session serves a window's requests in order, so the new
title reaches the screen with the data, never ahead of it.

## Services and names

The map keeps one discovery session open, ringing a doorbell port that is a
member of the window's own wait-set, so it collects only when the service says
its answers moved. A message on that port counts only when the kernel attests
the service sent it and it names the map's own session. The map walks
everything the segment offers with `lib/discovery`'s walk
([`tairix_discovery::walk`](../lib/discovery.md)): it enumerates the segment's
service types, browses each, resolves each instance, looks up each host under
`.local` an instance resolves to — a unicast name is not the link's to answer
— and asks for the names of the link-local addresses on the map, every kind
bounded (the map's `BOUNDS`: 64 browses, 256 resolves, 128 hosts, 128 names),
together well inside what the service grants one account. It reconciles the open
requests against what is held once per collect, walking down from the type
list, so a type that goes takes every browse, resolve and lookup below it with
it, and a request whose updates the service dropped is asked again — started
before the old one stops, so the service replays what it holds rather than
asking the segment again, unless the map is at its account's bound, when the
old one stops first to make the room. One lost again within its wait is held
back until the wait passes — one read's interval, doubling with each loss in a
row up to sixty-four, and forgotten once a replacement outlives it — so a
request too large to replay whole is retried on a clock, never as fast as its
losses or doorbells arrive.

A refusal bears on what it refused, and the map says which. An ask the map
may not make (`CAP_NET_DISCOVER_ALL` withheld) or the service will not
answer is not made again while it is wanted, so it is refused and audited
once, and every other ask goes on; a service at its bounds ends that pass, and
the next read asks again. When the type list itself is refused the map says
service discovery is not permitted. A session the service refuses outright is
not asked for again. Every label a
peer authored is shown as a `DisplayLabel`:
printable Unicode as DNS-SD names are written, but every control and every
character that formats, joins or hides text escaped, so no label can pass for
another by an invisible difference.

A service belongs to the node at one of its host's addresses — a neighbour, a
router, or this machine — to a neighbour made for it when only discovery knows
the host, and to its interface until the host's addresses are known. It is
folded into that node until the user opens it (see *Services*, below). A host is
labelled with the reverse DNS name of any of its addresses, else with what the
segment calls one, else with the address it is best known by; both names are
kept as facts. Reverse
DNS runs on a worker of its own, one lookup at a time, so a slow resolver never
holds up a refresh; each routable address is looked up once per run. A
discovery session that fails, or a DNS transport refused, is stated on the map
and asked again at the next read. Discovery and naming make many calls, so
each needs a thread of its own: where the system grants none, that part is off
and the map says so, rather than making those calls from the window's
thread.

## Reachability probing

While its window is open the map checks which hosts are up and what well-known
services they offer, as an administrator's friendly host-discovery sweep — never
a scanner. It is configurable through a **posture**, chosen in the *Probe
Settings* window (*Probe Settings…* on any of the map's context menus) and kept
in the app's own settings store, read once at start and written off the
interactive loop when the chooser settles:

| Posture | Probes a second | Connects at once | Largest subnet swept |
|---|---|---|---|
| **Off** | none | none | none |
| **Polite** (the default) | 20 | 16 | 256 hosts |
| **Thorough** | 100 | 64 | 1024 hosts |

Only hosts on a link this machine is attached to are probed: the ones it knows
of (neighbours, next hops, advertised hosts), then every IPv4 subnet within the
posture's size swept whole. An address is probed over the link it lies on, so
one a peer advertised can aim a probe nowhere else, and this machine's own
addresses, multicast, and each subnet's network and broadcast addresses are
never probed. IPv6 is never swept, only its known hosts probed. At most 4096
hosts are probed, half of them by name, so what peers advertise cannot crowd out
the sweep.

Probing works in passes. Each host is sent one ICMP echo, and one that answers
has its well-known TCP ports connected to and closed again; echoes and connects
are paced together. An unreachable error from the host itself is an answer.
Whatever stays silent for two seconds did not answer. The hosts then rest for
five minutes before the next pass; a host that joins the network is probed as
soon as the map sees it, and a probe the stack would not send is tried again
after a minute. Every limit is a fixed containment bound, because choosing the
OS's own CPU and wire cost is a denial-of-service channel.

The probe runs on a worker thread of its own, so the window never waits on it.
Without `CAP_NET_RAW`, without a thread, at the Off posture, or where the stored
choice cannot be read, nothing is probed, and the window says why; where the
stack refused some of a pass, it says that. Each pass's start and end is
recorded in the system log, and a refusal once for as long as it stands
(`docs/src/security/network.md`, the `33_000` range).

A host that answered shows a reachable light, and its detail panel lists the hop
limit its reply arrived with and any open ports; these also feed its
classification (below). Many hosts drop echoes by policy, so silence alone never
marks one unreachable: that needs the stack to have failed to resolve it too. An
address nothing resolved and nothing answered at is not drawn.

## What each host is

Every host is classified from what the map holds of it, what probing found
included. `infer` reads these kinds of signal, each rule
suggesting a device class, an OS family, or both, with a weight out of 100:

- the routing role it plays (the default gateway, a named route's next hop);
- the organisation its hardware address was assigned to, matched on the
  leading words of the registered name, so `Cisco Meraki` and `Cisco Systems`
  can say different things; a locally administered address (a privacy or
  virtual-machine address) names no maker and says so;
- the DNS-SD service types it advertises (`_ipp._tcp`, `_companion-link._tcp`,
  `_googlecast._tcp`, …);
- the model its TXT data names (`model=`, `am=`, `md=`, `MacBookPro18,3`,
  `AppleTV11,1`, `Chromecast`) and a stated macOS version (`osxvers=`);
- the echo reply's hop limit, banded weakly to an OS family (near 255 suggests
  network gear, near 128 Windows; 64 and below is ambiguous), and the
  well-known ports a probe found open (9100/515 a printer, 445/139 NAS
  or Windows, 3389 Windows, 548 macOS or NAS, 22 a server) — classic, weak
  signals, so their weights are low.

Weights for one guess combine as independent hints, each removing its share of
the doubt left; the strongest guess wins less half the runner-up's score, so
conflicting evidence lowers the confidence; an exact tie is no guess. A host no
rule speaks for stays unknown. The detail panel states the guess with its
confidence ("Laptop (95% sure)", "Runs macOS (99% sure)") and every piece of
evidence behind it. The organisation table is the IEEE registry as `lib/devids`
vets and compiles it; a block the registry holds to sub-allocate, or one listed
for several organisations, names no maker rather than a wrong one.

## One device, one node

`Inventory::build` projects what was read into a fresh `Map` each time, so a
withdrawn record simply is not drawn next time. A machine usually holds an IPv4
address, a link-local IPv6 one and several routable IPv6 ones, and the
neighbour cache lists each apart. The entries that share a hardware address on a
link are one device: one node, listing every address, best known by a routable
IPv4 address before a routable IPv6 one before a link-local one, and with the
best-confirmed of its cache states. Two IPv4 addresses at one hardware address
stay two hosts, since a repeater or a proxy answers for many machines at its own.
The hardware address of a host that answered a probe is remembered while it goes
on answering, so the cache letting go of one entry does not split a device in
two.

A router the routing table names and the neighbour cache resolves is likewise
one node, and one that is the default gateway for both families is one gateway.
Default routes are projected first, so a next hop that carries both the default
route and named routes is drawn as the gateway.

A host is identified on the link it was seen on: `fe80::1` is a different
machine on every link, and a machine reached over two links stands in the panel
of each. This machine's own address, seen from another of its links, is no
neighbour.

## The page

`Arrangement::of` sorts the map into links and `Arrangement::lay` sets it out as
a page some number of columns wide, a pure function of the two: ordered by the
nodes' keys, never by the order they were found in.

- **This machine** stands at the head of the page, and **each of its links is a
  panel** under it, joined to it.
- **A panel's header is the path off the link**: the interface at the leading
  end, the networks on it beside that, and its routers at the trailing end, the
  gateways last.
- **What lies past the routers stands over the panel**, joined to the router that
  leads there: the networks routed through each in a panel titled by it, and
  everything beyond the default gateway. A gateway on another link is joined to
  that up the page's trailing margin.
- **The hosts stand below the header in titled groups** of what they are —
  network equipment, servers and storage, computers, phones and tablets,
  printers, connected devices, and those nothing has identified — each titled
  with how many there are. A group that fits beside the last one shares its band.
- A node on none of this machine's links has a panel of its own at the foot.

Every host has a card of one size, and no card overlaps another: a busy network
makes a longer page, not a denser one. A card carries the host's badge, its name,
and two lines of what is known of it — its address and its maker, or what it
looks like — so a host is told from the next without selecting either. Lines
bend only at right angles and never cross a host.

A badge is the node's glyph in white on a disc of the hue of what it is, the
hues the desktop's Settings categories use (`lib/icon`'s `BadgeHue`): computers
blue, servers graphite, routers and switches orange, interfaces and wireless
sky, networks indigo, printers purple, storage teal, phones green, connected
devices pink, and what nothing has identified grey. A service wears its host's
hue, and every line wears the hue of the node it leads to; those that carry
traffic off the link are drawn heavier. A host no inference has classified draws
`DeviceUnknown`, never nothing. One shoulder of a badge carries a light saying
whether the node was last seen reachable; the other carries its system's emblem
on a white sticker when one was inferred — a penguin for Linux, the Android
robot's head, a four-paned window for Windows, the looped square for Apple's
systems.

## The view

The map opens at its own size, as many columns wide as the window holds, and
scrolls to the rest; a window of another width lays the page out anew. *Fit Map
to Window* shows the whole page instead, at the width that shows it largest and
never past its own size, and keeps it fitted as it changes. `Home` and *Actual
Size* return to the first. Zooming by hand leaves the columns as they are.

A name is written no smaller than ten logical pixels however far out the page is
zoomed, while its card has the room, so a network of a hundred hosts fitted to a
window is still read by name; the lines under the name are left out first. Text
is set at steps of the zoom rather than at every size a pinch passes through,
since each size is asked of the font service.

The page scrolls to its own edges and no further, with a bar on each axis it
overflows. The scroll is counted in pixels, so a slow drag moves the page at any
zoom. When the map changes while the page is scrolled, what is being read — the
selection while it shows, else the first card in sight — stays where it is on
screen as cards come and go above it.

Selecting a node brings its card into sight and states everything known of it on
a panel over the page, in the corner away from the card. Each piece of evidence
is stated beside what it suggested. A panel with more to say than it has room
for scrolls.

Whatever could not be read, and why, is stated in a band under the page, which
the page never runs beneath; the band takes at most a third of the window, and
says how many more there are than it holds.

## Services

A host that advertises services wears their count on a pill, and its tooltip
names it and the services it offers by type — `printer.local — 4 services: http
(2), ipp, uscan` — whole entries only, ending `and N more` at the tooltip's
one-line bound. Every other node's tooltip is its full name, which its card may
have had to elide. The map declares the tip for what is under the pointer
through the seat's one tooltip (`plans/TOOLTIPS.md`), asking again only when the
region or its line changes, and declares none while a press, a pinch or a list is
moving.

Clicking a host that offers services lists them beside its card, each with its
type and port, ordered by identity: under the card, or over it where only that
keeps the list on the page, and brought into sight. The list unrolls from the
card's edge over the theme's panel-opening time, smoothed at both ends; with
reduced motion it lands at once. Clicking the open host again folds it, and so do
selecting anything else, clicking bare page and `Escape`. A fold that interrupts
a list reverses from where it stands. A listed service can be selected like any
node, and keeps its host open. Each frame of the movement is a one-shot deadline
folded into the window's park beside the refresh, never a poll; a map at rest
arms nothing.

A list is drawn over the page, which is laid out as if nothing were listed: no
card moves to make room. So a moving list changes nothing beyond its own reach,
and a frame that only moves one repaints and presents that reach rather than the
window.

One placement says where every card and every listed service is at a given
instant, and drawing, hit-testing and the tooltip all read it, so a node is
clicked where it is drawn, mid-movement included. A list's ground, the details
panel and the scroll bars cover the page beneath them: nothing under one is
clicked or tipped.

## The context menu

A secondary press opens the menu of the node under it, of the selected node
when it lands on the detail panel, or of the map on empty canvas. The map
builds the model and the desktop places, draws, grabs and answers it once
(`plans/NEW-MENUS.md`); the map acts only on the answer naming its own open.

| Row | Offered on | Does |
|---|---|---|
| *Show Services* / *Hide Services* | a host offering services | lists or folds them |
| *Copy Address* | a host known by one family of address; a service | the address; for a service `host:port`, an IPv6 host in brackets |
| *Copy IPv4 Address*, *Copy IPv6 Address* | a host known by both families | the first of each, a routable IPv6 address before a link-local one |
| *Copy URL* | a `_http._tcp` or `_https._tcp` service | its URL |
| *Copy Name* | a node named other than by its address | its name |
| *Copy Hardware Address* | a node whose MAC is known | its MAC |
| *Copy Network* | a network | its prefix |
| *Fit Map to Window* | every menu | shows the whole map, and keeps it fitted |
| *Actual Size* | every menu | as `Home` |
| *Probe Settings…* | every menu | opens the probe-posture window |

A URL is built only from parts valid in one, since every part of it was
authored by an unauthenticated peer: the host is the service's IPv4 address,
else a routable IPv6 address in brackets, else its advertised name when that
is a plain DNS name (a link-local address alone would need a zone the URL
cannot carry portably); the port is written unless it is the scheme's own; and
the `TXT` record's `path` is used only when it is an absolute URI path as it
stands — anything else is dropped, never encoded into something the peer did
not say. Copying puts the text on the desktop clipboard from the map's window;
a refused menu or copy is reported on the standard error stream and the map
carries on. *Open in Browser* waits on a web browser and a desktop URL hand-off
(`plans/NETMAP.md` NM2e).

## Input

| Gesture | Effect |
|---|---|
| Primary drag | Scroll |
| Wheel, two-finger touchpad scroll | Scroll, both axes; over the details panel, its facts |
| Scroll bars | Scroll by the thumb, a page or a line; a held press repeats |
| `Ctrl` + wheel | Zoom about the pointer |
| Pinch | Zoom about the pinch, relative to where it began; a cancelled pinch returns there |
| Arrow keys, `Page Up`, `Page Down`, `End` | Scroll by a card, a window, or to the page's foot |
| `Home` | The map at its own size, from its head |
| Click a node | Show its details |
| Click a host offering services | Show its details and list its services; again folds them |
| Click bare page, `Escape` | Put the details away and fold any list |
| Secondary click | The context menu |

A burst of input is drained and drawn once.

## On a running machine

The `netmap_qemu_aarch64` vertical boots the graphical desktop with a NIC whose
link peer advertises itself as a router (an autonomous `2001:db8::/64` prefix
and a non-zero router lifetime), so the guest's interface autoconfigures a
global address and a default route with no configuration of its own. It opens
`netmap` from the program library, photographs the window once the session
says it wears the title it takes on its first read, and asserts the map draws
its interface, subnet and gateway tiers: pixels on each tier hue's own badge
ramp, inside the window's client. It passes only once `netmap` exits through
*Quit* on its icon-bar slot, the gesture sent after that photograph is read
back.
