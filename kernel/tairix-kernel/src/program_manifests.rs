//! The manifest-requested capability list of every embedded program the
//! runtime `spawn` syscall resolves, and of PID 1 `init`
//! (`plans/CAPABILITY_USE.md` CU2).
//!
//! Each list is a program's **request** — the manifest side of the
//! `user ceiling ∩ manifest request` intersection the admit path derives a
//! child's effective set from — sized to every gated syscall the program
//! has a code path to issue, **including capability-gated optional
//! features that degrade gracefully when the intersection strips them**
//! (`plans/CAPABILITY_USE.md` §4.5, CU7). Requesting wide is not a grant
//! (the account ceiling bounds every session process — that intersection
//! is the security boundary), but an *unexercised* request is unaudited
//! surface, so a capability no code path uses stays out. The manifest
//! describes what the code *can* do; the ceiling describes what the user
//! *may* do. The registry rows in `spawn_layout` consume these lists; the
//! unit tests below pin each one, so a manifest change is a reviewed diff,
//! never an accident.
//!
//! The lists are pure data, free of the baked `rxe` fixtures the registry
//! rows carry, so they compile — and their pinning tests run — on the CI
//! host under `cargo test` as well as on each freestanding production
//! build whose registry consumes them, and on no other configuration, so
//! they are never dead code.

use tairix_abi::CapabilityId;

/// The session baseline (`plans/CAPABILITY_USE.md` §4.2) — the ceiling
/// every interactive account is seeded with. Account policy shared with
/// the users-database authors (the image builder's seeded grants, the
/// installer), so its one definition lives beside the account record in
/// `lib/users` and is re-exported here for the manifest-sizing tests
/// below; the per-capability rationale lives on that definition. A
/// program's manifest is sized to its own code paths — the shell's is
/// [`SHELL_MANIFEST`], not this ceiling.
// Consumed only by the exact-set pinning tests on the CI host, which
// verify every session tool's request against this ceiling; a freestanding
// production build has no consumer, so the re-export is test-gated.
#[cfg(test)]
pub use tairix_users::SESSION_BASELINE;

/// The shell's manifest: the console pair for its REPL, `CAP_FS_ACCESS`
/// for `cd`/redirection/completion through the secured VFS,
/// `CAP_PROC_SPAWN` to run programs, and the three `CAP_SYSINFO_*` classes
/// its System Information API reads are gated on. Exactly the capabilities
/// the shell has code paths for — deliberately **not** the account baseline
/// (`tairix_users::SESSION_BASELINE`), which carries the
/// graphical-session class (`CAP_DISPLAY`/`CAP_INPUT_READ`/`CAP_SHM`)
/// the shell never exercises: a manifest is sized to the program's code
/// paths, never to what an account may hold. Nothing else: `wait`,
/// `signal`, `rlimit_get`/`rlimit_set`, and `fs_getcwd` — the rest of
/// what the shell calls — are ungated.
///
/// The `CAP_SYSINFO_*` trio is a manifest sized to the code paths the shell
/// genuinely has, of which there are two: the completion engine's resource-name
/// lister (live interfaces, bonds, interrupt lines, CPUs) and the value-pipe
/// redirection that reads a value-backed reference for a child
/// (`cat < info:mem/physical`, `plans/ALIAS.md` §6.2 — `info:`/`state:`/
/// `stats:` are broker values, so no kernel backing can serve them and the
/// shell must be the reader). `CAP_SYSINFO_KERNEL` covers the
/// kernel-memory queries, `CAP_SYSINFO_GLOBAL` the surface-topology and
/// interface queries, `CAP_SYSINFO_HW` the hardware inventory.
///
/// It grants the shell no reach it lacked. Holding `CAP_PROC_SPAWN` and
/// `CAP_FS_ACCESS` already lets it obtain every one of these facts by
/// spawning `sysinfo`, whose own manifest CU7 audited for exactly these
/// queries and reading its output; what changes is that the read is now
/// direct and attributable to the shell rather than laundered through a
/// child. Each class stays an *optional* request above the baseline: the
/// `manifest ∩ ceiling` intersection strips it for an account whose ceiling
/// does not carry it, `sysinfod` still gates every query on the shell's
/// kernel-attested effective set, and the affected feature degrades — a
/// selector domain is silently skipped, a value redirection is refused
/// naming the capability it needed.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const SHELL_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::CONSOLE_READ,
    CapabilityId::FS_ACCESS,
    CapabilityId::PROC_SPAWN,
    CapabilityId::SYSINFO_GLOBAL,
    CapabilityId::SYSINFO_KERNEL,
    CapabilityId::SYSINFO_HW,
];

/// The login service's manifest: the console pair for its prompt
/// (`stream_read`/`stream_write`/`stream_input_mode` over its inherited
/// per-console streams), `CAP_PROC_SPAWN` plus `CAP_SPAWN_AS_USER` for the
/// one privileged identity transition (starting the authenticated
/// account's shell under that account's kernel-resolved credential and
/// ceiling), `CAP_USERS_READ` to verify offered credentials against the
/// kernel-held user database (`users_db_read`/`users_db_wait`),
/// `CAP_IPC_BIND_PRIVILEGED` to bind its console's reserved elevation
/// rendezvous (the `elevate_endpoint` id the shell's `elevate` builtin
/// calls — reserved ids fail closed against squatters),
/// `CAP_LOG_EMIT` for its structured audit records,
/// `CAP_SYSINFO_KERNEL` so the full-screen view's bottom bar can show the
/// memory figures (a refusal degrades that one figure to a placeholder,
/// never the login), and `CAP_FS_ACCESS` for exactly one read-only probe
/// — whether the desktop-session bundle exists, which decides if the
/// graphical option is offered (`plans/DISPLAY.md` D7d) — and
/// `CAP_SEAT_ADMIN` to say who may take the screen, each session as it is
/// started or resumed (`plans/DISPLAY.md` D14). Credentials still flow only
/// through the gated `users_db_read` syscall, never the filesystem.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const LOGIN_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::CONSOLE_READ,
    CapabilityId::PROC_SPAWN,
    CapabilityId::USERS_READ,
    CapabilityId::SPAWN_AS_USER,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::LOG_EMIT,
    CapabilityId::SYSINFO_KERNEL,
    CapabilityId::FS_ACCESS,
    CapabilityId::SEAT_ADMIN,
];

/// The device-manager service's manifest: `CAP_SYSINFO_HW` for the
/// privileged hardware-tree view (`hw_tree_read`/`hw_tree_wait`),
/// `CAP_DRV_LOAD` for the restricted driver-store `ipc_call` endpoint (the
/// kernel re-checks it at the load gate), `CAP_NET_ADMIN` to hand a bound
/// NIC driver's device channel to the network stack (the `BindDriver`
/// admin call the stack gates on it), `CAP_FS_ACCESS` to read the
/// world-readable machine-wide network policy post-unlock and deliver it
/// to the network stack on its behalf (the stack-wide `net.*` settings
/// and the per-interface `network.conf`, `plans/NETWORK.md` N9b-2 /
/// N9b-3-1; `netstack` itself holds no filesystem capability), and
/// `CAP_LOG_EMIT` for its structured diagnostics. It writes no standard
/// stream (no console pair) and holds no resource capability: the kernel
/// mints a loaded driver's grants from its matched node, never from this
/// caller.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const DEVMGR_MANIFEST: &[CapabilityId] = &[
    CapabilityId::SYSINFO_HW,
    CapabilityId::DRV_LOAD,
    CapabilityId::NET_ADMIN,
    CapabilityId::FS_ACCESS,
    CapabilityId::LOG_EMIT,
];

/// The System Information service's manifest: `CAP_SYSINFO_INTROSPECT`
/// (the privileged, unfiltered global introspection primitive it alone
/// holds and re-scopes per client), `CAP_SYSINFO_HW` for the hardware-tree
/// query (`hw_tree_read`), `CAP_IPC_BIND_PRIVILEGED` to bind the reserved
/// well-known `SYSINFO_ENDPOINT` rendezvous (reserved ids fail closed
/// against squatters serving forged system state), and `CAP_LOG_EMIT` for
/// its structured audit records. Per-query scoping stays in the broker
/// against each caller's kernel-attested origin.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const SYSINFOD_MANIFEST: &[CapabilityId] = &[
    CapabilityId::SYSINFO_INTROSPECT,
    CapabilityId::SYSINFO_HW,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::LOG_EMIT,
];

/// The seat-manager service's manifest (`plans/DISPLAY.md` D3):
/// `CAP_SEAT_ADMIN` — the seat-multiplexing authority, re-checked by the
/// kernel on every `seat_switch` /
/// `seat_revoke` it forwards — `CAP_IPC_BIND_PRIVILEGED` to bind the
/// reserved well-known `SEATMGR_ENDPOINT` rendezvous (reserved ids fail
/// closed against squatters intercepting seat-administration requests),
/// and `CAP_LOG_EMIT` for its structured audit records. It writes no
/// standard stream (no console pair) and reads no filesystem.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const SEATMGR_MANIFEST: &[CapabilityId] = &[
    CapabilityId::SEAT_ADMIN,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::LOG_EMIT,
];

/// The `netstack` network-stack service's manifest (`plans/NETWORK.md` §3):
/// `CAP_NET_RAW` for the NIC frame rings it alone drives (and to call a NIC
/// driver's restricted-sender device channel), `CAP_SHM` to create and
/// grant the shared frame-ring region each channel client owns,
/// `CAP_IPC_BIND_PRIVILEGED` to bind the reserved `NETSTACK_ENDPOINT` and
/// `NETSTACK_SOCKET_ENDPOINT` rendezvous (reserved ids fail closed against
/// squatters serving forged network state), and `CAP_LOG_EMIT` for its
/// structured audit records. It deliberately does **not** request
/// `CAP_NET_ADMIN` — the service *enforces* that capability against its
/// callers; it never holds it. The effective set is this request
/// intersected with the `netstack` account's `NETSTACK_CEILING`, which
/// carries exactly the same four.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const NETSTACK_MANIFEST: &[CapabilityId] = &[
    CapabilityId::NET_RAW,
    CapabilityId::SHM,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::LOG_EMIT,
];

/// The `fontd` font service's manifest (`plans/FONT-SERVICE.md`):
/// `CAP_IPC_BIND_PRIVILEGED` to bind the reserved well-known
/// `FONT_ENDPOINT` rendezvous (reserved ids fail closed against a squatter
/// feeding forged glyph coverage to the compositor), `CAP_FS_ACCESS` for the
/// startup scan of the `/System/Fonts` family manifests and the first-use read
/// of each face through the secured VFS (which still authorises every path
/// per-inode under the service's attested identity, and `/System` is mounted
/// read-only so this reach can never write), and `CAP_LOG_EMIT` for its audit
/// records. It requests no spawn or network authority, and the untrusted
/// TrueType parse runs in this service's own isolated address space, so a
/// malformed face can fault only this sandbox. Drawing text is not a security
/// boundary, so serving glyph coverage needs no capability of its own.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const FONTD_MANIFEST: &[CapabilityId] = &[
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::FS_ACCESS,
    CapabilityId::LOG_EMIT,
];

