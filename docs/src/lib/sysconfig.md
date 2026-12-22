# `tairix-sysconfig` — the boot-time system-configuration store engine

`lib/sysconfig` is the single definition of TAIRiX's machine configuration,
`system.conf`: the line grammar, the **closed** key registry, each key's
typed value set, the bounded fail-closed parser, and the canonical render.
The settings service (`docs/src/userland/settingsd.md`) writes the document
through this engine, `configure` checks a change through it before asking the
service, and every consumer reads it through the same engine, so producer and
consumer can never diverge.

## The store

One small text document: `key value` settings, one per line; `#` comments
and blank lines are ignored; every key appears at most once. The document
is bounded (`MAX_CONFIG_LEN`, 4 KiB) and the parser refuses — never guesses
at — anything it does not fully understand: an unknown key, a value outside
its key's set, a duplicate, an oversized document (`ConfigError`). An
**absent** document is not an error: it means every key is at its documented
default (`SystemConfig::default`), which is how a fresh installation
behaves.

## Two layers

The document has two layers (`tairix_sysconfig::LAYERS`): the image's own
default, read-only at `/System/Defaults/Configuration/system.conf`, and the
administrator's at `/System/Settings/Configuration/system.conf`
(`tairix_sysconfig::CONFIG_PATH`), which replaces the image's whole once it
exists. A reader takes the first that exists, and one that exists but cannot
be read is the answer, never a reason to read the next. The administrator's
layer is on the root volume, so a consumer that runs before the root is
mounted has only the image's — the device manager reads it over the
pre-unlock store endpoint — and one that can reach neither runs on defaults.

A running service follows the store on the settings service's
`Configuration` notice, published whenever what the store holds moves, and
reads it through `tairix_procinfo::ConfigFollower`: the documented defaults
while the store is not served and nothing has been read, and the last word
through a store that goes away or a reading that fails, so the service never
acts on a guess. The clock, cooling and network-share services read it
from the kernel itself (`system_config_read`), so no service stands between
the store and the setting each acts on, and none needs filesystem access for
it. None polls it.

Every account reads the document. Changing it is the settings service's
alone, which admits only a caller holding `CAP_SETTINGS_WRITE` — an
administrator's elevated program — and makes every change to the document as
it stands, so the first change keeps every setting the image shipped.

## The registry

