# `tairix-netconfig` — the network interface-configuration store engine

`lib/netconfig` is the single definition of TAIRiX's per-interface network
configuration, `network.conf`: the per-interface line grammar, the **closed**
key registry, each key's typed value set, the bounded fail-closed parser, and
the canonical render. The settings service writes the document through this
engine, `configure` checks an edit through it before asking the service, and
the one runtime reader — the device manager, which maps it into the
per-interface admin messages `netstack` applies — reads it through the same
engine, so producer and consumer can never diverge.

## Two layers

The document has two layers (`tairix_netconfig::LAYERS`):

- the image's own default, read-only on the `/System` volume at
  `/System/Defaults/Network/network.conf`, which the device manager also reads
  before the root is mounted, over the pre-unlock store endpoint (see
  `docs/src/userland/netstack.md`);
- the administrator's, at `/System/Settings/Network/network.conf`
  (`tairix_netconfig::CONFIG_PATH`) on the writable root, which only the
  settings service writes (`docs/src/userland/settingsd.md`).

The administrator's layer replaces the image's whole once it exists, and the
service makes every change to the document as it stands. Both layers are
readable by the services group alone, because the document names the
machine's hardware and its addresses; an elevated administrator reads it
through the settings service.

## The store

One text document: `<interface>.<key> value` settings, one per line; `#`
comments and blank lines are ignored; every `(interface, key)` pair appears
at most once. The document is bounded (`MAX_CONFIG_LEN`, 16 KiB;
`MAX_INTERFACES`; `MAX_BOND_MEMBERS`) and the parser refuses — never
guesses at — anything it does not fully understand, returning a
`ParseError` that carries the offending 1-based line where one is
meaningful. Neither layer existing is not an error: it means "no managed
interfaces beyond loopback" (`NetworkConfig::default`). An interface the
document does not declare is configured as an entry stating nothing but its
hardware would configure it (`automatic_config`): the device manager offers
that to every NIC no entry selects.

An edit is a `ConfigDraft`: `ConfigDraft::apply` takes a value or, as the
empty value, clears the key, and `commit` checks the result whole, so a
change spanning keys — a static interface moved to DHCP — is never refused
for a half that is inconsistent alone. `resolve_name` splits a
`<iface>.<suffix>` name by the rule the parser reads a line with. Applying a
saved change to the running stack is the `CAP_NET_ADMIN` admin reload, which
the tool that asked for the change performs.

## Interfaces are aliases bound by identity

An interface is named by a stable, admin-chosen **alias** (`wan`, `lan0`),
never a discovery-order name, and bound to hardware by identity —
`<iface>.match.mac` (the device's own address, never the private one a radio
joins a network from) or `<iface>.match.node` (the device's stable location
on the bus, written as the hex register-window base of its hardware-tree
node) — so a device keeps its configuration across reboots and reprobes
regardless of enumeration order. An interface carries at most one of the two
selectors; the two are mutually exclusive, and only a device (`ethernet`,
`wireless`) is bound by node.

## The registry

Every key is `<iface>.<suffix>` where the suffix is drawn from the closed
`IfaceKey` set:

| Suffix                  | Values                                   | Meaning |
|-------------------------|------------------------------------------|---------|
| `kind`                  | `ethernet` \| `wireless` \| `bond` \| `loopback` | the link kind (default `ethernet`) |
| `match.mac`             | `aa:bb:cc:dd:ee:ff`                       | bind the alias to the device with this address |
| `match.node`            | hex register base, e.g. `0xa003e00`      | bind the alias to the device at this bus location |
| `ipv4.method`           | `dhcp` \| `static` \| `disabled`          | IPv4 addressing (default `dhcp`) |
| `ipv4.address`          | `a.b.c.d/prefix`                         | the static IPv4 address (`static` only) |
| `ipv4.gateway`          | `a.b.c.d`                                | the IPv4 default gateway (`static` only) |
| `ipv6.method`           | `slaac` \| `static` \| `dhcp` \| `disabled` | IPv6 addressing (default `slaac`) |
| `ipv6.address`          | `addr/prefix`                            | the static IPv6 address (`static` only) |
| `ipv6.gateway`          | `addr`                                   | the IPv6 default gateway (`static` only) |
| `dns.servers`           | `9.9.9.9,2001:db8::1[,…]`                | recursive DNS servers for this interface |
| `mtu`                   | `1280..=65535`                           | the interface MTU |
| `bond.members`          | `eth0,eth1[,…]`                          | the member NIC aliases (bond only) |
| `bond.mode`             | `active-backup` \| `balance`             | the bond transmit policy |
| `bond.monitor-interval` | `100..=60000` (ms)                       | the member-health probe interval |
| `bond.primary`          | a member alias                           | the preferred active member |
| `discovery.mode`        | `off` \| `browse` \| `publish`         | what link-local service discovery may do here (default `browse`): `off` leaves its groups; `publish` also announces this computer and its services (`plans/ZEROCONF.md` §7) |

Adding a key is adding an `IfaceKey` variant (plus its `InterfaceConfig`
field and the parse/render arms) in the same change — the compiler then
forces every reader to state what the new key means. There is no free-form
key namespace and no second store. Values are case-sensitive with exactly
one canonical spelling, so a render→parse round trip is exact.

## Bonding

A **bond** is a virtual interface `netstack` composes over two or more
member NICs (`plans/NETWORK.md` §6.3). The engine enforces the structural
invariants a per-line parse cannot, whole-document, fail-closed
(`ConfigError::InconsistentInterface`):

