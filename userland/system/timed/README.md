# `tairix-timed` — the time-synchronisation service

Stability tier: **experimental**.

`timed` establishes and maintains the machine's wall clock. It is the **only**
principal in the system granted `CAP_TIME_SET`, so every path that sets the
clock from a network source runs through it (`plans/TIMESYNC.md`).

The installed binary lives at `/System/Services/timed.app/Run`, started by PID 1
from the enrolled tier before the root is mounted. A board with no RTC at all,
without this service, boots with
`WallTimeState::Unset` for ever — and the audit log's hash chains, ARXFS
`Time64` metadata, and certificate lifetimes all rest on the clock it
establishes. Disabling the service stops the clock chip being read as well as
the network being asked; turning network time off alone is `time.network`.

## What it holds, and what it deliberately does not

`CAP_TIME_SET` (the clock), `CAP_NET` (an ordinary UDP datagram socket),
`CAP_SANDBOX_SPAWN` (the response evaluation worker), `CAP_FS_ACCESS` (the
machine configuration and its own record), `CAP_LOG_EMIT` (its audit records).
It reads the configuration itself, so no relay stands between the operator's
servers and the clock; the servers the network offers are read through the
ungated system-information query.

It binds no endpoint — it is only ever a client — and holds no `CAP_NET_RAW`,
no `CAP_NET_ADMIN`, no general spawn authority, and no chown or
users-database reach.

## The packet never meets the capability

Setting the machine clock arbitrarily is a real attack: it can invalidate
certificate lifetimes, reorder how a reader interprets the audit log, and move
capability expiry. So the process holding `CAP_TIME_SET` never parses an
attacker-controlled packet. Every received datagram is evaluated inside a
capability-empty sandbox worker (`tairix_sandbox::timesync`) — this same binary,
respawned through the kernel's sandbox spawn mode holding two pipe ends and
nothing else. Three things keep the worker from mattering:

* The **nonce echo is gated here**, before the worker is involved at all, so an
  injected flood is dropped without a round trip rather than becoming a denial
  of service against the real reply.
* Only the fixed 48-byte header is copied in. Copying a fixed-length buffer is
  not parsing.
* Any sample the worker returns is **re-validated** against the plausibility
  window, the round-trip ceiling, and the usable stratum range before it can
  reach the clock.

## When it queries

The decision is `tairix_timesync::decide`, not a schedule. It queries as soon
as the network allows only when there is a *reason* to distrust the clock: it is
unset, it reads outside the plausibility window, it has gone backwards, or the
persisted last-seen record is further behind than five days. Otherwise the clock
is believed and the next query waits for the configured cadence to elapse **in
uptime** — so a machine that reboots ten times an hour does not query at each
boot, but once its record shows the last sync more than five days old, which is
the whole point of trusting a working RTC.

The persisted record is `/System/Settings/Time/state`, a fixed-length
checksummed document. A missing, corrupt, short or long one resolves to "time
was never seen", which makes the stale-boot and went-backwards rules simply not
fire rather than fire on a fiction. It lives on the root, which is usually
mounted after the service starts, so it is read again once the root is reached:
a reason it then gives to distrust a believed clock brings the first query
forward, and a sync made before it was reachable is written then.

## Configuration

Three keys of the machine configuration (`tairix_sysconfig`), read from the
administrator's layer at `/System/Settings/Configuration/system.conf`, else the
image's default under `/System/Defaults`, and changed through the settings
service:

* `time.network` — `on` (the default) or `off`. Off drops everything that asks
  the network — no query, no name lookup, no socket — and keeps the clock chip,
  which is read at every start either way.
* `time.servers` — `none` (the default) or a comma-separated list of at most
  eight host names or address literals. `none` leaves the lower tiers: the
  server DHCP named, else the public pool.
* `time.refresh` — `6h`, `12h`, `1d` (the default), `2d`, or `7d`.

The service follows the document while it runs. The settings service's
`Configuration` notice, published whenever what the store holds moves, wakes
the reactor, which reads the document again — the first of its layers that
exists — and applies only what changed: switching network time off abandons
the query in flight, switching it on queries as promptly as an unset clock
would, a changed server list replaces the servers in use, and a changed cadence
applies in place, keeping what the engine learned of its servers. A
replacement asks no later than the half it replaces would have, never sooner
after the last request that left than the poll floor allows, and never against
what a server's Kiss-o'-Death codes asked this boot — retirement, a widened
rate limit — so flipping the switch can neither flood a server nor postpone a
query. The standings of the last 32 servers heard are kept, a rate limit,
which lapses on its own, giving way before any retirement. A document that cannot be read or fully
understood changes nothing: the settings in use stand, and the refusal is
recorded once for the run of them.

The store lives on the root volume, which this service usually starts before
is served, and until a reading of it lands the defaults apply — network time
on, whatever the document says — whatever kept it from landing: a root not
served yet, a read that failed, or a document refused. A read that failed for
a passing reason is asked again, the wait widening to about a minute, until
one lands. The root coming to be served
moves what the store holds, so the same notice says when it is, as the mount
table's does; the first wake to find it served reads the service's own record,
which lives in the same tree, and the configuration beside it.

The servers DHCP offers are followed the same way: the network stack's
`Network` notice moves whenever an interface's addresses or the servers its
leases name do, and the service reads the offer again then, whenever it could
matter — network time on and no operator's server named — at most once a
second however fast the notice moves. Whatever lease arrives, however long
after start-up, is used, and the servers in use follow the current lease: one
naming others replaces them, and one withdrawn leaves the built-in fallback.
A change the lease alone asks for applies at most once per poll floor, so a
network renaming its servers faster costs the service one change and one
query a `MIN_POLL`, and what each server's Kiss-o'-Death codes asked holds
across every change, within the 32 standings kept. Equal readings change nothing, so a notice that moved something
else costs one bounded query.

With nothing due, the service parks on its notices while one could still change
what it asks. Only when none could does it **exit** rather than hold a task and
a bound delivery port doing nothing; PID 1 audits the exit.

## Politeness

The cadence controls live in the engine (`tairix_net::ntp`), not here: a hard
minimum poll floor configuration cannot lower, one request in flight at a time,
rotation across the configured servers, bounded exponential backoff with CSPRNG
jitter, a randomised initial delay, and Kiss-o'-Death obeyed. A request that
cannot be sent is not retried on the spot: it waits out a backoff of its own, or
about a second after the network stack's notice that the network moved, so a
machine whose network comes up late learns the time then, and one whose network
never does spins on nothing.

## Tests

The whole orchestration is host-tested over injected clock, record-store, and
transport seams with the sandbox worker running in-process
(`tairix_sandbox::loopback`), so the authority split, the anti-spoof gate, the
plausibility refusal, and every audit record are covered without processes or
sockets. The end-to-end path — an unset-clock guest reaching
`WallTimeState::Trusted` from a fixture responder, and a wrong-nonce reply being
refused — is a QEMU vertical.
