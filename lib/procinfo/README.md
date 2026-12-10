# tairix-procinfo

Shared `no_std` client helpers for the TAIRiX System Information API
(`sysinfo-v1`, `AGENTS.md` §16.6): the request/response seams, the
capability-aware call mapping, a generic paged-list walk, and the
process-list and mount-list row rendering used by the terminal tools that
read live system state.

TAIRiX has no `/proc` and no `/sys`; the `sysinfo` umbrella command, the
POSIX-named `ps`, and the `mount` listing all speak the typed API served by
`/System/Services/sysinfod.app/Run`. They would otherwise duplicate the request
envelope, the page walk, and the row render, so that shape lives here in one
place (`AGENTS.md` §2.2). Sibling userland crates may not depend on each
other (`AGENTS.md` §17.4); this `lib/*` crate is the permitted shared home.

The crate provides:

- `Transport` and `Output` — the object-safe seams a tool injects, so its
  request/render logic runs against in-memory fixtures with no kernel. Every
  byte stream (`tairix_util::output::Output`, the standard streams among
  them) is a line `Output`: each line, then its newline, a refused write
  reported with the stream's own reason.
- `encode_request` / `call` / `CallError` — framing a `sysinfo-v1` request
  and mapping a capability denial onto a distinguished error.
- `ListError` — the shared error type for the paged-list walks, returned by
  both `for_each_process` and `for_each_mount`.
- `walk_pages` / `WalkStep` — the generic paging loop every list walk is
  built on, asking each page with a `PageRequest` naming the walk's one id,
  so the service answers every page from one reading of the list; a walk the
  service let go of fails with `Interrupted` for its caller to start again,
  since records already handed to the sink cannot be taken back. `walk_records` decodes each
  record for a sink, and is what every `for_each_*` walk is; `walk_pages_with`
  is the same loop for a query whose payload carries more than its page. All
  are public so a consumer with its own bound or cadence policy (the
  Switchboard sampler, which caps how many records one reading may
  accumulate) drives them directly rather than re-implementing one.
- `WalkStep` is how *every* walk is bounded on the caller's side: each
  `for_each_*` sink answers `WalkStep::Continue` for the next record or
  `WalkStep::Stop` to end the walk there, and stopping returns `Ok`, so a
  deliberate truncation is never mistaken for a failed service and no
  caller is left paging a list only an offset overflow would end. A sink
  that wants everything simply always continues; one with an answer already
  (a single-uid lookup, a named-volume lookup) stops at the match.
- `for_each_cpu_time` / `CpuTotals` — the paged CPU-time walk and its busy/idle
  delta arithmetic.
- `for_each_process` / `PROCESS_HEADER` / `render_process` / `state_char` —
  the paged process-list walk and its fixed-column rendering.
- `for_each_mount` / `for_each_view` / `Namespace` / `render_binding` /
  `render_options` — the paged walks of the attached volumes and the view
  bindings onto them, the join that resolves a path to the binding covering
  it and that binding to its volume (one definition `df`, `stat`, `mount`,
  `fstree` and `stress` all resolve through), and the
  `source on target type fstype (options)` row. `for_each_volume_service`
  pages each block-backed volume's cumulative service counters, joined to its
  mount by volume id.
- `named_volume` / `Caller` / `Unnamed` — which attached volume a command
  line's name means: a durable root, a path spelled or resolved, a catalog
  word, or the file a volume was attached from, the caller's own over
  another's, and why a name names none. The one resolution `unmount` and
  `label` share.
- `rate_per_sec` — a per-second rate from two readings of one cumulative
  counter and the interval between them, the one division every throughput
  surface samples through; a counter read going backwards gives `0`, never a
  wrapped rate.
- `volume` — the one mount-record view model every surface turns a record
  into facts with: `VolumeBytes` (`total`/`free`/`available`, with `used`,
  `usable`, the `used_permille` share of the whole medium, and a saturating
  `plus` fold), the two availability spellings (`availability_marker` for a
  `mount(8)` listing, `availability_name` for a fact list), `medium_name`,
  and `volume_health_name`. `df`'s GNU `Use%` is a fraction of `usable()`
  rather than of the medium, which is why both shares are named.
- `render_ip` / `render_server` / `render_if_addr` — the one text spelling of
  a network address every surface prints: dotted-quad for IPv4, RFC 5952
  canonical for IPv6 (lowercase, leading zeros dropped, the leftmost longest
  run of two or more zero groups compressed to `::`), and `addr/prefix` with
  a DAD/SLAAC suffix for a bound interface address. One definition because a
  desktop that spelled one address two ways would be asking a reader which is
  the machine's — the `info:`/`state:` reads, the Switchboard's interface
  section and the Settings DNS pane all render through this.