- a `bond.*` key may appear only on an interface of `kind bond`;
- a bond has at least `MIN_BOND_MEMBERS` (2) members, and any `bond.primary`
  must be one of them;
- every member must be a **declared** interface of `kind ethernet` — a
  radio's frames carry its own address, which a bond cannot lend it — must
  carry no addressing of its own (a member's addresses belong to the bond),
  and must be enrolled in at most one bond.

Addressing is also checked for internal consistency: a `static` method
requires its `address`, and an `address`/`gateway` requires the `static`
method. A `dhcp` interface (DHCPv4 on `ipv4`, RFC 8415 stateful DHCPv6 on
`ipv6`) carries no static `address`/`gateway` — the lease supplies the
address — so setting either alongside `dhcp` is inconsistent and refused.

## DNS servers

`<iface>.dns.servers` names the recursive DNS servers to use on an
interface, as a comma-separated list of IPv4 and/or IPv6 addresses
(at most `MAX_DNS_SERVERS`, the same bound as the host-wide active
resolver set). Each entry must be a genuine unicast host address —
the unspecified address, any multicast group, and the IPv4 limited
broadcast are refused; loopback is allowed for a local resolver.
The device manager delivers the list to `netstack`, where it joins
the interface's DHCP-learned servers (option 6 / option 23) in the
active resolver set, ranking first as the operator's explicit choice.
DNS servers are addressing the bond owns, so — like an address — a
bond member may not carry a `dns.servers` key.

## API shape

- `NetworkConfig::parse(&str) -> Result<NetworkConfig, ParseError>` — the
  bounded, fail-closed, line-numbered parse.
- `NetworkConfig::render() -> String` — the canonical document (header
  comment plus one line per **set** key, in declaration + registry order,
  so render→parse round-trips exactly and shows exactly the live config).
- `NetworkConfig::{interfaces, interface}` — the parsed interface set.
- `NetworkConfig::edit() -> ConfigDraft`, `ConfigDraft::{set, unset, commit}`
  — the writer's side (see below).
- `InterfaceConfig` — one interface's `Option`-per-key state plus the
  effective-value accessors
  (`kind`/`ipv4_method`/`ipv6_method`/`members`/`dns_servers`).
- `IfaceKey::{ALL, name, from_name, shape}` — the closed registry, each key
  stating what it accepts in the shared `tairix_util::conf::ValueShape`
  vocabulary; a closed key's spellings are its own value enum's `VALUES`,
  derived from that enum's `ALL` and `as_str` so the set a chooser offers
  and the set the parser admits cannot drift.
- `InterfaceConfigPlan::{of, message_for, bond_for}` — the document → wire
  projection (see below).
- `IfaceKind` / `Ipv4Method` / `Ipv6Method` / `BondMode` / `MacAddr` /
  `Ipv4Cidr` / `Ipv6Cidr` — the typed value vocabulary.

## What the document means to the running stack

`InterfaceConfigPlan::of(&config)` projects a parsed document onto the
`netstack-v1` messages that ask the running stack to *be* it: one
`NetInterfaceConfigMsg` per deliverable interface (a plain interface's
addressing, an address-less member's rename, a bond's own alias-matched
addressing), one `NetBondConfigMsg` per bond, and the aliases of interfaces
the document cannot bind to hardware at all. One mapping because two
consumers make it — the device manager delivers it at boot and on every
hardware-tree bump, and `configure` pushes it after writing a live edit — so
neither can invent its own reading of what a setting means. `message_for` /
`bond_for` answer what a plan carries for one alias, which is how a consumer
tells an interface an edit changed from one it left alone. An interface's
`discovery.mode` travels in its `NetInterfaceConfigMsg`, so the stack's group
membership and send gate follow the document like its addressing does.

## Changing the document

A whole-document invariant cannot be checked a key at a time. Moving an
interface from `static` addressing to `dhcp` has to drop `ipv4.address` and
change `ipv4.method` together: either half on its own is a document the
parser refuses, and no ordering of the two avoids that. So a writer works on
a `ConfigDraft` — `NetworkConfig::edit()` — applies as many `set`/`unset`
calls as its invocation names, and `commit()`s once. Until the commit the
configuration the draft came from is untouched, so a refusal can never leave
a partly-applied change anywhere, and a committed `NetworkConfig` is always
one the parser accepts back.

`set` takes the value in the spelling the document holds and checks it
against the key's typed set exactly as a parsed line is checked. There is no
empty value: every key in the registry refuses one, which is what makes the
empty string an unambiguous spelling for *unset* on a writer's command line
(`configure`'s, for instance) with nothing for it to collide with.

`commit` checks two things the per-key path cannot. It re-runs the
whole-document consistency check, and it refuses a document whose render
would exceed `MAX_CONFIG_LEN` — `MAX_INTERFACES` fully specified interfaces
render past that bound, and a store the writer had just written would then be
refused by the next reader. An interface left declaring no key at all is
dropped, since it would write no line and keeping it would make the
render→parse round trip inexact.

The crate is `no_std` + `alloc`, performs no I/O, holds no authority, is
host-unit-tested in `src/lib.rs`, and is fuzzed by `tests/fuzz_netconfig.rs`
(registered with `cargo xtask fuzz`) — which covers the writer too: no
sequence of draft edits may commit a store the next parse would refuse.
Stability tier: experimental (`lib/netconfig/README.md`).