/// The app-data service's manifest: `CAP_IPC_BIND_PRIVILEGED` to bind the
/// reserved `APPDATA_ENDPOINT` (a squatter that claimed the rendezvous could
/// otherwise serve forged settings to every application on the machine),
/// `CAP_APPDATA_ADMIN` — the per-inode gate the per-app store trees carry, of
/// which this service is the system's only holder — `CAP_FS_ACCESS` for the
/// document reads and writes through the secured VFS (which still authorises
/// every path per-inode under the service's own attested identity), and
/// `CAP_LOG_EMIT` for its audit records.
///
/// It stops there deliberately: no `CAP_FS_CHOWN`, so it can neither seize a
/// user's file nor hand one away; no `CAP_USERS_READ`, because it resolves a
/// home by the owning uid recorded on the volume rather than by reading the
/// credential database, and `users_db_read` would hand it every account's
/// password record; and no spawn or network authority at all. Compromising it
/// yields applications' settings and nothing else.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const CONFD_MANIFEST: &[CapabilityId] = &[
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::APPDATA_ADMIN,
    CapabilityId::FS_ACCESS,
    CapabilityId::LOG_EMIT,
];

/// The `timed` time-synchronisation service's manifest
/// (`plans/TIMESYNC.md` TS-2): `CAP_TIME_SET` — the machine clock, of which
/// this service is the system's only holder — `CAP_NET` for the UDP datagram
/// socket it queries the configured time servers over (and the one the stub
/// resolver looks a server name up with), `CAP_SANDBOX_SPAWN` because every
/// NTP response is decoded in a capability-empty worker rather than in the
/// address space holding `CAP_TIME_SET`, `CAP_FS_ACCESS` to read the
/// boot-time configuration store and rewrite its own last-seen record through
/// the secured VFS (still authorised per-inode under the service's attested
/// identity), and `CAP_LOG_EMIT` for its audit records.
///
/// It stops there deliberately: no `CAP_IPC_BIND_PRIVILEGED` (it serves
/// nothing and is only ever a client), no `CAP_NET_RAW` or `CAP_NET_ADMIN`
/// (reaching a time server is ordinary transport use), no `CAP_PROC_SPAWN` or
/// `CAP_SPAWN_AS_USER` (the sandbox authority admits only a canonical parser
/// child), and no chown or users-database authority. The effective set is
/// this request intersected with the `timed` account's `TIMED_CEILING`, which
/// carries exactly the same five.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const TIMED_MANIFEST: &[CapabilityId] = &[
    CapabilityId::TIME_SET,
    CapabilityId::NET,
    CapabilityId::SANDBOX_SPAWN,
    CapabilityId::FS_ACCESS,
    CapabilityId::LOG_EMIT,
];

/// The `discoveryd` link-local discovery service's manifest
/// (`plans/ZEROCONF.md` Z4): `CAP_NET` for the two multicast DNS datagram
/// sockets — the one principal the stack lets bind the port or address the
/// groups — `CAP_SANDBOX_SPAWN` because every datagram is decoded in a
/// capability-empty worker rather than in the process holding the sockets,
/// `CAP_IPC_BIND_PRIVILEGED` to claim the reserved discovery endpoint a
/// squatter would otherwise answer every program's browse from,
/// `CAP_FS_ACCESS` to read the grant store on the read-only `/System`, and
/// `CAP_LOG_EMIT` for its audit records.
///
/// It stops there: no `CAP_NET_RAW` or `CAP_NET_ADMIN`, no general spawn, and
/// not the `CAP_NET_DISCOVER_ALL` it enforces against its callers. The
/// effective set is this request intersected with the account's
/// `DISCOVERYD_CEILING`, which carries exactly the same five.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const DISCOVERYD_MANIFEST: &[CapabilityId] = &[
    CapabilityId::NET,
    CapabilityId::SANDBOX_SPAWN,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::FS_ACCESS,
    CapabilityId::LOG_EMIT,
];

/// The `audiod` audio service's manifest: `CAP_AUDIO_DEVICE` (the whole
/// authority it has over hardware, and the system's only holder — every
/// audio driver's device-channel endpoint is bound restricted-sender on it,
/// so no other process can command a sound device at all),
/// `CAP_IPC_BIND_PRIVILEGED` to claim the reserved `audio-v1` rendezvous (a
/// squatter there would receive every program's samples and learn their
/// shared-memory grants), `CAP_SHM` for the PCM regions both hops run over —
/// the device ring it creates and grants to a driver, and the client rings it
/// adopts — `CAP_MEM_PIN` so an audio buffer is never paged and never reaches
/// swap, `CAP_SCHED_REALTIME` for the mixing path whose whole job is not to
/// have jitter, and `CAP_LOG_EMIT` for its audit records.
///
/// It deliberately does **not** carry `CAP_AUDIO_CAPTURE`: the service
/// *enforces* that against its callers at stream open and never needs to hold
/// it. It holds no filesystem, network, users-database or spawn authority
/// either, so compromising it yields the speakers, not the machine.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const AUDIOD_MANIFEST: &[CapabilityId] = &[
    CapabilityId::AUDIO_DEVICE,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::SHM,
    CapabilityId::MEM_PIN,
    CapabilityId::SCHED_REALTIME,
    CapabilityId::LOG_EMIT,
];

/// The `ps` tool's manifest: `CAP_CONSOLE_WRITE` for its listing on fd 1
/// and diagnostics on fd 2, `CAP_FS_ACCESS` because its short-help
/// switches read the bundle's own `Help/` tree through the secured VFS
/// (which still authorises every path per-inode under the caller's
/// attested identity), and `CAP_SYSINFO_GLOBAL` because `-e`/`-A` issue
/// the `GLOBAL_PROCESS_LIST` query — an optional feature above the
/// session baseline: armed only when the account ceiling carries the
/// capability (an administrator's intersection keeps it), refused with a
/// stated reason for everyone else while the self-scoped listing still
/// works. Every per-query scope is enforced by `sysinfod` against this
/// process's kernel-attested origin.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const PS_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::FS_ACCESS,
    CapabilityId::SYSINFO_GLOBAL,
];

/// The `sysinfo` tool's manifest: like `ps`, `CAP_CONSOLE_WRITE` for the
/// rendered results on fd 1 plus `CAP_FS_ACCESS` because its short-help
/// switches read the bundle's own `Help/` tree through the secured VFS
/// (which still authorises every path per-inode under the caller's
/// attested identity), plus the three privileged observability requests
/// its query surface exercises — `CAP_SYSINFO_GLOBAL`
/// (`GLOBAL_PROCESS_LIST`), `CAP_SYSINFO_KERNEL` (`KERNEL_MEMORY_STATS`),
/// and `CAP_SYSINFO_HW` (`HARDWARE_TREE`). Each is an optional feature
/// above the session baseline: armed only when the account ceiling
/// carries it (an administrator's intersection keeps all three), refused
/// with a stated reason for everyone else while the ungated queries still
/// work. Per-query authority stays with `sysinfod` and the caller's
/// attested origin.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const SYSINFO_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::FS_ACCESS,
    CapabilityId::SYSINFO_GLOBAL,
    CapabilityId::SYSINFO_KERNEL,
    CapabilityId::SYSINFO_HW,
];

/// The `top` tool's manifest: `CAP_CONSOLE_WRITE` for its full-screen
/// display on fd 1, `CAP_CONSOLE_READ` for raw-mode keystrokes on fd 0
/// (the latter also authorises its `stream_input_mode` raw discipline),
/// `CAP_FS_ACCESS` because its short-help switches read the bundle's own
/// `Help/` tree through the secured VFS (which still authorises every
/// path per-inode under the caller's attested identity), plus the two
/// privileged observability requests its optional features exercise —
/// `CAP_SYSINFO_KERNEL` for the memory summary line
/// (`KERNEL_MEMORY_STATS`, every refresh) and `CAP_SYSINFO_GLOBAL` for
/// the `a` system-wide toggle (`GLOBAL_PROCESS_LIST`). Each is an
/// optional feature above the session baseline: armed only when the
/// account ceiling carries it (an administrator's intersection keeps
/// both), degraded to the stated placeholder/refusal for everyone else
/// while the self-scoped viewer keeps working. The `USER` column's uid →
/// name map comes from the ungated, secret-free user-directory `sysinfo`
/// query, so no further capability is requested; `terminal_size` is
/// ungated and per-query `sysinfo` scope is enforced by `sysinfod`.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const TOP_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::CONSOLE_READ,
    CapabilityId::FS_ACCESS,
    CapabilityId::SYSINFO_GLOBAL,
    CapabilityId::SYSINFO_KERNEL,
];

/// The `sysmon` monitor's manifest: the `top` console/help surface
/// (`CAP_CONSOLE_WRITE` for the full-screen display on fd 1,
/// `CAP_CONSOLE_READ` for raw-mode keystrokes on fd 0 — also authorising
/// its `stream_input_mode` raw discipline — and `CAP_FS_ACCESS` for the
/// short-help read of its own bundle's `Help/` tree through the secured
/// VFS) plus the three privileged features its panels exercise:
/// `CAP_SYSINFO_KERNEL` for the kernel-wide statistics every refresh
/// issues (`KERNEL_MEMORY_STATS`, `MEMORY_PRESSURE`, `RECLAIM_STATS`,
/// `RAMZIP_STATS`, `CPU_LOAD`), `CAP_SYSINFO_GLOBAL` for the all-process
/// census, `CAP_SYSINFO_HW` for the interrupt-lines panel's `IRQ_LIST`
/// (which names which driver task owns each physical interrupt line —
/// cross-principal surface topology, gated like the hardware tree and
/// seat inventory), and `CAP_MEM_PIN` for the startup `mem_pin` that
/// exempts the monitor's own memory from the swap tiers it observes
/// (`plans/STRESSTEST.md` ST4). Each is an optional feature above the
/// session baseline: armed only when the account ceiling carries it (an
/// administrator's intersection keeps them all), degraded to the stated
/// per-panel refusal — or an unpinned title-line notice — for everyone
/// else while the session keeps running.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const SYSMON_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::CONSOLE_READ,
    CapabilityId::FS_ACCESS,
    CapabilityId::SYSINFO_GLOBAL,
    CapabilityId::SYSINFO_KERNEL,
    CapabilityId::SYSINFO_HW,
    CapabilityId::MEM_PIN,
];