| Key               | Values               | Consumer                                                        |
|-------------------|----------------------|-----------------------------------------------------------------|
| `os.loginType`    | `text` \| `graphical` | `login`: the boot-default session type (`graphical`, the default, starts the desktop directly, degrading to the text prompt on a machine that cannot run one; `text` keeps the prompt) |
| `os.hostname`     | a host name (RFC 1123), `tairix` by default | the kernel's system identity: what `discoveryd` announces this computer as by its first label and `smbd` answers to, both following a change at once |
| `cache.all`       | `on` \| `off`         | the kernel cache-admission control: the master caching switch / ceiling |
| `cache.filesystem`| `auto` \| `off`       | the kernel filesystem cache (`kernel/core::fs::CachedFs`) |
| `cache.block`     | `auto` \| `off`       | the kernel whole-disk block cache (`kernel/tairix-kernel::block_cache`) |
| `cache.transform` | `auto` \| `off`       | the ARXFS decompressed-cluster cache (`kernel/tairix-kernel::transform_cache`) |
| `cache.semantic`  | `auto` \| `off`       | the application-launch cache (`kernel/core::launch_cache`) |
| `net.ipv4.enabled`| `true` \| `false`     | the network stack (`netstack`): the stack-wide IPv4 address-family switch |
| `net.ipv6.enabled`| `true` \| `false`     | the network stack (`netstack`): the stack-wide IPv6 address-family switch |
| `net.ipv6.privacy`| `true` \| `false`     | the network stack (`netstack`): RFC 8981 temporary (privacy) IPv6 addresses |
| `net.tcp.syncookies` | `auto` \| `always` | the network stack (`netstack`): the TCP SYN-flood defence policy |
| `net.tcp.keepalive` | `true` \| `false`   | the network stack (`netstack`): RFC 9293 §3.8.4 TCP keepalive probing on idle connections |
| `net.tcp.ecn`     | `true` \| `false`     | the network stack (`netstack`): RFC 3168 Explicit Congestion Notification negotiation |
| `net.sockets.mem` | `auto` \| a byte size   | the network stack (`netstack`): the socket-memory budget — `auto` derives it from the machine's RAM |
| `wireless.control` | `seat` \| `admin`     | the wireless service (`wland`): whether whoever is at the machine may change its Wi-Fi, or only read it |
| `wireless.country` | `world` \| an ISO 3166 code | the wireless service (`wland`): the regulatory rules every radio applies |
| `wireless.private-address` | `on` \| `off` | the wireless service (`wland`): whether a network new to the machine is joined from an address of its own |
| `smb.dialect.floor` | `3.0` \| `3.0.2` \| `3.1.1` | the network-share service (`smbfs`): the oldest SMB dialect any connection settles on, above what its calls ask, a connection made again included |
| `time.servers`    | `none` \| a server list | the clock service (`timed`): the operator's time servers, outranking DHCP's and the public-pool fallback |
| `time.refresh`    | `6h` \| `12h` \| `1d` \| `2d` \| `7d` | the clock service (`timed`): the uptime between steady-state re-queries |
| `time.network`    | `on` \| `off`         | the clock service (`timed`): whether the clock is kept from the network at all; the clock chip is read either way |
| `time.zone`       | `default` \| a zone name | the desktop session's clocks for a user who chose none, and the login screen (`TZ`): the machine's own time zone; `default` is the zone store's |
| `input.mouse.debounce` | milliseconds, `0`–`100` | the kernel seat (`kernel/core::seat`): the pointer-button chatter window |
| `audio.output`, `audio.input` | `auto` \| an endpoint location | the device manager (`devmgr`), for the audio service: the machine's default sink and source |
| `audio.level`     | decibels, at most `0dB` | the device manager (`devmgr`), for the audio service: the level every sink and source starts at |

Adding a key is adding a `Key` variant (plus its `SystemConfig` field and
match arms) **and** its consumer in the same change — the compiler then
forces every reader to state what the new key means for it. There is no
free-form key namespace and no second store.

