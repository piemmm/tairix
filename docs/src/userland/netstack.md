# Network-stack service (`netstack`)

`userland/net/netstack` is the user-space process that owns the
network (`plans/NETWORK.md` §2.2): every managed interface, its
addresses and routes, and the frame flow between the pure `lib/net`
protocol engine and the link-layer drivers over the shared-memory
frame-ring transport. It ships as the `netstack.app` service bundle
under `/System/Services/` and runs as the compiled-in `netstack`
service account (uid 14).

It is a **core boot service**: PID 1 `init` launches it from its
compiled-in startup config (`userland/system/init` `DEFAULT_CONFIG`),
after `sysinfod` and before `devmgr`, so the network endpoints are
published and the interface table is ready before `devmgr` binds any
discovered NIC device channel to it (`plans/NETWORK.md` N4d). On the
aarch64 production image the service is spawned from its verified
on-disk bundle; on x86_64/riscv64 it is part of the compiled-in boot
floor (`spawn_layout::SPAWN_PROGRAMS`) until those targets' on-disk
stores land. Until a NIC is bound the interface table is empty, the
one-shot deadline is unarmed, and the loop parks solely on its
endpoints — the service does no work and consumes no CPU.

## Architecture

- **The engine stays pure.** All protocol behaviour lives in
  `lib/net`; the service is thin glue. Each managed interface is one
  `tairix_net::stack::Stack`, named by its admin-chosen alias (`wan`,
  `lan0` — never a discovery-order name).
- **Frames move over rings, not IPC payloads.** The service owns a
  `FrameRings` pair per interface and pumps it through the driver's
  `Net::service` doorbell (`docs/src/drivers/network.md`): engine
  output is queued into the TX ring, the driver call moves frames both
  ways, and every delivered frame runs back through the engine — whose
  replies are queued and flushed in the same pass. A pass takes at most a
  ring's worth from each receive ring (`FrameRing::take_pass`): the driver
  fills them concurrently, so a flood would otherwise hold the loop on one
  interface. A steady send allocates nothing: each segment is built as its
  connection hands it over, into scratch the socket service keeps, and the
  batch it travels in (`Netstack::batch`) goes back to the stack's spares
  once carried (`Netstack::recycle_batch`).
- **Event-driven only.** The `Run` binary binds the reserved
  `NETSTACK_ENDPOINT` (requires `CAP_IPC_BIND_PRIVILEGED`) and parks
  on a wait set; the engines' earliest `next_deadline` arms the
  one-shot wait timeout. There is no polling loop. Each bound NIC's
  notify port joins the wait set, so a received-frame wake pumps just
  that interface.
- **Live NIC binding.** `BindDriver` (below) makes the stack the
  `netchan-v1` *client* of a NIC driver process: it sizes the shared
  frame region from the driver's `DeviceFacts`, `shm_create`s and
  grants it, `port_bind`s a per-interface notify port
  (`net_channel::notify_endpoint_for`), `NetChannelClient::attach`es and
  reads the facts again, so the interface starts from a link no older than
  the one the driver reports changes from. The interface's kind is the
  device's medium (`ethernet` or `wireless`), its IPv6 identity the
  modified EUI-64 of the address its frames carry
  (`tairix_net::iface::eui64_interface_id`). Every failure unwinds what
  was provisioned, the notify port included. The one generic
  `Netstack::service_interface` pump drives both an in-process device
  (`LocalFrameService`) and a channel-backed one (`NetChannelClient`)
  identically (`docs/src/drivers/network.md`).

## The `netstack-v1` IPC surface

Three fixed-width, fail-closed framed messages arrive on the admin
endpoint: the 64-byte `tairix_abi::net_ipc::NetstackRequest` (below), the
wider per-interface `NetInterfaceConfigMsg` (its own `"NIC1"` magic; see
*Per-interface configuration*) and the bond's `NetBondConfigMsg` (`"NBC1"`).
The transport reads which one a frame is from its magic
(`NetstackFrame::of`) and decodes it once, as itself, so a malformed message
is refused with its own reason. Every request is
capability-checked against the caller's kernel-attested origin **before
any state is touched**, and every mutation and refusal is a structured
audit record (event range `16000..17000`).