/// The `stress` load generator's manifest (`plans/STRESSTEST.md` ST5):
/// `CAP_CONSOLE_WRITE` for the dispatch/summary lines on fd 1 and
/// diagnostics on fd 2, `CAP_FS_ACCESS` because the disk-touching workers
/// write beneath the run's scratch directory (the secured VFS still
/// authorises every path per-inode under the caller's attested identity),
/// `CAP_PROC_SPAWN` because the controller re-enters its own attested
/// binary as the workers through the `@self` token (and starts the
/// installed `sysmon` bundle under `--monitor`), and `CAP_MEM_PIN` for
/// the startup `mem_pin` that keeps the controller responsive under the
/// very pressure it creates. No `CAP_CONSOLE_READ`: the tool reads
/// nothing from fd 0 (`^C` arrives through the audited signal intake).
/// Loading the machine needs no privilege beyond the caller's own
/// resource limits — the limits are the defence.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const STRESS_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::FS_ACCESS,
    CapabilityId::PROC_SPAWN,
    CapabilityId::MEM_PIN,
];

/// The `ls` tool's manifest: `CAP_CONSOLE_WRITE` for the listing on fd 1
/// and diagnostics on fd 2, plus `CAP_FS_ACCESS` because inspecting paths
/// and reading directories *is* the tool's job — the secured VFS still
/// authorises every path per-inode under the caller's attested identity.
/// No `CAP_CONSOLE_READ`: the tool reads nothing from fd 0.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const LS_MANIFEST: &[CapabilityId] = &[CapabilityId::CONSOLE_WRITE, CapabilityId::FS_ACCESS];

/// The `cat` tool's manifest: `CAP_CONSOLE_WRITE` for the concatenated
/// stream on fd 1 and diagnostics on fd 2, `CAP_CONSOLE_READ` because the
/// `-` operand (and the no-operand default) reads standard input on fd 0,
/// `CAP_FS_ACCESS` because reading its file operands *is* the tool's job —
/// the secured VFS still authorises every path per-inode under the caller's
/// attested identity — and the three `CAP_SYSINFO_*` classes because an
/// operand may be an `info:`/`state:`/`stats:` reference, whose value the tool
/// reads through the `sysinfod` broker (a typed value has no kernel backing).
///
/// The trio is an optional request above the session baseline: the
/// intersection strips it for an account whose ceiling lacks it, the broker
/// still gates every query on this process's attested set, and the refused
/// read names the capability it needed while file and stream operands keep
/// working.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const CAT_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::CONSOLE_READ,
    CapabilityId::FS_ACCESS,
    CapabilityId::SYSINFO_GLOBAL,
    CapabilityId::SYSINFO_KERNEL,
    CapabilityId::SYSINFO_HW,
];

/// The `man` help tool's manifest: `CAP_CONSOLE_WRITE` for the rendered
/// page on fd 1 (and diagnostics on fd 2), `CAP_CONSOLE_READ` for the
/// pager's keystrokes on fd 0 (also authorising its `stream_input_mode`
/// raw discipline, as in `top`), `CAP_FS_ACCESS` because reading a
/// bundle's `Help/` documents *is* the tool's job — the secured VFS still
/// authorises every path per-inode under the caller's attested identity —
/// and `CAP_PROC_SPAWN` to re-spawn its own binary as the parser-sandbox
/// render worker (`docs/src/security/sandbox.md`): the foreign document is
/// parsed there, never in `man`'s own process. `CAP_LOG_EMIT` carries that
/// seam's containment record — a worker crashed and was replaced — so the
/// crash is reported rather than refused into an audited denial that hides
/// it.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const MAN_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::CONSOLE_READ,
    CapabilityId::FS_ACCESS,
    CapabilityId::PROC_SPAWN,
    CapabilityId::LOG_EMIT,
];

/// The `clear` tool's manifest: `CAP_CONSOLE_WRITE` for the clear sequence
/// on fd 1 and `CAP_FS_ACCESS` because its short-help switches read the
/// bundle's own `Help/` tree through the secured VFS (which still
/// authorises every path per-inode under the caller's attested identity).
/// No `CAP_CONSOLE_READ`: the tool reads no input and leaves the input
/// discipline alone.
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const CLEAR_MANIFEST: &[CapabilityId] = &[CapabilityId::CONSOLE_WRITE, CapabilityId::FS_ACCESS];

/// The `reset` tool's manifest: `CAP_CONSOLE_WRITE` for the restoration
/// sequence on fd 1, `CAP_CONSOLE_READ` because restoring the cooked input
/// discipline (`stream_input_mode`) belongs to the principal that reads
/// the console, and `CAP_FS_ACCESS` because its short-help switches read
/// the bundle's own `Help/` tree through the secured VFS (which still
/// authorises every path per-inode under the caller's attested identity).
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const RESET_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::CONSOLE_READ,
    CapabilityId::FS_ACCESS,
];

/// The `users` account-administration tool's manifest: the console pair
/// for its interactive prompts (`stream_read`/`stream_write`/
/// `stream_input_mode` over its inherited streams — the secret discipline
/// around passwords) plus
/// `CAP_USER_ADMIN` for the `users_admin` syscall it exists to drive.
/// Deliberately **above** the session baseline: only an account whose
/// ceiling carries `CAP_USER_ADMIN` (an administrator, §4.3 of
/// `plans/CAPABILITY_USE.md`) ends up with a working tool — on any other
/// account the intersection strips the capability and every operation is
/// refused at dispatch. Accounts are edited through the gated syscall and
/// the salt is read through the unprivileged `sys:random` resource, never
/// the filesystem; `CAP_FS_ACCESS` exists solely so the short-help
/// switches can read the bundle's own `Help/` tree through the secured
/// VFS (which still authorises every path per-inode under the caller's
/// attested identity).
#[cfg(any(test, not(all(freestanding, kernel_isa = "aarch64"))))]
pub const USERS_TOOL_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::CONSOLE_READ,
    CapabilityId::USER_ADMIN,
    CapabilityId::FS_ACCESS,
];

/// PID 1 `init`'s manifest: `CAP_CONSOLE_WRITE` for its startup banner
/// (`stream_write`), `CAP_PROC_SPAWN` to launch the boot services and
/// the per-console login supervisors, `CAP_SPAWN_AS_USER` because
/// every service and session it launches is switched onto its own
/// compiled-in service account (`plans/USERS.md` — the startup config
/// names the account, the kernel resolves the credential from the
/// boot-installed identity table), and `CAP_LOG_EMIT` so its service
/// manager can record structured service-lifecycle events (skip, spawn,
/// ready) through the diagnostic sink — the same authority the boot
/// services it launches (`login`, `devmgr`, `sysinfod`) already carry, and
/// `CAP_IPC_BIND_PRIVILEGED` to bind the four reserved service-manager
/// endpoints it serves — well-known ids a squatter could otherwise claim ahead
/// of it; control and enrolment are bound restricted-sender so only a
/// `CAP_SERVICE_CONTROL` holder can call them. `CAP_FS_ACCESS` is held solely
/// for the two enrolment documents: the image's record it obeys, on the
/// read-only `/System` volume its reach there can never write, and the
/// administrator's overrides it writes back on the root volume — both still
/// authorised per-inode under its own attested identity. `CAP_MEM_PIN` keeps
/// its memory resident: a page of PID 1's the compressed tier took would need
/// a frame to come back, and a refused restore would end the system with it.
/// As a system program its manifest is
/// also its ceiling (there is no account row for the system principal),
/// and each child it spawns is bounded by that child's *own* registered
/// manifest intersected with its service account's ceiling, never by
/// this set.
pub const INIT_MANIFEST: &[CapabilityId] = &[
    CapabilityId::CONSOLE_WRITE,
    CapabilityId::PROC_SPAWN,
    CapabilityId::SPAWN_AS_USER,
    CapabilityId::LOG_EMIT,
    CapabilityId::IPC_BIND_PRIVILEGED,
    CapabilityId::FS_ACCESS,
    CapabilityId::MEM_PIN,
];

#[cfg(test)]
mod tests {
    //! Pinning tests: one exact-set assertion per manifest, so widening or
    //! narrowing any program's request is a reviewed test diff, never an
    //! accident — plus the invariant that every session *tool* requests
    //! within the session baseline, so a baseline-only account can run the
    //! whole default toolset.

    use tairix_abi::ProgramKind;
    use tairix_caps::CapabilitySet;

    use super::*;

    /// The exact-set form of `caps`: duplicates collapse, order is
    /// irrelevant, and equality compares all 256 bits.
    fn set(caps: &[CapabilityId]) -> CapabilitySet {
        let mut out = CapabilitySet::empty();
        for cap in caps {
            out.insert(*cap);
        }
        out
    }

    #[test]
    fn shell_manifest_is_pinned() {
        // The shell requests exactly its exercised capabilities; the wider
        // account baseline (which now carries the graphical-session class)
        // is a ceiling, never this program's request.
        assert_eq!(
            set(SHELL_MANIFEST),
            set(&[
                CapabilityId::FS_ACCESS,
                CapabilityId::PROC_SPAWN,
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::CONSOLE_READ,
                CapabilityId::SYSINFO_GLOBAL,
                CapabilityId::SYSINFO_KERNEL,
                CapabilityId::SYSINFO_HW,
            ])
        );
        // Its core REPL — the console pair, spawn, and the filesystem — is
        // within the baseline, so a baseline-only account still gets a
        // fully working shell.
        for cap in [
            CapabilityId::FS_ACCESS,
            CapabilityId::PROC_SPAWN,
            CapabilityId::CONSOLE_WRITE,
            CapabilityId::CONSOLE_READ,
        ] {
            assert!(set(SESSION_BASELINE).contains(cap));
        }
        // The `CAP_SYSINFO_*` trio is deliberately *above* the baseline: an
        // optional, gracefully-degrading read surface (the completion
        // engine's resource-name lister and the value-pipe redirection),
        // armed only for an account whose ceiling carries it. The exact
        // above-baseline set is pinned in
        // `session_tool_requests_above_the_baseline_are_the_audited_set`.
        for cap in [
            CapabilityId::SYSINFO_GLOBAL,
            CapabilityId::SYSINFO_KERNEL,
            CapabilityId::SYSINFO_HW,
        ] {
            assert!(!set(SESSION_BASELINE).contains(cap));
        }
    }