The `net.*` family is the stack-wide network configuration; its consumer is
the user-space network stack (`netstack`). Because `netstack` is the
network-parsing sandbox and holds **no** filesystem capability, it cannot
read the store itself: the **device manager** (`devmgr`, which already
drives the stack's admin endpoint) reads these keys — the administrator's
document at the canonical path when the root is mounted, the
shipped default off the read-only `/System` volume before that — and
delivers them whenever they differ from what the stack last accepted, over
the capability-gated
(`CAP_NET_ADMIN`) `ApplyNetworkSettings` admin op — audited, and
fail-soft-retried until the stack accepts them (`plans/NETWORK.md` N9b-2).
Until then the stack holds these same registry defaults. `configure` additionally delivers the policy itself when it changes a
`net.*` key, so the change takes effect on the running stack rather than
only at the next boot; both deliverers use the one
`SystemConfig::network_settings` mapping, so the stack cannot be handed two
different policies for one document. A refused live apply (no stack running,
or a ceiling without `CAP_NET_ADMIN`) leaves the saved setting standing and
is reported. Per-interface network settings (addresses, MTU, bonding) live in
the separate `/System/Settings/Network/network.conf` store
(`lib/netconfig`), never here.

## The caching switches

Caching is a first-class, classed subsystem (`plans/SMARTRAM.md`), so its
switches live in a dedicated `cache.*` domain rather than scattered under
`fs`/`net`/… A master `cache.all` sits above the per-class switches as a
**ceiling**: `SystemConfig::effective_cache(class)` is `off` whenever
`cache.all` is `off`, otherwise the class's own value — one canonical,
fail-closed interpretation of the two persisted keys, never an ambiguous
contradiction.

The per-class values are `auto` (the pressure governor manages the class —
today's behaviour, and the absent-store default) and `off` (a hard bypass:
the cache admits and holds nothing). There is deliberately **no** per-class
`on` — a class cannot be forced to ignore memory pressure without breaking
the SMARTRAM reserve invariants. Only classes whose cache exists today have
a key; a shelved or future cache gains its key in the change that lands it.

The switch is safe because every SMARTRAM cache is a reclaimable
accelerator that is never the source of truth: disabling any or all of them
is degrade-gracefully (slower, still correct), never a behavioural change.
The kernel applies these switches once at unlock (`kernel/core::syscfg`
reads the store off the just-unlocked root and calls
`CacheControl::apply`), into the one process-global control every cache
consults at admission — so `off` takes effect on each cache's next
operation, dropping (and zeroing any decrypted plaintext) what it held.

## The network switches

The `net.*` keys are the stack-wide network posture, typed as
`NetToggle` (`true` / `false`) for the two address-family switches, the
privacy switch, the TCP keepalive switch, and the TCP ECN switch, and
`SynCookies` (`auto` / `always`) for the SYN-flood defence. Their defaults
reproduce today's behaviour: both families enabled, IPv6 privacy addresses
off, the `auto` SYN-cookie policy (bounded half-open queue, stateless
cookies on overflow), TCP keepalive off (RFC 1122 §4.2.3.6 — an idle
connection is never probed unless the operator opts in), and TCP ECN off
(RFC 3168 — connections are Not-ECT unless the operator opts in). There is
deliberately **no** `off` for `net.tcp.syncookies` — an undefended or
unbounded connection queue is a security regression the charter forbids,
not a configuration. A disabled address family binds no addresses, answers
no packets, and refuses a socket in that family with a typed error (fail
closed), never a silent drop.

## API shape

- `SystemConfig::parse(&str) -> Result<SystemConfig, ParseError>` — the
  bounded, fail-closed parse. A refusal names the line that raised it
  (`ParseError` is `tairix_util::conf::Located<ConfigError>`), so an editor
  can mark it where the user typed it.
- `SystemConfig::render() -> String` — the canonical document (header
  comment plus every registry key, so render→parse round-trips exactly and
  the file a user opens always shows the whole registry).
- `SystemConfig::render_value(Key)` / `set(Key, &str)` — the per-key access
  `configure` lists and edits through.
- `Key::{ALL, name, from_name, shape}` — the closed registry, for listings
  and stated-choice diagnostics. `shape` answers in the shared
  `tairix_util::conf::ValueShape` vocabulary the per-interface registry
  states too, so a tool naming the valid choices reads one definition
  whichever registry refused a value.
- `SystemConfig::effective_cache(CacheClass) -> CacheMode` — the master
  `cache.all` ceiling folded over a class's own switch, the one
  interpretation the kernel cache-admission control applies.
- `CacheClass::{ALL, key}` / `CacheMode` / `Switch` — the closed
  cache-switch vocabulary the kernel reuses (no duplicate enum); `Switch` is
  also `time.network`'s.
- `SystemConfig::time_zone` — the machine's zone, `None` for `default`; a
  name needs only a zone name's shape here, and a reader passes over one its
  zone store does not hold.
- `CONFIG_PATH` / `LAYERS` — the administrator's layer, and both layers in
  the order a reader takes them.
- `NetToggle` (`true`/`false`, `is_enabled`) / `SynCookies`
  (`auto`/`always`) — the closed `net.*` value vocabulary the network
  stack reuses (no duplicate enum).

The crate is `no_std` + `alloc`, performs no I/O, holds no authority, and
is host-unit-tested in `src/lib.rs`. Stability tier: experimental
(`lib/sysconfig/README.md`).