| Operation | Gate | Reply |
|---|---|---|
| `InterfaceList` | `CAP_NET_ADMIN` | paged interface aliases |
| `AddrAdd` / `RouteAdd` | `CAP_NET_ADMIN` | status frame |
| `InterfaceFacts` / `InterfaceState` / `InterfaceCounters` | `CAP_SYSINFO_INTROSPECT` | paged facts / link+address / monotonic-counter records |
| `InterfaceRates` | `CAP_SYSINFO_INTROSPECT` | paged windowed throughput-rate records (carries the caller's averaging window) |
| `Sockets` | `CAP_SYSINFO_INTROSPECT` | paged open-socket records (protocol, state, local/peer address, owning pid, queue depths) — the `ss`/`netstat` socket table |
| `BindDriver` | `CAP_NET_ADMIN` | the device's own hardware address and the interface serving it (`BoundDriver`; the device manager hands the stack a NIC driver's device channel, named by the node it was published as, under the device's `netN` alias, or `wlanN` for a radio) |
| `UnbindDriver` | `CAP_NET_ADMIN` | status frame (the device left the tree: the channel is let go and the interface's link taken down) |
| `ApplyNetworkSettings` | `CAP_NET_ADMIN` | status frame (the stack-wide `net.*` policy — IPv4/IPv6 family enable and the TCP SYN-cookie mode) |

The facts/state reads are the *broker* surface: `netstack` answers
whole-system interface state only to the System Information service,
exactly as the kernel's introspection primitive does, and all
per-client narrowing lives in that audited broker (`sysinfod` gates
facts on `CAP_SYSINFO_HW` — the record carries the MAC, stable
hardware identity — and state on `CAP_SYSINFO_GLOBAL`).

So that no reader has to poll those queries to learn the network moved, the
stack publishes the `Network` system notice (`docs/src/abi/notice.md`) as the
process bound to `NETSTACK_ENDPOINT`. After each pass of its loop it renders
the interface-state records it would answer, beside the servers each
interface's leases name (`Stack::leased_servers`), and compares them with the
ones it last published; only a difference — an interface appearing or going, a
link moving, an address added, removed or changing state, or a lease naming
other resolvers or time servers, as a renewal can with every address standing
— counts a change and publishes the new count. A pass that changed nothing visible publishes
nothing, and the comparison buffer is reused, so a quiet stack allocates
nothing for it. A refused publish is logged (`NOTICE_UNAVAILABLE`, 16029) and
retried with the next change. The count resumes one past the value already on
the board (`tairix_rt::changenotice`) and the stack announces it once at start,
so a restarted stack never re-states its last instance's count — which the
kernel would take as no change — and its readers always re-read its table.

## Following the link

A device states its link and its *attachment* — a generation that moves each
time it attaches, and for a radio the network it attached to and whether the
move was a roam — on every service report (`plans/WIRELESS.md` §6). The pump
follows them for a plain interface, before it builds anything; a bond
member's link is its bond's. Every frame a plain interface's engine emits
carries the attachment it was built for, and every frame it takes must have
been heard on the attachment it belongs to (`docs/src/drivers/network.md`), so
no frame crosses from one attachment to the next however the move races the
traffic. A bond's addresses outlive any one member's attachment, so a member
stamps what it carries for the bond with the attachment it last heard of its
own device, and hears for the bond on that one.

- **Down.** Nothing is sent, and nothing that counts what it sent moves:
  duplicate-address detection, router solicitation, membership reports, the
  DHCP clients' retransmissions and neighbour probes all wait, so none of them
  concludes anything from frames that reached nobody. Lifetimes keep running:
  a DHCP lease ends on time though nothing could renew it.
- **A new attachment.** The stack reads the device's facts again — the address
  its frames carry may have changed — and rejoins (`Stack::rejoin`): a roam
  straight on within one known network keeps everything and announces it; a
  different network, or a different address, starts fresh (leases, SLAAC and
  temporary addresses, routers and neighbours dropped, the link-local formed
  anew); anything else is checked again (DHCPv4 INIT-REBOOT, DHCPv6 Confirm,
  duplicate detection, router solicitation, every group reported). A link
  that flaps is told at each exchange's own pace, not once a flap. Every
  rejoin but a roam redraws the interface's IP identification key and counters
  (`tairix_net::ident`), so nothing of one network's identification sequence
  reaches the next. A TCP connection keeps the address it opened from; one
  whose address the interface lets go — the link moved, a lease or an
  address's lifetime ran out — ends at once and its client is told, rather
  than carrying on from the next network's address.
- **A device that returns.** A restarted driver, or a device back at its place,
  binds a new channel once the device manager has let the old one go
  (`UnbindDriver`); the stack recognises the device by its own hardware
  address at the hardware location the device manager names
  (`Netstack::adopt_channel`) — or, where its driver chose the address (a
  locally administered one, naming nothing past that driver's life), by a
  known location alone — whatever its interface has since been renamed,
  moves the interface onto the channel and rejoins on the attachment it
  finds. The returning device numbers its attachments afresh, so until then
  the engine holds none of them and is as on a link that is down. A channel
  never displaces one still served, so a driver elsewhere claiming a served
  device's address is refused, and the bind's reply names
  the interface the device returned to (`BoundDriver`), which the device
  manager keeps for it while its node stays in the tree. The interface
  outlives its device: a device that leaves takes only the link down.
- **A channel that stops serving.** A driver that ended, an instance that
  answers but was never attached, or a channel that faults takes the
  interface's link down, recorded once as `CHANNEL_LOST` (`16_032`); the first
  pump it answers after that learns the link afresh from the driver's reply. A
  momentary refusal — the driver busy or slow, the stack short of memory —
  leaves the interface as it was and owes it a doorbell, for whatever the
  refused pump left in its transmit ring: retried after `IPC_MEMORY_RETRY_NS`
  as a sweep the loop owes like an engine deadline (`sweep_due`), so traffic
  that keeps the loop awake cannot starve it. What a pump gathered before it
  stopped — the events an engine raised, a group set the device refused — is
  routed however it ended (`PumpError`). A lost channel is not
  called again until its driver rings its notify, so every timer wake runs
  the engines whose link is down through their own timers
  (`Netstack::advance_unlinked`): an address's lifetime or a lease still runs
  out, and no lapsed deadline is left to wake the service again at once.

## Stack-wide network policy (`net.*`)

`netstack` is the network-parsing sandbox and holds no filesystem
capability (`plans/NETWORK.md` §0), so it never reads `system.conf`
itself. The FS-capable device manager reads the `net.*` registry keys
(`lib/sysconfig`, §6.2 — `net.ipv4.enabled`, `net.ipv6.enabled`,
`net.tcp.syncookies`, `net.ipv6.privacy`, `net.tcp.keepalive`,
`net.tcp.ecn`) after the root unlock and delivers them once over the
`CAP_NET_ADMIN` `ApplyNetworkSettings` admin op (audited, fail-soft-retried;
`plans/NETWORK.md` N9b-2). Until it arrives the stack holds safe defaults
(both families enabled, SYN cookies `auto`, keepalive off, ECN off).

The policy is enforced, not advisory:

- **A disabled family binds no address and answers nothing.** With
  `net.ipv6.enabled false` an interface forms no link-local, accepts no
  inbound IPv6 (an inbound Router Advertisement cannot SLAAC-configure
  it), and a socket `open` for the family is refused up front
  (`Errno::NotSupported`, audited) rather than handed a dead handle;
  `net.ipv4.enabled false` is the symmetric IPv4 case. Applying the
  policy reconfigures every interface already managed as well as those
  bound later, so delivery order does not matter (idempotent).
- **`net.sockets.mem`** is the socket-memory budget, and it is *derived*
  rather than written down: `auto` (the default) takes an eighth of the
  machine's usable physical RAM, and each principal may hold a sixteenth
  of that, so there is always room for sixteen principals at their full
  share. A 1 GiB machine comes to 128 MiB and 8 MiB, a 256 MiB board to
  32 MiB and 2 MiB, and a 512 GiB server to 64 GiB and 4 GiB. A byte size
  such as `64M` overrides the derivation. The *refusal* at the bound is
  unchanged and fixed: `Errno::LimitExceeded`, audited, never a partial
  grant. The stack reads neither the machine nor `system.conf` — it is
  the network-parsing sandbox — so the deliverer resolves both and hands
  it the one effective figure.

  **Bytes, not a socket count.** A count cannot bound the resource at
  stake: the same number of sockets is a few kilobytes when idle and tens
  of megabytes when fully buffered, so any count is either a refusal
  while the memory is free or an overrun while it is not. What each
  socket is charged is its **commitment** — what it may grow to, not what
  it holds — because the ceilings were handed out long before the data
  that fills them arrives, so admission has to reserve. A new
  connection's send and receive ceilings are sized from what is left of
  its owner's share *and* of the stack's budget, whichever binds; their
  sum therefore cannot pass either, and no buffer is ever clawed back.
  A principal opening many connections gets smaller windows on each
  rather than the first few taking everything.

  A listener is priced at `listen` time, because only remote peers decide
  how much it comes to hold: its bounded half-open backlog plus its
  queue of completed connections at the window its template grants each.
  How deep that queue may be is what the budget sets; the backlog is the
  SYN-flood brake and is charged, never scaled — a defence does not
  shrink because memory is tight. A share too small to hold the backlog
  therefore refuses `listen` outright (`Errno::LimitExceeded`): such a
  machine can connect but not serve, which is said plainly rather than by
  handing back a listener with no brake. `net.tcp.syncookies always` sets
  the backlog to zero and so costs nothing, which is how a very small
  budget still serves.
- **`net.tcp.syncookies always`** sets each new listener's
  `max_half_open = 0`, so it holds no half-open state and answers every
  SYN with a stateless RFC 4987 cookie; `auto` keeps the bounded default
  backlog, falling back to cookies only on overflow.
- **`net.tcp.keepalive true`** enables RFC 9293 §3.8.4 keepalive probing
  on every new connection, actively opened and accepted alike (the
  outbound `TcpConfig` and each listener's accepted-connection template):
  an idle connection is probed after the standard idle interval and torn
  down if the peer stops answering. `false` (the default, RFC 1122
  §4.2.3.6) never probes and never drops an idle connection for
  inactivity. Like the SYN-cookie mode it is read at connect/`listen`
  time, so it needs no per-interface re-application.
- **`net.tcp.ecn true`** enables RFC 3168 Explicit Congestion
  Notification on every new connection, actively opened and accepted
  alike (the outbound `TcpConfig` and each listener's accepted-connection
  template): the connection offers ECN in its SYN/SYN-ACK and, once
  negotiated, marks eligible segments ECT(0) and treats a CE mark as a
  congestion signal (a loss-equivalent window reduction with no
  retransmission) instead of forcing a drop. `false` (the default)
  leaves connections Not-ECT. Like keepalive it is read at
  connect/`listen` time, so it needs no per-interface re-application.
  The whole switched-on path is proven live by the
  `netstack_ecn_qemu_aarch64` two-process QEMU vertical
  (`plans/NETWORK.md` N13): a guest whose planted `system.conf` set
  `net.tcp.ecn true` negotiates ECN with an ECN-capable host peer, which
  verifies on the wire that the guest offered ECN, marked its data
  ECT(0), and set CWR after the peer echoed ECE for an injected
  congestion mark.
- **`net.ipv6.privacy true`** forms RFC 8981 temporary (privacy) IPv6
  addresses: alongside the stable SLAAC address of each autonomous
  prefix, the interface adds a short-lived address with a randomised
  interface identifier, regenerated before it deprecates, and prefers it
  as the source for outbound flows (RFC 6724 rule 7). Disabled by
  default; toggling it re-applies to every managed interface (enabling
  forms them promptly, disabling removes them and keeps the stable
  address).

## Per-interface configuration (`network.conf`)

Each managed interface's addressing is declared in one document,
`network.conf`, whose grammar, closed key registry, typed values, bounded
fail-closed parser, and canonical render are the one `lib/netconfig` engine
(`plans/NETWORK.md` §6.1). As with the
stack-wide policy, `netstack` never reads it: the device manager does, maps
each managed interface that carries a stable hardware identity — its
`match.mac` (MAC) or `match.node` (bus location) — into a
`NetInterfaceConfigMsg`, and delivers it over the `CAP_NET_ADMIN` admin
endpoint. A managed interface carrying neither selector cannot be bound to
hardware by identity and is surfaced loud (`devmgr` event `13_016`), never
silently ignored.

A NIC no entry selects is given the automatic configuration instead — DHCPv4
and IPv6 autoconfiguration, what an entry stating no method means
(`tairix_netconfig::automatic_config`) — by the alias it was handed over with,
once a document has been read. One the document names later takes what it says;
one it stops naming keeps what it has until the next boot.

A family is in effect only where the stack-wide policy and the interface both
have it, whichever is delivered last: the stack keeps what each interface was
configured to be, and re-applies it when the policy brings a family back or a
bond releases the interface.

The document has two layers (`docs/src/lib/netconfig.md`): the image's
default on the read-only `/System` volume, and the administrator's on the
root. NIC drivers autoload from the read-only volume and their interfaces
must be addressed as they come up — headless, with nobody at a passphrase
prompt — so before the root is mounted the device manager reads the image's
layer over the always-mounted `/System` store endpoint
(`StoreRequest::ReadConfig`), at the volume-relative path the closed
`SystemConfigFile` set names (`SystemConfigFile::volume_path`), which is also
where the image builder plants it: writer and reader derive that path from
the one definition, so they cannot land on different volumes. Once the root
is readable, the administrator's layer, where one exists, is what it reads.

`netstack` locates the interface by its **stable hardware identity** — the
device's own address from the driver's facts (never the private one a radio
sends from on a network), or the hardware location the device manager
recorded at bind time (the register-window base of the matched node, which a
`match.node` selector names) — and renames that interface to the admin-chosen
alias, so an interface first brought up under a derived `netN` or `wlanN`
alias becomes `wan`/`lan0` once its configuration is applied. The apply is
**atomic per interface**: the whole message is validated (unicast
addresses, an on-subnet IPv4 gateway, a `≥ 1280` MTU override) before any
state is touched, so a refusal leaves the interface untouched, and it is
idempotent (re-applying the same configuration is a success, not a
duplicate). Interfaces bind
asynchronously as their drivers come up, so the device manager offers a
configuration only once the NIC it names is bound — the stack answers each
`BindDriver` with the interface's MAC, and both sides match a configuration
through the one `NetInterfaceConfigMsg::selects` rule. A successful apply is
recorded so it is not re-pushed, and a refusal is recorded once and offered
again only when its entry changes or another NIC binds (`devmgr` events
`13_014`/`13_015`).

An image ships the addressing default its own hardware warrants, validated
at build time through the same `lib/netconfig` engine the stack reads it
with, so an image can never ship a document its own parser would reject.
The Raspberry Pi image declares one interface per NIC it can meet, both
DHCPv4 + SLAAC: the board's on-board GENET by its register aperture, and
the virtio-net NIC of an emulated or virtualised boot by the MAC the runner
pins (`docs/src/platform/aarch64.md`). Only one is ever discovered, so the
other is never offered. Every other image ships the canonical **empty**
document, which leaves each NIC to the automatic configuration; so is the
Raspberry Pi's radio, whose SDIO bus gives it no register window to be named by.

The store is read as two layers, neither copied into the other: the device
manager reads the administrator's document at the canonical
`/System/Settings/` path once the root is mounted, and the shipped
default off the read-only `/System` volume before that (and on every system
where nobody has overridden anything). The settings service is the runtime
writer of both `network.conf` and the stack-wide `net.*` policy in
`system.conf`, and `configure`, which asks it for a change, delivers the change
to the running stack (`docs/src/lib/sysconfig.md`).

## The loopback interface (`lo`)

The stack makes `lo` itself at start, before any NIC binds: kind
`loopback`, always up, MTU 65535, holding `127.0.0.1/8` and `::1/128` from
the start — no link-local address, no duplicate detection, no router
solicitation, no IGMP or MLD report (`IfaceConfig::loopback`, the engine's
loopback mode).

- **Every packet to this host goes through it.** A destination in
  `127.0.0.0/8`, `::1`, or an address any interface holds is sent out `lo`,
  whatever interface holds the address and whatever one the caller named;
  no other interface is ever chosen for one. A packet to one of the host's
  other addresses leaves from that address, so both ends of the connection
  name it. Outside those, `lo` is never an egress candidate, and a multicast
  datagram leaves through `lo` only when the caller names it.
- **Its device is a queue in the service.** A frame sent on `lo` waits for
  the next turn of the loop, which receives it through the same event
  dispatch every NIC's frames take. A pass takes the frames queued when it
  began; what is left keeps the next wait from parking. The queue holds
  4 MiB, past which a frame is dropped and counted in `lo`'s `rx_dropped`.
  Nothing on `lo` crosses a wire, so a TCP segment's checksum is never
  folded there and never checked.
- **It cannot be configured.** `AddrAdd`, `RouteAdd`, a `network.conf`
  entry naming it and a bond enrolling it are refused `PermissionDenied`;
  `network.conf`'s `loopback` kind configures nothing.
- **Loopback addresses never come off a wire.** An ordinary interface drops a
  packet from or to `127.0.0.0/8` or `::1` (RFC 1122 §3.2.1.3, RFC 4291
  §2.5.3), and the service drops one that claims as its source an address
  of this host, counted in the arrival interface's `rx_dropped`: only `lo`
  carries the host's own traffic, so such a packet could otherwise reach a
  connection between two of its programs.
- **It is listed, and left out where only networks count.** The interface
  pages list `lo`; its state record carries its kind, so the session's
  network status and the network map pass over it.

## Link aggregation (bonds)

A **bond** is a virtual interface `netstack` composes over two or more
member NICs (`plans/NETWORK.md` §6.3): the bond owns the addresses,
routes, and neighbour cache, while its members are the physical NICs that
carry its frames but hold **no** addresses of their own (a member refuses
a direct address/route assignment with a typed error — the bond owns
them). Sockets and the routing table see one interface; member fan-out is
internal to the interface table. The device manager derives from
`network.conf` (a) an address-less rename for each member (matched by its
hardware identity, `match.mac` or `match.node`), (b) a `NetBondConfigMsg`
composing the bond over those
members, and (c) the bond's own addressing (matched by the bond alias),
delivering all three over the `CAP_NET_ADMIN` admin endpoint and retrying
`NotFound` until each member has bound — so a bond composes once all its
members are present, in any bind order. The delivery re-attempts the
still-pending per-interface configs after composing the bonds (a bounded
until-stable pass), so the bond's own address lands in the *same* bump the
bond was composed, not a later one — a per-interface config for the bond
alias returns `NotFound` until the bond exists.

Failover is driven by the pure `tairix_net::bond` engine: the bond
inherits its first member's MAC (kept stable for its life, so a peer's
ARP/ND cache survives failover). The live link-down/up report is the sole
source of a failover: a NIC driver senses its link (the virtio-net driver
negotiates `VIRTIO_NET_F_STATUS` and reads the device-config link bit,
updated on the config-change interrupt it already wakes the stack for) and
carries the current `LinkState` on every `netchan` `Service` reply
(`ServiceReport.link`); `service_interface` turns a change into a
`set_member_link` report the service (`run.rs`, `Netstack::on_link_change`)
drives. A member reporting its link up on a new attachment went down and came
back between two reports, and a member device that returns was gone, so
either reaches its bond as down and then up (`MemberLink::Bounced`). A member
that loses its link becomes
ineligible **immediately**, and transmit re-targets a healthy member
within one link-down report; a recovered member (or a declared `primary`)
is readmitted only after one `monitor-interval` up-delay (deliberate
failback, never flapping), driven by the tickless failover monitor folded
into the service's wait-set deadline. A bond that comes up rejoins as on any
new attachment, since no member was left holding the network; on a
transmit-path change within a bond still up it re-announces its presence with
a gratuitous ARP / unsolicited Neighbour Advertisement out the newly-selected
member so peers relearn the path; one owed until a retransmission interval has
passed goes when it falls due, by the path the bond takes then.
A member speaks for its bond only as the path the bond's own output takes, and
hears for it only while it carries the bond's traffic: the active member in
`active-backup`, whose backups hear only copies of what a switch floods to every
port, and any eligible member in `balance`. A backup's received frames are
drained and dropped, never answered, so no switch learns the bond's address on
the wrong port.
Each transition is audited under its own event and *independently of
whether an announcement came of it* — a bond holding no announceable
address (none yet, or an IPv6 address still in DAD) still moved its path,
and a bond losing its last member announces nothing at all: acquiring the
first eligible member is `BOND_UP`, a move between members while already
transmitting is `BOND_FAILOVER` (a failover, or a deliberate failback),
and losing the last one is `BOND_DOWN` at `Warn`. When no member is
eligible the bond's aggregate link is down and transmit fails closed. Two transmit
policies form a closed set: `active-backup` (one transmitting member,
ordered failover, an optional reclaiming `primary`) and `balance`
(flow-hashed spread — one flow stays on one member so a TCP stream never
reorders across links: a connection's segments are tagged with the member its
flow selects, as datagrams are, and a batch tagged by a member that has since
stopped carrying the bond's traffic leaves by the member that does,
`Netstack::channel_for`). Runtime reload (`configure` + a redelivered
`NetBondConfigMsg`) reconciles mode, primary, monitor interval, and
membership in place; a released member returns to a plain, addressable
interface.

## Sockets (the data plane)

Alongside the admin endpoint the service binds a second reserved
rendezvous, `NETSTACK_SOCKET_ENDPOINT`, and serves the `netsock-v1`
contract (`docs/src/abi/net-sockets.md`) from the same event-driven loop.
`tairix_netstack::SocketService` is the origin-keyed socket table — one id
space for **datagram** (UDP) and **stream** (TCP) sockets alike, as a POSIX
fd table holds every kind — gating every call on `CAP_NET` before any state
is touched. It is *indexed*, not scanned: a handle, an established
four-tuple, a local port, and a principal's live count each resolve through
their own keyed hash index, because the table's capacity scales with the
machine and a scan on the packet-receive path would let one principal's
sockets slow every other principal's traffic. The indices are keyed with
the process's SipHash key, since a peer chooses the address and port half
of every connection key and an unkeyed hash would be collision-floodable. A datagram socket demultiplexes each inbound
`StackEvent::UdpDatagram` to its bound socket and delivers a
`SocketDatagram` naming the logical interface it arrived on (a bond, never the
member that carried it) and the stack's verdict on whether the source is on
that interface's link — link-local, or reached by a route with no gateway —
which a link-scoped protocol such as multicast DNS takes rather than keeping a
copy of the prefixes that goes stale. `Connect` on a datagram socket sets its
default peer and refuses one nothing routes to (`NetworkUnreachable`), so a
program can ask whether an address is reachable without sending to it — which
is how the resolver chooses between a name's IPv4 and IPv6 addresses.

Multicast memberships are counted once per group in `Netstack`, which joins a
group on every logical interface when its first socket joins it, on each
interface added or bond composed later, and on a bond's members silently so a
released member resumes holding exactly what sockets hold; it leaves at the
last. After every wake the service republishes, for each logical interface and
family, whether that family can speak there — the link up and a source address
held — under an epoch that moves on each edge, and tells each member socket
what changed in its own family since it was last told (`SocketLinkEvent`), a
flap as down then up. A
socket whose port had no room, or the stack no budget, keeps its place: the
service waits on that port's room and tells it the rest, so no edge is lost to a
full mailbox or a spent budget. A principal's
first socket asks the kernel's `peer_watch` for its exit, and the exit releases
everything the principal held — groups, connections, listeners, ports — so a
crashed process never holds a port for the rest of the boot. The multicast DNS
and WS-Discovery ports and groups are reserved to the discovery service's
account (`docs/src/abi/net-sockets.md`), and so is `Watch`, which tells that
service when a socket a publication names has ended.

Each interface carries its `discovery.mode` from `network.conf`, in its
interface configuration and its state record. `off` leaves the discovery
groups on that interface — a join of the groups covers only the interfaces
whose posture allows it, and a posture moving to or from `off` joins or leaves
them there, a join refused leaving none half-joined — and a datagram to a
discovery group must name an interface whose posture is not `off`. A posture
change counts a change of interface state, so the `Network` notice tells
`discoveryd`.

A socket bound to the wildcard address (or to a broadcast
address) receives IPv4 broadcast on its port, and after every socket
operation the service republishes the set of bound IPv4 datagram ports to
every interface engine, which is what admits broadcast to those ports
through the interface's acceptance rule and the device's receive pre-filter
(`docs/src/drivers/network.md`). Broadcast to a port nothing holds is
dropped at the IP layer, so a segment's `NetBIOS`/SSDP background noise
costs neither a parse nor a wake. A stream socket owns one pure `tairix_net::tcp::conn::Tcb`
per connection: `Connect` actively opens it (CSPRNG ISN, egress interface
chosen once), inbound `StackEvent::TcpSegment`s drive it, and the service
turns the results into segment egress (through `Stack::send_tcp`) and
client-visible `SocketStreamEvent`s (`Connected`/`Data`/`Room`/`Closed`,
and a listener's `Accepted`). Stream timers (retransmit, delayed ACK,
persist, user timeout, TIME-WAIT) fold into the wait-set deadline and run on
the timer wake, so the stream path is event-driven with no polling.

An IPv6 address narrower than global — link-local above all — names a host
only on its own link (RFC 4007), so TCP carries the link with it
(`tairix_net::addr::zone_of`): a listener's peer, an established connection's
key and a reply's egress all name the interface such a peer was met on, so one
link-local address on two links is two peers, a SYN is answered on the link it
came in on, and a segment for a connection on one link is not taken from
another. A connect, a datagram or an echo to such an address that names no
interface goes out its default zone — the one link that could carry it — and
is refused (`OutOfRange`) as ambiguous where several could, never sent out
whichever comes first.

Each connection a listener completes becomes a pending child socket queued
on that listener in completion order: the children link each other by
handle and the listener holds the queue's two ends, so `Accept` takes the
oldest, and a child leaving the queue any other way (a close of its handle,
its owner exiting) unlinks itself, each in constant time however large the
table. Closing a listener abandons its queue, child by child.

A socket whose client is owed an event is listed, and the service posts
what each is owed at the top of every loop pass (`deliver_owed`). Received
bytes leave a connection only once a post of them lands, so a client whose
port is full shuts the connection's window on the peer instead of losing
acknowledged bytes; the service parks on `PortRoom` for every port still
owed (level-triggered, so a port that drained wakes it at once) and resumes
there. A post refused for the stack's own IPC budget waits the same way, the
kernel waking the member as the budget frees; one the kernel had no memory for,
which nothing reports, is offered again after `IPC_MEMORY_RETRY_NS`, folded
into the park, with no room member armed meanwhile. A post a port refuses for
good gives its event up, and one to a port gone with its client takes nothing
more. Each refusal is read by the one rule every sender shares
(`tairix_abi::ipc::SendRefusal`). A send the buffer takes only part of owes the
client one `Room` once half the buffer is free.

A datagram, or an echo answer, a client's port refuses is dropped, as UDP
allows under congestion, but counted: every delivery given up on — refused by
a port still there — is reported (`DELIVERIES_LOST`, 16030) with the running
total each time it doubles, so a flood of losses costs the log a record per
doubling.

## Observability

`info:net/<iface>/{mac,mtu,kind}`,
`state:net/<iface>/{link,address}`,
`stats:net/<iface>/{rx,tx}.{packets,bytes,dropped}`, and the windowed
throughput rates `stats:net/<iface>/{rx,tx}.{pps,bps}?window=…` resolve
through `lib/procinfo`'s userspace resolver onto the `NET_INTERFACE_FACTS`
/ `NET_INTERFACE_STATE` / `NET_INTERFACE_COUNTERS` / `NET_INTERFACE_RATES`
sysinfo queries — never a `/proc` shape, never text scraping
(`plans/NETWORK.md` §5). A rate is the average over the window that
*actually* elapsed (an interface with too little history reports a
shorter, possibly zero, window rather than a fabricated figure); the meter
is tickless — it snapshots counters opportunistically as the service
wakes, never on a periodic timer. Addresses
render canonically (dotted-quad v4; RFC 5952 v6) with their SLAAC/DAD
state annotated. The per-interface counters are monotonic since boot; a
denial-of-service in progress is visible through the stack-wide counters:
the packet-path aggregates
`stats:net/stack/{icmp-errors,icmp-suppressed,reassembly-evicted}`, summed
across every managed interface, and the TCP connection-defence totals
`stats:net/stack/{syn-cookies,syn-cookies-accepted,syn-cookies-rejected,
syn-backlog-started,syn-backlog-expired,accepts,accept-overflow,tcp-resets}`,
read from the stack's one socket table and monotonic over the boot (a
closing listener folds its totals in, so a finished flood stays counted). The counter reads are gated on
`CAP_SYSINFO_GLOBAL` (system-wide network metrics), like the address
state; the engine keeps one honest `dropped` bucket per direction rather
than a fabricated errors/dropped split.

A bond's live topology and failover state resolve the same way:
`info:net/<bond>/members` (the member aliases in configured order),
`state:net/<bond>/active-member` (the currently-transmitting member in
active-backup, `none` in balance mode or while the bond is down), and
`state:net/<bond>/member-health` (each member `up`/`down` with its
`eligible`/`active` flags) resolve through the `NET_BOND_MEMBERS` sysinfo
query, gated `CAP_SYSINFO_GLOBAL` and audited like the interface state
(link aggregation is system-wide topology and its live failover state,
`plans/NETWORK.md` §5, §6.3). A non-bond alias fails closed.

The routing table and the neighbour cache are served by the paged
`NetstackRequest::Routes` and `NetstackRequest::Neighbors` broker reads
(`plans/NETMAP.md` NM-S1, NM-S2), forwarded by `sysinfod` as `NET_ROUTES`
(`CAP_SYSINFO_GLOBAL`) and `NET_NEIGHBORS` (`CAP_SYSINFO_HW`, because the
entries are other hosts' link-layer addresses). The route page lists every
interface's IPv4 and IPv6 routes and, for each IPv6 default router a Router
Advertisement named, the default route through it — those routers live in the
default-router list, not the routing table. The neighbour page is an
observation of the cache: it refreshes no entry, so a read never moves which
one eviction takes.

## Capabilities

The bundle requests `CAP_NET_RAW` (the NIC frame rings, and to call a
driver's restricted-sender device channel), `CAP_SHM` (create and
grant the shared frame-ring region each channel client owns),
`CAP_IPC_BIND_PRIVILEGED` (the reserved endpoint), and `CAP_LOG_EMIT`
(audit records); the service account's ceiling
(`tairix_users::NETSTACK_CEILING`) carries exactly those. The service
*enforces* `CAP_NET_ADMIN` against its callers and never holds it;
the administrator account ceiling — and the device manager, which
makes the `BindDriver` call — carries it.

## Per-boot secrets

Before binding either endpoint the service draws its per-boot secrets from
the kernel CSPRNG: the HMAC-SHA256 SYN-cookie key (held in a buffer wiped on
drop), which also keys a passive open's TCP timestamp offset; one generator
that ephemeral ports, initial sequence numbers and an active open's timestamp
offset are drawn from; and the process hash key. Each interface's DHCPv4
client, and its own randomness — temporary addresses and the IP
identification counters — get generators forked from that one, with no
further kernel draw. A kernel that cannot
supply them — a reserve that never seeded — makes the service exit with
`SERVICE_UNAVAILABLE` (`16_028`) and its reason rather than serve
predictable sequence numbers, cookies, ports, or identifiers; every other
start-up refusal is recorded under the same id with its own reason.

## Readiness and crash containment

`netstack` is `notify`-ready: once its endpoints are bound it announces
readiness, which provides `network-up` and carries back its watchdog
interval. Dying resets network state but never the system: the kernel holds
only endpoint plumbing, never protocol state, and PID 1 supervises and
relaunches the service. The relaunch withdraws `network-up`, so every service
that requires it is stopped and started again against the new stack. The
device manager follows the `Services` notice and offers the relaunched stack
every channel and configuration again; a stack that did not restart answers
each repeat as before.

## Tests

`cargo test -p tairix-netstack` drives the engine end-to-end over a
loopback fake whose "device" is a full peer `Stack` (v4 ARP + echo
and v6 DAD + ND + echo round-trips through the real ring pump), a TCP
stream connect-and-echo through the real socket-service pump against a
passive-peer echo server, and the dispatcher's capability-refusal/audit
matrix.

The `netstack_autoload_qemu_{aarch64,riscv64,x86_64}` QEMU verticals
(`plans/NETWORK.md` N4e-β / N4e-riscv64 / A4) prove the service live in the
**two-process** production boot on all three Tier-1 targets: the autoloaded
virtio-net driver runs in its own process, `devmgr` calls `BindDriver`, and
`netstack` auto-configures the interface's EUI-64 IPv6 link-local (no IPv4)
and answers a host peer's link-local echo — witnessed by `devmgr`'s
`NETSTACK_BOUND`, the stack's `DRIVER_BOUND`, and the stack's
`INBOUND_ECHO_SERVED` audit records (a provisioning failure now also reports
its errno through `DRIVER_BIND_FAILED`, fail-loud). aarch64 and riscv64 drive
the headless `virt`-board virtio-mmio / GIC-or-PLIC path; x86_64 drives
virtio-PCI with kernel-routed MSI-X.

The `netstack_static_qemu_{aarch64,riscv64,x86_64}` and
`netstack_bond_qemu_{aarch64,riscv64,x86_64}` verticals prove the declarative
`network.conf` path live on all three Tier-1 targets. The static vertical binds
one NIC to an admin alias by `match.node` (its bus location — the virtio-mmio
transport slot base on aarch64/riscv64, the config-window BAR base on x86_64)
and assigns it a static IPv6 address. The bond vertical composes an
active-backup bond over **two** NICs (bound by `match.mac`, so its config is
arch-neutral) with a static address, then drops the primary member's carrier
mid-flow over the QEMU monitor (`set_link net0 off`): the driver's
`VIRTIO_NET_F_STATUS` config-change interrupt reports the link down and the
bond fails over to the surviving member, witnessed by `BOND_CONFIG_APPLIED`,
`BOND_FAILOVER`, and a post-failover `INBOUND_ECHO_SERVED` (the ordering makes
a pre-failover echo insufficient) — the end-to-end proof of the live
link-status → failover path. The bond's own bring-up is `BOND_UP`, so it
cannot satisfy the failover witness; while the two shared one event the
vertical could exit on a bring-up, before the harness had dropped
anything.

The `netstack_dhcp_qemu_{aarch64,riscv64,x86_64}` verticals prove the RFC 2131
dynamic-addressing path live on all three Tier-1 targets (`plans/DHCP.md` D3).
The planted `network.conf` binds the NIC to the `wan` alias by `match.node`
(its per-bus location, as the static vertical does) but selects `ipv4.method
dhcp` and disables IPv6, so the interface forms **no** address of its own: the
stack must drive its DHCP client to lease one from the harness-side DHCP-server
peer (`NetPeerMode::V4DhcpEcho`), which OFFERs/ACKs a lease and then pings the
guest at the leased address. Witnessed by `devmgr`'s `NETSTACK_BOUND`, the
stack's `DHCP_LEASE_ACQUIRED`, and a post-lease `INBOUND_ECHO_SERVED`, plus the
peer's own offered/acked/echo verdict — so a broken lease cannot pass on an
address the guest formed itself (it forms none). The three arches differ only
in the NIC's bus (aarch64/riscv64 virtio-mmio, x86_64 virtio-PCI) and hence the
`match.node` the planted config names.

The `netstack_dhcp6_qemu_{aarch64,riscv64,x86_64}` verticals prove the RFC 8415
stateful DHCPv6 path live on all three Tier-1 targets (`plans/DHCP.md` D4c) —
the IPv6 peer of the DHCPv4 verticals. The planted `network.conf` binds the NIC
to the `wan` alias by `match.node` but selects `ipv6.method dhcp` and disables
IPv4, so the interface forms **no** global address of its own: the stack must
drive its DHCPv6 client to lease one (Solicit → Advertise → Request → Reply)
from the harness-side DHCPv6-server peer (`NetPeerMode::V6Dhcp6Echo`). Because
DHCPv6 conveys no on-link prefix, that peer *also* acts as the on-link router —
it emits a Router Advertisement naming the shared `/64` on-link and
non-autonomous (the guest installs the on-link route and default router but
forms no SLAAC address, keeping the lease its only global address) — and only
then pings the guest at the leased address. Witnessed by `devmgr`'s
`NETSTACK_BOUND`, the stack's `DHCP6_LEASE_ACQUIRED`, and a post-lease
`INBOUND_ECHO_SERVED`, plus the peer's own advertised/replied/echo verdict, so
a broken lease cannot pass on an address the guest formed itself. The
test-only DHCPv6 server and RA live beside their one consumer in `tools/xtask`'s
`netpeer` and encode the same wire layout the production
`tairix_net::dhcpv6` / `tairix_net::nd` decoders parse, round-trip-checked so
the two sides cannot drift.