    #[test]
    fn login_manifest_is_pinned() {
        assert_eq!(
            set(LOGIN_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::CONSOLE_READ,
                CapabilityId::PROC_SPAWN,
                CapabilityId::USERS_READ,
                CapabilityId::SPAWN_AS_USER,
                CapabilityId::IPC_BIND_PRIVILEGED,
                CapabilityId::LOG_EMIT,
                CapabilityId::SYSINFO_KERNEL,
                CapabilityId::FS_ACCESS,
                CapabilityId::SEAT_ADMIN,
            ])
        );
    }

    #[test]
    fn devmgr_manifest_is_pinned() {
        assert_eq!(
            set(DEVMGR_MANIFEST),
            set(&[
                CapabilityId::SYSINFO_HW,
                CapabilityId::DRV_LOAD,
                CapabilityId::NET_ADMIN,
                CapabilityId::FS_ACCESS,
                CapabilityId::LOG_EMIT,
            ])
        );
    }

    #[test]
    fn sysinfod_manifest_is_pinned() {
        assert_eq!(
            set(SYSINFOD_MANIFEST),
            set(&[
                CapabilityId::SYSINFO_INTROSPECT,
                CapabilityId::SYSINFO_HW,
                CapabilityId::IPC_BIND_PRIVILEGED,
                CapabilityId::LOG_EMIT,
            ])
        );
    }

    #[test]
    fn seatmgr_manifest_is_pinned() {
        assert_eq!(
            set(SEATMGR_MANIFEST),
            set(&[
                CapabilityId::SEAT_ADMIN,
                CapabilityId::IPC_BIND_PRIVILEGED,
                CapabilityId::LOG_EMIT,
            ])
        );
    }

    #[test]
    fn netstack_manifest_is_pinned() {
        assert_eq!(
            set(NETSTACK_MANIFEST),
            set(&[
                CapabilityId::NET_RAW,
                CapabilityId::SHM,
                CapabilityId::IPC_BIND_PRIVILEGED,
                CapabilityId::LOG_EMIT,
            ])
        );
    }

    #[test]
    fn confd_manifest_is_pinned() {
        assert_eq!(
            set(CONFD_MANIFEST),
            set(&[
                CapabilityId::IPC_BIND_PRIVILEGED,
                CapabilityId::APPDATA_ADMIN,
                CapabilityId::FS_ACCESS,
                CapabilityId::LOG_EMIT,
            ]),
        );
        // The service account's ceiling and the bundle's request are separate
        // by design — the intersection is the security boundary — but for a
        // service whose account exists only to run it they must coincide, or
        // the intersection would silently strip an authority the code needs.
        assert_eq!(set(CONFD_MANIFEST), set(tairix_users::CONFD_CEILING));
        // It must hold none of the authority that would make a compromise
        // reach past applications' settings.
        for denied in [
            CapabilityId::USERS_READ,
            CapabilityId::FS_CHOWN,
            CapabilityId::PROC_SPAWN,
            CapabilityId::SPAWN_AS_USER,
            CapabilityId::NET,
        ] {
            assert!(!CONFD_MANIFEST.contains(&denied), "{denied:?}");
        }
    }

    #[test]
    fn timed_manifest_is_pinned() {
        assert_eq!(
            set(TIMED_MANIFEST),
            set(&[
                CapabilityId::TIME_SET,
                CapabilityId::NET,
                CapabilityId::SANDBOX_SPAWN,
                CapabilityId::FS_ACCESS,
                CapabilityId::LOG_EMIT,
            ]),
        );
        // The account exists only to run this service, so its ceiling and the
        // bundle's request must coincide or the intersection would silently
        // strip an authority the code needs.
        assert_eq!(set(TIMED_MANIFEST), set(tairix_users::TIMED_CEILING));
        // The audio service's account exists only to run it, so its ceiling
        // and the bundle's request must coincide.
        assert_eq!(set(AUDIOD_MANIFEST), set(tairix_users::AUDIOD_CEILING));
        // It enforces the capture capability against its callers; holding it
        // would let a compromise record the room.
        for denied in [
            CapabilityId::AUDIO_CAPTURE,
            CapabilityId::FS_ACCESS,
            CapabilityId::NET,
            CapabilityId::PROC_SPAWN,
            CapabilityId::SPAWN_AS_USER,
            CapabilityId::USERS_READ,
        ] {
            assert!(!AUDIOD_MANIFEST.contains(&denied), "{denied:?}");
        }
        // The clock is the whole authority. It must hold nothing that would
        // let a compromise reach further — and in particular no general spawn
        // authority, because the only child it may start is the canonical
        // parser worker that keeps the packet decode out of this process.
        for denied in [
            CapabilityId::IPC_BIND_PRIVILEGED,
            CapabilityId::NET_RAW,
            CapabilityId::NET_ADMIN,
            CapabilityId::PROC_SPAWN,
            CapabilityId::SPAWN_AS_USER,
            CapabilityId::FS_CHOWN,
            CapabilityId::USERS_READ,
        ] {
            assert!(!TIMED_MANIFEST.contains(&denied), "{denied:?}");
        }
        // Nothing else in the system holds the clock.
        for other in [
            CONFD_MANIFEST,
            DEVMGR_MANIFEST,
            NETSTACK_MANIFEST,
            SEATMGR_MANIFEST,
            SYSINFOD_MANIFEST,
            FONTD_MANIFEST,
        ] {
            assert!(
                !other.contains(&CapabilityId::TIME_SET),
                "only `timed` may hold CAP_TIME_SET"
            );
        }
    }

    #[test]
    fn discoveryd_manifest_is_pinned() {
        // The account exists only to run this service, so its ceiling and the
        // bundle's request must coincide.
        assert_eq!(
            set(DISCOVERYD_MANIFEST),
            set(tairix_users::DISCOVERYD_CEILING)
        );
        // It enforces the whole-segment grant against its callers; holding
        // it, or any wider network authority, would let a compromise do what
        // it refuses them.
        for denied in [
            CapabilityId::NET_DISCOVER_ALL,
            CapabilityId::NET_RAW,
            CapabilityId::NET_ADMIN,
            CapabilityId::PROC_SPAWN,
            CapabilityId::SPAWN_AS_USER,
            CapabilityId::USERS_READ,
        ] {
            assert!(!DISCOVERYD_MANIFEST.contains(&denied), "{denied:?}");
        }
    }

    #[test]
    fn fontd_manifest_is_pinned() {
        assert_eq!(
            set(FONTD_MANIFEST),
            set(&[
                CapabilityId::IPC_BIND_PRIVILEGED,
                CapabilityId::FS_ACCESS,
                CapabilityId::LOG_EMIT,
            ])
        );
    }

    #[test]
    fn greeter_manifest_is_pinned() {
        assert_eq!(
            set(GREETER_REQUEST),
            set(&[
                CapabilityId::DISPLAY,
                CapabilityId::INPUT_READ,
                CapabilityId::SHM,
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::LOG_EMIT,
            ])
        );
    }

    /// The login screen may draw and read one seat and nothing more: it
    /// holds no credential store, reads no file, starts no process of any
    /// kind, and serves nothing, so compromising it yields a screen rather
    /// than an account.
    #[test]
    fn the_greeter_can_neither_read_a_credential_nor_start_a_session() {
        let greeter = set(GREETER_REQUEST);
        for withheld in [
            CapabilityId::USERS_READ,
            CapabilityId::FS_ACCESS,
            CapabilityId::SPAWN_AS_USER,
            CapabilityId::PROC_SPAWN,
            CapabilityId::SANDBOX_SPAWN,
            CapabilityId::IPC_BIND_PRIVILEGED,
        ] {
            assert!(!greeter.contains(withheld), "{withheld:?} must stay off");
        }
        // The authority it calls holds exactly the two it must not.
        let login = set(LOGIN_MANIFEST);
        assert!(login.contains(CapabilityId::USERS_READ));
        assert!(login.contains(CapabilityId::SPAWN_AS_USER));
    }

    #[test]
    fn ps_manifest_is_pinned() {
        assert_eq!(
            set(PS_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::FS_ACCESS,
                CapabilityId::SYSINFO_GLOBAL,
            ])
        );
    }

    #[test]
    fn sysinfo_manifest_is_pinned() {
        assert_eq!(
            set(SYSINFO_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::FS_ACCESS,
                CapabilityId::SYSINFO_GLOBAL,
                CapabilityId::SYSINFO_KERNEL,
                CapabilityId::SYSINFO_HW,
            ])
        );
    }

    #[test]
    fn top_manifest_is_pinned() {
        assert_eq!(
            set(TOP_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::CONSOLE_READ,
                CapabilityId::FS_ACCESS,
                CapabilityId::SYSINFO_GLOBAL,
                CapabilityId::SYSINFO_KERNEL,
            ])
        );
    }

    #[test]
    fn sysmon_manifest_is_pinned() {
        assert_eq!(
            set(SYSMON_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::CONSOLE_READ,
                CapabilityId::FS_ACCESS,
                CapabilityId::SYSINFO_GLOBAL,
                CapabilityId::SYSINFO_KERNEL,
                CapabilityId::SYSINFO_HW,
                CapabilityId::MEM_PIN,
            ])
        );
    }

    #[test]
    fn stress_manifest_is_pinned() {
        assert_eq!(
            set(STRESS_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::FS_ACCESS,
                CapabilityId::PROC_SPAWN,
                CapabilityId::MEM_PIN,
            ])
        );
    }

    #[test]
    fn ls_manifest_is_pinned() {
        assert_eq!(
            set(LS_MANIFEST),
            set(&[CapabilityId::CONSOLE_WRITE, CapabilityId::FS_ACCESS])
        );
    }

    #[test]
    fn cat_manifest_is_pinned() {
        assert_eq!(
            set(CAT_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::CONSOLE_READ,
                CapabilityId::FS_ACCESS,
                CapabilityId::SYSINFO_GLOBAL,
                CapabilityId::SYSINFO_KERNEL,
                CapabilityId::SYSINFO_HW,
            ])
        );
    }

    #[test]
    fn clear_manifest_is_pinned() {
        assert_eq!(
            set(CLEAR_MANIFEST),
            set(&[CapabilityId::CONSOLE_WRITE, CapabilityId::FS_ACCESS])
        );
    }

    #[test]
    fn reset_manifest_is_pinned() {
        assert_eq!(
            set(RESET_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::CONSOLE_READ,
                CapabilityId::FS_ACCESS,
            ])
        );
    }

    #[test]
    fn man_manifest_is_pinned() {
        assert_eq!(
            set(MAN_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::CONSOLE_READ,
                CapabilityId::FS_ACCESS,
                CapabilityId::PROC_SPAWN,
                CapabilityId::LOG_EMIT,
            ])
        );
    }

    #[test]
    fn users_tool_manifest_is_pinned() {
        assert_eq!(
            set(USERS_TOOL_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::CONSOLE_READ,
                CapabilityId::USER_ADMIN,
                CapabilityId::FS_ACCESS,
            ])
        );
    }

    #[test]
    fn init_manifest_is_pinned() {
        assert_eq!(
            set(INIT_MANIFEST),
            set(&[
                CapabilityId::CONSOLE_WRITE,
                CapabilityId::PROC_SPAWN,
                CapabilityId::SPAWN_AS_USER,
                CapabilityId::LOG_EMIT,
                CapabilityId::IPC_BIND_PRIVILEGED,
                CapabilityId::FS_ACCESS,
                CapabilityId::MEM_PIN,
            ])
        );
    }

    /// Every capability a session tool requests is either in the session
    /// baseline (its core function, so a baseline-only account can run
    /// the whole default toolset usefully) or in the administrator
    /// ceiling (an optional, gracefully-degrading feature that arms only
    /// for an entitled account's intersection). A session tool never
    /// requests a service- or driver-class capability: those belong to
    /// the specific system program whose manifest requests them.
    #[test]
    fn session_tool_requests_stay_within_the_administrator_ceiling() {
        let ceiling = tairix_users::administrator_ceiling();
        for manifest in [
            CAT_MANIFEST,
            CLEAR_MANIFEST,
            DESKTOP_SESSION_REQUEST,
            LS_MANIFEST,
            MAN_MANIFEST,
            PS_MANIFEST,
            RESET_MANIFEST,
            SHELL_MANIFEST,
            SYSINFO_MANIFEST,
            SYSMON_MANIFEST,
            TOP_MANIFEST,
        ] {
            for cap in manifest {
                assert!(ceiling.contains(*cap), "{cap:?} exceeds the admin ceiling");
            }
        }
    }

    /// The exact above-baseline subset of every session tool's request —
    /// each entry names an optional, capability-gated feature that
    /// degrades gracefully when a non-administrator's intersection strips
    /// it (the tool still performs its core function within the
    /// baseline). Widening any tool above the baseline is a reviewed diff
    /// here, never an accident; a tool absent from this list requests
    /// nothing above the baseline.
    #[test]
    fn session_tool_requests_above_the_baseline_are_the_audited_set() {
        let baseline = set(SESSION_BASELINE);
        let above = |manifest: &[CapabilityId]| {
            let mut out = CapabilitySet::empty();
            for cap in manifest {
                if !baseline.contains(*cap) {
                    out.insert(*cap);
                }
            }
            out
        };
        // ps: `-e`/`-A` list every process.
        assert_eq!(above(PS_MANIFEST), set(&[CapabilityId::SYSINFO_GLOBAL]));
        // top: the memory summary line and the `a` system-wide toggle.
        assert_eq!(
            above(TOP_MANIFEST),
            set(&[CapabilityId::SYSINFO_GLOBAL, CapabilityId::SYSINFO_KERNEL])
        );
        // sysmon: the kernel-wide statistics panels, the all-process
        // census, the interrupt-lines panel, and the startup self-pin.
        assert_eq!(
            above(SYSMON_MANIFEST),
            set(&[
                CapabilityId::SYSINFO_GLOBAL,
                CapabilityId::SYSINFO_KERNEL,
                CapabilityId::SYSINFO_HW,
                CapabilityId::MEM_PIN,
            ])
        );
        // sysinfo: the global process, kernel-memory, and hardware-tree
        // queries of its reporting surface.
        assert_eq!(
            above(SYSINFO_MANIFEST),
            set(&[
                CapabilityId::SYSINFO_GLOBAL,
                CapabilityId::SYSINFO_KERNEL,
                CapabilityId::SYSINFO_HW,
            ])
        );
        // elsh: the completion engine's resource-name lister (live
        // interfaces, bonds, interrupt lines, CPUs) and the value-pipe
        // redirection that reads a value-backed reference for a child
        // (`cat < info:mem/physical`). Both degrade: a selector domain is
        // silently skipped and a value redirection is refused naming the
        // capability it needed, while the whole baseline REPL keeps working.
        // The trio adds no reach the shell lacked — `CAP_PROC_SPAWN` already
        // let it read these facts out of a spawned `sysinfo` — it makes the
        // read direct and attributable instead.
        assert_eq!(
            above(SHELL_MANIFEST),
            set(&[
                CapabilityId::SYSINFO_GLOBAL,
                CapabilityId::SYSINFO_KERNEL,
                CapabilityId::SYSINFO_HW,
            ])
        );
        // cat: an `info:`/`state:`/`stats:` operand, whose value it reads
        // through the broker because no kernel backing can serve one. Every
        // file and stream operand still works when the intersection strips
        // the trio.
        assert_eq!(
            above(CAT_MANIFEST),
            set(&[
                CapabilityId::SYSINFO_GLOBAL,
                CapabilityId::SYSINFO_KERNEL,
                CapabilityId::SYSINFO_HW,
            ])
        );
        // Every other session tool — including the desktop session, whose
        // whole graphical class is baseline (CU6) — requests nothing above
        // the baseline.
        for manifest in [
            CLEAR_MANIFEST,
            DESKTOP_SESSION_REQUEST,
            LS_MANIFEST,
            MAN_MANIFEST,
            RESET_MANIFEST,
        ] {
            assert_eq!(above(manifest), CapabilitySet::empty());
        }
    }

    /// The store-only account-administration tools' expected request:
    /// console write for their output, the administrative gate the
    /// `users_admin` syscall demands, and the filesystem gate their
    /// short-help read needs. No console-read: they never prompt
    /// (`passwd`, which does, is pinned to the users tool's console pair
    /// instead). They
    /// ship purely as discovered on-disk bundles — the boot floor never
    /// grows — so no `spawn_layout` row or manifest constant exists for
    /// them and their `AppInfo.toml` is pinned here directly.
    const ADMIN_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::USER_ADMIN,
        CapabilityId::FS_ACCESS,
    ];

    /// The account-administration tools request the administrative gate,
    /// their console reach, and the filesystem gate their short-help read
    /// needs — nothing else — and every capability each requests is within
    /// the administrator ceiling, so an administrator's intersection loses
    /// nothing.
    #[test]
    fn admin_tool_requests_are_within_the_administrator_ceiling() {
        let ceiling = tairix_users::administrator_ceiling();
        for manifest in [USERS_TOOL_MANIFEST, ADMIN_TOOL_REQUEST] {
            for cap in manifest {
                assert!(ceiling.contains(*cap), "{cap:?} exceeds the admin ceiling");
            }
        }
    }

    // The store-only file tools' expected request: the console pair for
    // their prompts/diagnostics plus filesystem reach, which *is* their
    // job. They ship purely as discovered on-disk bundles — the boot
    // floor never grows — so no `spawn_layout` row or manifest constant
    // exists for them and their `AppInfo.toml` is pinned here directly.
    const FILE_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::CONSOLE_READ,
        CapabilityId::FS_ACCESS,
    ];

    // A file tool that additionally re-spawns its own binary as its
    // parser-sandbox worker (fstree's disassembly viewer decodes
    // every container and instruction window there, never in-process):
    // the file-tool request plus `CAP_PROC_SPAWN`, and `CAP_LOG_EMIT` so
    // the seam's containment record — a worker crashed and was replaced —
    // reaches the log instead of being refused into an audited denial that
    // hides the crash.
    // `flock`'s expected request: console write for its short help and
    // diagnostics, filesystem reach to open and lock the file, and
    // `CAP_PROC_SPAWN` to run the command while the lock is held — which
    // *is* its job. It never prompts, so it asks for no console read.
    const LOCK_RUNNER_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::PROC_SPAWN,
    ];

    const SANDBOXED_FILE_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::CONSOLE_READ,
        CapabilityId::FS_ACCESS,
        CapabilityId::PROC_SPAWN,
        CapabilityId::LOG_EMIT,
    ];

    // The store-only pure text tools' expected request: console write
    // for their output and the filesystem gate their short-help read
    // needs — they touch no operand path and never prompt. They ship
    // purely as discovered on-disk bundles — the boot floor never
    // grows — so no `spawn_layout` row or manifest constant exists for
    // them and their `AppInfo.toml` is pinned here directly.
    const PURE_TOOL_REQUEST: &[CapabilityId] =
        &[CapabilityId::CONSOLE_WRITE, CapabilityId::FS_ACCESS];

    // `chown` gives a node to another account, or to a group its caller is
    // not in, only under CAP_FS_CHOWN; without it a caller still gives a node
    // it owns to one of its own groups.
    const CHOWN_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::FS_CHOWN,
    ];

    // `configure` reads its own Help/ (CAP_FS_ACCESS), asks the settings
    // service to change a document and to read the closed network one
    // (CAP_SETTINGS_WRITE), and hands a
    // changed `net.*` key or interface to the *running* network stack over
    // its admin endpoint (CAP_NET_ADMIN), since a saved change alone takes
    // effect at the next boot. A caller whose ceiling withholds the last
    // still saves the setting and is told the running stack did not take it.
    const CONFIGURE_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::SETTINGS_WRITE,
        CapabilityId::NET_ADMIN,
    ];

    // The desktop session component (plans/DISPLAY.md D7c,
    // plans/APPWIN.md AW3/AW5), started by a graphical login: the
    // boot seat's revocable lease (CAP_DISPLAY), the owner-gated seat
    // input drains (CAP_INPUT_READ), the zero-copy frame regions it
    // creates for the display service and maps from each served app
    // window (CAP_SHM), the taskbar's launchers and program-library
    // popup (CAP_PROC_SPAWN), the trusted file picker and the catalog
    // stores (CAP_FS_ACCESS — the session lists directories, reads the
    // program-library documents, and opens the user's chosen file under
    // its own identity, then delegates that one file one-shot over
    // fd_grant; plans/CAPABILITY_USE.md CU6), the command surface
    // (CAP_CONSOLE_WRITE — the short help on stdout and the fail-loud
    // teardown reasons on stderr), and its diagnostic voice
    // (CAP_LOG_EMIT — the cache ledgers and the one-shot record marking
    // the desktop fully revealed on screen; a framebuffer session's fd 2
    // is the video console, so a diagnostic written there would paint
    // over the very screen it describes). Binding the seat-scoped window
    // rendezvous needs no capability: the kernel authorises it by the
    // session's live seat lease. It ships purely as a discovered
    // on-disk bundle — the boot floor never grows — so no
    // `spawn_layout` row or manifest constant exists for it and its
    // `AppInfo.toml` is pinned here directly.
    const DESKTOP_SESSION_REQUEST: &[CapabilityId] = &[
        CapabilityId::DISPLAY,
        CapabilityId::INPUT_READ,
        CapabilityId::SHM,
        CapabilityId::PROC_SPAWN,
        CapabilityId::FS_ACCESS,
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::LOG_EMIT,
    ];

    // The RAID array administration tool `mdadm` (plans/FIX-IO.md IO6f):
    // the pure-tool request, plus `CAP_SYSINFO_HW` for the array and
    // member reads (the composer gates its own read at the bar the
    // hardware tree is read under, so a caller cannot side-step the
    // System Information query by asking it directly), plus
    // `CAP_STORAGE_ADMIN` for the create/add/remove/stop mutations, which
    // overwrite disks and change what a mounted filesystem is made of.
    // The composer attests the caller kernel-side and refuses without the
    // capability; the tool only reports that refusal. Not an embedded
    // spawn-floor program, so the list lives only in this pin.
    const RAID_ADMIN_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::SYSINFO_HW,
        CapabilityId::STORAGE_ADMIN,
    ];

    // The service-control tool `servicectl` (plans/NEW-SERVICEMANAGER.md
    // SVC-8): the console write for its outcome line, `CAP_FS_ACCESS` so the
    // short-help switches can read the bundle's own Help/ tree, and
    // `CAP_SERVICE_CONTROL`, which is what lets the kernel admit its call to
    // the manager's restricted-sender control endpoint at all. Deliberately
    // above the session baseline: on an account whose ceiling lacks it the
    // intersection strips the capability and the kernel refuses the call, so
    // the tool cannot even reach the manager to be told no. Not an embedded
    // spawn-floor program, so the list lives only in this pin.
    const SERVICECTL_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::SERVICE_CONTROL,
        CapabilityId::FS_ACCESS,
    ];

    // `blendcheck` (plans/GPU.md GD3) holds the seat while its pattern is up:
    // the graphical class, plus its report and its own Help/ documents.
    const BLENDCHECK_REQUEST: &[CapabilityId] = &[
        CapabilityId::DISPLAY,
        CapabilityId::INPUT_READ,
        CapabilityId::SHM,
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
    ];

    // `gpucheck` (plans/GPU.md GP11.2, GP8) runs work on each served GPU:
    // the device channel, the region its bytes cross, its report, its own
    // Help/ documents and the kernel file `--shader` names, the sandboxed
    // worker a WGSL kernel is compiled in, and that worker's replacement
    // recorded.
    const GPUCHECK_REQUEST: &[CapabilityId] = &[
        CapabilityId::GPU,
        CapabilityId::SHM,
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::SANDBOX_SPAWN,
        CapabilityId::LOG_EMIT,
    ];

    // The device-inventory listing tools `lspci` and `lsusb`
    // (plans/DEVICES.md DEVICE1): the pure-tool request plus
    // `CAP_SYSINFO_HW` for the `HARDWARE_TREE` query they render. Not
    // embedded spawn-floor programs, so the list lives only in this pin.
    const HW_LIST_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::SYSINFO_HW,
    ];

    // The windowed file browser `files` (plans/APPWIN.md AW3): console
    // write for its fail-loud diagnostics, filesystem reach for the
    // listings it browses, CAP_SHM to create and grant the zero-copy
    // window frame region the desktop session maps, and CAP_PROC_SPAWN
    // to launch an activated <Name>.app bundle through the ordinary
    // signed app-load gate (plans/NEW-FILEMANAGER.md FM6b — double-click
    // / Enter on a bundle spawns its own Run, never a private path), and
    // CAP_NET, which the discovery service admits its Network view's browse
    // against (plans/ZEROCONF.md Z9). Not an embedded spawn-floor program,
    // so the list lives only in this pin.
    const FILES_BROWSER_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::SHM,
        CapabilityId::PROC_SPAWN,
        CapabilityId::LOG_EMIT,
        CapabilityId::NET,
    ];

    // The windowed terminal `terminal` (plans/APPWIN.md AW4,
    // plans/GUI-TERMINAL.md): console write for its fail-loud diagnostics,
    // CAP_PROC_SPAWN to host the user's shell as its own child over a pty,
    // and CAP_SHM to create and grant the zero-copy window frame region the
    // desktop session maps. Its profile lives in the app-data store, so it
    // holds no filesystem authority. Not an embedded spawn-floor program, so
    // the list lives only in this pin.
    const TERMINAL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::PROC_SPAWN,
        CapabilityId::SHM,
    ];

    // A windowed application that parses what it shows — the viewer `view`
    // (plans/VIEW.md), the editor `TextEdit` (plans/TEXTEDIT.md), the painter
    // `Paint` (plans/PAINT.md), the vector editor `Draw` (plans/DRAW.md), the
    // micro emulator `OpenMicro` (plans/BEEB.md), whose machines are that parser:
    // console write for its fail-loud diagnostics,
    // `CAP_SHM` for the zero-copy window frame region and the pipe pair its
    // parser is reached over, and `CAP_SANDBOX_SPAWN` to re-enter its own
    // binary as that capability-empty parser, the only kind of child it
    // admits — a document is untrusted input and is never parsed in the
    // application's own address space — and `CAP_LOG_EMIT` to record that
    // parser being replaced after a crash. Deliberately NO filesystem
    // capability: every document arrives as a descriptor handed over at spawn
    // or a one-shot fd_grant the session's trusted picker delegated. Not
    // embedded spawn-floor programs, so the list lives only in this pin.
    const SANDBOXED_DOCUMENT_APP_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::LOG_EMIT,
        CapabilityId::SANDBOX_SPAWN,
        CapabilityId::SHM,
    ];

    // PCEmulator (`plans/PCEMU.md`): a sandboxed document app that also
    // installs the code its compiler sandbox translates.
    const PCEMULATOR_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::JIT_MAP_EXEC,
        CapabilityId::LOG_EMIT,
        CapabilityId::SANDBOX_SPAWN,
        CapabilityId::SHM,
    ];

    // The Date & Time dialog `datetime` (plans/TIMEZONES.md TZ6): console
    // write for its fail-loud diagnostics, `CAP_SHM` to create and grant the
    // zero-copy window frame region the desktop session maps, `CAP_TIME_SET`
    // to set the wall clock and the clock chip, `CAP_SETTINGS_WRITE` to ask
    // the settings service to change network time and the machine's zone,
    // and `CAP_FS_ACCESS` to read the machine configuration and what the time
    // service last did. The kernel and the service re-check each, and an
    // account whose ceiling strips one runs the dialog with that change
    // refused, which it states. Not an embedded spawn-floor program, so the
    // list lives only in this pin.
    const DATETIME_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::SHM,
        CapabilityId::TIME_SET,
        CapabilityId::SETTINGS_WRITE,
        CapabilityId::FS_ACCESS,
    ];

    // The volume tools `unmount` (plans/DEVICES.md D4b) and `label`: the
    // pure-tool request plus `CAP_FS_MOUNT`, which the kernel's
    // `volume_detach` and `volume_retitle` paths re-check, auditing every
    // decision. Not embedded spawn-floor programs, so the list lives only in
    // this pin.
    const VOLUME_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::FS_MOUNT,
    ];

    // `mount` (plans/DISK-IMAGES.md DI6, plans/SMB.md SMB10): the volume
    // tools' request, `CAP_FS_MOUNT` being what `volume_replay` and a shared
    // share's attach ask, plus `CAP_NET`, what the network-share service
    // admits a caller by, and `CAP_CONSOLE_READ` for a share's password read
    // with the console's echo off.
    const MOUNT_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::CONSOLE_READ,
        CapabilityId::FS_ACCESS,
        CapabilityId::NET,
        CapabilityId::FS_MOUNT,
    ];

    // `smbtree` (plans/SMB.md SMB10): `CAP_NET`, what the discovery and
    // network-share services admit a caller by, and `CAP_CONSOLE_READ` for a
    // password read with the console's echo off, beside the pure-tool
    // request.
    const SMBTREE_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::CONSOLE_READ,
        CapabilityId::FS_ACCESS,
        CapabilityId::NET,
    ];

    // The socket-listing tool `ss` (plans/NETWORK.md N8b-2): console write
    // for its output/diagnostics, filesystem access to read its own bundle
    // Help/ payload, `CAP_NET` for the UDP socket the `-r` reverse lookups
    // use (a run without `-r` opens none), and `CAP_SYSINFO_GLOBAL` for the
    // system-wide `NET_SOCKETS` query the listing renders (the socket table
    // names every principal's sockets, so it is privileged and audited). Not
    // an embedded spawn-floor program, so the list lives only in this pin.
    const SS_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::NET,
        CapabilityId::SYSINFO_GLOBAL,
    ];

    // The echo-probing tools, `ping` and `traceroute`: console write for
    // their output, filesystem access for their own bundle Help/ payload, and
    // `CAP_NET` + `CAP_NET_RAW` for the ICMP/ICMPv6 echo socket they probe
    // with (the stack re-checks both and audits the open).
    const ECHO_PROBE_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::NET,
        CapabilityId::NET_RAW,
    ];

    // The `play` sound player (plans/SOUND.md SND10): console write for its
    // output, diagnostics and full-screen interface, console read for the
    // raw keystrokes and the foreground it follows, filesystem access for
    // the files it is named and its own Help/, `CAP_SANDBOX_SPAWN` to
    // re-enter its own binary as the capability-empty decoder, `CAP_SHM` for
    // the stream's ring, and `CAP_LOG_EMIT` to record a decoder replaced
    // after it failed. Playback asks for nothing more: the audio service
    // authorises the stream against the caller's seat. Not an embedded
    // spawn-floor program, so the list lives only in this pin.
    const PLAY_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::CONSOLE_READ,
        CapabilityId::FS_ACCESS,
        CapabilityId::SANDBOX_SPAWN,
        CapabilityId::SHM,
        CapabilityId::LOG_EMIT,
    ];

    // `audioctl` (plans/SOUND.md SND15): CAP_SYSINFO_GLOBAL is for `streams
    // --all` alone; a device control asks for nothing, being admitted by room.
    const AUDIOCTL_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::SYSINFO_GLOBAL,
    ];

    // The `host` DNS-lookup tool (plans/DNS.md DNS3): console write for its
    // answers and diagnostics, filesystem access for its own Help/ documents,
    // and CAP_NET for the ordinary UDP socket the stub resolver queries the
    // recursive DNS servers with (the stack re-checks it and audits the open).
    // The active-server set is read through the ungated NET_RESOLVER_SERVERS
    // query, so no CAP_SYSINFO_* is requested. Not an embedded spawn-floor
    // program, so the list lives only in this pin.
    const HOST_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::NET,
    ];

    // The `dns-sd` link-local discovery diagnostic (plans/ZEROCONF.md Z4):
    // console write for its listing, filesystem access for its own Help/
    // documents, CAP_NET — the authority every discovery session needs — and
    // CAP_NET_DISCOVER_ALL, which is what lets it browse every type and
    // enumerate the types themselves. The last is administrative, so only an
    // administrator's intersection keeps it; everyone else's dns-sd is
    // refused a browse with the reason stated. Not an embedded spawn-floor
    // program, so the list lives only in this pin.
    const DNS_SD_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::NET,
        CapabilityId::NET_DISCOVER_ALL,
    ];

    // The `telnet` NVT client (plans/TELNET.md): console write for the remote
    // host's output and its own diagnostics, console *read* for the raw-mode
    // keystrokes it relays (which also authorises its input-mode switch),
    // filesystem access for its own Help/ documents, and CAP_NET for the TCP
    // stream socket the session runs over plus the UDP socket the stub
    // resolver looks a host name up with (the stack re-checks it and audits
    // the open). Reaching a remote host is ordinary transport use, so neither
    // CAP_NET_RAW nor CAP_NET_BIND_PRIVILEGED: connecting *to* a well-known
    // port is unprivileged, and `-b` binds an ephemeral local port. Not an
    // embedded spawn-floor program, so the list lives only in this pin.
    const TELNET_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::CONSOLE_READ,
        CapabilityId::FS_ACCESS,
        CapabilityId::NET,
    ];

    // A self-contained windowed application's expected request: console write
    // for its fail-loud stderr diagnostics, and `CAP_SHM` for the zero-copy
    // window frame region it creates and grants to the desktop session. It
    // reads no filesystem and spawns nothing, so it asks for nothing else — the
    // graphical counterpart of `PURE_TOOL_REQUEST`. An application that grows a
    // need beyond this earns a request of its own rather than widening this
    // one. They ship purely as discovered on-disk bundles, so no `spawn_layout`
    // row or manifest constant exists for them.
    const WINDOWED_APP_REQUEST: &[CapabilityId] = &[CapabilityId::CONSOLE_WRITE, CapabilityId::SHM];

    // The Settings application: the windowed pair, and its records — the
    // witness a pane settled under, which the desktop vertical waits for.
    const SETTINGS_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::SHM,
        CapabilityId::LOG_EMIT,
    ];

    // The screen recorder (plans/CAPTURE.md CP8): its frame slots, the sound
    // it may hear, and the log every refusal goes to.
    const RECORDER_REQUEST: &[CapabilityId] = &[
        CapabilityId::SHM,
        CapabilityId::AUDIO_CAPTURE,
        CapabilityId::LOG_EMIT,
    ];

    // The network map `netmap` (plans/NETMAP.md): the windowed application's
    // pair, plus `CAP_FS_ACCESS` to read the table of hardware makers its
    // bundle ships in `Resources/`, `CAP_SYSINFO_GLOBAL` for the interface
    // state and routing table, `CAP_SYSINFO_HW` for interface and neighbour
    // hardware addresses, `CAP_NET` for the reverse DNS that names hosts and
    // the reachability probe's TCP connects, `CAP_NET_DISCOVER_ALL` to
    // enumerate and browse every advertised service type, `CAP_NET_RAW` for the
    // probe's ICMP echoes, and `CAP_LOG_EMIT` to record each pass it makes.
    // Under a narrower ceiling the map states what it cannot do and draws the
    // rest.
    const NETMAP_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::LOG_EMIT,
        CapabilityId::NET,
        CapabilityId::NET_DISCOVER_ALL,
        CapabilityId::NET_RAW,
        CapabilityId::SHM,
        CapabilityId::SYSINFO_GLOBAL,
        CapabilityId::SYSINFO_HW,
    ];

    // A window a GPU draws, `wintersun`'s (plans/WINTERSUN.md) and `daymark`'s
    // (plans/GPU.md): the windowed application's pair, `CAP_GPU` to have a
    // served GPU draw it, `CAP_LOG_EMIT` to record what draws it, and
    // `CAP_FS_ACCESS` to read what its own bundle ships.
    const GPU_DRAWN_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::FS_ACCESS,
        CapabilityId::GPU,
        CapabilityId::LOG_EMIT,
        CapabilityId::SHM,
    ];

    // The desktop companion's expected request (plans/CINDER.md): the windowed
    // application's pair, plus `CAP_DESKTOP_LAYER` — presence on the desktop
    // outside a window of its own, which is the whole difference between a
    // companion and an ordinary windowed app. It earns a request of its own
    // rather than widening `WINDOWED_APP_REQUEST`, because every other
    // application would then be entitled to a desktop surface it never asks
    // for.
    const COMPANION_APP_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::SHM,
        CapabilityId::DESKTOP_LAYER,
    ];

    // The Switchboard monitor service (plans/NEW-TASKBAR.md T10/T11): console
    // write for its fail-loud stderr diagnostics, and the three sysinfo reads
    // its sampler has code paths for — `CAP_SYSINFO_GLOBAL` (the system-wide
    // process list), `CAP_SYSINFO_KERNEL` (the memory-pressure bands), and
    // `CAP_SYSINFO_HW` (the network-interface facts its Network page and tile
    // are built from, and the seat list its Session page reads) — all
    // optional features that degrade to an honest unmeasured mark when the
    // launching user's ceiling strips them. `CAP_SHM` creates and grants the
    // zero-copy frame region the desktop session maps for its overview
    // window, exactly as any other windowed program; `CAP_PROC_CONTROL`
    // carries the overview's force-quit of an owner it did not spawn, and
    // without it that control simply renders refused. `CAP_SYSTEM_POWER`
    // makes this small service — not the large, exposed desktop session —
    // the one holder of the authority to end the machine's power state, on
    // behalf of the session's confirmed quick-actions choice; an ordinary
    // account's ceiling strips it and the rows render refused. It publishes
    // over the ungated `ipc_call`, and a window is raised or re-launched by
    // asking the session, never the kernel. `CAP_FS_ACCESS` reads the
    // launching bundle's own icon asset so every running application draws
    // its own picture rather than one generic glyph, and `CAP_SANDBOX_SPAWN`
    // decodes those untrusted bytes in a kernel-branded capability-empty
    // worker instead of in the address space that holds `CAP_PROC_CONTROL`
    // and `CAP_SYSTEM_POWER`; the narrow authority admits only that canonical
    // parser child, so this is not `CAP_PROC_SPAWN` and the monitor can start
    // nothing else. Not an embedded spawn-floor program, so the list lives
    // only in this pin.
    const SWITCHBOARD_MONITOR_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::SYSINFO_GLOBAL,
        CapabilityId::SYSINFO_KERNEL,
        CapabilityId::SYSINFO_HW,
        CapabilityId::SHM,
        CapabilityId::PROC_CONTROL,
        CapabilityId::SYSTEM_POWER,
        CapabilityId::FS_ACCESS,
        CapabilityId::SANDBOX_SPAWN,
        CapabilityId::LOG_EMIT,
    ];

    // The `soundd` cue authority (plans/SOUND.md SND21): the reserved cue
    // rendezvous, the rings its sounds play through, the decode sandbox, its
    // audit records and a read of the theme store — what any player holds.
    // Launched by init from its on-disk bundle, never as an embedded
    // spawn-floor program, so the list lives only in this pin; the effective
    // set is this request intersected with `SOUNDD_CEILING`, the same five.
    const SOUNDD_REQUEST: &[CapabilityId] = &[
        CapabilityId::IPC_BIND_PRIVILEGED,
        CapabilityId::SHM,
        CapabilityId::SANDBOX_SPAWN,
        CapabilityId::LOG_EMIT,
        CapabilityId::FS_ACCESS,
    ];

    // The `settingsd` machine-settings service: the reserved settings
    // rendezvous, both layers of its two documents, and its audit records.
    // It enforces `CAP_SETTINGS_WRITE` and never holds it. Launched by init
    // from its on-disk bundle, never as an embedded spawn-floor program, so
    // the list lives only in this pin; the effective set is this request
    // intersected with `SETTINGSD_CEILING`, the same three.
    const SETTINGSD_REQUEST: &[CapabilityId] = &[
        CapabilityId::IPC_BIND_PRIVILEGED,
        CapabilityId::FS_ACCESS,
        CapabilityId::LOG_EMIT,
    ];

    // The `thermald` cooling service: the fan's header line, the hardware
    // tree and its sensors, its reserved status endpoint, and its records.
    // Launched by init from its on-disk bundle only; the effective set is this
    // request intersected with `THERMALD_CEILING`, the same four.
    const THERMALD_REQUEST: &[CapabilityId] = &[
        CapabilityId::GPIO,
        CapabilityId::SYSINFO_HW,
        CapabilityId::IPC_BIND_PRIVILEGED,
        CapabilityId::LOG_EMIT,
    ];

    // The `smbfs` network-share service: the servers its callers name, the
    // volumes it offers them, its reserved endpoint, its sandboxed workers,
    // and its records. Launched by init from its on-disk bundle only; the
    // effective set is this request intersected with `SMBFS_CEILING`, the
    // same five.
    const SMBFS_REQUEST: &[CapabilityId] = &[
        CapabilityId::NET,
        CapabilityId::FS_SERVE,
        CapabilityId::IPC_BIND_PRIVILEGED,
        CapabilityId::SANDBOX_SPAWN,
        CapabilityId::LOG_EMIT,
    ];

    // The `smbd` file server (plans/SHARING.md): its two listeners, the
    // protocol worker's sandbox, the file workers and openers it spawns as an
    // account, NT-hash verification and its records. `CAP_FS_ACCESS` is the
    // opener's alone: the account's ceiling strips it from the front, and the
    // opener is spawned holding nothing else.
    const SMBD_REQUEST: &[CapabilityId] = &[
        CapabilityId::NET,
        CapabilityId::NET_BIND_PRIVILEGED,
        CapabilityId::SANDBOX_SPAWN,
        CapabilityId::SPAWN_AS_USER,
        CapabilityId::SMB_SERVE,
        CapabilityId::FS_ACCESS,
        CapabilityId::LOG_EMIT,
    ];

    // The `greeter` login screen (plans/NEW-DESKTOP-LOGIN.md G3):
    // `CAP_DISPLAY` holds the seat's lease, configures the display service
    // and switches the display off while the login screen sleeps,
    // `CAP_INPUT_READ` drains that seat's keyboard and pointer, `CAP_SHM`
    // creates and grants the double-buffered frame region,
    // `CAP_CONSOLE_WRITE` states an abnormal exit's reason on fd 2, and
    // `CAP_LOG_EMIT` carries its audit records. It stops there because the
    // greeter draws and types but never decides: no `CAP_USERS_READ` (it
    // sees only the names the authority publishes), no `CAP_FS_ACCESS` (the
    // ribbon behind its column is drawn, not loaded), no
    // `CAP_PROC_SPAWN`/`CAP_SPAWN_AS_USER`/`CAP_SANDBOX_SPAWN` (it starts
    // no process, so it cannot start the session it authenticates for), and
    // no `CAP_IPC_BIND_PRIVILEGED` (it serves nothing and is only ever a
    // client). The effective set is this request intersected with the
    // account's `GREETER_CEILING`, which carries exactly the same five.
    // Launched from its on-disk bundle by the login authority, never as an
    // embedded spawn-floor program, so the list lives only in this pin.
    const GREETER_REQUEST: &[CapabilityId] = &[
        CapabilityId::DISPLAY,
        CapabilityId::INPUT_READ,
        CapabilityId::SHM,
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::LOG_EMIT,
    ];

    // The `wifi` command (plans/WIRELESS.md §7): the terminal, its Help/
    // documents and a passphrase file, and `CAP_NET_ADMIN`, which only an
    // administrator's run of it is granted.
    const WIFI_TOOL_REQUEST: &[CapabilityId] = &[
        CapabilityId::CONSOLE_WRITE,
        CapabilityId::CONSOLE_READ,
        CapabilityId::FS_ACCESS,
        CapabilityId::NET_ADMIN,
    ];

    /// Every store program's name, kind and embedded capability list, in the
    /// order discovery sorts them. PID 1 `init` is deliberately absent: it is
    /// the boot floor the boot path enters directly, never a store bundle.
    const STORE_INVENTORY: &[(&str, ProgramKind, &[CapabilityId])] = &[
        ("BubbleUniverse", ProgramKind::Screensaver, &[]),
        ("Clock", ProgramKind::Screensaver, &[]),
        (
            "Draw",
            ProgramKind::Application,
            SANDBOXED_DOCUMENT_APP_REQUEST,
        ),
        ("Life", ProgramKind::Screensaver, &[]),
        (
            "OpenMicro",
            ProgramKind::Application,
            SANDBOXED_DOCUMENT_APP_REQUEST,
        ),
        ("PCEmulator", ProgramKind::Application, PCEMULATOR_REQUEST),
        (
            "Paint",
            ProgramKind::Application,
            SANDBOXED_DOCUMENT_APP_REQUEST,
        ),
        ("Raytrace", ProgramKind::Screensaver, &[]),
        ("RetroGames", ProgramKind::Screensaver, &[]),
        ("Ribbon", ProgramKind::Screensaver, &[]),
        ("Slideshow", ProgramKind::Screensaver, &[]),
        ("Starfield", ProgramKind::Screensaver, &[]),
        ("SystemMonitor", ProgramKind::Screensaver, &[]),
        (
            "TAIRiXBridge",
            ProgramKind::Application,
            SANDBOXED_DOCUMENT_APP_REQUEST,
        ),
        (
            "TextEdit",
            ProgramKind::Application,
            SANDBOXED_DOCUMENT_APP_REQUEST,
        ),
        ("applib", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("audioctl", ProgramKind::Command, AUDIOCTL_TOOL_REQUEST),
        ("audiod", ProgramKind::Service, AUDIOD_MANIFEST),
        ("basename", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("blendcheck", ProgramKind::Command, BLENDCHECK_REQUEST),
        ("cat", ProgramKind::Command, CAT_MANIFEST),
        ("chmod", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("chown", ProgramKind::Command, CHOWN_TOOL_REQUEST),
        ("cinder", ProgramKind::Application, COMPANION_APP_REQUEST),
        ("clear", ProgramKind::Command, CLEAR_MANIFEST),
        ("confd", ProgramKind::Service, CONFD_MANIFEST),
        ("configure", ProgramKind::Command, CONFIGURE_REQUEST),
        ("cp", ProgramKind::Command, FILE_TOOL_REQUEST),
        ("datetime", ProgramKind::Component, DATETIME_REQUEST),
        ("daymark", ProgramKind::Application, GPU_DRAWN_REQUEST),
        ("desktop", ProgramKind::Component, DESKTOP_SESSION_REQUEST),
        ("devmgr", ProgramKind::Service, DEVMGR_MANIFEST),
        ("df", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("dirname", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("discoveryd", ProgramKind::Service, DISCOVERYD_MANIFEST),
        ("dns-sd", ProgramKind::Command, DNS_SD_TOOL_REQUEST),
        ("du", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("edit", ProgramKind::Command, FILE_TOOL_REQUEST),
        ("elsh", ProgramKind::Command, SHELL_MANIFEST),
        ("false", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("files", ProgramKind::Component, FILES_BROWSER_REQUEST),
        ("flock", ProgramKind::Command, LOCK_RUNNER_REQUEST),
        ("fontd", ProgramKind::Service, FONTD_MANIFEST),
        ("fstree", ProgramKind::Command, SANDBOXED_FILE_TOOL_REQUEST),
        ("gpucheck", ProgramKind::Command, GPUCHECK_REQUEST),
        ("greeter", ProgramKind::Service, GREETER_REQUEST),
        ("groupadd", ProgramKind::Command, ADMIN_TOOL_REQUEST),
        ("groupdel", ProgramKind::Command, ADMIN_TOOL_REQUEST),
        ("head", ProgramKind::Command, FILE_TOOL_REQUEST),
        ("host", ProgramKind::Command, HOST_TOOL_REQUEST),
        ("label", ProgramKind::Command, VOLUME_TOOL_REQUEST),
        ("link", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("ln", ProgramKind::Command, FILE_TOOL_REQUEST),
        ("login", ProgramKind::Service, LOGIN_MANIFEST),
        ("ls", ProgramKind::Command, LS_MANIFEST),
        ("lspci", ProgramKind::Command, HW_LIST_TOOL_REQUEST),
        ("lsusb", ProgramKind::Command, HW_LIST_TOOL_REQUEST),
        ("man", ProgramKind::Command, MAN_MANIFEST),
        ("mdadm", ProgramKind::Command, RAID_ADMIN_TOOL_REQUEST),
        ("mkdir", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("mount", ProgramKind::Command, MOUNT_TOOL_REQUEST),
        (
            "music",
            ProgramKind::Application,
            SANDBOXED_DOCUMENT_APP_REQUEST,
        ),
        ("mv", ProgramKind::Command, FILE_TOOL_REQUEST),
        ("netmap", ProgramKind::Application, NETMAP_REQUEST),
        ("netstack", ProgramKind::Service, NETSTACK_MANIFEST),
        ("passwd", ProgramKind::Command, USERS_TOOL_MANIFEST),
        ("patience", ProgramKind::Application, WINDOWED_APP_REQUEST),
        ("ping", ProgramKind::Command, ECHO_PROBE_TOOL_REQUEST),
        ("play", ProgramKind::Command, PLAY_TOOL_REQUEST),
        ("printf", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("ps", ProgramKind::Command, PS_MANIFEST),
        ("readlink", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("recorder", ProgramKind::Component, RECORDER_REQUEST),
        ("reset", ProgramKind::Command, RESET_MANIFEST),
        ("rm", ProgramKind::Command, FILE_TOOL_REQUEST),
        ("rmdir", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("sapper", ProgramKind::Application, WINDOWED_APP_REQUEST),
        ("seatmgr", ProgramKind::Service, SEATMGR_MANIFEST),
        ("seq", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("servicectl", ProgramKind::Command, SERVICECTL_TOOL_REQUEST),
        ("settings", ProgramKind::Component, SETTINGS_REQUEST),
        ("settingsd", ProgramKind::Service, SETTINGSD_REQUEST),
        ("sleep", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("smbd", ProgramKind::Service, SMBD_REQUEST),
        ("smbfs", ProgramKind::Service, SMBFS_REQUEST),
        ("smbtree", ProgramKind::Command, SMBTREE_TOOL_REQUEST),
        ("soundd", ProgramKind::Service, SOUNDD_REQUEST),
        ("ss", ProgramKind::Command, SS_TOOL_REQUEST),
        ("stat", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("stress", ProgramKind::Command, STRESS_MANIFEST),
        (
            "switchboard",
            ProgramKind::Service,
            SWITCHBOARD_MONITOR_REQUEST,
        ),
        ("sysinfo", ProgramKind::Command, SYSINFO_MANIFEST),
        ("sysinfod", ProgramKind::Service, SYSINFOD_MANIFEST),
        ("sysmon", ProgramKind::Command, SYSMON_MANIFEST),
        ("tail", ProgramKind::Command, FILE_TOOL_REQUEST),
        ("tee", ProgramKind::Command, FILE_TOOL_REQUEST),
        ("telnet", ProgramKind::Command, TELNET_TOOL_REQUEST),
        ("terminal", ProgramKind::Application, TERMINAL_REQUEST),
        ("thermald", ProgramKind::Service, THERMALD_REQUEST),
        ("timed", ProgramKind::Service, TIMED_MANIFEST),
        ("top", ProgramKind::Command, TOP_MANIFEST),
        ("traceroute", ProgramKind::Command, ECHO_PROBE_TOOL_REQUEST),
        ("true", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("unlink", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("unmount", ProgramKind::Command, VOLUME_TOOL_REQUEST),
        ("useradd", ProgramKind::Command, ADMIN_TOOL_REQUEST),
        ("userdel", ProgramKind::Command, ADMIN_TOOL_REQUEST),
        ("usermod", ProgramKind::Command, ADMIN_TOOL_REQUEST),
        ("users", ProgramKind::Command, USERS_TOOL_MANIFEST),
        (
            "view",
            ProgramKind::Application,
            SANDBOXED_DOCUMENT_APP_REQUEST,
        ),
        ("vim", ProgramKind::Command, FILE_TOOL_REQUEST),
        ("wc", ProgramKind::Command, FILE_TOOL_REQUEST),
        ("whoami", ProgramKind::Command, PURE_TOOL_REQUEST),
        ("widgets", ProgramKind::Application, WINDOWED_APP_REQUEST),
        ("wifi", ProgramKind::Command, WIFI_TOOL_REQUEST),
        ("wintersun", ProgramKind::Application, GPU_DRAWN_REQUEST),
        ("wland", ProgramKind::Service, tairix_users::WLAND_CEILING),
        ("yes", ProgramKind::Command, PURE_TOOL_REQUEST),
    ];

    #[test]
    fn the_network_share_service_requests_exactly_its_ceiling() {
        assert_eq!(set(SMBFS_REQUEST), set(tairix_users::SMBFS_CEILING));
    }

    #[test]
    fn the_file_server_requests_its_ceiling_and_the_openers_folder_access() {
        let mut ceiling = set(tairix_users::SMBD_CEILING);
        assert!(!ceiling.contains(CapabilityId::FS_ACCESS));
        ceiling.insert(CapabilityId::FS_ACCESS);
        assert_eq!(set(SMBD_REQUEST), ceiling);
    }

    #[test]
    fn the_cooling_service_requests_exactly_its_ceiling() {
        assert_eq!(set(THERMALD_REQUEST), set(tairix_users::THERMALD_CEILING));
    }

    #[test]
    fn the_settings_service_requests_exactly_its_ceiling() {
        assert_eq!(set(SETTINGSD_REQUEST), set(tairix_users::SETTINGSD_CEILING));
        assert!(!SETTINGSD_REQUEST.contains(&CapabilityId::SETTINGS_WRITE));
    }

    /// Every program crate's on-disk `AppInfo.toml` manifest source
    /// requests exactly the capability set this registry embeds, and the
    /// two program inventories are identical (`plans/APPS.md` deliverable
    /// 8). The on-disk sources are the migration's single authorship
    /// point; this pin guarantees the still-embedded registry cannot
    /// silently diverge from them before it is deleted.
    #[test]
    fn appinfo_sources_match_the_embedded_registry() {
        use tairix_itest_harness::app_image::discover_app_manifests;

        let userland = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../userland");
        let discovered = discover_app_manifests(&userland).expect("discovery walks");

        assert_registry_matches(&discovered, STORE_INVENTORY);
    }

    /// Assert the discovered on-disk `AppInfo.toml` inventory and the
    /// embedded registry agree entry for entry — name, kind, and exact
    /// capability set. Split from the pin test so the (long) inventory
    /// table stays readable in one place.
    fn assert_registry_matches(
        discovered: &[tairix_itest_harness::app_image::DiscoveredApp],
        embedded: &[(&str, ProgramKind, &[CapabilityId])],
    ) {
        assert_eq!(discovered.len(), embedded.len());
        for ((name, kind, caps), found) in embedded.iter().zip(discovered) {
            assert_eq!(found.manifest.name, *name, "inventory drift");
            assert_eq!(found.manifest.kind, *kind, "{name}: store drift");
            assert_eq!(
                set(&found.manifest.capabilities),
                set(caps),
                "{name}: capability drift between AppInfo.toml and the registry"
            );
        }
    }
}
