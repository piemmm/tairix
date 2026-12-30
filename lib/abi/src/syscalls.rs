//! The `abi-v1` syscall specification table.
//!
//! This module is the **source of truth** for the user/kernel syscall
//! contract: every entry in [`SYSCALLS`] pins one syscall's number, argument
//! shape, return type, and the capability a caller must hold to invoke it.
//! The kernel side (`kernel/syscall/src/table.rs`) is generated against this
//! table and the two are cross-checked by `cargo xtask abi-check`. Until the
//! first release an entry changes in place, with every caller; from then
//! `abi-v1` is frozen and new behaviour ships as `abi-v2`.
//!
//! # Cross-check protocol
//!
//! The byte layout encoded in [`ENCODED_TABLE`] is the canonical input to
//! the SHA-256 fingerprint embedded in every `rxe` manifest
//! ([`crate::manifest`]). The kernel re-computes that digest at boot and
//! refuses to run binaries whose embedded value disagrees. The same digest
//! is independently stored as `SYSCALL_TABLE_HASH` in
//! `kernel/syscall/src/table.rs`; the `xtask abi-check` tool fails if
//! either half is missing or if the two halves disagree on a single byte.
//!
//! # Layout of [`ENCODED_TABLE`]
//!
//! For each [`SyscallSpec`], in [`SyscallNumber`] ascending order, the
//! encoded record is a fixed-stride [`SYSCALL_ENCODED_RECORD_LEN`]-byte
//! tuple (14 fixed bytes + [`SYSCALL_NAME_MAX`] name bytes):
//!
//! | Offset | Size | Field |
//! |-------:|-----:|-------|
//! |   0    |  2   | `number` as little-endian `u16` |
//! |   2    |  1   | `arg_count` |
//! |   3    |  1   | `ret` (raw [`AbiType`] discriminant) |
//! |   4    |  6   | `args[0..6]` (raw [`AbiType`] discriminants; `Unit` for unused slots) |
//! |  10    |  1   | `required_capability.is_some()` (`0` or `1`) |
//! |  11    |  2   | `required_capability` as little-endian `u16` (`0` when absent) |
//! |  13    |  1   | `audit` (`0` or `1`) |
//! |  14    | [`SYSCALL_NAME_MAX`] | `name`, ASCII, right-padded with `0x00` |
//!
//! Names exceeding [`SYSCALL_NAME_MAX`] bytes are forbidden — the const
//! encoder produces a compile error rather than silently truncate.

use crate::{CapabilityId, SyscallNumber};

/// Maximum number of register-passed arguments per syscall.
///
/// Sized for the six argument registers every Tier-1 architecture exposes
/// on its syscall ABI (x86_64 System V: `rdi`/`rsi`/`rdx`/`r10`/`r8`/`r9`;
/// `AArch64`: `x0`..=`x5`; RISC-V: `a0`..=`a5`). Growing this is a breaking
/// ABI change and would require `abi-v2`.
pub const SYSCALL_MAX_ARGS: usize = 6;

/// Maximum length, in bytes, of the ASCII `name` of any [`SyscallSpec`].
///
/// Pinned so that [`ENCODED_TABLE`] uses a fixed stride per record and the
/// encoding is computable in a `const fn` without an allocator. Sized to fit
/// the longest `abi-v1` name (`sysinfo_introspect`, 18 bytes).
pub const SYSCALL_NAME_MAX: usize = 18;

/// Stride, in bytes, of one record inside [`ENCODED_TABLE`].
pub const SYSCALL_ENCODED_RECORD_LEN: usize = 14 + SYSCALL_NAME_MAX;

/// Stable ABI type tag carried by [`SyscallSpec`].
///
/// The discriminants are part of the `abi-v1` cross-check encoding and may
/// not be re-numbered or removed. New tags take the next free value.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum AbiType {
    /// Slot is unused (only valid past `arg_count` and as the `ret` of a
    /// syscall that does not return a value).
    Unit = 0,
    /// 32-bit signed integer in the low 32 bits of the register; the upper
    /// bits must equal the sign extension of the low 32 bits.
    I32 = 1,
    /// 32-bit unsigned integer in the low 32 bits; the upper bits must be
    /// zero.
    U32 = 2,
    /// Full-width 64-bit unsigned integer.
    U64 = 3,
    /// [`CapabilityId`] in the low 16 bits, upper bits zero, value within
    /// [`crate::CAPABILITY_ID_MAX`].
    Cap = 4,
    /// [`crate::Errno`] discriminant as `i32` (used as a return type).
    Errno = 5,
    /// User-space pointer. The kernel dispatcher checks non-null and the
    /// owning subsystem walks page tables.
    UserPtr = 6,
    /// Length in bytes; must fit in `usize` on the target.
    Len = 7,
    /// IPC endpoint handle (opaque `u64`).
    IpcEndpoint = 8,
    /// Generic kernel-issued handle (opaque `u64`).
    Handle = 9,
    /// Full-width 64-bit signed integer, carried in the whole register.
    ///
    /// Unlike [`Self::I32`] there is no reserved half to police: every bit
    /// pattern is a value. Task ids are drawn over the whole 64-bit space,
    /// so a pid selector is this width rather than `I32`.
    I64 = 10,
    /// User-space pointer to an operand a call may omit. The dispatcher checks
    /// nothing: the handler decides what null means and walks page tables
    /// for any other value.
    UserPtrOrNull = 11,
}

