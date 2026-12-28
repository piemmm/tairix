# System Information API (`sysinfo`, `sysinfo-v1`)

TAIRiX has no `/proc` and no `/sys` (`AGENTS.md` §16.1). Every piece of
live system information that would have lived under those trees is exposed
through one versioned, capability-checked API: the **System Information
API**, whose wire types live in `lib/abi/src/sysinfo.rs`
(`tairix_abi::sysinfo`). The user-space service that answers the queries is
`/System/Services/sysinfod.app/Run` (`userland/system/sysinfod`); the command-line
`sysinfo` tool and the `ps`/`mount` utilities are clients of this API and
never scrape a virtual filesystem.

## Discipline

Each query is a *typed* request returning a *typed* response — there is no
free-form text-scraping interface. Adding a query carries the same
discipline as adding a syscall (`AGENTS.md` §9, §16.6):

- The registry is **versioned** ([`SYSINFO_VERSION_V1`]) and **frozen** on
  release: existing [`SysinfoQueryId`] numbers and [`SysinfoQuerySpec`]
  rows are never re-numbered or removed; a new query takes the next free
  identifier and ships in `sysinfo-v2`.
- The registry has a canonical, **hashable** byte image
  ([`ENCODED_QUERY_TABLE`], borrowed by [`encoded_query_table`]) so a
  service and a client built against different registries produce
  different digests. A golden unit test pins the encoding.
- Every query **declares the capability** it requires; the serving
  service checks it before touching any state and fails closed.

## Queries (`sysinfo-v1`)

| `SysinfoQueryId`        | Capability             | Audited |
|-------------------------|------------------------|:-------:|
| `SELF_PROCESS_LIST`     | none (self-scoped)     | no      |
| `GLOBAL_PROCESS_LIST`   | `CAP_SYSINFO_GLOBAL`   | yes     |
| `KERNEL_MEMORY_STATS`   | `CAP_SYSINFO_KERNEL`   | yes     |
| `HARDWARE_TREE`         | `CAP_SYSINFO_HW`       | yes     |
| `SYSTEM_IDENTITY`       | none                   | no      |
| `UPTIME`                | none                   | no      |
| `MOUNT_LIST`            | none (scoped)          | no      |
| `VIEW_LIST`             | none (scoped)          | no      |
| `VOLUME_REMOVALS`       | none                   | no      |
| `PLATFORM_COMPATIBLE`   | none                   | no      |
| `RESOURCE_LIMITS`       | none (self-scoped)     | no      |
| `PROCESS_IDENTITY`      | none (self-scoped)     | no      |
| `LOAD_AVERAGE`          | none                   | no      |
| `USER_DIRECTORY`        | none                   | no      |
| `GROUP_DIRECTORY`       | none                   | no      |
| `SELF_ACCOUNT`          | none (self-scoped)     | no      |
| `CPU_TIME_STATS`        | none                   | no      |
| `SEAT_LIST`             | `CAP_SYSINFO_HW`       | yes     |
| `MEMORY_PRESSURE`       | `CAP_SYSINFO_KERNEL`   | yes     |
| `RECLAIM_STATS`         | `CAP_SYSINFO_KERNEL`   | yes     |
| `RAMZIP_STATS`          | `CAP_SYSINFO_KERNEL`   | yes     |
| `CPU_LOAD`              | `CAP_SYSINFO_KERNEL`   | yes     |
| `NET_INTERFACE_FACTS`   | `CAP_SYSINFO_HW`       | yes     |
| `NET_INTERFACE_STATE`   | `CAP_SYSINFO_GLOBAL`   | yes     |
| `NET_INTERFACE_COUNTERS`| `CAP_SYSINFO_GLOBAL`   | yes     |
| `NET_INTERFACE_RATES`   | `CAP_SYSINFO_GLOBAL`   | yes     |
| `NET_SOCKETS`           | `CAP_SYSINFO_GLOBAL`   | yes     |
| `NET_BOND_MEMBERS`      | `CAP_SYSINFO_GLOBAL`   | yes     |
| `CPU_INFO`              | none                   | no      |
| `NET_RESOLVER_SERVERS`  | none                   | no      |
| `IRQ_LIST`              | `CAP_SYSINFO_HW`       | yes     |
| `CRASH_RECORD`          | `CAP_SYSINFO_KERNEL`   | yes     |
| `VOLUME_IO_HEALTH`      | `CAP_SYSINFO_KERNEL`   | yes     |
| `RAID_ARRAYS`           | `CAP_SYSINFO_HW`       | yes     |
| `RAID_MEMBERS`          | `CAP_SYSINFO_HW`       | yes     |
| `MEMORY_PRESSURE_BAND`  | none                   | no      |
| `MEMORY_TOTAL`          | none                   | no      |
| `CACHE_LEDGERS`         | `CAP_SYSINFO_KERNEL`   | yes     |
| `CACHE_REPORT`          | none (self-scoped)     | no      |
| `NET_STACK_DEFENCE`     | `CAP_SYSINFO_GLOBAL`   | yes     |
| `DESKTOP_FRAME_REPORT`  | none (self-scoped)     | no      |
| `DESKTOP_FRAME_STATS`   | `CAP_SYSINFO_GLOBAL`   | yes     |
| `NET_TIME_SERVERS`      | none                   | no      |
| `VOLUME_IO_STATS`       | none                   | no      |
| `VOLUME_IO_QUEUE`       | `CAP_SYSINFO_KERNEL`   | yes     |
| `DISPLAY_DEVICE_STATS`  | `CAP_SYSINFO_HW`       | yes     |
| `GPU_DEVICES`           | none                   | no      |
| `DMA_UNITS`             | `CAP_SYSINFO_HW`       | yes     |
| `DMA_GROUPS`            | `CAP_SYSINFO_HW`       | yes     |
| `DMA_NODES`             | `CAP_SYSINFO_HW`       | yes     |
| `AUDIO_DEVICES`         | none                   | no      |
| `SELF_AUDIO_STREAMS`    | none (self-scoped)     | no      |
| `GLOBAL_AUDIO_STREAMS`  | `CAP_SYSINFO_GLOBAL`   | yes     |
| `NET_NEIGHBORS`         | `CAP_SYSINFO_HW`       | yes     |
| `NET_ROUTES`            | `CAP_SYSINFO_GLOBAL`   | yes     |
| `SERVICE_STATE`         | none                   | no      |
| `SERVICE_CLASS`         | none                   | no      |
| `NET_WIRELESS_STATE`    | `CAP_SYSINFO_GLOBAL`   | yes     |
| `GPU_DEVICE_STATS`      | `CAP_SYSINFO_HW`       | yes     |

