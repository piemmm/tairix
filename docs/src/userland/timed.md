# The time service (`timed`)

`timed` establishes and maintains the machine's wall clock. It is the only
principal in the system granted `CAP_TIME_SET`, so every path that sets the
clock from a network source runs through it. The staged design is
`plans/TIMESYNC.md`; the clock policy it drives is
[`tairix-timesync`](../lib/timesync.md) and the wire protocol is
`tairix_net::ntp`.

The installed binary lives at `/System/Services/timed.app/Run`. It is the
**enrolment-governed** tier rather than the bootstrap floor: PID 1 starts it
only if the enrolment record enables it, and an administrator's `servicectl
disable timed` survives a reboot ([`servicectl`](servicectl.md)). A stock image
enrols it. Disabling the service stops the clock chip being read as well as the
network being asked; turning automatic time-setting off is `time.network`
(below), which keeps the chip. A Raspberry Pi 3/4 has no RTC at all, so without this service such a machine boots with
`WallTimeState::Unset` for ever — and the audit log's hash chains, ARXFS
`Time64` metadata, and certificate lifetimes all rest on the clock it
establishes.

## The authority split

Setting the machine clock arbitrarily is a real attack: it can invalidate
certificate lifetimes, reorder how a reader interprets the audit log, and move
capability expiry. The process holding `CAP_TIME_SET` therefore never parses an
attacker-controlled packet. Every received datagram is evaluated inside a
capability-empty sandbox worker (`tairix_sandbox::timesync`) — this same binary
respawned through the kernel's sandbox spawn mode, holding two pipe ends and
nothing else.

Three properties keep a compromised worker from mattering:

* The **nonce echo is gated caller-side**, before the worker is involved at all.
  The origin timestamp sits at a fixed offset in a fixed-length header, so
  reading it is a field extraction rather than a parse, and an injected flood
  is dropped without a round trip instead of becoming a denial of service
  against the real reply.
* Only the fixed 48-byte header crosses the boundary. A longer datagram's tail
  is what the codec ignores anyway, and copying a fixed-length buffer is not
  parsing.
* Any sample the worker returns is **re-validated** against the plausibility
  window, the round-trip ceiling, and the usable stratum range before it can
  reach the clock.

The engine's transaction machine is reached through
`NtpClient::on_reply`/`TimeSync::on_reply`, which take an already-evaluated
verdict, so the retry, rotation, and Kiss-o'-Death discipline has exactly one
implementation whether or not the decode was sandboxed.

## Capabilities

`CAP_TIME_SET`, `CAP_NET`, `CAP_SANDBOX_SPAWN`, `CAP_FS_ACCESS`,
`CAP_LOG_EMIT` — the service account's `TIMED_CEILING` carries exactly the same
five, so the kernel's `manifest ∩ ceiling` grant strips nothing the code needs.

It binds no endpoint (it is only ever a client) and holds no `CAP_NET_RAW`, no
`CAP_NET_ADMIN`, no general spawn authority, and no chown or users-database
reach. Compromising it yields the machine clock — which is precisely why the
packet parsing is not in it.

## Which servers, from where

Three tiers, worst to best, with the first non-empty one winning outright
(`tairix_timesync::select_servers`):

| Tier | Where it comes from |
|---|---|
| `fallback` | The built-in `0.pool.ntp.org` … `3.pool.ntp.org`. |
| `network` | DHCPv4 option 42 / DHCPv6 option 56, learned by `netstack` from the current lease and published through the ungated `net_time_servers` system-information query. |
| `configured` | The `time.servers` key the operator or the installer wrote. |

The tiers are never merged: a machine whose network named a server must not
keep querying the public pool as well, and an operator who named one must not
have a DHCP server's choice mixed into their list. The set is therefore never
empty, so a stock installation keeps time with no configuration at all — the
`fallback` tier exists precisely because a machine that asks nobody has no
clock.

A network-supplied server arrives *as an address*, so it needs no name
resolution: a machine whose only DNS advice would have come from the same lease
still keeps time. The `state:net/time/servers` read shows what the network
offered, and the service's own start-up audit record carries a `source` field
naming the tier actually in use.

RFC 8633 §3.1 asks a vendor shipping a fleet to obtain its own NTP-pool vendor
zone rather than point every device at the generic names; TAIRiX has no such
zone yet, so the generic names are what it can honestly use. What makes that
acceptable is the politeness policy the engine enforces on every tier alike — a
hard minimum poll interval, one request in flight per server, bounded
exponential backoff with CSPRNG jitter, a randomised initial delay, and
obedience to a Kiss-o'-Death — plus the pool's own DNS rotation. Registering a
vendor zone changes only `FALLBACK_TIME_SERVERS`.

## Configuration

Three keys of the machine configuration, `system.conf`, read from the first
of its layers that exists — the administrator's at
`/System/Settings/Configuration/system.conf`, else the image's default at
`/System/Defaults/Configuration/system.conf` (`docs/src/lib/sysconfig.md`).
The settings service changes them for an elevated administrator
(`docs/src/userland/settingsd.md`):

* `time.network` — `on` (the default) or `off`: whether the clock is kept from
  the network at all. Off drops the half of the service that asks the network —
  its sockets, its resolver and its engine — and keeps the clock chip, which is
  read at every start either way, so a machine with network time off still
  boots with the time its chip vouches for.
* `time.servers` — `none` (the default) or a comma-separated list of at most
  eight host names or address literals. `none` does not mean "never query": it
  means the operator expressed no preference, so a lower tier above applies.
* `time.refresh` — `6h`, `12h`, `1d` (the default), `2d`, or `7d`: how much
  *uptime* passes between steady-state re-queries.

The service follows the administrator's layer while it runs — the image's never
changes at runtime. On each `Configuration` notice it reads the document again,
and `tairix_timed::Reactor` decides what it means:

| Change | What the service does |
|---|---|
| Network time switched off | Drops the network half; the query in flight is abandoned and its answer sets nothing. |
| Network time switched on | Builds the network half with its first query as prompt as an unset clock's (`SwitchedOn`), whatever the reading. |
| The operator's server list | Replaces the servers in use, from whichever tier the new list leaves in charge. |
| The refresh cadence alone | Applies it in place (`TimeSync::set_refresh`), keeping the rotation, the backoff and every Kiss-o'-Death the servers sent. |
| Anything else | Nothing. |

A replacement never re-reads the clock chip, and its first request waits out
`MIN_POLL` after the last request sent, so flipping the switch cannot make the
service ask more often than the poll floor allows. A document that cannot be
read or fully understood — over `MAX_CONFIG_LEN` included — changes nothing:
the settings in use stand, and the refusal is recorded. An administrator's layer
that exists but cannot be read is such a refusal; the image's is never read in
its place.

The store lives on the root volume and this service starts before that root
is mounted, so its first reading normally finds the root not served. Until a
reading lands the defaults apply — network time on, whatever the document says
— whatever kept it from landing: a root not served yet, a layer that could not
be read, or a document refused. A configuration nobody could read is never
taken for network time switched off. The service reads the document from the
kernel itself (`system_config_read`, through
`tairix_procinfo::config_reading`) each time the settings service publishes
its `Configuration` notice, which it does whenever what the store holds moves —
the root coming to be served, however long the unlock takes, is one such move;
a reading that failed for a passing reason is asked again, the wait widening to
about a minute, until one lands. The wake that first finds the root served, on
that notice or the mount table's, reads the record (below), which lives in the
same tree, and the configuration beside it. Reading the document from the
kernel keeps any relay out of the trust path between the operator's
`time.servers` — the defence against a hostile network's advice — and the
clock.

The servers the network offers are followed on the network stack's `Network`
notice, which moves whenever an interface's addresses, or the servers its
leases name, do: a renewal naming other servers moves it with every address
standing. The service reads the offer again then, through the ungated
`NET_TIME_SERVERS` query, whenever it could matter — network time on and no
operator's server named — and at most once a second however fast the notice
moves, so a lease arriving at any time after start-up is used, with no
deadline polled for it. An offer the information service did not answer
leaves the servers in use, never an empty offer, and is asked again until it
is answered.

The servers in use are always what the settings in force and the current offer
select, and a wake replaces them only when that selection differs from the one
running: a lease naming other servers replaces them, one withdrawn leaves the
built-in fallback, and a notice that moved something else — an address coming
and going — changes nothing. The operator's changes apply at once; one the
offer alone asks for applies at most once per `MIN_POLL`, so a network renaming
its servers faster costs one change, one audit record and one query a
`MIN_POLL`. Every replacement keeps what matters of the half it replaces: it
asks no later than that half would have, so no replacement postpones a query;
its first request waits out `MIN_POLL` after the last that left, whatever later
brings it forward; and what a server's Kiss-o'-Death codes asked this boot —
retirement, a widened rate limit — still holds, the service carrying each
server's standing across replacements, the oldest of a bounded number
forgotten first.

A server name resolves through the shared literal-first host-operand policy
(`lib/resolver`), so an address literal works with no resolver configured at
all; the stub-resolver transport is opened only when a name actually needs it.
A name is looked up for every request, not once: a pool answers each lookup with
different members and drops those that stop serving. The last answer serves
only while no resolver answers. A request that could not leave is recorded with
its reason — the name led to no address, or the network stack refused it.

## The persisted record

`/System/Settings/Time/state` is a fixed-length, CRC-32C-checksummed document
holding the last successful sync instant and the latest instant the machine is
known to have observed. It is the only input that can distinguish "powered off
for an hour" from "powered off for a month", which no clock reading alone can
tell.

A missing, short, long, wrongly-magicked, torn, implausible, or
invariant-violating document resolves to "time was never seen", which makes the
stale-boot and went-backwards rules simply not fire rather than fire on a
fiction. A long one is caught by reading one byte past the record's length.
The checksum guards corruption, not tampering: a principal that can write the
file can recompute it, and only the per-inode policy on the document keeps a
forged instant out.

The record lives on the root, which is usually mounted after the service has
started and decided, so it is read when the root is first reached
(`Timed::store_reachable`). Nothing is written over it until it has been read:
what this boot synchronised meanwhile is held, then merged into the record read
and written out. A read that failed for a passing reason — no memory, a device
fault — is taken again on a widening schedule rather than taken for no record,
so a record that is there is never written over unread; one that can never be
read as it stands reads as none. If the record then
gives a reason to distrust a clock the service believed — the chip lost its time
to a plausible date, or the machine was off for longer than five days — a first
query not yet sent is brought forward (`TimeSync::reconsider`), recorded as
`CLOCK_DOUBTED`. Once a request has gone out the record no longer moves the
schedule: the engine's own cadence decides.

## The reactor

One wait-set over the delivery port the network stack posts the service's
datagrams to, the `Configuration` and `Network` notices, and the `Mounts`
notice until the record's volume is served, armed with the timeout the earliest
of the engine's deadline, the clock chip's next look and any reading or change
due again implies. The loop parks; it never polls. A reply is measured from
the instant the network stack took it from its interface
(`SocketDatagram::received_at`), and a request from just before the stack
has it, after any name resolution its send needed, so nothing the service does
in between —
another reading, a record write, a worker started to evaluate the reply — is
counted as time on the wire; a sample is applied as of the moment it is
applied, its evaluation since receipt added, and its correction is measured
against the clock as it read at receipt. Each wake takes the readings
`tairix_timed::Reactor` asks for, in its order, then drains at most a
mailbox's worth of datagrams, so a reply that arrived while a reading waited
is judged before a replacement or a timeout ends its transaction, and carries
out what the reactor decides. The clock chip is
read before anything else at start, and every reading of another service is
bounded, so a stalled one costs a wake its answer, never the service.

With no deadline left — network time off, or every server retired by a
Kiss-o'-Death — the service parks on its notices while one could still change
what it asks. Only when none could does it exit, rather than hold a task and a
bound delivery port doing nothing.

Every nonce and jitter value comes from one generator keyed from the kernel
CSPRNG at start-up. A service the kernel cannot key exits with its reason
recorded rather than send a predictable nonce, and the delivery port it binds
is process-private (`tairix_rt::PrivatePort`), so no other process can
squat it; the socket layer discards any datagram the network stack did not
send.

A request that cannot be sent asked no server, so it is held against none and
no reply is waited for. It is not retried on the spot either: it waits out a
bounded backoff of its own, or about a second after the network stack's notice
that the network moved. A machine whose lease arrives after its first attempt
therefore learns the time then, and one whose network never comes up spins on
nothing.

## Audit records

The service owns the `23000..24000` event range, whose identifiers are defined
in `lib/timesync`'s `events` module so an audit-log reader can match on them
without depending on the service crate. Every clock change carries the
applied instant, whether it was a step or a refinement, the correction
magnitude where there was a previous reading, the measured round trip, and the
server's stratum; every refused sample, retired server, rate limit, failed
evaluation, unsent query, and unwritten record has its own stable id. A change
to what the service asks the network (`NETWORK_TIME_CHANGED`) carries the state
it now has, as the start-up record does; a configuration it could not read
(`CONFIG_REFUSED`, once for a run of them) or a notice it cannot watch
(`NOTICE_NOT_FOLLOWED`, naming the topic) is
recorded too. A spoofed
datagram is deliberately *not* audited per packet — that would make an injected
flood a log-flood denial of service — and is instead invisible in exactly the
way the nonce gate makes it irrelevant.

## Tests

The whole orchestration is host-tested over injected clock, record-store, and
transport seams with the sandbox worker running in-process, so the authority
split, the anti-spoof gate, the plausibility refusal, the kernel-refusal path,
and every audit record are covered without processes or sockets. The
`fuzz_sandbox` harness fuzzes the evaluation surface from both directions
(hostile datagrams into the worker, hostile verdicts back at the caller).

The end-to-end path is two QEMU verticals. `tairix-test-timed-qemu-aarch64`
covers the `configured` tier: an unset-clock guest, a fixture responder that
answers each request **spoof first**, and a serial witness requiring the
*exact* instant the truthful reply carried — so a guest that believed the
spoof, or that let the spoof cancel its outstanding transaction, fails the run
rather than passing it. `tairix-test-timed-dhcp-qemu-aarch64` covers the
`network` tier with **no** configured server at all: the peer leases an address
carrying DHCP option 42 that names itself, and only a guest that read that
option finds a reachable server — the fallback names cannot resolve on an
isolated wire, so a guest that ignored it never sets its clock and the run
fails loud.