impl AbiType {
    /// Numeric representation carried by [`ENCODED_TABLE`].
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Whether `raw` is the canonical encoding of an [`AbiType::I32`] slot.
///
/// The upper half must repeat bit 31 of the value, so the reserved half
/// carries no information a caller could vary independently of the value the
/// kernel acts on.
#[must_use]
pub const fn i32_register_is_canonical(raw: u64) -> bool {
    let sign_extension = if raw & 0x8000_0000 == 0 {
        0
    } else {
        0xFFFF_FFFF
    };
    raw >> 32 == sign_extension
}

/// Recover the `i64` an [`AbiType::I64`] slot carries.
///
/// The whole register is the value, so — unlike [`i32_from_register`] —
/// there is no canonical-encoding question to ask first.
#[must_use]
pub const fn i64_from_register(raw: u64) -> i64 {
    raw.cast_signed()
}

/// Recover the `i32` an [`AbiType::I32`] slot carries.
///
/// The low half is the whole value once [`i32_register_is_canonical`] has
/// accepted the register. Every entry path recovers it through here — the
/// dispatcher and the QEMU test kernels alike — so the reserved upper bits
/// cannot mean one thing to production and another to a fixture.
#[must_use]
pub const fn i32_from_register(raw: u64) -> i32 {
    ((raw & 0xFFFF_FFFF) as u32).cast_signed()
}

/// One row of the `abi-v1` syscall table.
///
/// Fields are public and `const`-constructible so that the table can be
/// declared as a `&'static [SyscallSpec]`.
#[derive(Copy, Clone, Debug)]
pub struct SyscallSpec {
    /// Stable identifier.
    pub number: SyscallNumber,
    /// ASCII name. `len <= SYSCALL_NAME_MAX`.
    pub name: &'static str,
    /// Number of meaningful entries in [`Self::args`] (`<= SYSCALL_MAX_ARGS`).
    pub arg_count: u8,
    /// Argument types. Trailing unused slots must be [`AbiType::Unit`].
    pub args: [AbiType; SYSCALL_MAX_ARGS],
    /// Return type.
    pub ret: AbiType,
    /// Capability required to invoke this syscall, if any.
    ///
    /// `None` means any task may invoke the syscall (subject to its own
    /// internal checks); `Some(cap)` means the dispatcher refuses with
    /// [`crate::Errno::PermissionDenied`] if the caller's effective set
    /// does not contain `cap`.
    pub required_capability: Option<CapabilityId>,
    /// Whether the dispatcher must emit an audit record for every
    /// invocation. Security-relevant calls (`exit`, IPC, capability
    /// management) are audited; pure observers (`yield`, `cap_query`,
    /// `clock_get`) are not, to avoid drowning the audit log.
    pub audit: bool,
}

/// The `abi-v1` syscall table.
///
/// Indexed by [`SyscallNumber::as_u16`]. Every entry's array index equals
/// its `number` field (verified by the in-module `table_is_dense_and_ordered`
/// unit test).
pub const SYSCALLS: &[SyscallSpec] = &[
    SyscallSpec {
        number: SyscallNumber::YIELD,
        name: "yield",
        arg_count: 0,
        args: [AbiType::Unit; SYSCALL_MAX_ARGS],
        ret: AbiType::Unit,
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::EXIT,
        name: "exit",
        arg_count: 1,
        args: [
            AbiType::I32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Unit,
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::IPC_SEND,
        name: "ipc_send",
        arg_count: 3,
        args: [
            AbiType::IpcEndpoint,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::IPC_RECV,
        name: "ipc_recv",
        arg_count: 4,
        args: [
            // Port id, payload buffer ptr, payload buffer cap, and the
            // sender-origin out pointer (exactly `ORIGIN_WIRE_LEN` bytes):
            // the kernel-attested identity snapshotted at send time, so
            // the owner authenticates each message's sender fail-closed.
            AbiType::IpcEndpoint,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the payload-bytes-written-or-`-errno` register
        // convention `call_recv` / `ipc_call` use.
        ret: AbiType::U64,
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CAP_QUERY,
        name: "cap_query",
        arg_count: 1,
        args: [
            AbiType::Cap,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U32,
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CAP_DELEGATE,
        name: "cap_delegate",
        arg_count: 2,
        args: [
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CAP_REVOKE,
        name: "cap_revoke",
        arg_count: 2,
        args: [
            AbiType::Handle,
            AbiType::Cap,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        required_capability: Some(CapabilityId::USER_ADMIN),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CLOCK_GET,
        name: "clock_get",
        arg_count: 0,
        args: [AbiType::Unit; SYSCALL_MAX_ARGS],
        ret: AbiType::U64,
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::IRQ_BIND,
        name: "irq_bind",
        arg_count: 1,
        args: [
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Handle,
        required_capability: Some(CapabilityId::IRQ_BIND),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::IRQ_WAIT,
        name: "irq_wait",
        arg_count: 2,
        args: [
            AbiType::Handle,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        required_capability: Some(CapabilityId::IRQ_BIND),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::RANDOM_GET,
        name: "random_get",
        arg_count: 3,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Drawing randomness needs no capability: a normal request must not
        // block and is available to every task. It is a pure observer, so,
        // like `clock_get`, it is not audited, to avoid drowning the log.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::STREAM_WRITE,
        name: "stream_write",
        arg_count: 3,
        args: [
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Writing one of the calling process's inherited standard
        // streams routes to that descriptor's kernel
        // stream backing. Authority is the per-process descriptor table
        // the spawner established — never an ambient device — so the
        // dispatcher applies no blanket capability: a stream may be
        // backed by a pipe or a wired file (`plans/SPAWN.md` SP10),
        // which needs no console authority. The handler checks
        // `CAP_CONSOLE_WRITE` exactly when the descriptor resolves to a
        // console backing (the `fs_read`/`CAP_FS_ACCESS` precedent).
        // Like the other high-volume data movers (`ipc_recv`,
        // `random_get`) it is not audited per call, to avoid drowning the
        // audit log.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::SPAWN,
        name: "spawn",
        arg_count: 6,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            // The attach block: the address of an encoded
            // `tairix_abi::SpawnAttach` block selecting the child's
            // target user (`SPAWN_UID_INHERIT` or a concrete uid,
            // kernel-gated on `CAP_SPAWN_AS_USER`), its base console
            // (`CONSOLE_INHERIT` or an installed index), and one `FdWire`
            // per standard descriptor (`plans/SPAWN.md` SP10). Null means
            // "no block": full inherit, the pre-SP10 semantics. The handler
            // stages and parses a present block fail-closed and
            // owner-checks every named handle before any state is touched.
            AbiType::UserPtrOrNull,
            // Exact byte length of the attach block
            // (`SPAWN_ATTACH_LEN`), zero when absent; any other value
            // fails closed before staging.
            AbiType::Len,
            // The child's startup strings: the address of an encoded
            // `tairix_abi::process` startup-vector block (the same `PSV1`
            // format the kernel writes into a child's image) carrying the
            // argument vector and environment the caller chose. Null means
            // "no block": the child receives the program's registered
            // default arguments and an empty environment. The handler
            // stages and parses a present block fail-closed (the strings
            // are data — they carry no authority and the kernel mints the
            // child's canary itself, ignoring the block's).
            AbiType::UserPtrOrNull,
            // Byte length of the startup-strings block (zero when absent);
            // bounded by the handler against
            // `PROCESS_START_MAX_TOTAL_LEN` before staging.
            AbiType::Len,
        ],
        ret: AbiType::U64,
        // Which authority a spawn needs depends on its attach block, which
        // only the handler decodes: a canonical parser-sandbox block needs
        // `CAP_SANDBOX_SPAWN`, every other spawn needs `CAP_PROC_SPAWN`
        // (which subsumes the narrow one). The dispatcher therefore applies
        // no blanket gate — the `fs_read`/`CAP_FS_ACCESS` precedent
        // `stream_write` follows — and the handler refuses a caller holding
        // neither before it stages the block. Spawning is still a
        // security-relevant state change, so unlike the high-volume data
        // movers it IS audited per call; the `ProcessSpawn*` events the
        // spawn path emits cover the decision, and the dispatcher's per-call
        // record attributes the request to the caller.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::STREAM_READ,
        name: "stream_read",
        arg_count: 4,
        args: [
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            // `timeout_ns`: how long a read with no pending input may park,
            // in nanoseconds. `0` waits indefinitely (the interactive
            // default); a non-zero bound returns `-TimedOut` when it
            // elapses with no input, so a full-screen program can refresh
            // a clock or status figure without a busy poll.
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Reading one of the calling process's inherited standard streams routes to that descriptor's kernel stream
        // backing. Authority is the per-process descriptor table the
        // spawner established — never an ambient device — so the
        // dispatcher applies no blanket capability: a stream may be
        // backed by a pipe or a wired file (`plans/SPAWN.md` SP10),
        // which needs no console authority. The handler checks
        // `CAP_CONSOLE_READ` exactly when the descriptor resolves to a
        // console backing (the `fs_read`/`CAP_FS_ACCESS` precedent).
        // Like the other high-volume data movers (`stream_write`,
        // `ipc_recv`, `random_get`) it is not audited per call, to avoid
        // drowning the audit log.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::MEM_MAP,
        name: "mem_map",
        arg_count: 3,
        args: [
            AbiType::Len,
            AbiType::U32,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Growing one's *own* hardware-isolated address space with
        // anonymous RW memory is the unprivileged baseline (precedent — "list my own processes" needs no capability):
        // a region is mapped only into the caller's own space, so it
        // grants no authority over anything else (no
        // global user heap, no cross-process mapping). Like the other
        // high-volume own-process operations it is not audited per call,
        // to avoid drowning the audit log.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::MEM_UNMAP,
        name: "mem_unmap",
        arg_count: 2,
        args: [
            AbiType::U64,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The release half of `mem_map`; same unprivileged, unaudited
        // posture — it only releases the caller's own anonymous memory.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::WAIT,
        name: "wait",
        arg_count: 3,
        args: [
            AbiType::I64,
            AbiType::UserPtr,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Reaping one's *own* child is the unprivileged baseline
        // (precedent — observing/managing one's own
        // processes needs no capability): a process may only wait on
        // children it spawned, so waiting grants no authority over any
        // other principal (no ambient authority). Unlike
        // the high-volume own-process data movers it IS audited per call:
        // reaping a child is a security-relevant process-lifecycle state
        // change — a principal disappears — exactly as `spawn`/`exit` are
        // audited. The `flags` argument selects blocking (the default) or a
        // non-blocking poll (`WaitFlags::NONBLOCK`); a poll that finds no
        // reapable child returns `Errno::WouldBlock`, which the dispatcher
        // records below the error level, so neither the blocking wait nor a
        // polling job-control loop drowns the log.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::RLIMIT_GET,
        name: "rlimit_get",
        arg_count: 2,
        args: [
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Reading one's *own* effective resource limit grants no authority
        // over anything else, so — like the other own-process observers
        // (`mem_map`, `wait`'s self-scoping) — it is the unprivileged
        // baseline and is not audited per call.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::RLIMIT_SET,
        name: "rlimit_set",
        arg_count: 2,
        args: [
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Lowering one's own bound needs no capability; the dispatcher
        // therefore leaves the syscall ungated and the handler performs the
        // finer `CAP_RLIMIT_RAISE` check only when a request would *raise* a
        // hard bound — the same pattern `stream_*` uses
        // (coarse syscall gate, fine handler-side check). It changes a
        // task's enforced limits, a security-relevant policy change, so it
        // IS audited per call.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::USERS_DB_READ,
        name: "users_db_read",
        arg_count: 2,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // The user database carries every account's identity and salted
        // password record, so reading it is privileged rather than ambient: only the authentication principal (login) is
        // granted `CAP_USERS_READ`. It IS audited per call — credential-database access is a security-relevant
        // decision and is low-volume (once per login process), so the
        // record cannot drown the log.
        required_capability: Some(CapabilityId::USERS_READ),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CONSOLE_COUNT,
        name: "console_count",
        arg_count: 0,
        args: [AbiType::Unit; SYSCALL_MAX_ARGS],
        // `U64` so the C view carries the count-or-`-errno` register
        // convention `spawn` / `users_db_read` use (the stub returns the
        // raw register).
        ret: AbiType::U64,
        // Console topology belongs to the principals that drive
        // consoles (PID 1 `init`, login) rather than to every task; the count itself is low-sensitivity
        // metadata, so like `cap_query` it is a pure observer and is
        // NOT audited (avoid drowning the log).
        required_capability: Some(CapabilityId::CONSOLE_WRITE),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::STREAM_INPUT_MODE,
        name: "stream_input_mode",
        arg_count: 2,
        args: [
            AbiType::U32,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The input discipline is a property of the console the reader
        // holds, so the control shares `stream_read`'s `CAP_CONSOLE_READ`
        // gate — never ambient. The kernel performs the echo/indicator
        // itself as part of the read line discipline, so setting the mode
        // needs no separate `CAP_CONSOLE_WRITE`. Like the other terminal
        // operations it is low-volume configuration, not a
        // security-relevant state change, so — like `console_count` — it
        // is NOT audited per call.
        required_capability: Some(CapabilityId::CONSOLE_READ),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::KEY_INJECT,
        name: "key_inject",
        arg_count: 3,
        args: [
            // The seat whose keyboard produced the edge, then the encoded
            // edge. An unknown seat id fails closed with `NotFound`.
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` so the C view carries the bytes-consumed-or-`-errno`
        // register convention `stream_write` / `console_count` use.
        ret: AbiType::U64,
        // Feeding the system keyboard stream is privileged, never ambient: only the keyboard-input driver that decoded a
        // discovered keyboard holds `CAP_INPUT_INJECT`. Like the other
        // per-event stream operations (`stream_write` / `stream_read`) it
        // fires once per key edge, so auditing every call would drown the
        // log — it is NOT audited; the device
        // manager's one-time driver load IS the audited security decision.
        required_capability: Some(CapabilityId::INPUT_INJECT),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::DISPLAY_ACQUIRE,
        name: "display_acquire",
        arg_count: 1,
        args: [
            // The seat to acquire. Seat 0 is the boot seat; each further
            // discovered display node mints its own seat (`SEAT_LIST`
            // enumerates them). An unknown seat id fails closed with
            // `NotFound`.
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` for the value-or-`-errno` register convention: a
        // successful acquire returns the minted lease's generation
        // (>= 1), the handle the present right is later derived from
        // (`plans/DISPLAY.md` D4).
        ret: AbiType::U64,
        // Owning the seat (the display and, with it, the keyboard) is
        // privileged, never ambient: only a session's
        // window manager holds `CAP_DISPLAY`, and the kernel additionally
        // records and checks the owning task, so a held seat is never
        // displaced (`plans/DISPLAY.md`). Taking the screen and
        // re-routing the system keyboard stream is a security-relevant
        // ownership change — the analogue of a foreground-tty switch — so
        // unlike the high-volume stream operations it IS audited per call; it is low-volume (once per session
        // hand-over), so the record cannot drown the log.
        required_capability: Some(CapabilityId::DISPLAY),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::DISPLAY_RELEASE,
        name: "display_release",
        arg_count: 2,
        args: [
            // The seat to release; only its recorded owner may. An unknown
            // seat id fails closed with `NotFound`.
            AbiType::U64,
            // What becomes of the seat's screen: a `ReleaseSurface`
            // discriminant. Only the releasing owner knows whether the seat
            // is going back to its text console or on to another graphical
            // presenter, and the two want opposite things on screen, so the
            // release says which. A value outside the closed set fails
            // closed with `OutOfRange`.
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The release half of `display_acquire`; same `CAP_DISPLAY` gate
        // (plus the kernel-side owner check — only the recorded owner may
        // release) and same audited posture — returning input to the text
        // console is the matching security-relevant ownership change.
        required_capability: Some(CapabilityId::DISPLAY),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::KEYBOARD_READ,
        name: "keyboard_read",
        arg_count: 3,
        args: [
            // The seat whose desktop keyboard channel is drained (only its
            // owner may), then the record buffer. An unknown seat id fails
            // closed with `NotFound`.
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` so the C view carries the bytes-read-or-`-errno` register
        // convention `stream_read` uses.
        ret: AbiType::U64,
        // Reading the keyboard channel is privileged, never ambient: the
        // capability is `CAP_INPUT_READ`, and the drain is additionally
        // owner-gated kernel-side against the seat's live lease, so the
        // keyboard stream is delivered only to the task that owns the
        // surface (`plans/DISPLAY.md`). Like the other
        // high-volume stream readers (`stream_read`) it fires once per key
        // edge, so it is NOT audited.
        required_capability: Some(CapabilityId::INPUT_READ),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::MMIO_MAP,
        name: "mmio_map",
        arg_count: 4,
        args: [
            // The grant handle, the offset and length within the grant, then
            // the caching (`RegionCaching::arg`): what the device states for
            // a memory region's part, `0` for every other grant.
            AbiType::Handle,
            AbiType::Len,
            AbiType::Len,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the mapped base virtual address (or, by the
        // shared register convention, a negated errno) back to the
        // driver, exactly like `mem_map`.
        ret: AbiType::U64,
        // Mapping a device's register block is privileged, never ambient: only a driver granted the matched node's MMIO
        // resource holds `CAP_MMIO_MAP`, and the kernel additionally maps
        // only the `[offset, offset + len)` sub-region — bounded inside the
        // unforgeable grant handle the driver owns — so a driver granted a
        // large outbound bus aperture maps just the one BAR it enumerated,
        // never the whole window. It IS audited per call —
        // handing a principal direct access to hardware registers is a
        // security-relevant grant and is low-volume (once per window at
        // driver init), so the record cannot drown the log.
        required_capability: Some(CapabilityId::MMIO_MAP),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::DMA_ALLOC,
        name: "dma_alloc",
        arg_count: 4,
        args: [
            // The `Dma` grant handle, the byte length, the address bits the
            // device drives, then the out pointer for the device address.
            AbiType::Handle,
            AbiType::Len,
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the mapped base virtual address (or, by the shared
        // register convention, a negated errno) back to the driver; the
        // device-visible address is written to the `device_out` user
        // pointer, exactly as `wait` writes the reaped status.
        ret: AbiType::U64,
        // Carving a driver a DMA-coherent buffer the hardware reads/writes
        // is privileged, never ambient: only a driver
        // granted the matched node's DMA constraint holds `CAP_MEM_DMA`, and
        // the kernel bounds the carve by that unforgeable grant, narrowed to
        // the reach the driver states for its device and never widened. It
        // IS audited per call — handing a principal a
        // region the hardware can touch is a security-relevant grant and is
        // low-volume (once per buffer at driver init), so the record cannot
        // drown the log.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::RESOURCE_GRANTS,
        name: "resource_grants",
        arg_count: 2,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` register convention
        // `users_db_read` / `keyboard_read` use.
        ret: AbiType::U64,
        // Reading the calling task's *own* minted device-resource grants
        // confers no authority over anything else (the handles are useless
        // without the `CAP_MMIO_MAP` / `CAP_MEM_DMA` the driver also holds,
        // and the kernel re-checks ownership when they are presented), so —
        // like the other own-process observers (`mem_map`, `rlimit_get`) — it
        // is the unprivileged baseline and is not
        // audited per call: the device manager's one-time driver load IS the
        // audited security decision.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::HW_TREE_READ,
        name: "hw_tree_read",
        arg_count: 2,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` register convention
        // `resource_grants` / `users_db_read` use.
        ret: AbiType::U64,
        // The discovered hardware inventory is a privileged *global* view,
        // not a calling-task observation: it reveals every device on the
        // machine, so it is gated by `CAP_SYSINFO_HW` exactly like the
        // System Information API's hardware query, never the unprivileged own-process baseline. Not audited
        // per call: the device manager re-reads the tree on every change
        // (it is the high-volume reactive consumer), and the audited
        // security decision is the subsequent driver load,
        // not the observation; the capability *denial* is audited by the
        // dispatcher regardless.
        required_capability: Some(CapabilityId::SYSINFO_HW),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::HW_TREE_WAIT,
        name: "hw_tree_wait",
        arg_count: 2,
        args: [
            // `last_generation` then `timeout_ns`.
            AbiType::U64,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `Errno` register convention `irq_wait` uses: `Ok(0)` on a change,
        // `-TimedOut` on deadline.
        ret: AbiType::Errno,
        // Same privilege as reading the tree — waiting for it to change is
        // the reactive half of the same global observation. Not audited per call: it is a high-volume blocking wait,
        // and a refused capability is audited by the dispatcher regardless.
        required_capability: Some(CapabilityId::SYSINFO_HW),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::IPC_CALL,
        name: "ipc_call",
        arg_count: 5,
        args: [
            // endpoint, request ptr, request len, reply ptr, reply cap.
            AbiType::IpcEndpoint,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        // `U64` carries the reply-bytes-written-or-`-errno` register
        // convention `hw_tree_read` / `users_db_read` use.
        ret: AbiType::U64,
        // The endpoint enforces its own required send capability against the
        // caller before posting, exactly like `ipc_send`
        // over a port, so the dispatcher gate is `None`. Audited per call:
        // a synchronous system-service call is a security-relevant IPC, like
        // `ipc_send`; the driver-store consumer is
        // low-volume (a boot/hotplug match pass), so the record cannot drown
        // the log.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_CREATE,
        name: "call_create",
        arg_count: 6,
        args: [
            // endpoint id, send-caps ptr, recv-caps ptr, max_request,
            // max_reply, and the per-caller depth: the calls one caller
            // process may have waiting on the server at once.
            AbiType::IpcEndpoint,
            AbiType::UserPtr,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Len,
            AbiType::Len,
        ],
        // `Errno` register convention: `Ok(0)` on a bind, else `-errno`.
        ret: AbiType::Errno,
        // No flat dispatcher gate: binding a *restricted-sender* endpoint
        // requires `CAP_IPC_BIND_PRIVILEGED`, but an unrestricted (open)
        // endpoint needs none, so the gate is conditional and enforced
        // inside the handler/`CallEndpoint::create`,
        // exactly as port binding gates conditionally. Audited: binding a
        // service endpoint is a security-relevant, low-volume event.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_RECV,
        name: "call_recv",
        arg_count: 5,
        args: [
            // endpoint id, request buffer ptr, request buffer cap,
            // ticket-out ptr, `CallRecvFlags` bits (`NON_BLOCKING` makes
            // an empty queue return `-WouldBlock` instead of parking —
            // the wait-set event-loop mode; reserved bits fail closed).
            AbiType::IpcEndpoint,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::U32,
            AbiType::Unit,
        ],
        // `U64` carries the request-bytes-written-or-`-errno` register
        // convention `ipc_recv` / `ipc_call` use.
        ret: AbiType::U64,
        // Gated by the endpoint's required *receive* capability against the
        // caller (enforced in the handler), not a flat
        // dispatcher gate. Not audited per call: a server's receive loop is
        // high-volume, and a refused capability is audited by the dispatcher
        // regardless (mirrors `ipc_recv`).
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_REPLY,
        name: "call_reply",
        arg_count: 4,
        args: [
            // endpoint id, ticket, reply ptr, reply len.
            AbiType::IpcEndpoint,
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `Errno` register convention: `Ok(0)` on a reply, else `-errno`.
        ret: AbiType::Errno,
        // Gated like `call_recv` by the endpoint's required receive
        // capability (the same task that receives answers). Not audited per
        // call for the same high-volume reason.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::USERS_DB_WAIT,
        name: "users_db_wait",
        arg_count: 1,
        args: [
            // `timeout_ns` (`u64::MAX` for an unbounded wait).
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `Errno` register convention `hw_tree_wait` uses: `Ok(0)` once the
        // database is no longer pending, `-TimedOut` on deadline.
        ret: AbiType::Errno,
        // Same privilege as reading the database — waiting for it to become
        // available is the reactive half of the same access. NOT audited per call: it is a blocking wait, not a state
        // change, and a refused capability is audited by the dispatcher
        // regardless (the same pattern `hw_tree_wait` uses). Auditing the
        // wait per call is what flooded the boot log when `login` polled
        // `users_db_read` instead.
        required_capability: Some(CapabilityId::USERS_READ),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::LOG_EMIT,
        name: "log_emit",
        arg_count: 2,
        args: [
            // The encoded `LogRecordRef` wire image pointer, then its length.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `Errno` register convention: `Ok(0)` once the record is accepted,
        // else `-errno` for a malformed record.
        ret: AbiType::Errno,
        // Emitting a diagnostic record to the system console log is
        // capability-gated (`CAP_LOG_EMIT`) but part of the interactive
        // account baseline, so an ordinary session can report its own
        // operational state; the kernel attributes each record to the calling
        // task. NOT audited per call: this is the diagnostic log, not the
        // hash-chained security audit log, and a caller emits records at
        // volume — auditing each one would drown the audit log; a refused
        // capability is audited by the dispatcher regardless.
        required_capability: Some(CapabilityId::LOG_EMIT),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::HW_EMIT_NODE,
        name: "hw_emit_node",
        arg_count: 2,
        args: [
            // The encoded `HwNode` wire image pointer, then its length.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `Errno` register convention: `Ok(0)` once the node is published,
        // else `-errno` for a malformed node, an unknown parent, or a
        // resource outside the caller's grants.
        ret: AbiType::Errno,
        // Publishing a discovered child into the global hardware tree is a
        // privileged grant (`CAP_HW_EMIT`), held only by an autoloaded
        // user-space bus driver. It IS audited per
        // call: admitting a node that drives the device
        // manager to autoload a further driver — and that carries
        // device-resource grants — is a security-relevant event, and it is
        // low-volume (once per enumerated device), so the record cannot
        // drown the log.
        required_capability: Some(CapabilityId::HW_EMIT),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::HW_REMOVE_NODE,
        name: "hw_remove_node",
        arg_count: 2,
        args: [
            // The `HwNode::id` of the node to remove, then the
            // `HwRemoveFlags` word selecting surprise (empty) or orderly
            // stop-if-idle removal.
            AbiType::U64,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `Errno` register convention: `Ok(0)` once the node (and its
        // subtree) is removed, else `-errno` for an unknown id or a node the
        // caller does not own.
        ret: AbiType::Errno,
        // Removing a discovered child from the global hardware tree is the
        // exact mirror of publishing it: the same privileged grant
        // (`CAP_HW_EMIT`), held only by an autoloaded user-space bus driver
        // reporting a device it owns has gone. It IS
        // audited per call: retiring a node drives the
        // device manager to unload the driver bound to it, a security-relevant
        // event, and it is low-volume (once per hot-removed device), so the
        // record cannot drown the log — symmetric with `hw_emit_node`.
        required_capability: Some(CapabilityId::HW_EMIT),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::MSI_ALLOC,
        name: "msi_alloc",
        arg_count: 2,
        args: [
            // The out buffer the encoded `MsiAllocation` is written into,
            // then its capacity.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` register convention
        // `resource_grants` / `dma_alloc` use.
        ret: AbiType::U64,
        // Allocating an MSI vector is gated on `CAP_IRQ_BIND` — the same
        // privilege the driver needs to `irq_bind` the line it returns — and
        // is never ambient: the kernel mints a vector, brings the MSI
        // controller up, and grants the caller the matching device resource.
        // It IS audited per call — handing a principal an interrupt line is a
        // security-relevant grant and is low-volume (once per device at
        // bring-up), so the record cannot drown the log, exactly like
        // `mmio_map` / `dma_alloc`.
        required_capability: Some(CapabilityId::IRQ_BIND),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SHM_CREATE,
        name: "shm_create",
        arg_count: 2,
        args: [
            // The region length in bytes, then the out pointer the new
            // region's id is written to.
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the mapped base virtual address (or, by the shared
        // register convention, a negated errno) back to the caller; the
        // region id is written to the `id_out` user pointer, exactly as
        // `dma_alloc` writes the device address.
        ret: AbiType::U64,
        // Creating a shared region the caller then grants to another task is
        // privileged, never ambient: only a service holding `CAP_SHM` may
        // mint one, and the kernel grants the creator only the matching
        // per-region resource. It IS audited per call — minting cross-process
        // shared memory is a security-relevant grant and is low-volume (once
        // per served device at bring-up), so the record cannot drown the log,
        // exactly like `mmio_map` / `dma_alloc`.
        required_capability: Some(CapabilityId::SHM),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SHM_MAP,
        name: "shm_map",
        arg_count: 2,
        args: [
            // The grant handle, then the out pointer the mapped region's
            // byte length is written to — the kernel's own record of the
            // region size, so a server never sizes a frame slice from a
            // client's claimed geometry.
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the mapped base virtual address (or a negated errno)
        // back to the driver, exactly like `mmio_map`; the region's byte
        // length is written to the `len_out` user pointer, exactly as
        // `shm_create` writes the region id.
        ret: AbiType::U64,
        // Mapping a granted shared region is privileged, never ambient: only
        // a driver granted the matched node's shared-region resource holds
        // `CAP_SHM`, and the kernel resolves the unforgeable grant handle
        // against the calling task so a driver maps only the one region it was
        // granted. It IS audited per call — handing a principal a window onto
        // another process's memory is a security-relevant grant and is
        // low-volume (once per buffer at driver init), so the record cannot
        // drown the log, exactly like `mmio_map`.
        required_capability: Some(CapabilityId::SHM),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SHM_UNMAP,
        name: "shm_unmap",
        arg_count: 1,
        args: [
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The release half of `shm_create` / `shm_map`; same unprivileged,
        // unaudited posture as `mem_unmap` — it only releases the caller's
        // own shared mapping and drops its reference to the region.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::WAITSET_CREATE,
        name: "waitset_create",
        arg_count: 0,
        args: [AbiType::Unit; SYSCALL_MAX_ARGS],
        // `Handle` carries the kernel-minted wait-set handle (or, by the
        // shared register convention, a negated errno), exactly like
        // `irq_bind` returns its bound-line handle.
        ret: AbiType::Handle,
        // Needs no capability: the set observes only resources the caller
        // already holds, each owner-checked when added. Low-volume (once per
        // multiplexing service) but not security-relevant on its own, so it is
        // not audited.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::WAITSET_CTL,
        name: "waitset_ctl",
        arg_count: 5,
        args: [
            // The wait-set handle, the op (Add/Del), the source kind
            // (Endpoint/Irq), the resource id (endpoint id or IRQ handle),
            // then the caller's opaque token for this member.
            AbiType::Handle,
            AbiType::U32,
            AbiType::U32,
            AbiType::U64,
            AbiType::U64,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Needs no capability: an `Add` resolves and owner-checks the named
        // resource against the kernel-trusted caller before recording it (a
        // resource the caller does not own fails closed), so the set can never
        // observe authority the caller lacks. Modifying membership is
        // low-volume and not audited per call.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::WAITSET_WAIT,
        name: "waitset_wait",
        arg_count: 3,
        args: [
            // The wait-set handle, the relative timeout in nanoseconds
            // (`u64::MAX` = no timeout), then the non-null `token_out`
            // `UserPtr` the ready member's token is written to.
            AbiType::Handle,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Needs no capability of its own: it only *observes* readiness of
        // resources the caller already holds (the members owner-checked when
        // added) and re-checks each against the kernel-trusted caller as it is
        // scanned. Like the other high-volume blocking waiters (`call_recv`,
        // `irq_wait`) it is not audited per call, to avoid drowning the audit
        // log.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_OPEN,
        name: "fs_open",
        arg_count: 5,
        args: [
            // The directory a relative path starts from (`FD_CWD` for the
            // working directory), the non-null path `UserPtr` and its length,
            // the `OpenFlags` bits, then the mode a create asks for.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
            AbiType::U32,
            AbiType::Unit,
        ],
        // Returns the new file descriptor; a `Handle` minted against the
        // caller's per-process descriptor table.
        ret: AbiType::Handle,
        // `CAP_FS_ACCESS` checked in the handler: a path named through a
        // directory capability (`GRANT_SUBTREE`) is authorised by it instead.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_CLOSE,
        name: "fs_close",
        arg_count: 1,
        args: [
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Ungated at the dispatcher: a descriptor may be backed by a
        // filesystem path (opened under `CAP_FS_ACCESS`) or by a resource
        // reference (opened under its namespace's own authority), so the
        // authority is possession of the descriptor, established at open —
        // not a blanket filesystem gate re-checked on every operation. The
        // handler resolves the backing and applies the backing-specific
        // check (a path-backed descriptor still requires `CAP_FS_ACCESS`),
        // like `rlimit_set`'s fine-grained handler gate. Releasing one's own
        // descriptor is high-volume and not audited.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_READ,
        name: "fs_read",
        arg_count: 4,
        args: [
            // fd, byte offset, non-null `UserPtr` destination, length.
            AbiType::U32,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Ungated at the dispatcher: the descriptor's backing decides the
        // authority (a path-backed descriptor requires `CAP_FS_ACCESS`, a
        // resource-backed one was authorised by its namespace at open), so
        // the handler applies the backing-specific check rather than a
        // blanket filesystem gate. Reads are high-volume; not audited.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_WRITE,
        name: "fs_write",
        arg_count: 4,
        args: [
            // fd, byte offset, non-null `UserPtr` source, length.
            AbiType::U32,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Ungated at the dispatcher: the descriptor's backing decides the
        // authority (a path-backed descriptor requires `CAP_FS_ACCESS`, a
        // resource-backed one was authorised by its namespace at open), so
        // the handler applies the backing-specific check rather than a
        // blanket filesystem gate. A write mutates state; audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_READDIR,
        name: "fs_readdir",
        arg_count: 4,
        args: [
            // The directory handle, the batch buffer, then a `ReaddirFrom`.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // `CAP_FS_ACCESS` checked in the handler: a path named through a
        // directory capability (`GRANT_SUBTREE`) is authorised by it instead.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_STAT,
        name: "fs_stat",
        arg_count: 3,
        args: [
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Ungated at the dispatcher, like `fs_read`: the descriptor's backing
        // decides the authority. A descriptor the caller opened itself still
        // requires `CAP_FS_ACCESS`, applied in the handler; a delegated one
        // runs under the grantor's captured set, which is what lets a
        // recipient holding no filesystem capability describe the file it was
        // handed. Not audited — a pure observer.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_TRUNCATE,
        name: "fs_truncate",
        arg_count: 2,
        args: [
            AbiType::U32,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Ungated at the dispatcher, like `fs_write`: the descriptor's
        // backing decides the authority, and the handler additionally refuses
        // a handle not opened for writing and a delegated extent ceiling the
        // new length would exceed. Mutates persistent state; audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_SYNC,
        name: "fs_sync",
        arg_count: 1,
        args: [
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Ungated at the dispatcher for the same reason as `fs_stat`: the
        // holder of a delegated descriptor must be able to force its own
        // writes to the medium, and the handler applies the backing's own
        // capability check.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_MKDIR,
        name: "fs_mkdir",
        arg_count: 4,
        args: [
            // The start directory, the path and its length, and the mode the
            // directory asks for.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // `CAP_FS_ACCESS` checked in the handler: a path named through a
        // directory capability (`GRANT_SUBTREE`) is authorised by it instead.
        required_capability: None,
        // Creates a directory; audited.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_UNLINK,
        name: "fs_unlink",
        arg_count: 5,
        args: [
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            // The validated `UnlinkFlags` word: empty removes the named
            // file or (empty) directory; `DIRECTORY` restricts the removal
            // to an (empty) directory (the atomic `rmdir` posture); an
            // `EXPECT_*` bit makes it conditional on the `NodeExpect` the
            // next word addresses. A reserved bit fails closed at dispatch.
            AbiType::U32,
            // The `NodeExpect` address, null exactly without an expectation
            // bit.
            AbiType::UserPtrOrNull,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // `CAP_FS_ACCESS` checked in the handler: a path named through a
        // directory capability (`GRANT_SUBTREE`) is authorised by it instead.
        required_capability: None,
        // Removes a name; audited.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::DMA_FREE,
        name: "dma_free",
        arg_count: 2,
        args: [
            AbiType::Handle,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Releasing a DMA buffer is gated by the same `CAP_MEM_DMA` that
        // carved it: a task that may carve a device-readable region must be
        // the one to reclaim it, and the kernel additionally frees only a
        // buffer live in the caller's own DMA window.
        required_capability: Some(CapabilityId::MEM_DMA),
        // IS audited per call, symmetric with `dma_alloc`: releasing a
        // region the hardware could touch is a security-relevant event, and
        // a long-running driver frees one buffer per transfer — low-volume
        // relative to the data it moves — so the record cannot drown the log.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_RENAME,
        name: "fs_rename",
        arg_count: 4,
        args: [
            // Non-null `UserPtr`s to the source's and the destination's
            // `PathAt`.
            AbiType::UserPtr,
            AbiType::UserPtr,
            // The validated `RenameFlags` word: empty is POSIX `rename()`,
            // replacing an existing destination; `NO_REPLACE` refuses the
            // move instead; `EXPECT_NODE` makes it conditional on the
            // `NodeExpect` the next word addresses. A reserved bit fails
            // closed at dispatch.
            AbiType::U32,
            // The `NodeExpect` address, null exactly without `EXPECT_NODE`.
            AbiType::UserPtrOrNull,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // `CAP_FS_ACCESS` checked in the handler: a path named through a
        // directory capability (`GRANT_SUBTREE`) is authorised by it instead.
        required_capability: None,
        // Moves a name (and may replace a destination); audited like the
        // other mutating filesystem calls.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_PEER_ORIGIN,
        name: "call_peer_origin",
        arg_count: 4,
        args: [
            // endpoint id, in-service ticket, origin-out ptr, out cap.
            AbiType::IpcEndpoint,
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the origin-bytes-written-or-`-errno` convention, like
        // `call_recv`.
        ret: AbiType::U64,
        // Gated like `call_recv`/`call_reply` by the endpoint's required
        // receive capability against the reading server (enforced in the
        // handler), not a flat dispatcher gate. Not audited per call: a
        // server reads a caller's origin on its high-volume serve path, and a
        // refused capability is audited by the dispatcher regardless.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::WALL_TIME_GET,
        name: "wall_time_get",
        arg_count: 2,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` convention, like
        // `call_peer_origin` / `call_recv`.
        ret: AbiType::U64,
        // Reading the wall clock is unprivileged, like `clock_get`: any task
        // may ask what time it is. Not audited — a pure observer, and a
        // high-volume one for a time-stamping caller.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::WALL_TIME_SET,
        name: "wall_time_set",
        arg_count: 3,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Driving the system clock is a privileged, security-relevant act
        // (it can move timestamps and certificate-validity windows), so it
        // is gated by `CAP_TIME_SET` and audited per call. The setter is
        // low-volume (a boot seed, occasional re-syncs).
        required_capability: Some(CapabilityId::TIME_SET),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::BOOT_ID_GET,
        name: "boot_id_get",
        arg_count: 2,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` convention, like
        // `wall_time_get`.
        ret: AbiType::U64,
        // The boot id is a public per-boot nonce, not a secret, so reading it
        // is unprivileged like `clock_get` / `wall_time_get`. Not audited — a
        // pure observer.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::SYSINFO_INTROSPECT,
        name: "sysinfo_introspect",
        arg_count: 4,
        args: [
            // domain, arg (selector/offset), out ptr, out capacity.
            AbiType::U32,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` register convention
        // `hw_tree_read` / `users_db_read` use.
        ret: AbiType::U64,
        // The unfiltered global system view is privileged and held only by
        // the `sysinfod` broker, gated exactly like the hardware-tree read.
        // Not audited per call: the broker re-reads on every client query (it
        // is the high-volume consumer) and the audited security decision is
        // the client-facing query the broker records, not this observation;
        // a capability denial is audited by the dispatcher regardless.
        required_capability: Some(CapabilityId::SYSINFO_INTROSPECT),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::TERMINAL_SIZE,
        name: "terminal_size",
        arg_count: 3,
        args: [
            // The standard descriptor to query, then the out buffer the
            // encoded `TerminalSize` is written into, then its capacity.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` register convention
        // `wall_time_get` / `boot_id_get` use.
        ret: AbiType::U64,
        // Asking how big one's own terminal is unprivileged, like
        // `clock_get` / `wall_time_get`. Not audited — a pure observer a
        // full-screen program may re-read freely.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::SIGNAL,
        name: "signal",
        arg_count: 2,
        args: [
            // The target PID to signal, the whole register, then the
            // `Signal` discriminant. The handler validates both.
            AbiType::I64,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The authority depends on the target, so the dispatcher cannot gate
        // the call with one capability: signalling a child the caller spawned
        // (like `wait`, the parent/child relationship is the authority) or
        // another process of the caller's own principal grants nothing over
        // anyone else and needs none, while a target belonging to a different
        // principal needs `CAP_PROC_CONTROL` — which the handler checks
        // against the target's kernel-attested owner and audits. It IS
        // audited per call — delivering a signal is a security-relevant
        // process-lifecycle decision, exactly as `spawn`/`wait`/`exit` are
        // audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_CHDIR,
        name: "fs_chdir",
        arg_count: 4,
        args: [
            // The start directory, the path and its length (null and 0
            // exactly with `EMPTY_PATH`), then the `AtFlags` bits.
            AbiType::U32,
            AbiType::UserPtrOrNull,
            AbiType::Len,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The coarse filesystem-access gate; the per-path authority is the
        // VFS inode model (search on the target directory) under the caller's
        // real credentials. Changing the working directory is a
        // security-relevant resolve+authorise, so it is audited like
        // `fs_open`.
        required_capability: Some(CapabilityId::FS_ACCESS),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_GETCWD,
        name: "fs_getcwd",
        arg_count: 2,
        args: [
            // Non-null `UserPtr` the working directory is written into, then
            // its capacity.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` register convention
        // `terminal_size` / `wall_time_get` use.
        ret: AbiType::U64,
        // Spelling the directory reads the entries of every directory above
        // it, which is filesystem use like any other; it changes nothing, so
        // it is not audited.
        required_capability: Some(CapabilityId::FS_ACCESS),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::RESOURCE_OPEN,
        name: "resource_open",
        arg_count: 3,
        args: [
            // Non-null `UserPtr` to the textual resource reference, its
            // length (at most `RESOURCE_REF_MAX`), then the `OpenFlags` bits.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // Returns the new descriptor; a `Handle` minted against the caller's
        // per-process descriptor space, exactly as `fs_open` does.
        ret: AbiType::Handle,
        // Ungated at the dispatcher: authorisation is per namespace and
        // selector inside the resolver (an unprivileged resource such as
        // `sys:random` needs no capability; a privileged namespace is
        // checked against the kernel-attested caller and fails closed),
        // mirroring how `ipc_call` / `rlimit_set` carry no blanket gate but
        // enforce a fine-grained check in the handler. Resolving a resource
        // to a descriptor is a security-relevant decision, so it IS audited
        // per call, like `fs_open`.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SELF_ORIGIN,
        name: "self_origin",
        arg_count: 2,
        args: [
            // Non-null `UserPtr` to the caller's output buffer, then its
            // capacity (at least `ORIGIN_WIRE_LEN`).
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` register convention
        // `call_peer_origin` / `boot_id_get` use.
        ret: AbiType::U64,
        // A task may always read its own kernel-attested identity; doing so
        // grants no authority over any other principal, so — like `boot_id_get`
        // — it needs no capability and is not audited (a pure self-observer).
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::USERS_ADMIN,
        name: "users_admin",
        arg_count: 4,
        args: [
            // Non-null `UserPtr` to the typed request record, its length,
            // then the non-null `UserPtr` response buffer the list
            // operations fill and its capacity.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` register convention
        // `hw_tree_read` / `users_db_read` use (mutating operations answer
        // zero bytes).
        ret: AbiType::U64,
        // Editing the account databases is the account-administration
        // authority, never ambient: gated on `CAP_USER_ADMIN` at dispatch,
        // with the finer never-widen / last-administrator / format checks
        // enforced in the handler. Every call IS audited — account
        // administration is a security-relevant decision and is low-volume,
        // so the records cannot drown the log.
        required_capability: Some(CapabilityId::USER_ADMIN),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SEAT_SWITCH,
        name: "seat_switch",
        arg_count: 2,
        args: [
            // The seat to retarget, then the index of the installed text
            // console that becomes its foreground.
            AbiType::U64,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Retargeting a seat's foreground redirects every subsequent
        // keystroke of an unowned seat — the console-hijack primitive — so
        // it is the seat-multiplexing authority's alone (`CAP_SEAT_ADMIN`),
        // never ambient and never a
        // `CAP_DISPLAY` power. A security-relevant ownership change, so it
        // IS audited per call; switches are low-volume (a session
        // hand-over), so the record cannot drown the log.
        required_capability: Some(CapabilityId::SEAT_ADMIN),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SEAT_REVOKE,
        name: "seat_revoke",
        arg_count: 1,
        args: [
            // The seat whose current lease is revoked.
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Evicting another principal's lease is the seat-multiplexing
        // authority's alone (`CAP_SEAT_ADMIN`), never ambient: `CAP_DISPLAY`
        // owns one lease and cannot revoke another's. A security-relevant
        // ownership change, so it IS audited per call — the handler's record
        // carries the evicted owner's task id, so every eviction is
        // attributable — and revocations are low-volume, so the record
        // cannot drown the log.
        required_capability: Some(CapabilityId::SEAT_ADMIN),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CONSOLE_FOREGROUND,
        name: "console_foreground",
        arg_count: 2,
        args: [
            // The readable standard-stream descriptor naming the console,
            // then the child PID to mark foreground, the whole register
            // (`0` clears the slot).
            AbiType::U32,
            AbiType::I64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The controlling ownership is a property of the console the
        // reader holds, so the control shares `stream_input_mode`'s
        // `CAP_CONSOLE_READ` gate; the *target* authority is the
        // parent/child relationship the handler validates, and the slot
        // transition itself is owner/granter-checked on the device
        // (`plans/DISPLAY.md` D5) so a bystander can neither take nor
        // clear the drain right. It IS audited — redirecting who drains
        // the console and receives `^C`/`^Z` signal delivery is a
        // security-relevant process-lifecycle decision (like `signal`) and
        // is low-volume (once per foreground job), so the record cannot
        // drown the log.
        required_capability: Some(CapabilityId::CONSOLE_READ),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::PIPE_CREATE,
        name: "pipe_create",
        arg_count: 1,
        args: [
            // The out-pointer the kernel writes the two new descriptors
            // into: the read end first, then the write end (two `u32`s).
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Unprivileged: a pipe mints two descriptors of the caller's own
        // open table and reaches nothing else — no cross-principal
        // authority exists to gate (`plans/SPAWN.md` SP10; the `mem_map`
        // precedent). Handing an end to a child rides the
        // `CAP_PROC_SPAWN`-gated spawn. Not audited: creating a pipe is a
        // high-volume, security-neutral allocation (every shell pipeline
        // mints one), and the spawn that transfers an end IS audited.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_SET_MODE,
        name: "fs_set_mode",
        arg_count: 5,
        args: [
            // The start directory, the path and its length (null and 0
            // exactly with `EMPTY_PATH`).
            AbiType::U32,
            AbiType::UserPtrOrNull,
            AbiType::Len,
            // The new permission bits. A word carrying any bit above
            // `FS_MODE_MASK` (the `rwx` triads plus setuid/setgid/sticky)
            // fails closed at dispatch — never masked to a mode the caller
            // did not ask for.
            AbiType::U32,
            // The `AtFlags` bits.
            AbiType::U32,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        required_capability: Some(CapabilityId::FS_ACCESS),
        // Rewrites an inode's permission bits; audited.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::PORT_RESOLVE,
        name: "port_resolve",
        arg_count: 2,
        args: [
            // The ASCII name bytes; validated against the `PortName`
            // grammar kernel-side before the registry is consulted.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::IpcEndpoint,
        // Unprivileged: resolving a name grants nothing — every send is
        // still capability-checked at the port, and publication is a
        // kernel-side bind-authority-checked operation. Not audited: a
        // pure observer, like `cap_query` and `clock_get`.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FILE_MAP,
        name: "file_map",
        arg_count: 3,
        args: [
            // The descriptor to map; must be open for reading and backed
            // by a node of a mounted volume (a resource or pipe backing is
            // refused by the handler — only a positional byte store can page).
            AbiType::U32,
            // The file byte offset the mapping starts at (page-aligned).
            // Always 64-bit: a mappable file may exceed both `usize` and
            // any 32-bit figure (storage width is never pointer width).
            AbiType::U64,
            // The mapping length in bytes (rounded up to whole pages);
            // 64-bit for the same reason as the offset.
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Ungated at the dispatcher, like `fs_read`: the descriptor's
        // backing decides the authority, and the region keeps it, so every
        // demand-paged read is checked as the descriptor would be — the
        // process's live identity for a descriptor it opened, the captured
        // one for a conferred or granted descriptor. Like `fs_read` it is
        // not audited per call.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FILE_UNMAP,
        name: "file_unmap",
        arg_count: 2,
        args: [
            AbiType::U64,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The release half of `file_map`: it only shrinks the caller's
        // own address space, so it is the unprivileged, unaudited
        // baseline (the `mem_unmap` posture).
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::POINTER_INJECT,
        name: "pointer_inject",
        arg_count: 4,
        args: [
            // The seat the decoded pointer event belongs to (the seat whose
            // pointing device produced it), then the encoded record, then
            // when the device reported it — `POINTER_EDGE_UNTIMED` when the
            // driver cannot say — which the seat's chatter filter measures
            // a button edge by. An unknown seat id fails closed with
            // `NotFound`.
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` so the C view carries the bytes-consumed-or-`-errno`
        // register convention `key_inject` uses.
        ret: AbiType::U64,
        // Feeding the system pointer stream is privileged, never ambient:
        // only the pointer-input driver that decoded a discovered device
        // holds `CAP_INPUT_INJECT` — the same gate, and the same posture,
        // as `key_inject`. It fires once per motion/button event (far more
        // often than a key edge), so auditing every call would drown the
        // log — it is NOT audited; the device manager's one-time driver
        // load IS the audited security decision.
        required_capability: Some(CapabilityId::INPUT_INJECT),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::POINTER_READ,
        name: "pointer_read",
        arg_count: 3,
        args: [
            // The seat whose desktop pointer channel is drained (only its
            // owner may), then the buffer a timed record is written to. An
            // unknown seat id fails closed with `NotFound`.
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` so the C view carries the bytes-read-or-`-errno` register
        // convention `keyboard_read` uses.
        ret: AbiType::U64,
        // Reading the pointer channel is privileged, never ambient: the
        // capability is `CAP_INPUT_READ`, and the drain is additionally
        // owner-gated kernel-side against the seat's live lease, so pointer
        // input is delivered only to the task that owns the surface
        // (`plans/DISPLAY.md`) — the same double gate as `keyboard_read`.
        // Like the other high-volume stream readers it is NOT audited.
        required_capability: Some(CapabilityId::INPUT_READ),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::VOLUME_ATTACH,
        name: "volume_attach",
        arg_count: 2,
        args: [
            // Non-null `UserPtr` to the encoded `VolumeAttachRequest`,
            // then its length (at most `VOLUME_ATTACH_MAX_LEN`).
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Attaching a filesystem and publishing its root reshapes the
        // storage namespace for every principal, so it carries the mount
        // authority and every decision is audited (the drives.md
        // fs.root.attached / fs.hotplug.root_added events).
        required_capability: Some(CapabilityId::FS_MOUNT),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::VOLUME_DETACH,
        name: "volume_detach",
        arg_count: 2,
        args: [
            // Non-null `UserPtr` to the encoded `VolumeDetachRequest`
            // (the 16-byte volume identity and the mode byte), then its
            // exact length.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `0` for a volume taken down, `VOLUME_LEFT_IN_USE` for one an idle
        // detach left as it was.
        ret: AbiType::I32,
        // The retraction half of `volume_attach`, `fsserve_attach` and
        // `image_attach`. The principal a network or disk-image volume was
        // attached for may detach it, and the user at the seat a removable
        // device's volume, so the mount authority is checked by the handler
        // against the volume named; every decision is audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SHM_GRANT,
        name: "shm_grant",
        arg_count: 3,
        args: [
            // The shared-region id the caller holds, the call-endpoint id
            // whose serving task receives the grant, and its `ShareTerms`.
            AbiType::Handle,
            AbiType::IpcEndpoint,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the minted grant handle (or a negated errno) back to
        // the caller, who forwards it in-band; the handle is owner-checked
        // at `shm_map`, so the value is useless to a bystander.
        ret: AbiType::U64,
        // Delegating a mapping of cross-process shared memory is privileged
        // exactly as minting one: the same `CAP_SHM` gate as `shm_create`,
        // and every mint is audited — it is a security-relevant grant and
        // low-volume (once per display-surface configure), so the record
        // cannot drown the log.
        required_capability: Some(CapabilityId::SHM),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_PEER_SEAT,
        name: "call_peer_seat",
        arg_count: 3,
        args: [
            // endpoint id, in-service ticket, then the seat id checked.
            AbiType::IpcEndpoint,
            AbiType::Handle,
            AbiType::Handle,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the live lease generation (>= 1), zero where the
        // peer holds none and the seat is given to it, or a negated errno.
        ret: AbiType::U64,
        // Gated like `call_peer_origin` by the endpoint's required receive
        // capability against the reading server (enforced in the handler),
        // not a flat dispatcher gate. Not audited per call: it is the
        // per-frame present gate on the display service's serve path — the
        // kernel-side `PresentGate` is not audited per check either.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_ATTR_GET,
        name: "fs_attr_get",
        arg_count: 5,
        args: [
            // The descriptor, the fsmeta-grammar key bytes, then the
            // caller's value-out buffer. The dispatcher bounds the key
            // length to 1..=FS_ATTR_KEY_MAX before any copy; the grammar
            // itself is validated by the secured VFS through lib/fsmeta.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        // `U64` carries the value byte count (or a negated errno; an
        // absent attribute is `-NoData`, never an empty read).
        ret: AbiType::U64,
        // Ungated at the dispatcher, like `fs_stat`: through a descriptor
        // open for reading the read acts as a byte read does, so a holder of
        // a delegated document with no filesystem capability can read what
        // type it is. `CAP_FS_ACCESS` is applied in the handler against that
        // identity, and against the caller's own for any other descriptor.
        required_capability: None,
        // A pure read, high-volume like fs_stat; not audited per call.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_ATTR_SET,
        name: "fs_attr_set",
        arg_count: 5,
        args: [
            // The descriptor, key bytes, then the opaque value bytes. The
            // dispatcher bounds the key to 1..=FS_ATTR_KEY_MAX and the
            // value to FS_ATTR_VALUE_MAX before any copy.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        required_capability: None,
        // Rewrites persistent inode metadata; audited like fs_set_mode.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_ATTR_LIST,
        name: "fs_attr_list",
        arg_count: 4,
        args: [
            // The descriptor, the index to yield, then the caller's key-out
            // buffer: one key per call.
            AbiType::U32,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the key byte count, `0` for end-of-list (a real
        // key is never empty), or a negated errno.
        ret: AbiType::U64,
        // Ungated at the dispatcher and gated in the handler, as
        // `fs_attr_get` is.
        required_capability: None,
        // A pure read, high-volume like fs_readdir; not audited per call.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_ATTR_REMOVE,
        name: "fs_attr_remove",
        arg_count: 3,
        args: [
            // The descriptor, then the key bytes of the attribute to remove.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        required_capability: None,
        // Rewrites persistent inode metadata; audited like fs_set_mode.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::PORT_BIND,
        name: "port_bind",
        arg_count: 3,
        args: [
            // Port id, maximum payload bytes, and the per-sender depth: the
            // messages one sender may have queued at once (both fail-closed
            // bounds re-checked against the ABI ceilings in the handler).
            AbiType::IpcEndpoint,
            AbiType::Len,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // No flat dispatcher gate: an unrestricted port is an ordinary
        // process resource (the app's window-event mailbox). Binding a
        // reserved well-known id still requires CAP_IPC_BIND_PRIVILEGED,
        // enforced in `Port::create` exactly as `call_create` does.
        required_capability: None,
        // Binding a rendezvous point is a security-relevant, low-volume
        // decision, audited like `call_create`.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::BOOT_FACTS_GET,
        name: "boot_facts_get",
        arg_count: 2,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` convention, like
        // `boot_id_get`.
        ret: AbiType::U64,
        // The boot facts are the machine's public shape (arch, core count,
        // installed memory), minted once at boot and immutable — not live
        // state and not a secret — so reading them is unprivileged like
        // `boot_id_get`. Not audited — a pure observer.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FD_GRANT,
        name: "fd_grant",
        arg_count: 5,
        args: [
            // The caller's own file or pipe-end descriptor, then the
            // write-extent ceiling, then the recipient's attested process
            // *instance*.
            AbiType::U32,
            // The highest file length the recipient may write or truncate
            // the delegation to: zero for a read-only file and for a pipe
            // end, which have no extent to bound; for a writable file a
            // stated bound, or `GRANT_EXTENT_INHERIT` for the caller's own
            // reach, so that reach is always asked for and never implied by
            // a zero.
            AbiType::U64,
            // The recipient's kernel-attested `ProcId`, as the grantor read
            // it from an `Origin`. A task id is redrawn once its task is
            // gone, so a number could name a later holder by the time the
            // mint runs; the 128-bit instance is minted once and never
            // reissued, so it names one process for all time.
            AbiType::UserPtr,
            AbiType::Len,
            // The flags: `GRANT_FILE_ONLY`, `GRANT_SUBTREE`, or none; any
            // other bit is refused.
            AbiType::U64,
            AbiType::Unit,
        ],
        // `U64` carries the minted grant handle (or a negated errno) back to
        // the caller, who forwards it in-band; the handle resolves only when
        // presented by the recipient task (`fd_redeem`), so the value is
        // useless to a bystander — the `shm_grant` shape.
        ret: AbiType::U64,
        // Delegating filesystem authority is gated exactly as acquiring it:
        // the same `CAP_FS_ACCESS` the descriptor's `fs_open` required. A
        // pipe end carries no filesystem authority but takes the same gate,
        // which is checked before the descriptor is read and so cannot vary
        // with what it is. The mint is audited — a security-relevant grant of
        // authority to another process, and low-volume (once per picker choice
        // or per blob open), so the record cannot drown the log.
        required_capability: Some(CapabilityId::FS_ACCESS),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FD_REDEEM,
        name: "fd_redeem",
        arg_count: 1,
        args: [
            // The grant handle minted to the calling task by `fd_grant`.
            AbiType::Handle,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the freshly installed descriptor number (or a
        // negated errno), like `fs_open`.
        ret: AbiType::U64,
        // Ungated: receiving user-mediated, already-checked authority is the
        // point of the delegation — the recipient may hold no filesystem
        // capability at all, and every later operation on a delegated file is
        // still VFS-checked under the grantor's captured identity. The
        // redemption is audited so the grant's consumption is attributable
        // in the same trail as its mint; it is one-shot, so the volume is
        // bounded by the audited mints.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::MEM_PIN,
        name: "mem_pin",
        arg_count: 0,
        args: [
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Exempting the caller's anonymous memory from the swap tiers is a
        // system-wide denial-of-service lever (pinned bytes can never be
        // reclaimed by compression), so the pin is gated on the dedicated
        // capability and audited per call — a pin is a security-relevant
        // resource decision, and the volume is low (once per monitor/
        // controller start), so the record cannot drown the log.
        required_capability: Some(CapabilityId::MEM_PIN),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::MEM_UNPIN,
        name: "mem_unpin",
        arg_count: 0,
        args: [
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Ungated: releasing the caller's own exemption narrows its
        // footprint and grants nothing (the `mem_unmap` posture). Audited
        // like `mem_pin`, so the trail carries both edges of every pin
        // window.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SIGNAL_INTAKE,
        name: "signal_intake",
        arg_count: 1,
        args: [
            // The `SignalIntakeOp` discriminant; the dispatcher rejects an
            // unknown value before the handler runs (fail closed).
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the value-or-negative-errno convention: `Take`
        // returns the drained signal's wire discriminant, the other ops 0.
        ret: AbiType::U64,
        // Own-process signal disposition grants no authority over any other
        // principal (the `stream_input_mode` tier), so no capability is
        // required. It IS audited per call — changing one's own
        // termination-signal disposition and draining an observed delivery
        // are security-relevant process-lifecycle decisions, exactly as
        // `signal` is audited — so the trail carries the opt-in, the
        // opt-out, and every observed delivery's drain.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SCHED_SET_REALTIME,
        name: "sched_set_realtime",
        arg_count: 1,
        args: [
            // `realtime` boolean: non-zero enters the strict-priority
            // real-time class, zero returns to the fair time-shared class.
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Entering the real-time class lets a task preempt every ordinary
        // task on its CPU system-wide, so the whole syscall is gated on the
        // dedicated capability. A task's scheduling class is per-task state
        // and the capability is static, so only a holder is ever real-time
        // and only a holder ever needs to leave the class: gating both
        // directions denies a legitimate caller nothing while keeping the
        // privileged direction firmly closed. Audited per call: entering or
        // leaving strict priority is a security-relevant scheduling
        // decision, and the volume is low (once per driver start).
        required_capability: Some(CapabilityId::SCHED_REALTIME),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_SET_OWNER,
        name: "fs_set_owner",
        arg_count: 6,
        args: [
            // The start directory, the path and its length (null and 0
            // exactly with `EMPTY_PATH`).
            AbiType::U32,
            AbiType::UserPtrOrNull,
            AbiType::Len,
            // The new owning user id, or `FS_OWNER_UNCHANGED` to leave it.
            AbiType::U32,
            // The new owning group id, or `FS_OWNER_UNCHANGED` to leave it.
            AbiType::U32,
            // The `AtFlags` bits.
            AbiType::U32,
        ],
        ret: AbiType::Errno,
        // The coarse "may use the filesystem at all" gate, like the other
        // path-taking calls; the privileged per-inode rule (reassigning the
        // uid, or setting a gid the caller is not a member of, requires
        // `CAP_FS_CHOWN`) is the secured VFS's. Rewrites persistent inode
        // ownership metadata; audited like `fs_set_mode`.
        required_capability: Some(CapabilityId::FS_ACCESS),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::PTY_CREATE,
        name: "pty_create",
        arg_count: 3,
        args: [
            // The out-pointer the kernel writes the two new descriptors
            // into: the master end first, then the slave end (two `u32`s).
            AbiType::UserPtr,
            // The pty's initial row count; non-zero and `u16`-bounded, else
            // `OutOfRange` before any state is touched.
            AbiType::U32,
            // The pty's initial column count; same bounds.
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Unprivileged, exactly like `pipe_create`: a pty mints two
        // descriptors of the caller's own open table and reaches nothing
        // else, so there is no cross-principal authority to gate. Handing
        // the slave to a child rides the `CAP_PROC_SPAWN`-gated spawn. Not
        // audited: creating a pty is a security-neutral allocation (a
        // terminal mints one per shell), and the spawn that transfers the
        // slave IS audited.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::PTY_SET_SIZE,
        name: "pty_set_size",
        arg_count: 3,
        args: [
            // The pty **master** descriptor whose geometry to set; not a
            // master of the caller fails closed with `NotFound`.
            AbiType::U32,
            // The new row count; non-zero and `u16`-bounded, else
            // `OutOfRange` before any state is touched.
            AbiType::U32,
            // The new column count; same bounds.
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Unprivileged, exactly like `pty_create`: it updates the geometry
        // of the caller's own pty and reaches nothing else. Not audited: a
        // window-size change is a security-neutral property of the caller's
        // own terminal, re-issued on every drag-resize.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_POST,
        name: "call_post",
        arg_count: 5,
        args: [
            // endpoint, request ptr, request len, ticket-out ptr,
            // deadline_ns (`u64::MAX` = no deadline).
            AbiType::IpcEndpoint,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::U64,
            AbiType::Unit,
        ],
        // `Errno` register convention: `Ok(0)` once posted (the ticket is
        // written through `ticket_out`), else `-errno`.
        ret: AbiType::Errno,
        // No flat dispatcher gate: the endpoint enforces its own required
        // send capability and per-endpoint grant against the caller before
        // posting, exactly like `ipc_call`. Audited per call: the async post
        // is the same security-relevant IPC send as `ipc_call`.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_REAP,
        name: "call_reap",
        arg_count: 4,
        args: [
            // endpoint, ticket, reply ptr, reply cap.
            AbiType::IpcEndpoint,
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the reply-bytes-written-or-`-errno` register
        // convention `ipc_call` uses; `-WouldBlock`/`-TimedOut`/`-BrokenPipe`
        // (the endpoint has gone)/`-NotFound` are the non-ready outcomes.
        ret: AbiType::U64,
        // No flat gate: the ticket is the unforgeable authority and the reap
        // is claimant-checked kernel-side. Not audited per call: it is the
        // high-volume drain step of the client event loop, like `call_recv`.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_CANCEL,
        name: "call_cancel",
        arg_count: 2,
        args: [
            // endpoint, ticket.
            AbiType::IpcEndpoint,
            AbiType::Handle,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `Errno` register convention: `Ok(0)` if the caller's posted call
        // was withdrawn, else `-errno` (`NotFound` for a foreign/unknown
        // ticket — no existence oracle).
        ret: AbiType::Errno,
        // No flat gate: only the ticket's own poster may cancel it,
        // claimant-checked kernel-side. Not audited per call: abandoning a
        // wedged transfer is part of the same client drain loop as the reap
        // and changes no authority.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::HW_NODE_HEALTH,
        name: "hw_node_health",
        arg_count: 1,
        args: [
            // The FaultDomainState discriminant of the caller's own node.
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `Errno` register convention: `Ok(0)` once the caller's own node's
        // health is recorded, else `-errno` (an out-of-range health, a caller
        // with no loaded node, or no store wired).
        ret: AbiType::Errno,
        // Shares the `CAP_HW_EMIT` grant with the emit/remove hotplug path: a
        // driver that may publish/retract its own subtree may report its own
        // fault-domain health. It IS audited per call — a coherent
        // fault-domain recovery episode is a security-relevant topology event
        // and is low-volume (a handful per blip), so the record cannot drown
        // the log — symmetric with `hw_emit_node` / `hw_remove_node`.
        required_capability: Some(CapabilityId::HW_EMIT),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::HW_SELF_NODE,
        name: "hw_self_node",
        arg_count: 2,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` convention: an
        // `HwSelfNode` record, the caller's own node id and match keys (a
        // caller with no matched node fails closed `NotFound`).
        ret: AbiType::U64,
        // Needs no capability: a driver learning *its own* node's identity is
        // the unprivileged self-identity baseline (the "read my own pid" /
        // `mem_map` precedent) — it reveals only the node the caller itself
        // bound to, never the global tree, which `hw_tree_read` guards. Not
        // audited: a read of one's own identity is not a security decision.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::SCHED_SET_PRIORITY,
        name: "sched_set_priority",
        arg_count: 2,
        args: [
            // The target PID, the whole register, then the `SchedPriority`
            // discriminant. The handler validates both.
            AbiType::I64,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The authority depends on the target, exactly as `signal`'s does,
        // so the dispatcher cannot gate the call with one capability: the
        // caller may lower a child it spawned or another process of its own
        // principal, a cross-principal target needs `CAP_PROC_CONTROL`, and
        // *raising* a level needs `CAP_PROC_CONTROL` regardless — all
        // checked in the handler against the target's kernel-attested owner
        // and the scheduler's recorded level. It IS audited per call —
        // re-weighting a process's CPU share is a security-relevant
        // process-lifecycle decision, exactly as `signal` is audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SYSTEM_POWER,
        name: "system_power",
        arg_count: 1,
        args: [
            // The `PowerAction` discriminant. The handler decodes it against
            // the closed set and fails closed on `0` or anything unknown.
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `Errno` register convention: the call does not return on success —
        // the platform stops — so every value the caller can observe is a
        // refusal (`-errno`) with the machine still running.
        ret: AbiType::Errno,
        // Unlike `signal` and `sched_set_priority`, the target is not a
        // process whose owner decides the tier: it is the whole machine, so
        // one flat capability expresses the authority exactly and the
        // dispatcher gates the call before the handler runs. Audited on
        // every call — ending every principal's execution is the most
        // security-relevant decision the kernel takes.
        required_capability: Some(CapabilityId::SYSTEM_POWER),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_GRANT,
        name: "call_grant",
        arg_count: 2,
        args: [
            // The call-endpoint id the caller already holds a grant for,
            // then the call-endpoint id whose serving task receives the
            // delegated grant. Both are resolved and owner-checked by the
            // handler; neither is a PID, so a grant can never land on a
            // recycled task identity.
            AbiType::IpcEndpoint,
            AbiType::IpcEndpoint,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the minted grant handle (or a negated errno) back to
        // the caller, who forwards it in-band to the recipient; the handle is
        // owner-checked when the recipient presents it, so the value is
        // useless to a bystander — the `shm_grant` shape.
        ret: AbiType::U64,
        // The endpoint half of `shm_grant`, gated the same way: on the
        // capability the delegated resource itself declares
        // (`HwResourceKind::Endpoint::required_capability`), so delegating
        // per-endpoint call authority is gated exactly as exercising it. It
        // widens nothing — the handler refuses an endpoint the caller does
        // not already hold — and every mint is audited: it is a
        // security-relevant grant and low-volume (once per member at array
        // assembly), so the record cannot drown the log.
        required_capability: Some(CapabilityId::IPC_ENDPOINT),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::BOOT_SESSION_GET,
        name: "boot_session_get",
        arg_count: 0,
        args: [AbiType::Unit; SYSCALL_MAX_ARGS],
        // `U64` carries the `BootSession` discriminant; the value is small
        // and closed, so it needs no out-buffer.
        ret: AbiType::U64,
        // The `boot_facts_get` shape: boot-static, public machine state
        // that names no principal and carries no authority, so no
        // capability gates it and a read is not a security decision worth
        // a record.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::TERMINAL_PURGE,
        name: "terminal_purge",
        arg_count: 1,
        args: [
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The purge destroys the terminal's retained output, so the
        // dispatcher gates it on the write half; the handler additionally
        // requires `CAP_CONSOLE_READ` before touching any state, because
        // the same call discards queued input. Audited, unlike the other
        // terminal controls: this one destroys one principal's data at a
        // session boundary, and it is low-volume (once per session end), so
        // the record cannot drown the log.
        required_capability: Some(CapabilityId::CONSOLE_WRITE),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::THREAD_CREATE,
        name: "thread_create",
        arg_count: 5,
        args: [
            AbiType::UserPtr,
            AbiType::U64,
            AbiType::Len,
            AbiType::U64,
            AbiType::U64,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // A thread runs in the caller's *own* isolated address space under the
        // caller's own single capability record, so creating one grants no
        // authority over anything else — the unprivileged baseline `mem_map`
        // established. The capacity it consumes is bounded by the settable
        // `threads` and `stack-bytes` limits instead of by a capability.
        // Audited: a new schedulable principal is a lifecycle event, like
        // `spawn`.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::THREAD_EXIT,
        name: "thread_exit",
        arg_count: 0,
        args: [
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Unit,
        // Ending oneself needs no capability; audited for the same
        // process-lifecycle reason `exit` is (the last thread out *is* the
        // process exit).
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FUTEX_WAIT,
        name: "futex_wait",
        arg_count: 3,
        args: [
            AbiType::UserPtr,
            AbiType::U32,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The wait key is `(process, uaddr)`, so the call names nothing
        // outside the caller's own address space: unprivileged, exactly as
        // `mem_map`. Not audited — it is the hot blocking primitive every
        // userland mutex and condition variable contends through and it
        // decides no security question; a per-call record would drown the log.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FUTEX_WAKE,
        name: "futex_wake",
        arg_count: 2,
        args: [
            AbiType::UserPtr,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // The release half of `futex_wait`; same self-scoped, unprivileged,
        // unaudited posture.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_SYMLINK,
        name: "fs_symlink",
        arg_count: 5,
        args: [
            // target ptr/len (stored verbatim), then the start directory and
            // the link's own path.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        required_capability: Some(CapabilityId::FS_ACCESS),
        // Adds a name that changes how later resolutions behave; audited
        // like the other mutating filesystem calls.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_READLINK,
        name: "fs_readlink",
        arg_count: 5,
        args: [
            // The start directory, the link path ptr/len, then the caller's
            // output buffer.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // `CAP_FS_ACCESS` checked in the handler: a path named through a
        // directory capability (`GRANT_SUBTREE`) is authorised by it instead.
        required_capability: None,
        // A pure read, high-volume like fs_stat; not audited per call.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_LINK,
        name: "fs_link",
        arg_count: 3,
        args: [
            // Non-null `UserPtr`s to the existing name's and the new name's
            // `PathAt`.
            AbiType::UserPtr,
            AbiType::UserPtr,
            // The validated `LinkFlags` word: empty is POSIX `link()`,
            // following neither final component; `FOLLOW` is
            // `linkat(AT_SYMLINK_FOLLOW)`, resolving the existing name's
            // final link. A reserved bit fails closed at dispatch.
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // `CAP_FS_ACCESS` checked in the handler: a path named through a
        // directory capability (`GRANT_SUBTREE`) is authorised by it instead.
        required_capability: None,
        // Adds a name that changes what a later resolution reaches, and
        // changes when the node's storage is freed; audited like fs_symlink.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_REALPATH,
        name: "fs_realpath",
        arg_count: 6,
        args: [
            // The start directory, the path ptr/len, then the caller's
            // output buffer.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            // The validated `RealpathMode` value: how much of the path must
            // exist. An undefined value fails closed at dispatch.
            AbiType::U32,
        ],
        ret: AbiType::U64,
        required_capability: Some(CapabilityId::FS_ACCESS),
        // A pure read like fs_readlink; not audited per call.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::PORT_READ,
        name: "port_read",
        arg_count: 3,
        args: [
            AbiType::Handle,
            AbiType::Len,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the value read (zero-extended) or, by the shared
        // register convention, a negated errno.
        ret: AbiType::U64,
        // Reaching the legacy I/O port space is privileged, never ambient:
        // the ports a machine exposes include the interrupt controller, the
        // DMA controller, and the reset line, so only a driver granted the
        // matched node's port range holds `CAP_MMIO_MAP` — the same
        // authority that node's port resource already requires — and the
        // kernel bounds every access inside that unforgeable grant. A read
        // is NOT audited: a driver polls a status register (the CMOS
        // update-in-progress flag) far too often for a per-call record, and
        // the read changes nothing a later reader could not observe.
        required_capability: Some(CapabilityId::MMIO_MAP),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::PORT_WRITE,
        name: "port_write",
        arg_count: 4,
        args: [
            AbiType::Handle,
            AbiType::Len,
            AbiType::U32,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries zero on success or a negated errno, exactly like
        // the other unit-returning traps.
        ret: AbiType::U64,
        // The same grant-bounded gate as `port_read`. It IS audited per
        // call, unlike the read: a write changes device state a later
        // reader cannot reconstruct, and a driver issues few of them
        // (selecting a CMOS register, arming a controller), so the record
        // cannot drown the log.
        required_capability: Some(CapabilityId::MMIO_MAP),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::LATENCY_WATCH,
        name: "latency_watch",
        arg_count: 1,
        args: [
            // The frame budget in nanoseconds; `0` disarms. Any value is
            // representable — the kernel clamps rather than refusing — so
            // the whole register is a plain `U64`.
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The budget actually armed, so a caller reads back the clamp and
        // learns from `0` that the image compiles the diagnostics out.
        ret: AbiType::U64,
        // A thread describes only its own responsiveness obligation: no
        // authority is granted, no other thread is reachable, and no
        // scheduling decision changes.
        required_capability: None,
        // Not a security decision, and a surface arms it once per session:
        // the overrun report is the record worth keeping, not the arming.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_LOCK,
        name: "fs_lock",
        arg_count: 6,
        args: [
            // The descriptor, then the `LockMode` and `LockFlags` words, the
            // `start`/`len` range spelling, and the wait deadline.
            AbiType::U32,
            AbiType::U32,
            AbiType::U32,
            AbiType::U64,
            AbiType::U64,
            AbiType::U64,
        ],
        ret: AbiType::Errno,
        // Ungated at the dispatcher, as the byte operations are: the lock is
        // judged on the node under the descriptor's authority, a read for a
        // shared lock and a write for an exclusive one, so a descriptor
        // conferred at spawn locks for a child holding no filesystem
        // capability of its own.
        required_capability: None,
        // A lock grants no authority and withholds none — it coordinates
        // participants who opt in — so it decides no security question. A
        // database taking a lock per record would drown the log.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_LOCK_QUERY,
        name: "fs_lock_query",
        arg_count: 6,
        args: [
            // The descriptor, the `LockMode` being tested, the `start`/`len`
            // range, then the caller's `LockConflict` buffer.
            AbiType::U32,
            AbiType::U32,
            AbiType::U64,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
        ],
        // Bytes written, and `0` for "the request would be granted".
        ret: AbiType::U64,
        // Judged as `fs_lock` is.
        required_capability: None,
        // A pure read of coordination state, like `fs_stat`.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CPUFREQ_BIND,
        name: "cpufreq_bind",
        arg_count: 1,
        args: [
            // The `CpuFreqLimits` the mechanism can deliver.
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Handle,
        required_capability: Some(CapabilityId::CPUFREQ),
        // Taking the role decides what speed the whole machine runs at for
        // every principal, so the grant is recorded — and it happens once per
        // driver bring-up, so the record cannot drown the log.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CPUFREQ_WAIT,
        name: "cpufreq_wait",
        arg_count: 3,
        args: [
            // The binding handle, the last sequence the caller observed, and
            // the caller's `CpuFreqTarget` buffer.
            AbiType::Handle,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `Ok(0)` with the target written, mirroring `irq_wait`.
        ret: AbiType::Errno,
        // The same gate the bind required: the wait only observes the role
        // this task already holds.
        required_capability: Some(CapabilityId::CPUFREQ),
        // One record per frequency change would drown the log, exactly as
        // `irq_wait` would per interrupt; the bind above is the audited act.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::NOTICE_READ,
        name: "notice_read",
        arg_count: 3,
        args: [
            // The notice topic, then the non-null `UserPtr` the payload is
            // written to and that buffer's capacity.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` register convention
        // `hw_tree_read` / `resource_grants` use.
        ret: AbiType::U64,
        // Needs no capability: every topic is a machine-wide fact no
        // principal owns — the desktop's own description, the mount table's
        // generation, the memory-pressure band — and each is already readable
        // through a query any process may issue. High-volume by design (one
        // per wake), so not audited per call.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::NOTICE_PUBLISH,
        name: "notice_publish",
        arg_count: 3,
        args: [
            // The notice topic, then the non-null `UserPtr` holding the
            // payload and its exact length.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Authority is per topic rather than one capability: the desktop
        // topic admits only the holder of a seat's live display lease (the
        // kernel-attested fact that names the one principal owning the
        // screen), and the kernel-owned topics admit nobody. A single
        // `CAP_*` would be coarser than the thing it guards. Audited: it is
        // a low-volume authority decision over machine-wide state.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::DMA_QUIESCED,
        name: "dma_quiesced",
        arg_count: 0,
        args: [AbiType::Unit; SYSCALL_MAX_ARGS],
        // `U64` carries the bytes freed, or a negated errno.
        ret: AbiType::U64,
        // Returning device-reachable memory to the allocator is gated by the
        // same `CAP_MEM_DMA` that carves it, and scoped by the kernel to the
        // caller's own node. Audited: it is a security decision, taken once
        // per driver bring-up.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SHM_CREATE_DMA,
        name: "shm_create_dma",
        arg_count: 6,
        args: [
            // The `Dma` grant handle, the byte length, the address bits the
            // device drives, the device's access (`DmaAccess`), how the
            // region's mappings are cached (`DmaCaching`), then the out
            // pointer for the region id and the device address.
            AbiType::Handle,
            AbiType::Len,
            AbiType::U32,
            AbiType::U32,
            AbiType::U32,
            AbiType::UserPtr,
        ],
        // The base virtual address of the caller's mapping, or `-errno`.
        ret: AbiType::U64,
        // A carve the hardware reaches, so `CAP_MEM_DMA` as `dma_alloc`; the
        // handler also demands the `CAP_SHM` any shared region takes. Audited:
        // a device-reachable grant, minted once per transfer set-up.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SHM_GRANT_PEER,
        name: "shm_grant_peer",
        arg_count: 3,
        args: [
            // The region id, the endpoint the caller serves, and the ticket
            // of the call whose poster receives the grant.
            AbiType::Handle,
            AbiType::IpcEndpoint,
            AbiType::Handle,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The minted grant handle, or `-errno`.
        ret: AbiType::U64,
        // Delegating a shared mapping, gated and audited exactly as
        // `shm_grant`.
        required_capability: Some(CapabilityId::SHM),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_PEER_HOLDS,
        name: "call_peer_holds",
        arg_count: 3,
        args: [
            // The endpoint id, the in-service ticket, then the non-null
            // pointer to the quoted resource record.
            AbiType::IpcEndpoint,
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Gated like `call_peer_seat` by the endpoint's receive capability
        // against its owner, and by the DMA controller duty naming the
        // endpoint, in the handler. Not audited: a query whose decision is
        // the server's to record.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::PEER_WATCH,
        name: "peer_watch",
        arg_count: 3,
        args: [
            // The `PeerWatchOp` discriminant; the dispatcher rejects an
            // unknown value before the handler runs.
            AbiType::U32,
            // One 16-byte `ProcId`: read for a watch or unwatch, written for
            // a take.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Watching grants nothing: the watch says only that a process has
        // gone. Not audited: a service watches once per client it holds
        // state for, and an exit is the audit trail's own record already.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_PEER_NODE,
        name: "call_peer_node",
        arg_count: 4,
        args: [
            // The endpoint id, the in-service ticket, then the node-out
            // pointer and its capacity.
            AbiType::IpcEndpoint,
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the record-bytes-written-or-`-errno` convention, like
        // `call_peer_origin`.
        ret: AbiType::U64,
        // Gated like `call_peer_seat` by the endpoint's receive capability
        // against its owner, in the handler. Not audited: a read whose
        // decision is the server's to record.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FD_REDEEM_FROM,
        name: "fd_redeem_from",
        arg_count: 3,
        args: [
            // The grant handle minted to the calling task, then the
            // expected grantor's attested `ProcId` and its length.
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the freshly installed descriptor number (or a
        // negated errno), like `fd_redeem`.
        ret: AbiType::U64,
        // Ungated and audited for `fd_redeem`'s reasons; the grantor binding
        // narrows what may be redeemed and grants nothing.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SHM_MAP_FROM,
        name: "shm_map_from",
        arg_count: 5,
        args: [
            // The grant handle, the expected grantor's attested `ProcId` and
            // its length, the most bytes the caller will map, then the out
            // pointer the region's byte length is written to.
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Unit,
        ],
        // The mapped base, or a negated errno, as `shm_map`.
        ret: AbiType::U64,
        // Gated and audited for `shm_map`'s reasons; the grantor binding
        // narrows what may be mapped and grants nothing.
        required_capability: Some(CapabilityId::SHM),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::TOUCH_INJECT,
        name: "touch_inject",
        arg_count: 3,
        args: [
            // The seat the touch surface belongs to, then the encoded frame.
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The bytes consumed, or a negated errno, as `pointer_inject`.
        ret: AbiType::U64,
        // Gated and unaudited for `pointer_inject`'s reasons: a frame per
        // device scan is far too frequent to audit, and the driver's load
        // is the audited decision.
        required_capability: Some(CapabilityId::INPUT_INJECT),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::TOUCH_READ,
        name: "touch_read",
        arg_count: 3,
        args: [
            // The seat whose touch channel is drained (only its owner may),
            // then the frame buffer.
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The bytes read, or a negated errno, as `pointer_read`.
        ret: AbiType::U64,
        // `CAP_INPUT_READ` and the seat's live lease, as `pointer_read`;
        // unaudited as every high-volume stream reader is.
        required_capability: Some(CapabilityId::INPUT_READ),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_WATCH,
        name: "fs_watch",
        arg_count: 2,
        args: [
            AbiType::U32,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // A watch observes no more than `fs_readdir` on the same descriptor
        // shows, as the same identity: a directory capability's, else the
        // caller's with `CAP_FS_ACCESS`, checked in the handler. Arming one
        // mutates nothing, so it is unaudited like the read.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_WATCH_READ,
        name: "fs_watch_read",
        arg_count: 3,
        args: [
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Checked in the handler as `fs_watch` is.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::PORT_ADMIT,
        name: "port_admit",
        arg_count: 2,
        args: [
            // The caller's own port, then the call endpoint whose serving
            // instance is admitted.
            AbiType::IpcEndpoint,
            AbiType::IpcEndpoint,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // No flat gate: the handler lets only the port's owner narrow it.
        required_capability: None,
        // Deciding who may wake a mailbox is a security decision, audited
        // like binding it.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FOREGROUND_HELD,
        name: "foreground_held",
        arg_count: 1,
        args: [
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `1` held, `0` not held: a two-valued answer needs no out-buffer.
        ret: AbiType::U64,
        // The read half's authority, as every terminal control names; the
        // answer is the caller's own standing, so it is no decision worth a
        // record.
        required_capability: Some(CapabilityId::CONSOLE_READ),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::HW_NODE_SETTLE,
        name: "hw_node_settle",
        arg_count: 0,
        args: [AbiType::Unit; SYSCALL_MAX_ARGS],
        // `Errno` register convention: `Ok(0)` once the caller's own node is
        // settled, else `-errno`.
        ret: AbiType::Errno,
        // The publish path's grant: settling says the publishing is done.
        // A progress report that changes no authority, once per driver, so
        // it is no decision worth a record.
        required_capability: Some(CapabilityId::HW_EMIT),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CONSOLE_ADOPT,
        name: "console_adopt",
        arg_count: 6,
        args: [
            // The `Dma` grant handle, the mode's width and height, the
            // address bits the device drives, then the buffer the hosted
            // console's record is written to and its capacity.
            AbiType::Handle,
            AbiType::U32,
            AbiType::U32,
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
        ],
        // `U64` carries the bytes-written-or-`-errno` convention.
        ret: AbiType::U64,
        // The caller's device reads the console's memory by DMA, so the DMA
        // grant gates it; the handler answers only the driver of the node
        // discovery marked `ConsoleHost`, and moves a console the firmware lit
        // a screen for only once the boot has handed it on. Audited: it gives
        // a device the console.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::WAITSET_CLOSE,
        name: "waitset_close",
        arg_count: 1,
        args: [
            AbiType::Handle,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The handler closes only a set of the caller's own; unaudited like
        // the create it undoes.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::PORT_UNBIND,
        name: "port_unbind",
        arg_count: 1,
        args: [
            AbiType::IpcEndpoint,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The handler unbinds only a port of the caller's own, and audits
        // it like the bind it undoes, so the trail carries both edges.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_PEER_PORT,
        name: "call_peer_port",
        arg_count: 3,
        args: [
            // The endpoint id, the in-service ticket, then the port id.
            AbiType::IpcEndpoint,
            AbiType::Handle,
            AbiType::IpcEndpoint,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Gated like `call_peer_seat` by the endpoint's receive capability
        // against its owner, in the handler. Not audited: a query whose
        // decision is the server's to record.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::HW_NODE_KEY_SOURCE,
        name: "hw_node_key_source",
        arg_count: 0,
        args: [AbiType::Unit; SYSCALL_MAX_ARGS],
        ret: AbiType::Errno,
        // Only a driver whose keys reach the seat has them to announce. A
        // readiness report that changes no authority, once per driver, so it
        // is no decision worth a record.
        required_capability: Some(CapabilityId::INPUT_INJECT),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FD_GRANT_LOCATION,
        name: "fd_grant_location",
        arg_count: 3,
        args: [
            // The caller's own descriptor, then the recipient's attested
            // `ProcId` and its length.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the minted handle (or a negated errno), like
        // `fd_grant`.
        ret: AbiType::U64,
        // A location opens nothing, so it takes no capability; what it tells
        // is recorded where it is told, at the redemption.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FD_REDEEM_LOCATION,
        name: "fd_redeem_location",
        arg_count: 5,
        args: [
            // The handle, the expected grantor's attested `ProcId` and its
            // length, then the buffer the path is written to and its
            // capacity.
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        // `U64` carries the path's length (or a negated errno), like
        // `fs_getcwd`.
        ret: AbiType::U64,
        // A path is told only to a principal that may name one; the telling
        // is audited.
        required_capability: Some(CapabilityId::FS_ACCESS),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CONSOLE_DAMAGE,
        name: "console_damage",
        arg_count: 2,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `U64` carries the bytes-written-or-`-errno` convention; `0` when
        // nothing is owed.
        ret: AbiType::U64,
        // Answered only for the driver instance the console is hosted for,
        // which the handler checks from kernel state. Not audited: a high-volume read
        // of what the caller's own display shows.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CONSOLE_RELINQUISH,
        name: "console_relinquish",
        arg_count: 0,
        args: [AbiType::Unit; SYSCALL_MAX_ARGS],
        // `Errno` register convention: `Ok(0)` once the memory is given back.
        ret: AbiType::Errno,
        // The caller vouches for its device's DMA, so the DMA grant gates it;
        // the handler answers only the live driver of the hosting node.
        // Audited: it takes the console off a device.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SHARE_MAP,
        name: "share_map",
        arg_count: 1,
        args: [
            // The out pointer the region's byte length is written to, the
            // kernel's own record of it.
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The mapped base address, or a negated errno.
        ret: AbiType::U64,
        // The grant minted at the sandbox spawn is the authority, so a
        // capability-empty child can map the one region it was handed and no
        // other. Audited like `shm_map`: a window onto another process's
        // memory, granted once per spawn.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_SEEK_REGION,
        name: "fs_seek_region",
        arg_count: 3,
        args: [
            // fd, byte offset, `SeekRegion` discriminant.
            AbiType::U32,
            AbiType::U64,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Ungated at the dispatcher, like `fs_read`: where a file's holes lie
        // is metadata of the node the descriptor already reaches, decided by
        // its backing. A read of placement, never of content; not audited.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_PUNCH,
        name: "fs_punch",
        arg_count: 3,
        args: [
            // fd, byte offset, length.
            AbiType::U32,
            AbiType::U64,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Ungated at the dispatcher, like `fs_truncate`: punching a hole is
        // writing zeros, so the handler refuses a handle not opened for
        // writing and the descriptor's backing decides the rest. Destroys
        // stored bytes; audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_UMASK,
        name: "fs_umask",
        arg_count: 1,
        args: [
            // The new mask, or `FS_UMASK_QUERY` to read it unchanged.
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The mask held before.
        ret: AbiType::U64,
        // A process's mask decides only what its own creates are born with,
        // bits their owner may change at will, so it is ungated and not
        // audited.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_ACCESS,
        name: "fs_access",
        arg_count: 5,
        args: [
            // The start directory, the path and its length (null and 0
            // exactly with `EMPTY_PATH`), the `Access` bits asked, then the
            // `AtFlags` bits.
            AbiType::U32,
            AbiType::UserPtrOrNull,
            AbiType::Len,
            AbiType::U32,
            AbiType::U32,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // `CAP_FS_ACCESS` checked in the handler: a path named through a
        // directory capability (`GRANT_SUBTREE`) is authorised by it instead.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::VOLUME_READ,
        name: "volume_read",
        arg_count: 4,
        args: [
            // Served-volume id, first block, non-null `UserPtr`
            // destination, length in bytes.
            AbiType::U64,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The class capability of a user-space filesystem driver; the
        // handler holds it to the one volume its grant names. The data path
        // of an authority decided at serve time: not audited.
        required_capability: Some(CapabilityId::FS_SERVE),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::VOLUME_WRITE,
        name: "volume_write",
        arg_count: 4,
        args: [
            // Served-volume id, first block, non-null `UserPtr` source,
            // length in bytes.
            AbiType::U64,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // As `volume_read`, its source rather than its destination.
        required_capability: Some(CapabilityId::FS_SERVE),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::VOLUME_CTL,
        name: "volume_ctl",
        arg_count: 5,
        args: [
            // Served-volume id, non-null `UserPtr` to the `VolumeCtl`
            // frame and its length, non-null `UserPtr` reply buffer and
            // its capacity.
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // As `volume_read`: a description, a flush or a discard of the
        // volume the grant names. Not audited.
        required_capability: Some(CapabilityId::FS_SERVE),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::VOLUME_SERVE,
        name: "volume_serve",
        arg_count: 5,
        args: [
            // Served-volume id, non-null `UserPtr` to the `ServeFrame` and
            // its length, non-null `UserPtr` for the `ServeGrant` and its
            // capacity.
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // Serving a filesystem puts a volume into the namespace under the
        // driver's account of it, so every decision is audited.
        required_capability: Some(CapabilityId::FS_SERVE),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FSSERVE_OFFER,
        name: "fsserve_offer",
        arg_count: 4,
        args: [
            // Non-null `UserPtr` to the `NetworkOffer` and its length,
            // non-null `UserPtr` for the `OfferGrant` and its capacity.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // The serving half of a network volume: the user-space filesystem
        // driver's class capability, and every offer is audited.
        required_capability: Some(CapabilityId::FS_SERVE),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FSSERVE_ATTACH,
        name: "fsserve_attach",
        arg_count: 5,
        args: [
            // The offer, non-null `UserPtr` to the `NetworkAttach` and its
            // length, non-null `UserPtr` for the `NetworkAttachReply` and its
            // capacity.
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // The offer names the one principal and program that may attach it,
        // and a wider presentation needs the mount authority, both judged by
        // the handler against the caller; every attach is audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FSSERVE_CTL,
        name: "fsserve_ctl",
        arg_count: 2,
        args: [
            // The offer, then the `FsserveCtl` code.
            AbiType::U64,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Only the server that made an offer speaks for it. A withdrawal or
        // an abandon is audited by the handler; a sign of life, sent often,
        // is not.
        required_capability: Some(CapabilityId::FS_SERVE),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::VIEW_BIND,
        name: "view_bind",
        arg_count: 2,
        args: [
            // Non-null `UserPtr` to the `ViewBindRequest` and its length.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // An owner may bind its own volume onto an empty directory it owns,
        // judged by the handler under the resolution the bind takes;
        // anything wider needs the mount authority. Every bind is audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::VIEW_UNBIND,
        name: "view_unbind",
        arg_count: 2,
        args: [
            // Non-null `UserPtr` to the target path and its length.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The binder or a mount-authority holder, judged by the handler;
        // every withdrawal is audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::IMAGE_ATTACH,
        name: "image_attach",
        arg_count: 6,
        args: [
            // The image's descriptor, non-null `UserPtr` to the
            // `ImageAttach` and its length, non-null `UserPtr` for the
            // `ImageAttachReply` and its capacity, and the descriptor of the
            // directory holding the image or `IMAGE_NO_DIRECTORY`.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
        ],
        ret: AbiType::U64,
        // The descriptor is the authority over the file, and a wider
        // presentation needs the mount authority, both judged by the handler
        // against the caller; every attach is audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::ARCHIVE_READ,
        name: "archive_read",
        arg_count: 5,
        args: [
            // Served-volume id, region, byte offset, non-null `UserPtr`
            // destination, length in bytes.
            AbiType::U64,
            AbiType::U32,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        ret: AbiType::U64,
        // As `volume_read`: the data path of an authority decided at serve
        // time, held to the one volume the grant names. Not audited.
        required_capability: Some(CapabilityId::FS_SERVE),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::ARCHIVE_WRITE,
        name: "archive_write",
        arg_count: 5,
        args: [
            // Served-volume id, work-file region, byte offset, non-null
            // `UserPtr` source, length in bytes.
            AbiType::U64,
            AbiType::U32,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // As `archive_read`, its source rather than its destination.
        required_capability: Some(CapabilityId::FS_SERVE),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_AWAIT,
        name: "call_await",
        arg_count: 4,
        args: [
            // endpoint, ticket, reply ptr, reply cap: `call_reap`'s.
            AbiType::IpcEndpoint,
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `call_reap`'s reply-bytes-written-or-`-errno` convention.
        ret: AbiType::U64,
        // As `call_reap`: the ticket is the authority, claimant-checked
        // kernel-side, and the wait for a reply is not a security decision.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::VOLUME_RETITLE,
        name: "volume_retitle",
        arg_count: 2,
        args: [
            // Non-null `UserPtr` to the encoded `VolumeRetitleRequest`, then
            // its length.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Who may retitle turns on the volume named, which the handler judges:
        // a disk image's owner, the mount authority over a device's volume, or
        // the user at the seat over a removable one whose root they may
        // write. Every decision is audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::VOLUME_REPLAY,
        name: "volume_replay",
        arg_count: 2,
        args: [
            // Non-null `UserPtr` to the encoded `VolumeReplayRequest`, then its
            // exact length.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Who may answer turns on the volume named, which the service judges
        // under the volume's claim: the mount authority over any volume, or
        // the process holding the seat, with the seat's own capability, over
        // a removable device's. Every decision is audited.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CHILD_ORIGIN,
        name: "child_origin",
        arg_count: 3,
        args: [
            // The child's pid, the whole register as `wait` takes it, then the
            // origin-out pointer and its capacity.
            AbiType::I64,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `self_origin`'s bytes-written-or-`-errno` convention.
        ret: AbiType::U64,
        // Ungated: the parent/child relation the handler checks is the whole
        // authority, as for `wait`, and learning who its own child is grants a
        // parent none, as `self_origin` grants a task none. Unaudited like
        // `self_origin` and `call_peer_origin`: it changes nothing.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::SHM_GRANT_TO,
        name: "shm_grant_to",
        arg_count: 4,
        args: [
            // The region id, the recipient's attested `ProcId` and its
            // length, then its `ShareTerms`: a process that binds no endpoint
            // is reached only by naming it, and an instance names one process
            // for all time.
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The minted grant handle, or `-errno`.
        ret: AbiType::U64,
        // Delegating a shared mapping, gated and audited exactly as
        // `shm_grant`.
        required_capability: Some(CapabilityId::SHM),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::CODE_INSTALL,
        name: "code_install",
        arg_count: 4,
        args: [
            // The compiler's and the target's pids, whole registers as `wait`
            // takes them; then the region in the compiler's space, an address
            // there rather than a pointer into the caller's, and its length.
            AbiType::I64,
            AbiType::I64,
            AbiType::U64,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The region's address in the target, or `-errno`.
        ret: AbiType::U64,
        // The one way to make memory executable that no signed image carried.
        required_capability: Some(CapabilityId::JIT_MAP_EXEC),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_SET_TIMES,
        name: "fs_set_times",
        arg_count: 6,
        args: [
            // The start directory, the path and its length (null and 0
            // exactly with `EMPTY_PATH`), the `TimesChange` record and its
            // length, and the `AtFlags` bits.
            AbiType::U32,
            AbiType::UserPtrOrNull,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
        ],
        // The `TimesKept` word, or `-errno`.
        ret: AbiType::U64,
        // `CAP_FS_ACCESS` checked in the handler: a path named through a
        // directory capability, or a granted descriptor, acts as its grantor.
        required_capability: None,
        // Rewrites an inode's times; audited.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_VOLUME_STATS,
        name: "fs_volume_stats",
        arg_count: 3,
        args: [
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The bytes written, or `-errno`.
        ret: AbiType::U64,
        // As `fs_stat`: the descriptor's backing decides the authority, a
        // descriptor the caller opened asking `CAP_FS_ACCESS` in the handler.
        // A pure observer, not audited.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::MMIO_UNMAP,
        name: "mmio_unmap",
        arg_count: 1,
        args: [
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The release half of `mmio_map`, in the `shm_unmap` posture: it only
        // takes back a window of the caller's own and confers nothing.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::CALL_DESTROY,
        name: "call_destroy",
        arg_count: 1,
        args: [
            AbiType::IpcEndpoint,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The undoing of `call_create`, in the `port_unbind` posture: the
        // handler takes down only an endpoint of the caller's own, and the
        // destruction and the grants it revokes are audited like the bind.
        required_capability: None,
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FD_DUP,
        name: "fd_dup",
        arg_count: 1,
        args: [
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The new descriptor.
        ret: AbiType::U64,
        // A copy within the caller's own table widens nothing, so it is
        // ungated and, crossing no boundary, not audited.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::DMA_CONTEXT_CREATE,
        name: "dma_context_create",
        arg_count: 3,
        args: [
            // The `Dma` grant handle, the context's reach in bytes, and where
            // the bytes its domain holds, which the caller is charged, go.
            AbiType::Handle,
            AbiType::U64,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The context's handle, or `-errno`.
        ret: AbiType::U64,
        // A domain the hardware walks, made under the grant that carves into
        // it, so `CAP_MEM_DMA`. Audited: a device-reachable address space,
        // made once per client context.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::DMA_CONTEXT_SELECT,
        name: "dma_context_select",
        arg_count: 1,
        args: [
            AbiType::Handle,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Choosing which of its own contexts its device reaches widens
        // nothing the caller was not given, and happens once a job, so it is
        // not audited.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::DMA_CONTEXT_END,
        name: "dma_context_end",
        arg_count: 1,
        args: [
            AbiType::Handle,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The undoing of `dma_context_create`, audited like it.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::DEVICE_RESET,
        name: "device_reset",
        arg_count: 0,
        args: [AbiType::Unit; SYSCALL_MAX_ARGS],
        ret: AbiType::Errno,
        // The device whose DMA the caller's contexts translate, reset by the
        // kernel that holds it: `CAP_MEM_DMA`, and scoped to the caller's own
        // node. Audited: it brings a device up reaching memory.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SYSTEM_CONFIG_READ,
        name: "system_config_read",
        arg_count: 3,
        args: [
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The bytes written, or `-errno`.
        ret: AbiType::U64,
        // A world-readable document holding no credential, read under no
        // authority: a pure observer.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::NTLM_CAPTURE,
        name: "ntlm_capture",
        arg_count: 3,
        args: [
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::UserPtr,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // `1` taken, `0` not wanted, or `-errno`.
        ret: AbiType::U64,
        // Only the authentication principal holds a password it has just
        // verified.
        required_capability: Some(CapabilityId::USERS_READ),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::NTLM_VERIFY,
        name: "ntlm_verify",
        arg_count: 4,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The answer's length, or `-errno`.
        ret: AbiType::U64,
        // An oracle over every kept NT hash, held by the SMB server alone.
        required_capability: Some(CapabilityId::SMB_SERVE),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_LEASE,
        name: "fs_lease",
        arg_count: 2,
        args: [
            // The descriptor and the `LeaseLevel`'s bits.
            AbiType::U32,
            AbiType::U32,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // The owner rule is the authority: a lease delays only operations on
        // its holder's own files, which no capability expresses better.
        required_capability: None,
        // A lease delays other principals' opens of the holder's file, so
        // each take is kept on the record.
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::FS_LEASE_QUERY,
        name: "fs_lease_query",
        arg_count: 3,
        args: [
            // The descriptor, then the caller's `LeaseStatus` buffer.
            AbiType::U32,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // Bytes written.
        ret: AbiType::U64,
        required_capability: None,
        // A read of the caller's own lease.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::FS_LEASE_BREAKS,
        name: "fs_lease_breaks",
        arg_count: 2,
        args: [
            // The caller's buffer of `LeaseBreakRecord`s.
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // Records written.
        ret: AbiType::U64,
        required_capability: None,
        // A read of the caller's own leases.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::IRQ_REARM,
        name: "irq_rearm",
        arg_count: 1,
        args: [
            AbiType::Handle,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        required_capability: Some(CapabilityId::IRQ_BIND),
        // As `irq_wait`, once per interrupt: the bind is the audited act.
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::DMA_REGION_MAP,
        name: "dma_region_map",
        arg_count: 6,
        args: [
            // The context's handle, the region's grant handle, the grantor's
            // attested `ProcId`, the bytes the region spans, the address bits
            // the device drives, and the device's access (`DmaAccess`).
            AbiType::Handle,
            AbiType::Handle,
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::U32,
            AbiType::U32,
        ],
        // The device address, or `-errno`.
        ret: AbiType::U64,
        // `shm_create_dma`'s reach for a region another process made: gated
        // and audited alike, the handler demanding `CAP_SHM` too.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::DMA_REGION_UNMAP,
        name: "dma_region_unmap",
        arg_count: 2,
        args: [
            AbiType::Handle,
            AbiType::U64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // It names a context as the other context calls do; giving a reach up
        // decides nothing worth a record.
        required_capability: Some(CapabilityId::MEM_DMA),
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::SHM_SYNC,
        name: "shm_sync",
        arg_count: 3,
        args: [
            // The mapping's base, then the bytes to settle.
            AbiType::U64,
            AbiType::U64,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        // The bytes settled, or `-errno`.
        ret: AbiType::U64,
        // Only the caller's own mapping, as `shm_unmap`, once a frame.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::SHM_LIVES,
        name: "shm_lives",
        arg_count: 1,
        args: [
            AbiType::Handle,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // A query of the caller's own carves, which decides nothing.
        required_capability: None,
        audit: false,
    },
    SyscallSpec {
        number: SyscallNumber::SEAT_GIVE,
        name: "seat_give",
        arg_count: 2,
        args: [
            // The seat to give, then the child it is given to, the whole
            // register (`0` gives it to nobody).
            AbiType::U64,
            AbiType::I64,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // Who may take a screen next decides who can draw a login prompt on
        // it, so it is the seat-multiplexing authority's alone, and audited:
        // once a session hand-over, so the record cannot drown the log.
        required_capability: Some(CapabilityId::SEAT_ADMIN),
        audit: true,
    },
    SyscallSpec {
        number: SyscallNumber::SPAWN_PREPARE,
        name: "spawn_prepare",
        arg_count: 2,
        args: [
            AbiType::UserPtr,
            AbiType::Len,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
            AbiType::Unit,
        ],
        ret: AbiType::Errno,
        // What starting the program would read, under the same authority, with
        // nothing started: the load's own record says what became of it.
        required_capability: Some(CapabilityId::PROC_SPAWN),
        audit: false,
    },
];

/// Length, in bytes, of the canonical encoding stored in
/// [`ENCODED_TABLE`].
///
/// Derived from [`SYSCALLS`]'s length, so a row added keeps the encoding
/// buffer in step.
pub const ENCODED_TABLE_LEN: usize = SYSCALL_ENCODED_RECORD_LEN * SYSCALLS.len();

/// Canonical byte representation of [`SYSCALLS`].
///
/// Computed in a `const fn` so that the encoding is fully determined at
/// compile time; `cargo xtask abi-check` hashes this buffer with SHA-256
/// and compares the result against the kernel-side `SYSCALL_TABLE_HASH`
/// literal. See the module-level layout table.
pub const ENCODED_TABLE: [u8; ENCODED_TABLE_LEN] = encode_table();

const fn encode_table() -> [u8; ENCODED_TABLE_LEN] {
    let mut out = [0u8; ENCODED_TABLE_LEN];
    let mut i = 0;
    while i < SYSCALLS.len() {
        let spec = &SYSCALLS[i];
        let base = i * SYSCALL_ENCODED_RECORD_LEN;
        let number = spec.number.as_u16();
        let [n_lo, n_hi] = number.to_le_bytes();
        out[base] = n_lo;
        out[base + 1] = n_hi;
        out[base + 2] = spec.arg_count;
        out[base + 3] = spec.ret.as_u8();
        let mut a = 0;
        while a < SYSCALL_MAX_ARGS {
            out[base + 4 + a] = spec.args[a].as_u8();
            a += 1;
        }
        let (present, cap_id) = match spec.required_capability {
            Some(c) => (1u8, c.as_u16()),
            None => (0u8, 0u16),
        };
        out[base + 10] = present;
        let [c_lo, c_hi] = cap_id.to_le_bytes();
        out[base + 11] = c_lo;
        out[base + 12] = c_hi;
        out[base + 13] = spec.audit as u8;
        // Name (ASCII), right-padded to SYSCALL_NAME_MAX with NUL.
        let name = spec.name.as_bytes();
        // Reject overlong names at compile time. `assert!` in a `const`
        // context surfaces the diagnostic at the use-site, so a future
        // rename that exceeds the fixed stride fails to build rather
        // than silently truncate the encoding.
        assert!(
            name.len() <= SYSCALL_NAME_MAX,
            "syscall name exceeds SYSCALL_NAME_MAX"
        );
        let mut n = 0;
        while n < name.len() {
            out[base + 14 + n] = name[n];
            n += 1;
        }
        i += 1;
    }
    out
}

/// Look up the [`SyscallSpec`] for a given identifier.
///
/// Returns `None` if `number` is not assigned in `abi-v1` (either above
/// the populated range or a reserved gap — there are no gaps today).
///
/// `number` is the caller's choice and indexes kernel memory, so the
/// index is clamped without a branch as well as checked: a mispredicted
/// check cannot read past the table speculatively (Spectre v1).
#[must_use]
pub fn spec_for(number: SyscallNumber) -> Option<&'static SyscallSpec> {
    let raw = number.as_u16() as usize;
    if raw >= SYSCALLS.len() {
        return None;
    }
    let spec = SYSCALLS.get(crate::nospec::index_within(raw, SYSCALLS.len()))?;
    // Defence in depth: SYSCALLS[i].number must equal i. The dedicated
    // unit test below pins this invariant; the runtime check exists so a
    // future re-shuffle that silently breaks the index cannot escape a
    // non-test caller either.
    (spec.number.as_u16() as usize == raw).then_some(spec)
}

/// Borrow the canonical encoding as a byte slice.
///
/// Convenience wrapper around [`ENCODED_TABLE`] so callers do not have to
/// name the constant explicitly when feeding a hasher.
#[must_use]
pub const fn encoded_table() -> &'static [u8] {
    &ENCODED_TABLE
}

#[cfg(test)]
mod tests {
    use super::{
        encoded_table, i32_from_register, i32_register_is_canonical, spec_for, AbiType,
        ENCODED_TABLE, ENCODED_TABLE_LEN, SYSCALLS, SYSCALL_ENCODED_RECORD_LEN, SYSCALL_MAX_ARGS,
        SYSCALL_NAME_MAX,
    };
    use crate::{CapabilityId, SyscallNumber};

    #[test]
    fn table_is_dense_and_ordered() {
        for (idx, spec) in SYSCALLS.iter().enumerate() {
            assert_eq!(spec.number.as_u16() as usize, idx, "{}", spec.name);
        }
    }

    #[test]
    fn arg_counts_are_within_bounds_and_trailing_slots_are_unit() {
        for spec in SYSCALLS {
            assert!(
                (spec.arg_count as usize) <= SYSCALL_MAX_ARGS,
                "{} arg_count out of range",
                spec.name
            );
            for slot in spec.args.iter().skip(spec.arg_count as usize) {
                assert_eq!(
                    *slot,
                    AbiType::Unit,
                    "{} has non-Unit trailing arg slot",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn names_are_ascii_and_fit() {
        for spec in SYSCALLS {
            assert!(spec.name.is_ascii(), "{} non-ASCII name", spec.name);
            assert!(
                spec.name.len() <= SYSCALL_NAME_MAX,
                "{} exceeds SYSCALL_NAME_MAX",
                spec.name
            );
        }
    }

    /// Every operand a call may omit is a pointer or null, so its C view is
    /// a pointer and the dispatcher leaves null to the handler.
    #[test]
    fn an_operand_a_call_may_omit_is_a_pointer_or_null() {
        for (number, slot) in [
            (SyscallNumber::SPAWN, 2),
            (SyscallNumber::SPAWN, 4),
            (SyscallNumber::FS_UNLINK, 4),
            (SyscallNumber::FS_RENAME, 3),
            (SyscallNumber::FS_CHDIR, 1),
            (SyscallNumber::FS_SET_MODE, 1),
            (SyscallNumber::FS_SET_OWNER, 1),
            (SyscallNumber::FS_ACCESS, 1),
        ] {
            let spec = spec_for(number).expect("an assigned number");
            assert_eq!(
                spec.args[slot],
                AbiType::UserPtrOrNull,
                "{} slot {slot}",
                spec.name
            );
        }
        assert_eq!(AbiType::UserPtrOrNull.as_u8(), 11);
    }

    #[test]
    fn spec_for_lookup_matches_table() {
        for spec in SYSCALLS {
            let found = spec_for(spec.number).expect("present");
            assert_eq!(found.number, spec.number);
            assert_eq!(found.name, spec.name);
        }
        // One past the populated range.
        let past = SyscallNumber::from_raw(u16::try_from(SYSCALLS.len()).unwrap()).unwrap();
        assert!(spec_for(past).is_none());
    }

    #[test]
    fn capability_requirements_are_frozen() {
        // The cap_revoke gate is part of abi-v1; locking it down here so
        // a refactor cannot loosen the requirement.
        let revoke = spec_for(SyscallNumber::CAP_REVOKE).unwrap();
        assert_eq!(revoke.required_capability, Some(CapabilityId::USER_ADMIN));
        // The IRQ pair is gated by CAP_IRQ_BIND on both ends — there
        // is no asymmetry between bind and wait (a task that may
        // bind a line must be able to wait on it, and a task that
        // may wait on a handle must have been authorised to mint
        // it). Lock that down so a refactor cannot split the gate.
        let bind = spec_for(SyscallNumber::IRQ_BIND).unwrap();
        assert_eq!(bind.required_capability, Some(CapabilityId::IRQ_BIND));
        assert!(bind.audit, "irq_bind must be audited");
        let wait = spec_for(SyscallNumber::IRQ_WAIT).unwrap();
        assert_eq!(wait.required_capability, Some(CapabilityId::IRQ_BIND));
        // stream_write / stream_read carry no dispatcher gate: a standard
        // stream may be backed by a pipe or wired file needing no console
        // authority. The handler checks CAP_CONSOLE_WRITE /
        // CAP_CONSOLE_READ exactly when the descriptor resolves to a
        // console backing, so the hardware console stays non-ambient.
        let console = spec_for(SyscallNumber::STREAM_WRITE).unwrap();
        assert_eq!(console.required_capability, None);
        assert!(!console.audit, "console_write must not audit per call");
        let console_read = spec_for(SyscallNumber::STREAM_READ).unwrap();
        assert_eq!(console_read.required_capability, None);
        assert!(!console_read.audit, "console_read must not audit per call");
        // pipe_create mints two descriptors of the caller's OWN open
        // table — the unprivileged, unaudited baseline (the mem_map
        // precedent); the spawn that transfers an end is the audited
        // decision.
        let pipe_create = spec_for(SyscallNumber::PIPE_CREATE).unwrap();
        assert_eq!(pipe_create.required_capability, None);
        assert!(!pipe_create.audit, "pipe_create must not audit per call");
        // spawn carries no dispatcher gate: the authority it needs depends on
        // its attach block, which only the handler decodes (a canonical
        // parser-sandbox block needs CAP_SANDBOX_SPAWN, every other spawn
        // needs CAP_PROC_SPAWN). It is still audited per call — a new process
        // is a security-relevant state change.
        let spawn = spec_for(SyscallNumber::SPAWN).unwrap();
        assert_eq!(spawn.required_capability, None);
        assert!(spawn.audit, "spawn must be audited");
        // mem_map / mem_unmap grow and shrink the caller's OWN
        // hardware-isolated address space, so they are the unprivileged
        // baseline and are not audited per call. Lock
        // that down so a refactor cannot accidentally gate or audit them.
        let mem_map = spec_for(SyscallNumber::MEM_MAP).unwrap();
        assert_eq!(mem_map.required_capability, None);
        assert!(!mem_map.audit, "mem_map must not audit per call");
        let mem_unmap = spec_for(SyscallNumber::MEM_UNMAP).unwrap();
        assert_eq!(mem_unmap.required_capability, None);
        assert!(!mem_unmap.audit, "mem_unmap must not audit per call");
        // file_map reads a filesystem object into the caller's OWN address
        // space through a descriptor, so — like fs_read — it is ungated at
        // the dispatcher and the handler applies the backing's own authority:
        // a descriptor the caller opened still requires CAP_FS_ACCESS, and a
        // delegated one maps under the grantor's captured set so its holder
        // needs no filesystem capability. Not audited per call; file_unmap
        // only shrinks the caller's own space (the mem_unmap posture).
        let file_map = spec_for(SyscallNumber::FILE_MAP).unwrap();
        assert_eq!(file_map.required_capability, None);
        assert!(!file_map.audit, "file_map must not audit per call");
        let file_unmap = spec_for(SyscallNumber::FILE_UNMAP).unwrap();
        assert_eq!(file_unmap.required_capability, None);
        assert!(!file_unmap.audit, "file_unmap must not audit per call");
        // rlimit_get reads the caller's own effective limit, so it is the
        // unprivileged baseline and is not audited per call. rlimit_set is ungated at the dispatcher (lowering a bound
        // needs no capability; the `CAP_RLIMIT_RAISE` check is fine-grained
        // in the handler) but IS audited — it changes enforced policy.
        let rlimit_get = spec_for(SyscallNumber::RLIMIT_GET).unwrap();
        assert_eq!(rlimit_get.required_capability, None);
        assert!(!rlimit_get.audit, "rlimit_get must not audit per call");
        let rlimit_set = spec_for(SyscallNumber::RLIMIT_SET).unwrap();
        assert_eq!(rlimit_set.required_capability, None);
        assert!(rlimit_set.audit, "rlimit_set must be audited");
        // console_count reports console topology to the principals that
        // drive consoles, so it shares stream_write's CAP_CONSOLE_WRITE
        // gate and, as a pure observer, is not audited.
        let console_count = spec_for(SyscallNumber::CONSOLE_COUNT).unwrap();
        assert_eq!(
            console_count.required_capability,
            Some(CapabilityId::CONSOLE_WRITE)
        );
        assert!(!console_count.audit, "console_count must not audit");
        // stream_input_mode controls the read line discipline on the
        // console the reader holds, so it shares stream_read's
        // CAP_CONSOLE_READ gate and, as low-volume terminal configuration,
        // is not audited.
        let stream_input_mode = spec_for(SyscallNumber::STREAM_INPUT_MODE).unwrap();
        assert_eq!(
            stream_input_mode.required_capability,
            Some(CapabilityId::CONSOLE_READ)
        );
        assert!(!stream_input_mode.audit, "stream_input_mode must not audit");
        // hw_tree_read / hw_tree_wait expose the privileged *global*
        // hardware inventory and its change notifications, gated on
        // CAP_SYSINFO_HW (never the ambient
        // own-process baseline) and, as the high-volume reactive
        // device-manager path, not audited per call: the audited security
        // decision is the subsequent driver load.
        for n in [SyscallNumber::HW_TREE_READ, SyscallNumber::HW_TREE_WAIT] {
            let spec = spec_for(n).unwrap();
            assert_eq!(spec.required_capability, Some(CapabilityId::SYSINFO_HW));
            assert!(!spec.audit, "hw-tree observation must not audit per call");
        }
        // ipc_call carries no dispatcher capability gate (the call endpoint
        // enforces its own required send capability against the caller, like
        // ipc_send over a port) but IS audited per call,
        // matching ipc_send (a synchronous system-service call is
        // security-relevant IPC).
        let ipc_call = spec_for(SyscallNumber::IPC_CALL).unwrap();
        assert_eq!(ipc_call.required_capability, None);
        assert!(ipc_call.audit, "ipc_call must be audited");
        // log_emit is gated on the privileged CAP_LOG_EMIT — the system
        // console log is never ambient — and, as a
        // high-volume diagnostic channel (not the hash-chained audit log),
        // is NOT audited per call.
        let log_emit = spec_for(SyscallNumber::LOG_EMIT).unwrap();
        assert_eq!(log_emit.required_capability, Some(CapabilityId::LOG_EMIT));
        assert!(!log_emit.audit, "log_emit must not audit per call");
        // hw_emit_node publishes a discovered child into the global hardware
        // tree, gated on the privileged CAP_HW_EMIT (never ambient) and IS audited per call: admitting a node that drives
        // an autoload and carries device-resource grants is a low-volume,
        // security-relevant event.
        let hw_emit_node = spec_for(SyscallNumber::HW_EMIT_NODE).unwrap();
        assert_eq!(
            hw_emit_node.required_capability,
            Some(CapabilityId::HW_EMIT)
        );
        assert!(hw_emit_node.audit, "hw_emit_node must be audited");
        // hw_remove_node is the exact mirror of hw_emit_node: the same
        // privileged CAP_HW_EMIT gate and the same per-call audit (retiring a
        // node drives an unload, a low-volume security-relevant event).
        let hw_remove_node = spec_for(SyscallNumber::HW_REMOVE_NODE).unwrap();
        assert_eq!(
            hw_remove_node.required_capability,
            Some(CapabilityId::HW_EMIT)
        );
        assert!(hw_remove_node.audit, "hw_remove_node must be audited");
        // Pure observers must remain ungated.
        for n in [
            SyscallNumber::YIELD,
            SyscallNumber::CAP_QUERY,
            SyscallNumber::CLOCK_GET,
            SyscallNumber::IPC_RECV,
            SyscallNumber::SYSTEM_CONFIG_READ,
        ] {
            assert!(spec_for(n).unwrap().required_capability.is_none());
        }
    }

    #[test]
    fn input_capability_requirements_are_frozen() {
        // key_inject feeds one decoded key edge into the input-focus
        // arbiter, so it is gated on the privileged CAP_INPUT_INJECT — the
        // system keyboard stream is never ambient — and,
        // like the per-event stream operations, is not audited per call.
        // pointer_inject and touch_inject are its pointer and touch
        // analogues: the same gate and the same unaudited per-event posture.
        for n in [
            SyscallNumber::KEY_INJECT,
            SyscallNumber::POINTER_INJECT,
            SyscallNumber::TOUCH_INJECT,
        ] {
            let spec = spec_for(n).unwrap();
            assert_eq!(spec.required_capability, Some(CapabilityId::INPUT_INJECT));
            assert!(!spec.audit, "input injection must not audit per event");
        }
        // hw_node_key_source announces that a driver's key presses reach the
        // seat, so it takes the grant they are delivered under.
        let spec = spec_for(SyscallNumber::HW_NODE_KEY_SOURCE).unwrap();
        assert_eq!(spec.required_capability, Some(CapabilityId::INPUT_INJECT));
        assert!(!spec.audit);
        // display_acquire / display_release own the display and keyboard
        // focus, gated on CAP_DISPLAY and audited per call — re-routing the
        // keyboard stream is a security-relevant ownership change.
        for n in [
            SyscallNumber::DISPLAY_ACQUIRE,
            SyscallNumber::DISPLAY_RELEASE,
        ] {
            let spec = spec_for(n).unwrap();
            assert_eq!(spec.required_capability, Some(CapabilityId::DISPLAY));
            assert!(spec.audit, "display ownership must be audited");
        }
        // keyboard_read drains the kernel keyboard channel for the seat
        // owner, gated on CAP_INPUT_READ (the kernel additionally
        // owner-gates the drain against the seat's live lease) and — like
        // stream_read — not audited per call. pointer_read and touch_read
        // are its pointer and touch analogues with the identical double gate.
        for n in [
            SyscallNumber::KEYBOARD_READ,
            SyscallNumber::POINTER_READ,
            SyscallNumber::TOUCH_READ,
        ] {
            let spec = spec_for(n).unwrap();
            assert_eq!(spec.required_capability, Some(CapabilityId::INPUT_READ));
            assert!(!spec.audit, "input drains must not audit per event");
        }
    }

    #[test]
    fn fs_capability_requirements_are_frozen() {
        // The path-taking calls a directory capability may make check
        // CAP_FS_ACCESS in the handler, since a path named through one is
        // authorised by the capability instead; the rest, which never act
        // through one, keep the coarse dispatcher gate (the per-path
        // authority is the VFS inode model either way). The
        // *descriptor-operating* calls are ungated at the dispatcher: a
        // descriptor may be backed by a node its holder opened, a resource
        // reference, or a delegation exercised under the grantor's captured
        // set, so the handler applies the backing-specific check. The
        // attribute reads act as a byte read through the descriptor does, and
        // a change through a writing grant as a time change does, as the
        // grant's identity, so all four are ungated. Mutators
        // are audited and the high-volume reads are not. Lock this down so a
        // refactor cannot loosen a gate or drop the audit on a mutator.
        for n in [
            SyscallNumber::FS_OPEN,
            SyscallNumber::FS_READDIR,
            SyscallNumber::FS_MKDIR,
            SyscallNumber::FS_UNLINK,
            SyscallNumber::FS_RENAME,
            SyscallNumber::FS_READLINK,
            SyscallNumber::FS_LINK,
            SyscallNumber::FS_ACCESS,
            SyscallNumber::FS_SET_TIMES,
            SyscallNumber::FS_WATCH,
            SyscallNumber::FS_WATCH_READ,
        ] {
            assert_eq!(
                spec_for(n).unwrap().required_capability,
                None,
                "{} checks CAP_FS_ACCESS in the handler, beside a directory capability",
                spec_for(n).unwrap().name
            );
        }
        for n in [
            SyscallNumber::FS_CHDIR,
            SyscallNumber::FS_SET_MODE,
            SyscallNumber::FS_SET_OWNER,
            SyscallNumber::FS_SYMLINK,
            SyscallNumber::FS_REALPATH,
        ] {
            assert_eq!(
                spec_for(n).unwrap().required_capability,
                Some(CapabilityId::FS_ACCESS),
                "{} must be gated on CAP_FS_ACCESS",
                spec_for(n).unwrap().name
            );
        }
        for n in [
            SyscallNumber::FS_OPEN,
            SyscallNumber::FS_WRITE,
            SyscallNumber::FS_TRUNCATE,
            SyscallNumber::FS_PUNCH,
            SyscallNumber::FS_MKDIR,
            SyscallNumber::FS_UNLINK,
            SyscallNumber::FS_RENAME,
            SyscallNumber::FS_SET_MODE,
            SyscallNumber::FS_ATTR_SET,
            SyscallNumber::FS_ATTR_REMOVE,
            SyscallNumber::FS_LEASE,
        ] {
            assert!(
                spec_for(n).unwrap().audit,
                "{} must be audited",
                spec_for(n).unwrap().name
            );
        }
        for n in [
            SyscallNumber::FS_CLOSE,
            SyscallNumber::FS_READ,
            SyscallNumber::FS_READDIR,
            SyscallNumber::FS_WATCH,
            SyscallNumber::FS_WATCH_READ,
            SyscallNumber::FS_STAT,
            SyscallNumber::FS_VOLUME_STATS,
            SyscallNumber::FS_SYNC,
            SyscallNumber::FS_ATTR_GET,
            SyscallNumber::FS_ATTR_LIST,
            SyscallNumber::FS_ACCESS,
            SyscallNumber::FS_LEASE_QUERY,
            SyscallNumber::FS_LEASE_BREAKS,
        ] {
            assert!(
                !spec_for(n).unwrap().audit,
                "{} must not audit per call",
                spec_for(n).unwrap().name
            );
        }
        // fs_umask sets the caller's own creation mask, which reaches no
        // other principal: ungated and unaudited.
        let umask = spec_for(SyscallNumber::FS_UMASK).unwrap();
        assert_eq!(umask.required_capability, None);
        assert!(!umask.audit, "fs_umask must not audit per call");
        assert_eq!(umask.arg_count, 1);
    }

    #[test]
    fn fs_descriptor_calls_are_ungated_at_the_dispatcher() {
        // The descriptor-operating calls carry no blanket dispatcher gate;
        // the handler enforces the backing-specific authority (a path-backed
        // descriptor still requires CAP_FS_ACCESS). Lock that down so a
        // refactor cannot silently re-impose or drop the coarse gate.
        for n in [
            SyscallNumber::FS_CLOSE,
            SyscallNumber::FS_READ,
            SyscallNumber::FS_WRITE,
            SyscallNumber::FS_STAT,
            SyscallNumber::FS_VOLUME_STATS,
            SyscallNumber::FS_TRUNCATE,
            SyscallNumber::FS_SYNC,
            SyscallNumber::FILE_MAP,
            SyscallNumber::FS_SEEK_REGION,
            SyscallNumber::FS_PUNCH,
            SyscallNumber::FS_LOCK,
            SyscallNumber::FS_LOCK_QUERY,
            SyscallNumber::FS_LEASE,
            SyscallNumber::FS_LEASE_QUERY,
            SyscallNumber::FS_LEASE_BREAKS,
            SyscallNumber::FS_ATTR_GET,
            SyscallNumber::FS_ATTR_LIST,
            SyscallNumber::FS_ATTR_SET,
            SyscallNumber::FS_ATTR_REMOVE,
        ] {
            assert_eq!(
                spec_for(n).unwrap().required_capability,
                None,
                "{} must be ungated at the dispatcher (backing-specific check in handler)",
                spec_for(n).unwrap().name
            );
        }
    }

    #[test]
    fn a_location_is_told_only_to_who_may_name_paths_and_the_telling_is_audited() {
        let grant = spec_for(SyscallNumber::FD_GRANT_LOCATION).unwrap();
        assert_eq!(grant.required_capability, None, "a location opens nothing");
        assert!(!grant.audit, "nothing is disclosed until it is redeemed");
        let redeem = spec_for(SyscallNumber::FD_REDEEM_LOCATION).unwrap();
        assert_eq!(redeem.required_capability, Some(CapabilityId::FS_ACCESS));
        assert!(redeem.audit);
    }

    #[test]
    fn resource_open_capability_requirements_are_frozen() {
        // resource_open carries no blanket dispatcher gate: authorisation is
        // per namespace and selector inside the resolver, so an unprivileged
        // resource (sys:random, sys:null) needs none and a privileged
        // namespace is checked in the handler and fails closed. It IS audited
        // per call — resolving a resource to a descriptor is a
        // security-relevant decision, like fs_open. Lock this down so a
        // refactor cannot impose a coarse gate or drop the audit.
        let spec = spec_for(SyscallNumber::RESOURCE_OPEN).unwrap();
        assert_eq!(spec.required_capability, None);
        assert!(spec.audit, "resource_open must be audited per call");
        assert_eq!(spec.name, "resource_open");
        assert_eq!(spec.arg_count, 3);
    }

    #[test]
    fn wall_time_capability_requirements_are_frozen() {
        // wall_time_get is a pure, unprivileged observer (like clock_get):
        // any task may read the wall clock, and it is not audited per call.
        let get = spec_for(SyscallNumber::WALL_TIME_GET).unwrap();
        assert_eq!(get.required_capability, None);
        assert!(!get.audit, "wall_time_get must not audit per call");
        // wall_time_set drives the system clock, so it is gated on
        // CAP_TIME_SET and audited per call.
        let set = spec_for(SyscallNumber::WALL_TIME_SET).unwrap();
        assert_eq!(set.required_capability, Some(CapabilityId::TIME_SET));
        assert!(set.audit, "wall_time_set must be audited");
    }

    #[test]
    fn boot_id_get_capability_requirements_are_frozen() {
        // The boot id is a public per-boot nonce, not a secret, so reading it
        // is a pure, unprivileged observer (like clock_get / wall_time_get)
        // and is not audited per call. Lock this down so a refactor cannot
        // gate or audit it.
        let get = spec_for(SyscallNumber::BOOT_ID_GET).unwrap();
        assert_eq!(get.required_capability, None);
        assert!(!get.audit, "boot_id_get must not audit per call");
    }

    #[test]
    fn child_origin_capability_requirements_are_frozen() {
        // A parent learning who its own child is gains no authority and changes
        // nothing, so the call is ungated and unaudited; the pid takes the
        // whole register, as `wait`'s does.
        let spec = spec_for(SyscallNumber::CHILD_ORIGIN).unwrap();
        assert_eq!(spec.name, "child_origin");
        assert_eq!(spec.required_capability, None);
        assert!(!spec.audit, "child_origin must not audit per call");
        assert_eq!(spec.arg_count, 3);
        assert_eq!(
            &spec.args[..3],
            &[AbiType::I64, AbiType::UserPtr, AbiType::Len]
        );
    }

    #[test]
    fn shm_grant_to_capability_requirements_are_frozen() {
        // Naming a recipient hands it a mapping right, so the call takes the
        // gate and the audit every shared-region delegation takes.
        for number in [
            SyscallNumber::SHM_GRANT,
            SyscallNumber::SHM_GRANT_PEER,
            SyscallNumber::SHM_GRANT_TO,
        ] {
            let spec = spec_for(number).unwrap();
            assert_eq!(
                spec.required_capability,
                Some(CapabilityId::SHM),
                "{}",
                spec.name
            );
            assert!(spec.audit, "{} must be audited", spec.name);
        }
        let spec = spec_for(SyscallNumber::SHM_GRANT_TO).unwrap();
        assert_eq!(spec.name, "shm_grant_to");
        assert_eq!(
            &spec.args[..3],
            &[AbiType::Handle, AbiType::UserPtr, AbiType::Len]
        );
    }

    #[test]
    fn sysinfo_introspect_capability_requirements_are_frozen() {
        // The unfiltered global system view is privileged and held only by
        // the sysinfod broker; it is gated on CAP_SYSINFO_INTROSPECT and, like
        // hw_tree_read, is not audited per call (the broker records the
        // client-facing query). Lock this down so a refactor cannot loosen
        // the gate or start auditing the high-volume observation.
        let spec = spec_for(SyscallNumber::SYSINFO_INTROSPECT).unwrap();
        assert_eq!(
            spec.required_capability,
            Some(CapabilityId::SYSINFO_INTROSPECT)
        );
        assert!(!spec.audit, "sysinfo_introspect must not audit per call");
        assert_eq!(spec.name, "sysinfo_introspect");
    }

    #[test]
    fn mem_pin_capability_requirements_are_frozen() {
        // Pinning exempts memory from pressure management system-wide, so
        // the pin carries the dedicated capability; the unpin only narrows
        // the caller's own footprint and is ungated. Both edges are
        // audited. Lock this down so a refactor cannot loosen the gate or
        // drop either audit record.
        let pin = spec_for(SyscallNumber::MEM_PIN).unwrap();
        assert_eq!(pin.required_capability, Some(CapabilityId::MEM_PIN));
        assert!(pin.audit, "mem_pin must be audited");
        assert_eq!(pin.name, "mem_pin");
        assert_eq!(pin.arg_count, 0);
        let unpin = spec_for(SyscallNumber::MEM_UNPIN).unwrap();
        assert_eq!(unpin.required_capability, None);
        assert!(unpin.audit, "mem_unpin must be audited");
        assert_eq!(unpin.name, "mem_unpin");
        assert_eq!(unpin.arg_count, 0);
    }

    #[test]
    fn signal_intake_capability_requirements_are_frozen() {
        // Own-process signal disposition grants no authority over any other
        // principal, so the call is ungated; it is audited per call like
        // `signal` itself so the trail carries the opt-in, the opt-out, and
        // each observed delivery's drain. Lock this down so a refactor
        // cannot gate the unprivileged tier or drop the audit.
        let spec = spec_for(SyscallNumber::SIGNAL_INTAKE).unwrap();
        assert_eq!(spec.required_capability, None);
        assert!(spec.audit, "signal_intake must be audited");
        assert_eq!(spec.name, "signal_intake");
        assert_eq!(spec.arg_count, 1);
    }

    #[test]
    fn volume_capability_requirements_are_frozen() {
        // Attaching a runtime volume reshapes the storage namespace for
        // every principal: it carries the mount authority. Detaching, an
        // attach of a network volume or a disk image and a view binding are
        // judged by their handlers against the volume and the caller, so they
        // carry none at the dispatcher, nor does answering for a volume's held
        // writes, judged by its service; serving carries the server's class
        // capability. Every one is audited. Lock this down so a refactor
        // cannot loosen a gate or drop an audit.
        let gates = [
            (SyscallNumber::VOLUME_ATTACH, Some(CapabilityId::FS_MOUNT)),
            (SyscallNumber::VOLUME_DETACH, None),
            (SyscallNumber::FSSERVE_OFFER, Some(CapabilityId::FS_SERVE)),
            (SyscallNumber::FSSERVE_ATTACH, None),
            (SyscallNumber::VIEW_BIND, None),
            (SyscallNumber::VIEW_UNBIND, None),
            (SyscallNumber::IMAGE_ATTACH, None),
            (SyscallNumber::VOLUME_RETITLE, None),
            (SyscallNumber::VOLUME_REPLAY, None),
        ];
        for (number, gate) in gates {
            let spec = spec_for(number).unwrap();
            assert_eq!(spec.required_capability, gate, "{}", spec.name);
            assert!(spec.audit, "{} must be audited", spec.name);
        }
        let ctl = spec_for(SyscallNumber::FSSERVE_CTL).unwrap();
        assert_eq!(ctl.required_capability, Some(CapabilityId::FS_SERVE));
    }

    #[test]
    fn encoded_table_has_expected_length() {
        assert_eq!(
            ENCODED_TABLE_LEN,
            SYSCALL_ENCODED_RECORD_LEN * SYSCALLS.len()
        );
        assert_eq!(encoded_table().len(), ENCODED_TABLE_LEN);
    }

    #[test]
    fn encoded_table_first_record_is_yield() {
        // number == 0, arg_count == 0, ret == Unit, all args Unit,
        // required cap absent, no audit, name "yield" + 7 NUL padding.
        let rec = &ENCODED_TABLE[..SYSCALL_ENCODED_RECORD_LEN];
        assert_eq!(&rec[0..2], &[0, 0]);
        assert_eq!(rec[2], 0);
        assert_eq!(rec[3], AbiType::Unit.as_u8());
        for slot in &rec[4..10] {
            assert_eq!(*slot, AbiType::Unit.as_u8());
        }
        assert_eq!(rec[10], 0); // required-cap absent
        assert_eq!(&rec[11..13], &[0, 0]);
        assert_eq!(rec[13], 0); // audit off
        assert_eq!(&rec[14..19], b"yield");
        for pad in &rec[19..SYSCALL_ENCODED_RECORD_LEN] {
            assert_eq!(*pad, 0);
        }
    }

    #[test]
    fn encoded_table_cap_revoke_records_required_capability() {
        let idx = SyscallNumber::CAP_REVOKE.as_u16() as usize;
        let base = idx * SYSCALL_ENCODED_RECORD_LEN;
        let rec = &ENCODED_TABLE[base..base + SYSCALL_ENCODED_RECORD_LEN];
        assert_eq!(rec[10], 1, "required-capability flag");
        let cap_le = u16::from_le_bytes([rec[11], rec[12]]);
        assert_eq!(cap_le, CapabilityId::USER_ADMIN.as_u16());
        assert_eq!(rec[13], 1, "audit flag");
    }

    #[test]
    fn canonical_i32_register_accepts_both_signs() {
        for value in [0i32, 1, -1, i32::MAX, i32::MIN, 4242, -4242] {
            let raw = i64::from(value).cast_unsigned();
            assert!(
                i32_register_is_canonical(raw),
                "sign-extended {value} must be canonical"
            );
            assert_eq!(i32_from_register(raw), value);
        }
    }

    #[test]
    fn non_sign_extended_i32_register_is_refused() {
        // A positive low half with any upper bit set, and a negative low half
        // whose upper half is not all-ones: both carry information the value
        // does not, so neither is a value the kernel may act on.
        for raw in [
            0x1_0000_0000u64,
            0xFFFF_FFFF_0000_0000,
            0x0000_0001_0000_0007,
            0x0000_0000_8000_0000,
            0xFFFF_FFFE_FFFF_FFFF,
            u64::MAX >> 1,
        ] {
            assert!(
                !i32_register_is_canonical(raw),
                "{raw:#x} must not be canonical"
            );
        }
        assert!(i32_register_is_canonical(0xFFFF_FFFF_8000_0000));
    }

    #[test]
    fn i32_register_recovery_keeps_the_low_half_verbatim() {
        // The recovery reinterprets, never saturates or clamps: a fixture that
        // reported a clamped code would name a different failure than the one
        // the program signalled.
        assert_eq!(i32_from_register(0xFFFF_FFFF_FFFF_FFFF), -1);
        assert_eq!(i32_from_register(0x0000_0000_7FFF_FFFF), i32::MAX);
        assert_eq!(i32_from_register(0xFFFF_FFFF_8000_0000), i32::MIN);
        // Recovery is defined on the whole register so it is total; the
        // canonical check is what refuses a malformed one.
        assert_eq!(i32_from_register(0x1234_5678_9ABC_DEF0), -1_698_898_192);
    }
}