- `system_config` — the machine's boot-time configuration store, read through
  the ungated `SYSTEM_CONFIG` query and parsed by `lib/sysconfig`, the engine
  `configure` writes through. `Ok(None)` is an installation that has never had
  a store, which means the documented defaults; a document outside the grammar
  is refused whole, exactly as the tool refuses it. This is how a surface with
  no filesystem authority shows what the machine is configured to be.
- `display` — the desktop's spellings of a reading: `format_bytes`,
  `byte_parts`, `format_rate`, `percent`, `whole_percent` and
  `format_duration`. The Switchboard and the System Monitor screensaver both
  spell their figures through these, so one reading never reads two ways.
- `composition::{memory_composition, MemoryPart}` — where the RAM went: one
  part per memory class holding anything, in class order, then the free
  remainder, with shares summing to exactly a thousand. The Switchboard's
  memory pane and the System Monitor both draw this one composition.
- `pressure::publish_depth` — publishing a reported memory-pressure band
  through the reporter a program names — `tairix_rt::pressure::report`, which
  also has the heap give back the pages it retains — the one definition every
  caching program keeps its band current through.
- `resolve` / `ResolveInfoError` — the userspace `info:`/`state:`/`stats:`
  resolver, mapping a parsed `resref` reference onto a registry-defined query.
  Its `Display` is the one wording of a refusal and its `to_errno` the one
  stable code, so `sysinfo show`, the shell, and a tool reading an operand all
  report the same refusal identically.
- `read_value` / `MAX_VALUE_LEN` — that resolver's value rendered as the bytes
  a reader consumes, bounded so a caller can size a pipe write against it.

- `config_reading` / `config_reading_of` / `ConfigReading` — the machine
  configuration as a service acting on it reads it, through the
  `SYSTEM_CONFIG` relay or from a read of its own: the document, a store not
  served yet, a document refused, or a service out of reach. One mapping
  serves both sources.
- `ConfigFollower` — what of the configuration is in force across readings:
  the documented defaults while the store is not served and nothing has been
  read, nothing while the first readings fail, the last word through a store
  that goes away or a reading that fails, an unanswered reading asked again
  (`unanswered_again`) until it is answered, and the start of a run of refused
  readings (`refusal_began`), which a service states once.

Each consuming tool keeps its own argument grammar, usage banner, and error
enum; this crate owns only the parts they share.

## The `program` feature (production seams)

The default-off `program` feature adds the concrete client implementations
the `sysinfo` and `ps` `Run` binaries link (and the `top` TUI when its `Run`
binary lands):

- `IpcTransport` — a `Transport` that carries a framed `sysinfo-v1` request to
  `/System/Services/sysinfod.app/Run` over the well-known `SYSINFO_ENDPOINT` IPC call
  (`tairix_rt::ipc_call`) and unwraps the reply frame (`decode_reply`),
  surfacing a per-query refusal as the exact `Errno`. `BoundedTransport` is
  the same call held to a deadline (`ANSWER_WITHIN_NS`, or the caller's own),
  for a service whose loop must not wait on a stalled information service.
- `NamedSource` / `OpenError` — the one open-by-name path for a readable
  source a tool was given: a path or stream reference through the kernel, an
  `info:`/`state:`/`stats:` value through the broker (which no kernel backing
  can serve). `cat` reads its operands through it; a refusal keeps the
  resolver's typed reason so the caller can name the capability a denial
  wanted.
- `args` / `write_stderr_line` — the shared argument-vector walk and the
  standard-error diagnostic sink the tool `Run` binaries use, written once
  here rather than pasted into each (`AGENTS.md` §2.2).
- `pressure::watch` / `pressure::refresh` — arming the edge-triggered
  `MemoryPressure` system-notice wake against this process's gauge, and
  draining it. `watch` also primes the gauge, because the wake reports only
  *changes* and the gauge admits nothing until it is told a band: a program
  that skips this does not cache imperfectly, it caches nothing at all and
  rebuilds every value on every use (`plans/SMARTRAM.md` SMART5).

The feature pulls the freestanding userland runtime `tairix-rt` and is enabled
only for a bare-metal (`target_os = "none"`) program build; the host tooling
and the pure library never link the runtime.

See the crate-level rustdoc for the full surface.

## Stability tier

`experimental` — the surface tracks the `sysinfo-v1` ABI in `lib/abi` and is
consumed by `userland/shell/sysinfo`, `userland/apps/ps`,
`userland/apps/mount`, and every program that keeps a reclaimable cache. It is
`no_std` (with `alloc`) and depends only on the audited `lib/abi` crate, the
shared reference parser `lib/resref`, and the shared reclaim model
`lib/reclaim` (`AGENTS.md` §17.4). No `unsafe`, and no
`unwrap`/`expect`/`panic!` in production paths (`AGENTS.md` §2.9).
