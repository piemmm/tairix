# tairix-ping

TAIRiX `ping` — send ICMP/`ICMPv6` echo requests to a network host, in the
familiar iputils shape (`plans/NETWORK.md` N8b-2b, a `plans/APPS.md`
command app).

`ping` sends echo requests to a host and prints each reply with its
sequence number and round-trip time, iputils' `From` line for each error a
router or the host reports about a request, then a closing statistics
block.
`-c` bounds the request count, `-i` sets the interval, `-s` the payload
size, `-W` the per-reply timeout, `-w` an overall deadline, `-p` a fixed
payload pattern, `-4`/`-6` force the address family, `-q` is quiet, and
`-n` keeps the output numeric. `-?`/`--help` render the tool's own
short help.

The target operand is an IPv4 or IPv6 address literal **or a host name**.

## Payload

Each request carries **high-entropy random data by default, drawn fresh
per request**. A link that compresses or de-duplicates traffic would
otherwise report a throughput and latency that say nothing about its real
capacity — which defeats the measurement the tool exists to make — and
the echoed random bytes double as a per-packet integrity check. `-p <hex>`
opts into a deterministic repeating pattern where one is wanted (a
pattern-sensitive fault, a codec under test); `-p random` names the
default explicitly.

The bytes come from `lib/rng`'s fast ChaCha12 generator, keyed once from
the kernel CSPRNG. A draw happens per echo, so the cheaper predictable
generator would buy nothing measurable; drawing every payload from the
CSPRNG would spend the reserve for nothing. A private generator is
forbidden, so `lib/rng` owns all three.

## Name resolution

A host name is resolved through the shared userland stub resolver
(`lib/resolver`), which reads the host's configured recursive servers from
the System Information API and drives the pure `lib/net` DNS engine. The
literal-first, family-preference policy (`resolve_host`) is shared with
`telnet`, so the two cannot disagree about what a host operand means, and
an address literal resolves with no query at all — so a literal target
still works on a machine with no resolver configured. A name with addresses
of both families resolves to one the machine can reach, IPv6 first.

The peer is reverse-resolved once per run through the same resolver, so a
reply line reads `<n> bytes from <name> (<address>)` when the address has
a `PTR` record and carries the bare address when it does not; each router
that reports an error is named the same way, once. `-n` suppresses the
lookups entirely: no `PTR` query goes on the wire and every line stays
numeric.

## How it reaches the network

The tool opens an ICMP/`ICMPv6` echo socket through the versioned
`netsock-v1` socket ABI served by `userland/net/netstack`, gated on
`CAP_NET` + `CAP_NET_RAW` and audited. The stack owns the echo identifier,
so a socket only ever receives replies to its own requests; the tool never
crafts a raw IP packet, never touches a device, and holds no ambient
authority (`AGENTS.md` §5.4). The stack delivers each reply's IPv4 TTL /
IPv6 hop limit through the echo-socket interface, so a reply line carries
the `ttl=` field `iputils` prints.

A request no interface can carry yet waits, up to its timeout, for the
stack's network notice that an interface came up or gained a usable
address; it never retries on a timer. Every wait — for a reply, for the
next request's turn — parks until its own deadline.

## Structure

* `command` — the option grammar (`Command`/`Config`) and its parser.
* `error` — `PingError`, the fatal outcomes of `run`.
* `net` — the `PingIo` seam (name resolution, clock, echo socket, payload
  entropy, wait/park) and the owned `EchoEvent`; a target that names no
  address fails with `lib/resolver`'s shared `TargetFailure`.
* `client` — the `run` entry point and the request loop.
* `report` — iputils' wording and number shapes: the reply and `From`
  lines, the ICMP error reasons, and the statistics.
* `run.rs` — the freestanding `Run` binary (pure-Rust, `tairix-rt`), which
  implements `PingIo` over `lib/resolver`, the `tairix_rt::net` echo-socket
  wrappers, and `lib/rng`'s payload generator.

The bundle's `Help/` documents are authored on disk and read at runtime
through the injected `tairix_help::HelpSource`; help is never embedded in
the program (`plans/APPS.md`).

## Stability

Experimental. The ICMP-echo socket path tracks the unfrozen `abi-v1`
`netsock-v1` contract and may evolve until the first release.