`CAP_SYSINFO_GLOBAL`, `CAP_SYSINFO_KERNEL`, and `CAP_SYSINFO_HW` are
[`CapabilityId`] values 13, 14, and 15. Self-scoped observers ("list my
own processes") require no capability; the global view does
(`AGENTS.md` §16.6). A `ProcessRecord`'s `flags` byte carries
`PROCESS_FLAG_SANDBOXED` for a parser sandbox worker, whose parent link
names its owner; every other bit is reserved, and a record carrying one is
refused. The hardware-tree query gates the read-only view of
the detected hardware tree (`AGENTS.md` §18.4). `MOUNT_LIST` and
`VIEW_LIST` are ungated: every volume is listed to every task, as the
`/Storage` catalog shows its name to any. What a principal attached presented
to itself alone — a private disk image or network share, which
`MountRecord::private` marks — is listed to another principal without the
source it was attached from, its title and whether it takes one, or the
usage of what it holds
(`MountRecord::withheld`, which `MountRecord::is_withheld` marks, so the
empty source and title and zero usage read as unknown rather than absent); one
presented to others too is listed whole. A binding is listed as the volume it
shows is: one of a volume kept from the caller is left out, unless it is that
volume's catalog entry, listed without the subtree it shows
(`ViewBindingRecord::withheld`). No capability widens either list — what an
ungated query discloses is fixed by the query, not its caller. `sysinfod`
applies this scope, as it scopes every per-principal answer. The privileged *act* of mounting is gated
separately by `CAP_FS_MOUNT` (`AGENTS.md` §5.2) and is not part of this
read-only API. `MOUNT_LIST`
reports each attached volume once — its source, type, attach flags,
capacity, availability, medium, the key it is published under and the
identity its content carries (a twin's differ,
[drives](../filesystem/drives.md)), and the view path showing its root — and
`VIEW_LIST` each view binding: its path, the subtree of the volume it shows,
the flags it narrows that volume to, the volume's key, and for a `view_bind`
binding its binder, so a consumer resolving
a path takes the covering binding and
joins it to its volume (`tairix_procinfo::Namespace`). A binding showing no
volume, the `/Storage` catalog, carries the all-zero identity and so joins
to nothing. `VOLUME_REMOVALS` lists the device-backed volumes whose device
went away while they were attached, rather than being detached first — the
newest `VOLUME_REMOVALS_KEPT` (32), oldest first, one `VolumeRemovalRecord`
each: the removal's number among those since boot, from 1, the volume's
key, and whether the writes it had not yet given its device were none,
are held for a verified re-insert, or were lost. An eject or unmount is never
one, so a reader learns from the kernel, not by guessing from a volume gone
from the mount table, which volumes left without being ejected, and from a
gap in the numbers how many it missed. The kernel records a removal before
the mount table moves, so a reader that reads the mount list and then this
one finds every volume it saw leave. It is ungated as `MOUNT_LIST` is: a
device-backed volume was listed there to every task. `RESOURCE_LIMITS` is self-scoped — it
returns the *caller's own* effective resource limits and live usage
(`AGENTS.md` §24.3) — so, like `SELF_PROCESS_LIST`, it needs no capability;
observing another principal's limits would be a separate, gated query.
`PROCESS_IDENTITY` is likewise self-scoped: it returns the caller's own
kernel-attested `Origin`. `LOAD_AVERAGE` is ungated for the same reason
as `UPTIME`: the `LoadAverage` response — the damped 1/5/15-minute
run-queue averages (fixed-point, `LOAD_FIXED_SHIFT` fractional bits) plus
the runnable/total-thread and logged-in-user censuses — is the classic
`uptime(1)` line, system-wide and secret-free. `USER_DIRECTORY` is
ungated for the same reason: each `UserDirectoryRecord` carries only the
`/etc/passwd`-class public fields — uid, login group and username, never
credential material, which stays behind the capability-gated
`users_db_read` syscall — so any task may resolve an account's name for
display and its login group for `chown OWNER:`.
`GROUP_DIRECTORY` is its sibling on identical ground: each
`GroupDirectoryRecord` carries a gid and a group name and nothing else —
no membership list, no ACL, no grant — because rendering a gid as a name
is the same display need as rendering a uid as one. A system whose group
registry is not loaded answers the compiled-in system groups alone,
never a fabricated one.

`SELF_ACCOUNT` answers the **caller's own** account record — its name,
display name, home, shell, primary group and memberships — as a single
`SelfAccountRecord`. It is ungated and self-scoped exactly as
`PROCESS_IDENTITY` and `RESOURCE_LIMITS` are: the broker resolves it
against the uid the kernel attested on the request, never a value the
payload supplies, so a principal can only ever read *itself* and there is
no field naming whose account to read. What it deliberately does **not**
carry is the capability grant ceiling, the account's lock state, and any
password material — the ceiling is a map of the machine's authority
rather than directory data, the lock state enumerates which accounts are
live and so worth attacking, and credentials stay behind
`CAP_USERS_READ`. Reading another account's fields is the
`CAP_USER_ADMIN` `users_admin` listing's job and has no path here. A uid
no database holds answers zero bytes, which a client renders as an
unknown record rather than as a failure.

`CPU_TIME_STATS` is ungated like `LOAD_AVERAGE`: each `CpuTimeRecord`
carries one CPU's cumulative busy nanoseconds (accounted on the
scheduler's dispatch bracket) and the idle remainder of the same monotonic
sample — the `top`-class busy/idle utilisation figure, which exposes
strictly less than the load-average census. A consumer derives a
utilisation percentage from the deltas of two samples; TAIRiX accounts
busy and idle time only, never a fabricated user/system/nice/iowait split.
`SEAT_LIST` is gated like `HARDWARE_TREE` and audited: each `SeatRecord`
names which task owns a physical display — cross-principal surface
topology, not a self-scoped observer. `MEMORY_PRESSURE_BAND` is ungated
and unaudited like `LOAD_AVERAGE`: its `MemoryPressureBand` response is a
single band index into `PRESSURE_BAND_NAMES` and nothing else — no byte
figure, no watermark, no per-task or per-user attribution — and it is
*read-only of the already-published state*, taking no fresh reading, so an
unprivileged caller cannot use it to drive a free-memory sample on demand.
It is strictly coarser than `LOAD_AVERAGE`'s run-queue census, and
withholding it would not protect anything: it would only leave an
unprivileged cooperative reclaimer (`plans/SMARTRAM.md` SMART5) with no
way to learn when to give memory back. The gated, audited
`MEMORY_PRESSURE` view below (free/total bytes, every watermark, the
transition history) is unchanged and is the one query privileged
monitoring reads.

`MEMORY_TOTAL` is ungated and unaudited for the same reason, and on even
weaker grounds: its `MemoryTotal` response is one `u64` — the machine's
total usable physical RAM in bytes, the figure printed on the machine's
spec sheet. Installed RAM is a *static hardware fact*, not a runtime
reading: it changes only when RAM is physically added or removed, and it
carries no per-process, per-user, or byte-level state, so it discloses
strictly less than the already-ungated `LOAD_AVERAGE` census (which
varies continuously with what the machine is doing). It exists so a
process can derive a cache budget from the real machine instead of a
hand-picked constant, as the scalability rule requires (`AGENTS.md`
§24.1); withholding it would protect nothing and would only force every
caller back to a constant that a small board outgrows and a large server
wastes.

A zero answer means **unknown and admits nothing**: an unprovisioned
machine (or a kernel that cannot report the census) reports zero, and a
budget scaled from it must come out as "size nothing", never as
"unbounded". The client helper `tairix_procinfo::memory_total_bytes`
passes zero through honestly rather than substituting a default.

The figure is the *same* one the gated `KERNEL_MEMORY_STATS` view reports
as `KernelMemoryStats::total_bytes`: the kernel derives both from one
usable-frame census, so the two can never disagree and there is no second
definition of "how much RAM this machine has". Only the total is exposed
here — the gated, audited `MEMORY_PRESSURE` view (free bytes, watermarks,
the reserve, transition history) is untouched and stays gated.

### The board

`PLATFORM_COMPATIBLE` answers the board's `compatible` strings, most
specific first: the root `compatible` of the device tree its firmware handed
over, which the shared device-tree walk carries as the hardware tree's root
node's match keys. A machine whose firmware states none (ACPI) answers an
empty list. `sysinfod` reads it from the tree once per boot, since the root
never changes, so the ungated answer never copies the tree. It is ungated on
the ground every other system shows a board's model to every user; the tree
itself stays behind `CAP_SYSINFO_HW`. `tairix_procinfo::platform_compatible`
reads it.

### The machine's boot-time configuration

Not a query. The configuration document is read from the kernel itself
(`system_config_read`, `docs/src/architecture/syscalls.md`), so no service
stands between the store and a reader acting on a setting. `lib/procinfo`
carries the readers: `system_config` for a surface showing it, and
`config_reading` for a service acting on it (below).

### Where the RAM went: the memory-class partition

`KernelMemoryStats` carries `class_bytes`, one figure per `MemoryClass`
(`lib/abi/src/memory.rs`), and those figures are a genuine **partition** of
the RAM in use: `free_bytes + Σ class_bytes == total_bytes` holds. The frame
allocator charges every frame to exactly one class at allocation and
discharges it from the same one at free — the class rides the block's own
per-frame bookkeeping byte, so a free is self-describing and no caller can
mis-attribute one — and the producer takes the whole record from a *single*
allocator snapshot, so the invariant holds of the figures a caller reads and
not merely of the allocator's internals.

The six classes are `UserAnon` (anonymous, stack and shared-region pages of
user spaces), `UserFile` (file-backed resident pages), `PageTable` (paging
structures and kernel address-space bookkeeping), `Kernel` (the kernel's own
heaps, slabs and per-task kernel stacks), `Dma` (device DMA buffers) and
`Compressed` (the compressed tier's store).

`user_resident_bytes` sits beside them and answers a different question: the
sum over live processes of the pages each one *maps*. It is a count of
mappings, not of RAM — a frame shared between two address spaces counts once
per space, and a user driver's MMIO window counts although it is no RAM at
all — so it can exceed `total_bytes` and is **not** a share of physical
memory. A consumer drawing where the RAM went reads `class_bytes`; one
answering "how much address space does this process hold" reads the per-process
figure.

The kernel-statistics queries (`plans/STRESSTEST.md` ST1; storage health
`plans/FIX-IO.md` IO5) share `KERNEL_MEMORY_STATS`'s security boundary —
gated on `CAP_SYSINFO_KERNEL` and audited — because each exposes
kernel-wide operational state:

- `MEMORY_PRESSURE` — a single `MemoryPressureStats`: the live five-band
  gauge's current band (an index into `PRESSURE_BAND_NAMES`), the
  free/total/reserve readings, the derived per-band enter/exit
  watermarks actually in force (reported, never promised), and the
  per-band transition counters since boot. Its `free_bytes` is what a new
  request can still be met from: memory promised to a program and not yet
  touched is left out, so it can be less than
  `KernelMemoryStats::free_bytes`, which counts free frames.
- `RECLAIM_STATS` — one `ReclaimClassRecord` per reclaim class: live
  payload/metadata byte and entry gauges plus the monotonic
  refusal/shrink/teardown/failure counters, aggregated across every
  registered live cache, kernel-measured and self-reported alike, with
  `self_reported_bytes` naming how much of the resident total came from
  the latter. The class ids and the stable names in `RECLAIM_CLASS_NAMES`
  are the shared vocabulary the `stats:mem/reclaim/<class>` selectors
  resolve through.
- `CACHE_LEDGERS` — one `CacheLedgerRecord` per *cache*: the breakdown
  behind those class totals. See
  [Cache ledgers](#cache-ledgers-and-the-one-submission) below.
- `RAMZIP_STATS` — a single `RamzipStats`: the compressed anonymous-
  memory tier's byte/entry gauges, derived min/soft/hard caps, every
  monotonic event counter, and `pinned_bytes` — the live system-wide
  aggregate of anonymous memory exempted from the tier by process pins
  (`mem_pin`, `plans/STRESSTEST.md` ST2), composed from the per-task
  registry so the exemption is observable whether or not a tier is
  running. Counters only — never page contents or key material; a build
  whose tier is not yet driven truthfully reports an idle tier (all
  zeros) rather than refusing or fabricating.
- `CPU_LOAD` — one `CpuLoadRecord` per online CPU: the run-queue depth
  sample plus the context-switch and preemption counters. The cumulative
  busy/idle time split stays in `CPU_TIME_STATS`, so the same figure is
  never served twice. The run-queue depth and context-switch counters are
  scheduler internals; the preemption counter is the kernel **preemption
  mechanism**'s own per-CPU count of real involuntary preemptions (the
  return-to-user preempt point suspending a running task), not a
  scheduler-policy tick observation — so it moves under load even on the
  tickless default policy (EEVDF), which takes no periodic scheduler tick.
  All are kernel internals, hence the gate the utilisation split does not
  carry.
- `VOLUME_IO_STATS` — one `VolumeIoStatsRecord` per fault-aware
  block-backed volume the kernel serves: the volume's durable id, the
  identity and name of the device serving it, and the cumulative
  `blkio::BlkIoCounters` the kernel folds from every attempt —
  `read_bytes`/`write_bytes`, `read_ops`/`write_ops`, `busy_ns`, and
  `read_wait_ns`/`write_wait_ns`.

  The device's identity is its block-service call-endpoint id where a
  user-space driver serves it, and its
  `blkio::kernel_block_device` identity where the kernel drives the
  device itself — the bootstrap-floor disk, which has no serving endpoint
  at all. The two spaces are disjoint by construction (an endpoint may
  not be created in the kernel-driven block), so one identity always
  names one device and a consumer grouping volumes into devices can never
  fold two together.

  The device's `name` is what its own driver declares
  (`driver::block::Block::device_name`, relayed in the geometry
  completion), or the unnamed device where it declares none. It rides
  this record rather than the per-mount `MountRecord` because it names
  the *device*: a consumer grouping by identity needs the name keyed the
  same way, and a per-mount copy would repeat one device's name once per
  projection of every volume on it. Being on the ungated read means a
  surface that may read no queue depth and no health can still name what
  it lists. The field admits only printable non-space ASCII and refuses
  anything else to the unnamed device, so an untrusted driver cannot
  reach a reader's terminal through it.
  The storage analogue of `CPU_TIME_STATS`, and ungated for the same
  reason: a machine-wide throughput and utilisation figure is one every
  user may see, and it exposes strictly less than the ungated
  `MOUNT_LIST`. **Nothing is served pre-derived** — throughput is a
  bytes delta over the reader's own interval, IOPS an ops delta,
  utilisation a `busy_ns` delta, and await a `wait_ns` delta over the
  matching `ops` delta — so no consumer inherits another's averaging
  window and a first sample yields no rate. The three populations differ
  deliberately: `busy_ns` covers every attempt the device held including
  one it never answered (a wedged disk's dead time is what utilisation
  must show), the `ops`/`wait_ns` pairs cover the attempts it *answered*
  (so await is a mean over requests that have a latency at all), and the
  byte tallies count only what a completion actually moved. A data-less
  operation (geometry, flush) belongs to neither direction.
- `VOLUME_IO_QUEUE` — one `VolumeIoQueueRecord` per fault-aware
  block-backed volume (keyed and ordered identically so a client joins the
  three per-volume lists by `volume_id`): the live `in_flight` count, the
  `queue_depth_sum` / `queue_samples` accumulators a *mean* depth is a
  delta ratio of, and the `budget_depth` / `budget_deadline_ns` of the
  `IoBudget` in force. The exact analogue of `CPU_LOAD` and gated for the
  same reason: a queue depth is a driver and scheduler internal, not the
  utilisation split every user may see above. The budget travels with the
  depth because a depth alone does not say whether a device is saturated —
  the reading is `in_flight` against the ceiling its discovered
  `BlkDeviceClass` permits, never a global constant.
- `DISPLAY_DEVICE_STATS` — one packed `display_ipc::DisplayStats` per graphics
  device a display service drives: the cumulative `busy_ns` / `idle_ns` —
  the device's own compositor's load where its driver accounts one
  (`engine_load`: a scan-out compositor's share of its throughput the planes
  it shows take, held over time), else the time the service measured around
  its present calls — the
  `mem_resident_bytes` / `mem_total_bytes` the driver reports the device
  owns, the `AccelCaps` of its hardware compositor (or their absence,
  where it has none), the `DisplayMode` it scans out, and the clock its
  compositor runs at with the most it runs at (or that its driver knows
  none). The record is
  the display service's own reply type rather than a second spelling of
  it, exactly as `RAID_ARRAYS` serves the composer's own
  `RaidArrayRecord`: the service that measures a reading defines it once.
  Gated with `HARDWARE_TREE` and audited with it, because it details a
  node that inventory already names. **Nothing is served pre-derived**:
  utilisation is a `busy_ns` delta over the reader's own interval, so a
  first sample yields no share and a service lifetime's average never
  masquerades as a live one. `mem_total_bytes == 0` states that the device
  has **no memory of its own** — a firmware framebuffer scanning out of
  system RAM — which is a different statement from none being free. A
  **per-engine** split is deliberately absent: no display driver in the
  tree reports its engines separately, so publishing a per-engine record
  would be an interface with no producer, and the Switchboard's Decode /
  encode engines row states that absence instead.
- `VOLUME_IO_HEALTH` — one `VolumeIoHealthRecord` per fault-aware
  block-backed volume the kernel serves: the volume's durable id, the
  serving block-service endpoint, its current `MountAvailability` (the
  same live reading the mount table overlays), and the cumulative
  `BlkHealthCounters` the kernel filesystem client folds from every
  completion — the per-status outcome tallies (`ok`, `degraded`,
  `transient`, `timeouts`, `resets`, `medium_errors`, `offline`, `faults`)
  plus the consumer `reissues` count. The per-status buckets partition
  every folded completion exactly once. Monotonic since the volume was
  attached, these tallies are the storage analogue of the per-line
  `IRQ_LIST` counters and the surface a failing or flapping disk becomes
  visible on; they are kernel-wide storage operational state, hence the
  gate the ungated `MOUNT_LIST` does not carry.
- `RAID_ARRAYS` — one `RaidArrayRecord` per array the RAID composer
  serves: the array's 128-bit identity, its `RaidLevel`, its
  `ArrayHealth`, the in-flight scrub/resync flags, its in-sync and defined
  member tallies, its logical block size and stripe unit, its block count,
  the block-service endpoint it is served on, the hardware-tree node it is
  published as, the scrub and resync cursors, and its metadata generation.
- `RAID_MEMBERS` — one `RaidMemberRecord` per device the composer holds:
  the array it belongs to (all zero for an unaffiliated candidate), its
  `RaidMemberDisposition`, the array slot it occupies (`RAID_SLOT_NONE`
  for none), the hardware-tree node it was offered under, its
  block-service endpoint, its size, and the metadata generation its own
  superblock carries.

The two RAID queries are sourced from the composer, not the kernel: the
broker forwards each read to the composer's reserved control endpoint and
pages the reply. They are gated like `HARDWARE_TREE` — on
`CAP_SYSINFO_HW`, and audited — because an array report says which
storage devices exist and how they are composed, which is the hardware
view itself rather than kernel operational state; the composer enforces
the identical bar on a caller that asks it directly, so the query cannot
be side-stepped. A machine with no running composer fails closed with the
transport's own error, never a fabricated empty table: "no arrays" and
"nothing answered" are different answers.

`SERVICE_STATE` answers, for the one service its request names, a
`ServiceStanding`: whether its effective enrolment enables it, how it runs —
`None` for one this boot never registered because it ships off and nobody
enabled it — and its incarnation, the count of this boot's starts of it, which
lets a peer that hands a service state tell a relaunched instance from the one
it handed to. It is ungated: whether a service is on is no secret, since the
port it opens says as much, and the standing names no process and no
principal, which is what keeps the full service rows of the service manager's
control endpoint gated. The broker forwards it to PID 1's introspection
endpoint (`SERVICE_INTROSPECT_ENDPOINT`), which admits only a holder of
`CAP_SYSINFO_INTROSPECT`, so the broker is the one door to it; an unknown name
is `NotFound`. A reader following a service subscribes to the `Services`
notice, counted when any service's enablement or state moves
([notice](notice.md)). Every forwarded query is held to half the answer
deadline (`ANSWER_WITHIN_NS`), so a stalled owner costs its reader that one
reading, never the broker's other callers.

`SERVICE_CLASS` answers, for the class its request names — the `class=`
word a service's `enrolled` line declares, `sharing` for the services
another computer reaches — a `ServiceClass`: each member's name and
`ServiceStanding`, the registered services first, at most
`SERVICE_CLASS_MAX` of them with any past that counted as omitted rather than
cut silently. It is ungated and forwarded on exactly the terms
`SERVICE_STATE` is, naming services and nothing about who runs them; a class
no service declares answers an empty list, and an empty or malformed class
name is refused. It is what lets a surface list a kind of service without
holding a list of its own: Settings' Sharing pane is the manager's `sharing`
class, read again on the `Services` notice.

`DMA_UNITS`, `DMA_GROUPS` and `DMA_NODES` are the kernel's DMA translation
state, gated and audited like `IRQ_LIST`, since which devices a unit
confines and how often they fault is hardware topology. `DMA_UNITS` answers
one `DmaUnitRecord` per discovered unit, those translating in discovery
order and then those stranded with why (unmatched, no registers, failed,
no DMA window — its node grants it no one window its physical addresses
cross unchanged — unsnooped — its window does not snoop the CPU's caches,
through which its tables are kept — no width, for a VT-d or AMD-Vi unit whose
platform states none, or unheld, a unit inside its master whose reset no
reset the kernel holds names):
its family, how it raises its faults (on a wire, as a message, unheard, or at
its owner's requests for a unit whose master's interrupt is its driver's), where its translations live, the
owners and firmware streams it holds, and its faults recorded, dropped past
its budget, and the streams a storm silenced, all since boot. A malformed
firmware table of units answers one record of its family under the tree's
root: `withheld` when no PCI function it would have described was published,
or `unconfined` when the administrator booted with
`iommu.malformed=unconfined` and they were published untranslated.
`DMA_GROUPS` answers one `DmaGroupRecord` per isolation group an owner has
taken, ascending by unit and group: the holding node, its generation and
where that owner stands (live, unadopted, ended, or unconfirmed — kept out of
reuse for good). `DMA_NODES` answers one `DmaNodeRecord` per
node a unit translates for an owner, ascending by node: its unit and group,
its owner's generation and standing, how many streams it masters through,
and the carves its domain maps and their bytes. A machine with no unit
answers empty lists.

`AUDIO_DEVICES` answers one `AudioDeviceDescriptor` per sink and then per
source the audio service lists, ascending by id: which sound devices exist is
the machine's, so it is ungated, and its `access` is cleared to `Shown`,
because what the *caller* may do with a device's controls is the audio
service's answer to the caller, not to the broker. `SELF_AUDIO_STREAMS` answers
one `StreamDescriptor` per stream the caller owns and `GLOBAL_AUDIO_STREAMS`
every principal's, gated and audited as `GLOBAL_PROCESS_LIST` is, since a
stream names its owner and what it is doing.

`GPU_DEVICES` answers one `GpuDeviceDescriptor` per GPU a driver serves, in
the hardware tree's order: the node of the device, and the device channel a
program connects to it on. It counts only the channel the kernel lets that
node's driver bind, the GPU block's endpoint for the node, so a channel
published under a foreign endpoint is never listed. Like `AUDIO_DEVICES` it is
ungated: which GPUs a machine has is no principal's secret, and the channel
itself refuses a caller without `CAP_GPU` ([gpu-v1](gpu.md)).

`GPU_DEVICE_STATS` answers one `GpuDeviceStats` per GPU `GPU_DEVICES` lists: its
node, and what its driver tells of it — how long work has been on it, the
clocks it and its way to memory run at, the memory its clients hold, and their
contexts ([gpu-v1](gpu.md#statistics)). It is gated and audited as
`DISPLAY_DEVICE_STATS` is, for the same reason. A GPU whose driver does not
answer in time is left out, so it hides none of the others.

`IRQ_LIST` is gated like `SEAT_LIST` and `HARDWARE_TREE` — on
`CAP_SYSINFO_HW`, and audited — because each `IrqRecord` names which
driver task owns a physical interrupt line: cross-principal surface
topology, not a self-scoped observer. The list carries one record per
*bound* line, in ascending line order. The per-line `count` is monotonic
since boot (the classic `/proc/interrupts` total, not reset when a line is
re-bound), and `flags` reports the line's containment state
(`IRQ_FLAG_QUARANTINED` for a line the kernel's runaway-interrupt safety
net has disabled). It exposes no per-principal secret beyond the ownership
the hardware view already carries.

`NET_INTERFACE_RATES` shares `NET_INTERFACE_COUNTERS`'s boundary —
`CAP_SYSINFO_GLOBAL` and audited — because it derives from the same
system-wide counters. It is the one query that carries a *decoration*: a
`NetInterfaceRatesRequest` adds a caller-supplied averaging window to its
`PageRequest`, and each `NetInterfaceRatesRecord` reports the received /
transmitted packets- and bits-per-second **averaged over the window that
actually elapsed** — which may be shorter than requested when an
interface's history is younger, and is `0` over a zero window when there
is no usable baseline yet. The rates are the surface a traffic flood
becomes visible on; the `stats:net/<iface>/{rx,tx}.{pps,bps}?window=…`
selectors resolve through it (`plans/NETWORK.md` §5).

`NET_BOND_MEMBERS` shares the same boundary — `CAP_SYSINFO_GLOBAL` and
audited — because link aggregation is system-wide topology and its live
failover state. It pages one `NetBondMemberRecord` per (bond, member)
pair, flattened in interface-table then configured-member order: the
owning bond alias, the member alias, whether the member is the bond's
currently-active transmitting member (active-backup only), and its
link/eligibility health. The `info:net/<bond>/members`,
`state:net/<bond>/active-member`, and `state:net/<bond>/member-health`
selectors resolve through it (`plans/NETWORK.md` §5, §6.3).

`NET_WIRELESS_STATE` pages one `WlanStatus` per Wi-Fi radio, in the wireless
service's order: whether the radio is on, where it stands, its latest join's
outcome, and the network it is joined to with that link's signal, channel and
addresses. `CAP_SYSINFO_GLOBAL` and audited, because the network a machine is
joined to and its access point's address locate it. The broker asks the
wireless service as its one client (`lib/wlanclient`), which admits it to
read. The `state:net/<iface>/wireless/{state,ssid,bssid,signal,channel,security}`
selectors resolve through it; what describes the joined network reads `none`
while the radio is joined to nothing, and a network's name is shown with every
byte that is not printable escaped (`plans/WIRELESS.md` §4).

## Cache ledgers, and the one submission

The reclaim model is two-sided. The kernel's block, filesystem, launch,
and transform caches and a desktop process's glyph atlases, decoded icon
artwork, and rasterised window chrome all declare the same
`ReclaimClass`, obey the same pressure bands, and shrink in the same
order (`plans/SMARTRAM.md`). Only the kernel's side can be *measured*
from outside a process: a process's heap is its own, so nothing but that
process can see how many bytes its glyph atlas is holding.

Left there, the class totals lie. `disposable-ui` is documented as
"rasterised assets, glyph atlases" and is the class reclaim *starts*
with, and it would read zero on a desktop holding megabytes of exactly
that. So the API carries the figures both ways:

- **`CACHE_LEDGERS`** reads one `CacheLedgerRecord` per cache: its label,
  its `CacheOwnerKind` and the numeric owner id the kind carries, its
  class, the reporting process's pid, a `CacheLedgerOrigin` saying
  whether the figures were measured or reported, and the same nine
  figures the class record aggregates. Kernel rows come first, then
  reported rows, in a stable order, so a paging client sees each row once
  while the rows do not change between its pages. Summing the rows of a
  class reproduces that class's `ReclaimClassRecord` exactly — there is one
  fold, `fold_cache_ledgers`, and both views go through it.

  A row's class is a reclaim class **or** `CACHE_CLASS_PINNED`, which names
  a **pinned** pool: memory the model measures but can never take, because
  it exists nowhere else and can only be written out. A mounted volume's
  unwritten filesystem blocks are the standing example
  (`plans/ARXFS-WRITEBACK.md`), and without a row they would be invisible —
  TAIRiX has no `/proc/meminfo`, so this is the only channel an operator can
  see them through. The id sits one *past* the reclaim classes rather than
  among them, and `fold_cache_ledgers` drops it: a reclaim class answers
  "when is this given back under pressure", the answer here is "never", and
  counting such bytes into a class total would report unreclaimable memory
  as headroom. `cache_class_name` renders both kinds from one lookup.
- **`CACHE_REPORT`** is the one submission in an otherwise read-only API:
  a `CacheReportRequest` header followed by the caller's own rows, at
  most `MAX_CACHE_REPORT_ENTRIES` of them. It is ungated for the same
  reason `SELF_PROCESS_LIST` is — a process describes only itself, grants
  nothing, and reads nothing — and a count of zero withdraws the
  process's rows, which is what a process does as it tears its caches
  down.

- **`DESKTOP_FRAME_REPORT` / `DESKTOP_FRAME_STATS`** are the same
  submission/read pair for what the desktop's frames cost. A compositor is
  the only thing on the machine that can count pixels — the kernel every
  other query reads knows nothing about them — so a session submits a
  `DesktopFrameTotals` and a reader asks for the retained
  `DesktopFrameRecord`s, one per publishing session, each stamped with the
  publisher `sysinfod` attested it to.

  The totals are **cumulative plus the worst frame**, because the two
  questions asked of these counters need different things: a monitor wants
  rates and ratios over a run (subtract two samples), while a regression
  gate wants the worst frame of a gesture — a hover that repaints one
  control cannot be told from one that repaints the screen by an average.
  A display-mode change starts a fresh epoch, since every pixel figure is
  read against `screen_px` as its denominator.

  `DesktopFrameTotals::from_bytes` refuses counts no composite pass could
  have produced — any other counter without a frame to do it in (`screen_px`
  included, since it is the denominator *of the counted frames*, so an epoch
  that has composed nothing is all-zero and nothing else), damage without a
  rectangle, more copied or scanned-out pixels than damaged ones, more
  damage than the counted frames could clip to the screen, more driver
  calls than one per rectangle plus one per frame, or a peak above its own
  sum or above one screen — so nothing renders or asserts on a sender's
  arithmetic. Blends, blur, and furniture lookups are deliberately
  unbounded: blends count layer *contributions*, a recomputed frost is
  blurred over the whole window rectangle that caused it, and a furniture
  lookup is not a pixel.

  The read is gated on `CAP_SYSINFO_GLOBAL` and audited because a record
  names another principal and its work. The desktop's own monitor is
  *pushed* the last frame's counts over the port that carries its seat
  report; this API is the pull side, for everything else
  (`plans/FIX-DESKTOP-SPEEDUP.md` A.3/A.4).

### What stops a lying process

A reported figure is a claim, and the design treats it as one.

- **It never enters the kernel.** The registry of reported rows lives in
  `sysinfod`, in user space. The kernel's own `reclaim_class_stats` sums
  only ledgers it measures itself, and that sum gates a real reclaim
  decision (the `ramzip` compress-out handoff waits for clean and
  transform cache residue to drain). Keeping reported rows out of the
  kernel makes it *structurally impossible* for a process to steer
  reclaim by inflating its own numbers, rather than merely forbidden.
- **The identity is the kernel's, not the caller's.** A submitted row
  must carry `CacheLedgerOrigin::Unset` and a zero `reporter_pid`; a row
  that pre-empts either is refused. `sysinfod` stamps
  `CacheLedgerOrigin::SelfReported` and the pid from the caller's
  kernel-attested `Origin`, so no process can attribute its figures to
  another or present them as measured. Nor can it claim to *be* the
  kernel: a submitted row naming `CacheOwnerKind::KernelSubsystem` is
  refused, because no correct reporter can produce one. The other four
  owner kinds stay open to it — a userland filesystem driver's cache is
  genuinely owned by the volume it caches, a per-task cache by its task,
  and a desktop cache by its seat.
- **The footprint is bounded and expires.** Rows are keyed by the
  caller's unforgeable process-instance id and *replace* that process's
  previous rows, so a process cannot grow its share of the registry by
  reporting repeatedly; the registry's reporter count is derived from the
  machine's RAM rather than hand-picked; and a reporter whose instance is
  no longer live is dropped, so a recycled numeric pid can never inherit
  a dead process's rows.
- **It cannot write the audit log.** The submission is ungated, so it
  emits no audit record — otherwise any process could spam the
  hash-chained journal by calling it. The privileged *reads* are audited,
  exactly as their capability gate implies.
- **It is labelled wherever it is shown.** Every row carries its origin,
  and `ReclaimClassRecord::self_reported_bytes` says how much of a class
  total came from reported ledgers, so an operator can see at a glance
  what is attested and what is claimed.

Both submissions obey all five, through the one `SelfReports` table:
`sysinfod` keys either kind on the caller's unforgeable process instance,
sizes each table's reporter count from the machine's RAM, sweeps dead
reporters before admitting a new one, and refuses a kernel-domain
principal outright.

That sweep needs the machine's live process set, which means enumerating the
whole process table — so it is paid only where it buys something. A
submission triggers it **only** when the table is full *and* the caller is
not already a reporter, which is the sole case where a dead reporter's slot
is what is missing; an established reporter restating its figures, which is
what these tables see by orders of magnitude, costs the replacement and
nothing else. The *reads* resolve liveness instead, so a departed reporter is
never served: a read is rare and asked for by a person, and each served row
is attributed by the **reusable** numeric pid, so serving a dead reporter's
figures would risk pinning them on whatever unrelated process has since
recycled that pid.

A frame submission carries no identity field at all,
so there is nothing in it to refuse — the pid is stamped onto the served
record instead — and an all-zero `DesktopFrameTotals` withdraws the
publisher, as a zero-row cache report withdraws its rows.

### How a process reports without polling

`tairix_rt::cachereport` holds the process-wide set of caches. Each time
round its event loop a program calls `publish_if_due()`, which samples
its caches and sends a report only when the sample *differs* from the
last one sent and the minimum interval has elapsed — the comparison is
the change detection, so there are no dirty flags to forget to set. When
a change is suppressed by the interval, `wait_deadline_ns()` returns the
remaining nanoseconds and the program passes them as its `waitset_wait`
timeout, so exactly one bounded wait is armed and only while something is
genuinely pending. A process whose caches are unchanged arms nothing at
all and reports nothing: its last report is still true, because an idle
process is not changing what it holds.

## Wire framing

A request is a fixed [`SysinfoRequestHeader`] (16 bytes: magic
`SYI1`, version, flags, query id, reserved and payload length) followed
by exactly the typed request payload it declares. All multi-byte fields
are little-endian. The decoder fails closed: bad magic, a non-zero flags
or reserved field, or bytes past the declared payload is
[`Errno::BadMagic`], an unknown version is
[`Errno::AbiVersionUnsupported`], an out-of-range query id is
[`Errno::OutOfRange`], and an over-large payload is
[`Errno::LengthOutOfRange`].

## Reply framing

The synchronous call transport (`ipc_call`) always succeeds at the
transport level, so it cannot carry a per-query refusal (a missing
`CAP_SYSINFO_GLOBAL`, say). `sysinfod` therefore frames every reply with a
four-byte little-endian status word ([`SYSINFO_REPLY_STATUS_LEN`]): zero
followed by the typed payload on success ([`encode_reply_ok`]), or the
non-zero [`Errno`] code alone on a refusal ([`encode_reply_err`]). A client
decodes it with [`decode_reply`], which returns the payload slice on
success, the server's reported `Errno` on a named refusal, and fails
closed with [`Errno::OutOfRange`] on a status word that is neither zero nor
a defined code. The reply frame is untrusted server output, so its decoder
— together with the kernel primitive's closed [`IntrospectDomain`] selector
(`IntrospectDomain::from_u32`) — is exercised by the `lib/abi` fuzz harness
(`AGENTS.md` §19.6) alongside the request decoders.

## Endpoint, message bounds, and the client transport

`sysinfod` binds the well-known unrestricted-sender call endpoint
[`SYSINFO_ENDPOINT`]; any process may post a request, and per-query scope
is enforced by the service against the caller's kernel-attested origin,
not by the transport. The id itself is a **reserved rendezvous**
(`tairix_abi::ipc::is_reserved_endpoint`): binding it requires
`CAP_IPC_BIND_PRIVILEGED` (carried by `sysinfod`'s manifest), so an
unprivileged squatter can never claim the endpoint and serve forged system
state. The endpoint's message sizes are one shared contract:
[`SYSINFO_MAX_REQUEST`] bounds the request the server accepts, and
[`SYSINFO_MAX_REPLY`] bounds the framed reply it delivers (one page of
records past the status word). The server sizes its endpoint by these
constants and every client sizes its buffers by them, so neither keeps a
private copy that could drift. Every list query's payload is the one
[`PageRequest`] — skip `offset` records, answer at most `limit`, which may
not be zero — except `NET_INTERFACE_RATES`, whose payload follows it with
the averaging window. A list longer than one page is paged across
successive requests, and a page with fewer than `limit` records ends it.
No page may exceed `reply_page(<record>::WIRE_LEN)`, the most whole
records `SYSINFO_REPLY_PAYLOAD_MAX` holds, and `lib/procinfo` asserts at
build time that every page it asks for fits one reply. Every page of one
walk names the same `walk`, an id distinct among the caller's own walks,
and is answered from the list as the walk's first page read it: `sysinfod`
reads the list once a walk and holds it until the walk's short page, so a
list changing under the walk can neither skip nor repeat a record. A walk
the service let go of before it ended — its caller began more than four at
once, or other walks needed the room — is answered `Interrupted`, and is
started again from offset zero. A page naming `PageRequest::FRESH` is part
of no walk and reads the list afresh. The hardware tree is the one list no
walk holds: each `HARDWARE_TREE` page is read from the current snapshot, and
its reply is the snapshot's `HwTreeHeader` (its total node count and
generation) followed by one page of whole `HwNode` records, so a client can
page a tree of any size and detect a snapshot that changed under its walk.

First-party programs do not hand-roll this call: the `program` feature of
`lib/procinfo` provides `IpcTransport`, the production `Transport` that posts
a framed request over [`SYSINFO_ENDPOINT`] with `ipc_call` and unwraps the
reply frame with [`decode_reply`]. It is what the `sysinfo` and `ps` `Run`
binaries link (registered at `/System/Commands/sysinfo.app/Run` and
`/System/Commands/ps.app/Run`), so a spawned tool queries the live service;
the request/render libraries stay testable against in-memory fixtures.
`BoundedTransport` is the same call held to a deadline, for a service whose
own loop must not wait on a stalled information service past it
(`ANSWER_WITHIN_NS`, or the caller's own call deadline).

A service acting on a settings document reads it as a `ConfigReading` — the
document, a store not served yet, a document refused, or a store that could
not be read — through `document_reading`, over the kernel's read, mapped by
`config_reading_of`. The document is any `SettingsDocument`: the machine
configuration (`config_reading` reads that one) or the shares, each parsed by
its own engine and standing for its own absence. `ConfigFollower` holds what
is in force across readings: the documented defaults while the store is not
served and
nothing has been read, nothing while the first readings fail, and the last
word through a store that goes away or a reading that fails. It reads a store
that could not be read again (`unanswered_again`), the wait widening to about
a minute, until it answers, and says when a run of refused readings begins
(`refusal_began`), which a service states once.

## Typed payloads

- [`PageRequest`] — the `offset`/`limit` window every list query takes
  (a reserved `flags` field, zero in `sysinfo-v1`), so a fixed-size
  transport buffer never bounds how long a list may be, and the `walk`
  every page of one walk names (`FRESH`, zero, for a page of no walk).
- [`ProcessRecord`] — one process entry. Identity is carried on two axes:
  the numeric `pid`/`parent_pid` (the scheduler task ids, familiar for a
  `ps`-style display but *reused* across process lifetimes) and the
  kernel-attested, never-reused `proc_id`/`parent_proc_id`
  ([`ProcId`], 16 bytes each) — a consumer that must correlate a process
  across time, or distinguish two lifetimes that reused a numeric id, keys
  on the `proc_id` pair. The record also carries `uid`, `gid`,
  [`ProcessState`] (its most active thread's), the CPU its lowest-numbered
  running thread is on (or [`PROCESS_CPU_NONE`] when no thread of it is
  scheduled), the
  scheduler's own [`SchedPriority`] service level, and an inline
  (allocation-free) name buffer bounded by [`PROCESS_NAME_MAX`].
  Three cumulative usage figures ride alongside them, each a `u64` a
  consumer turns into a rate by sampling twice and differencing:
  `cpu_time_ns` (on-CPU nanoseconds of all its threads together), `mem_bytes` (bytes currently mapped
  in the process's address space), and the `io_bytes_read` /
  `io_bytes_written` pair below.
- **Per-process disk I/O** (`io_bytes_read`, `io_bytes_written`) is the
  count of bytes the kernel *actually transferred* for that process's own
  file-read and file-write system calls, accounted at the syscall boundary
  against the task the kernel itself identifies. It is the same quantity
  Linux reports as `rchar`/`wchar` in `/proc/<pid>/io`, and the honest
  measure of "this process's disk activity" in a system where the
  filesystem and block services may live outside the kernel: the process
  that *asked* is charged, never the service that served it. A short read
  advances the counter by what came back, never by the length requested,
  and a transfer that faulted before reaching the process is not counted at
  all. The pair excludes pipe, pty, and resource I/O, and is **not**
  block-device traffic — a cached read that never reaches storage still
  counts. Both saturate at `u64::MAX` rather than wrapping, and are
  monotonic for the process's lifetime: a spawned child's effective
  capability record taking over from its admit-time placeholder continues
  the same totals rather than restarting them.
- [`KernelMemoryStats`] — total/free/kernel-heap/user-resident bytes and
  the architecture page size.
- [`Uptime`] — the monotonic span since boot as a [`Duration64`] and the
  wall-clock boot instant as a [`Time64`]; absolute time is carried with
  the 64-bit-native time types, never a seconds-only scalar
  (`AGENTS.md` §21).
- [`SystemIdentity`] — the per-installation machine id
  ([`MACHINE_ID_LEN`] bytes, read from [`MACHINE_ID_PATH`], all zero
  before one is minted), the OS version triple, and an inline hostname
  bounded by [`HOSTNAME_MAX`]: the machine configuration's `os.hostname`,
  [`DEFAULT_HOSTNAME`] where the document names none or cannot be read
  whole. [`host_label`] is its first label, what the machine is called on a
  link, and [`is_host_name`] the one host-name grammar (RFC 1123).
- [`MountRecord`] — one mount-table entry: the backing `source` (bounded
  by [`MOUNT_SOURCE_MAX`]; a longer name is cut between characters and the
  record marked `source_cut`, so a cut never passes for the whole), the
  `target` mount point ([`MOUNT_TARGET_MAX`]),
  the `fstype` naming its on-disk format (`ext2` for an ext2 volume the ext4
  driver serves; [`MOUNT_FSTYPE_MAX`]), the [`MountFlags`] mount-policy
  bitmap (`ro`/`noexec`), the volume's live [`MountAvailability`] (so
  neither a surprise-removed volume nor one on a composed backing that has
  lost redundancy reads as healthy — a degraded
  array's completions carry that state across the block-service seam,
  [block drivers](../drivers/block.md)), its stable 16-byte volume identity ([`VOLUME_ID_LEN`],
  all-zero when the mount publishes none — the identity a `volume_detach`,
  `volume_retitle` or `volume_replay` request names), the principal that
  attached a network or
  disk-image volume (`owner`, which may detach it without `CAP_FS_MOUNT`), its
  [`VolumeClass`] (`0` local, `1` network, `2` one a disk-image file holds,
  `3` one on a removable device, which the user at the seat may eject),
  its `title` (the label its filesystem records, at most `VOLUME_TITLE_MAX`
  bytes of text: the probe's as the volume attaches, then the one it is
  retitled to, empty where neither names one), whether its format takes
  one (`titled`) and whether a retitle may write it now (`title_writes`: its
  medium takes writes, and its volume does or its format writes the title
  apart from its files, as an ISO 9660 image's on a stick), each `0` or `1`,
  `title_writes` never `1` without `titled` nor either on a withheld record,
  any other value refusing the record, closing the record on the wire as the
  title's length byte, its buffer, the `titled` and `title_writes` bytes and
  a zero pad,
  the storage `medium` of the block device backing it, and
  the volume's space accounting as a `VolumeStats` usage block (block size,
  whether the volume is down to its reserve, and 64-bit
  total/free/available block and inode counts) — the figures `df` renders.
  On the wire the reserve flag is the usage block's fifth byte, `0` or `1`;
  any other value, or a non-zero byte in the three after it, refuses the
  record. Both the flag field and the usage block reuse the
  filesystem-driver ABI's types rather than re-declaring them
  (`AGENTS.md` §2.2); a mount with no live backing volume carries the
  all-zero usage (the honest "no capacity known"), and a decode refuses an
  internally inconsistent usage (available exceeding free, or free
  exceeding total) whole.

  The medium is the [`BlkMedium`] the backing block device declared,
  read through the typed [`MountRecord::medium`] accessor rather than as a
  raw byte, so a consumer such as the file manager can show a
  medium-appropriate drive icon instead of guessing one. It reuses the
  block ABI's own medium vocabulary (`BlkMedium`) rather than a second one
  (`AGENTS.md` §2.2) and is `None` — *unknown* — for a mount with no block
  backing (a synthetic or view mount), for a device whose medium word this
  ABI does not define, and for a wire byte a decoder does not recognise:
  the record never fabricates a medium nobody reported. On the wire the
  medium is the block ABI's eight-byte record after `availability`: the
  transport (`0xFF` for a device that declared none), the rotation and its
  evidence, the removability and its evidence, the form (`Unspecified`,
  `OpticalDisc`, `FloppyDisk`), and the nominal rate. An image's transport
  is `Virtual`, so an `OpticalDisc` or `FloppyDisk` form there names the
  layout of the volume its file holds, not a drive. A record this ABI does
  not define decodes as *unknown*; it is never refused.

  **The record's block counts are turned into facts in exactly one place.**
  Every surface that reports a volume — `df`, `mount`, `sysmon`, the
  desktop's Switchboard, Settings — reads the same derivation from
  `lib/procinfo`'s `volume` module rather than multiplying block counts
  itself: [`VolumeBytes`] (`total`/`free`/`available` bytes, with `used`,
  `usable` and the `used_permille` share), the two availability spellings
  (`availability_marker`, the bracketed `mount(8)` word; `availability_name`,
  the prose a fact list reads), `medium_name`, `volume_health_name`, and
  `mount_name` — what the volume is *called*, shown as any name from
  elsewhere is: its backing source as `source_text` shows it (a cut marked
  `…`, the character the cut fell inside left out), or its mount point where
  the table reports no source, so a volume named one way in the
  Switchboard's device rail is named the same way in Settings. A
  volume cannot therefore read half-full on one surface and nearly-full on
  another. The two *shares* it offers are deliberately distinct and both
  named: `used_permille` is of the whole medium, which is what a desktop
  capacity bar means, while `df`'s GNU `Use%` is of `usable()` — what a
  caller may actually allocate. A withheld reserve is unallocated to both
  numerators, but only the first counts it as part of the medium, so on a
  reserved format `df` reads the higher figure.

  [`MountAvailability::health`] bands the eight availability states into the
  three [`VolumeHealth`] answers a reader acts on — nothing to do, watch it,
  it is not serving. It is derived, never transmitted: the wire carries the
  eight-state availability. The banding preserves the
  [`MountAvailability::severity`] ranking, so folding a stack of layers with
  `worse_of` and banding the result agrees with banding each layer and taking
  the worst. `lib/theme`'s `SignalRole::for_volume_health` is the one binding
  from a band to the colour role a status pill is drawn in, so a degraded
  disk cannot read amber on one surface and green on another.
- [`ResourceLimitRecord`] — one row of the `RESOURCE_LIMITS` response: a
  resource's `kind` ([`LimitKind`]), its effective [`ResourceLimit`]
  (soft/hard), and the caller's current live `usage`. The query takes no
  request payload; its response is exactly `LimitKind::COUNT` records in
  discriminant order ([`RESOURCE_LIMITS_REPORT_LEN`] bytes), read
  positionally. See [Resource limits and scalability](../architecture/resource-limits.md).
- [`IrqRecord`] — one bound interrupt line: the architecture-defined
  `line` id, the kernel-attested `owner` task, the monotonic `count` of
  interrupts delivered since boot, and a `flags` bitmap
  ([`IRQ_FLAG_QUARANTINED`]). A `from_bytes` fails closed on an undefined
  `flags` bit, so an unknown record shape is refused whole rather than
  half-interpreted.

- [`DmaUnitRecord`], [`DmaGroupRecord`], [`DmaNodeRecord`] — a unit, a
  held isolation group, and a translated node. Each `from_bytes` fails
  closed on an unknown family, state, signal, table kind or owner standing,
  and on a reserved byte set.

Every payload is `#[repr(C)]`, allocation-free, and exposes a
`to_le_bytes`/`from_bytes` pair; every `from_bytes` is exercised by the
`lib/abi` fuzz harness (`AGENTS.md` §19.6).

[`SYSINFO_VERSION_V1`]: ../../tairix_abi/sysinfo/constant.SYSINFO_VERSION_V1.html
[`SysinfoQueryId`]: ../../tairix_abi/sysinfo/struct.SysinfoQueryId.html
[`SysinfoQuerySpec`]: ../../tairix_abi/sysinfo/struct.SysinfoQuerySpec.html
[`ENCODED_QUERY_TABLE`]: ../../tairix_abi/sysinfo/constant.ENCODED_QUERY_TABLE.html
[`encoded_query_table`]: ../../tairix_abi/sysinfo/fn.encoded_query_table.html
[`SysinfoRequestHeader`]: ../../tairix_abi/sysinfo/struct.SysinfoRequestHeader.html
[`PageRequest`]: ../../tairix_abi/sysinfo/struct.PageRequest.html
[`ProcessRecord`]: ../../tairix_abi/sysinfo/struct.ProcessRecord.html
[`ProcessState`]: ../../tairix_abi/sysinfo/enum.ProcessState.html
[`SchedPriority`]: ../../tairix_abi/process/enum.SchedPriority.html
[`PROCESS_NAME_MAX`]: ../../tairix_abi/sysinfo/constant.PROCESS_NAME_MAX.html
[`PROCESS_CPU_NONE`]: ../../tairix_abi/sysinfo/constant.PROCESS_CPU_NONE.html
[`ProcId`]: ../../tairix_abi/origin/struct.ProcId.html
[`KernelMemoryStats`]: ../../tairix_abi/sysinfo/struct.KernelMemoryStats.html
[`Uptime`]: ../../tairix_abi/sysinfo/struct.Uptime.html
[`Time64`]: ../../tairix_abi/time/struct.Time64.html
[`Duration64`]: ../../tairix_abi/time/struct.Duration64.html
[`SystemIdentity`]: ../../tairix_abi/sysinfo/struct.SystemIdentity.html
[`MACHINE_ID_LEN`]: ../../tairix_abi/sysinfo/constant.MACHINE_ID_LEN.html
[`HOSTNAME_MAX`]: ../../tairix_abi/sysinfo/constant.HOSTNAME_MAX.html
[`MACHINE_ID_PATH`]: ../../tairix_abi/sysinfo/constant.MACHINE_ID_PATH.html
[`DEFAULT_HOSTNAME`]: ../../tairix_abi/sysinfo/constant.DEFAULT_HOSTNAME.html
[`host_label`]: ../../tairix_abi/sysinfo/fn.host_label.html
[`is_host_name`]: ../../tairix_abi/sysinfo/fn.is_host_name.html
[`MountRecord`]: ../../tairix_abi/sysinfo/struct.MountRecord.html
[`MountRecord::medium`]: ../../tairix_abi/sysinfo/struct.MountRecord.html#method.medium
[`MountAvailability`]: ../../tairix_abi/sysinfo/enum.MountAvailability.html
[`MountAvailability::health`]: ../../tairix_abi/sysinfo/enum.MountAvailability.html#method.health
[`MountAvailability::severity`]: ../../tairix_abi/sysinfo/enum.MountAvailability.html#method.severity
[`VolumeHealth`]: ../../tairix_abi/sysinfo/enum.VolumeHealth.html
[`VolumeBytes`]: ../../tairix_procinfo/volume/struct.VolumeBytes.html
[`MOUNT_SOURCE_MAX`]: ../../tairix_abi/sysinfo/constant.MOUNT_SOURCE_MAX.html
[`MOUNT_TARGET_MAX`]: ../../tairix_abi/sysinfo/constant.MOUNT_TARGET_MAX.html
[`MOUNT_FSTYPE_MAX`]: ../../tairix_abi/sysinfo/constant.MOUNT_FSTYPE_MAX.html
[`VOLUME_ID_LEN`]: ../../tairix_abi/volume/constant.VOLUME_ID_LEN.html
[`VolumeClass`]: ../../tairix_abi/sysinfo/enum.VolumeClass.html
[`MountFlags`]: ../../tairix_abi/driver/filesystem/struct.MountFlags.html
[`BlkMedium`]: ../../tairix_abi/blkio/enum.BlkMedium.html
[`ResourceLimitRecord`]: ../../tairix_abi/sysinfo/struct.ResourceLimitRecord.html
[`RESOURCE_LIMITS_REPORT_LEN`]: ../../tairix_abi/sysinfo/constant.RESOURCE_LIMITS_REPORT_LEN.html
[`LimitKind`]: ../../tairix_abi/rlimit/enum.LimitKind.html
[`ResourceLimit`]: ../../tairix_abi/rlimit/struct.ResourceLimit.html
[`CapabilityId`]: ../../tairix_abi/capability/struct.CapabilityId.html
[`Errno::BadMagic`]: ../../tairix_abi/error/enum.Errno.html
[`Errno::AbiVersionUnsupported`]: ../../tairix_abi/error/enum.Errno.html
[`Errno::OutOfRange`]: ../../tairix_abi/error/enum.Errno.html
[`Errno::LengthOutOfRange`]: ../../tairix_abi/error/enum.Errno.html
[`Errno`]: ../../tairix_abi/error/enum.Errno.html
[`SYSINFO_ENDPOINT`]: ../../tairix_abi/sysinfo/constant.SYSINFO_ENDPOINT.html
[`SYSINFO_MAX_REQUEST`]: ../../tairix_abi/sysinfo/constant.SYSINFO_MAX_REQUEST.html
[`SYSINFO_MAX_REPLY`]: ../../tairix_abi/sysinfo/constant.SYSINFO_MAX_REPLY.html
[`SYSINFO_REPLY_STATUS_LEN`]: ../../tairix_abi/sysinfo/constant.SYSINFO_REPLY_STATUS_LEN.html
[`encode_reply_ok`]: ../../tairix_abi/sysinfo/fn.encode_reply_ok.html
[`encode_reply_err`]: ../../tairix_abi/sysinfo/fn.encode_reply_err.html
[`decode_reply`]: ../../tairix_abi/sysinfo/fn.decode_reply.html
[`IntrospectDomain`]: ../../tairix_abi/sysinfo/enum.IntrospectDomain.html
[`IrqRecord`]: ../../tairix_abi/sysinfo/struct.IrqRecord.html
[`DmaUnitRecord`]: ../../tairix_abi/sysinfo/struct.DmaUnitRecord.html
[`DmaGroupRecord`]: ../../tairix_abi/sysinfo/struct.DmaGroupRecord.html
[`DmaNodeRecord`]: ../../tairix_abi/sysinfo/struct.DmaNodeRecord.html
[`IRQ_FLAG_QUARANTINED`]: ../../tairix_abi/sysinfo/constant.IRQ_FLAG_QUARANTINED.html
