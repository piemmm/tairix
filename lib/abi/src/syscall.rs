//! Syscall identifiers shared between the kernel and user space.
//!
//! This module defines the numeric identifier each syscall carries on the
//! ABI. The kernel's per-architecture dispatch table — landing in
//! `kernel/syscall/src/table.rs` during Stage 2 — is generated from this
//! definition; `cargo xtask abi-check` enforces that the two never drift.
//!
//! ## Stage 1 boundary
//!
//! Only the *numbering* of syscalls is fixed here. The kernel-side dispatch
//! table is intentionally not yet introduced (see `PLAN.md` Stage 2). To
//! avoid prematurely triggering the cross-check, the syscall ABI lives in a
//! `syscall.rs` (singular) module rather than the `syscalls.rs` file that
//! `cargo xtask abi-check` watches for. The file `lib/abi/src/syscalls.rs`
//! will be introduced together with `kernel/syscall/src/table.rs` so that
//! the diff tool always sees both halves.

use crate::Errno;

/// Length in bytes of the cryptographic hash a manifest uses to pin the
/// syscall table it was built against.
///
/// A manifest carrying a hash whose value disagrees with the kernel's
/// compiled-in hash is refused at load time; this is the mechanism by which
/// `abi-v1` binaries are detected on an `abi-v2` kernel and vice-versa.
pub const SYSCALL_TABLE_HASH_LEN: usize = 32;

/// The [`SyscallNumber::FD_GRANT`] write ceiling that passes on the
/// grantor's own reach: unbounded for a descriptor the grantor opened, and
/// exactly what it was handed for one it was itself delegated.
///
/// What a launcher hands a program the user chose to edit a file with: the
/// program may write the file as the user could, and no further.
pub const GRANT_EXTENT_INHERIT: u64 = u64::MAX;

/// The [`SyscallNumber::FD_GRANT`] flag that delegates only a regular file,
/// refusing a pipe end, a link or anything else no document is.
///
/// What a relay that promises its recipient a document mints with, so the
/// kernel keeps the promise from the descriptor alone, touching no volume.
pub const GRANT_FILE_ONLY: u64 = 1;

/// The [`SyscallNumber::FD_GRANT`] flag that delegates a directory as a
/// capability to what lies beneath it, and nothing else.
///
/// Every path the recipient names through it stays beneath the directory —
/// an absolute path, a `..` at the directory and an absolute link are refused
/// — and is authorised by the delegation rather than by the recipient's own
/// `CAP_FS_ACCESS`. The ceiling decides writing: zero lets the recipient
/// change nothing beneath, and anything else lets it create, remove, rename
/// and write there, each file bounded as a writable file grant is. What the
/// trusted picker hands an application a folder to work in with.
pub const GRANT_SUBTREE: u64 = 2;

/// The [`SyscallNumber::CALL_REAP`] ticket that names no call: no endpoint
/// ever issues it. Reaping it takes nothing and answers whether the endpoint
/// can still answer at all — `NotFound` while it lives, `BrokenPipe` once it
/// has gone.
pub const CALL_TICKET_NONE: u64 = u64::MAX;

/// The most [`SyscallNumber::FD_GRANT`] delegations one grantor may have
/// pending — minted and not yet redeemed — to one recipient.
///
/// A fixed containment bound, not a capacity: an honest hand-over is redeemed
/// as it arrives, so only a grantor leaving them for the recipient to carry
/// reaches it. Charging the grantor rather than the recipient keeps one from
/// exhausting a recipient's table for every other, and a grantor's pending
/// delegations end with it, so churning processes cannot accumulate them.
pub const FD_GRANT_PENDING_MAX: usize = 64;

/// The most shared regions one grantor may have delegated to one recipient,
/// counting those that still exist, when it names the recipient with
/// [`SyscallNumber::SHM_GRANT_TO`].
///
/// A fixed containment bound, not a capacity: a recipient named outright never
/// asked for what it holds, so each grantor's share of its grant table is
/// bounded and its own, and a region every holder has released stops counting.
pub const SHM_GRANT_TO_MAX: usize = 64;

/// Stable syscall identifier.
///
/// Wraps a `u16` so it cannot be confused with raw integer arguments at call
/// sites. Identifiers are dense; gaps are not permitted because the kernel
/// dispatch table indexes directly with the value.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct SyscallNumber(u16);

impl SyscallNumber {
    /// Yield the calling thread.
    pub const YIELD: Self = Self(0);
    /// Terminate the calling process with the supplied exit code.
    pub const EXIT: Self = Self(1);
    /// Send a message to an IPC message port (fire-and-forget).
    ///
    /// Arguments: `endpoint: u64` (a port bound via [`Self::PORT_BIND`]),
    /// `payload: *const u8`, `len: usize`. The kernel copies the payload,
    /// re-checks the port's required send capabilities against the caller's
    /// effective set on every send, records the sender's kernel-attested
    /// [`crate::Origin`] beside the bytes, and wakes the port's owner if it
    /// is parked on a wait-set observing the port. The send never blocks: a
    /// full mailbox is the retryable [`crate::Errno::WouldBlock`], never a
    /// wait — so a server can deliver to an unresponsive client without ever
    /// being parked by it.
    pub const IPC_SEND: Self = Self(2);
    /// Receive a message from an IPC message port the caller owns.
    ///
    /// Arguments: `endpoint: u64`, `buf: *mut u8`, `len: usize`,
    /// `sender_out: *mut u8` (exactly [`crate::ORIGIN_WIRE_LEN`] bytes).
    /// Only the port's owning task may receive (checked against the
    /// kernel-trusted caller, alongside the port's required receive
    /// capabilities). On success the payload is copied into `buf`, the
    /// sending task's kernel-attested [`crate::Origin`] — snapshotted at
    /// send time, never claimable by the sender — is written through
    /// `sender_out`, and the payload length is returned, so a receiver can
    /// fail closed on a message from an unexpected principal. An empty
    /// mailbox is the retryable [`crate::Errno::WouldBlock`]; the caller
    /// parks on a wait-set member of kind
    /// [`crate::WaitSourceKind::Port`], never a poll loop.
    pub const IPC_RECV: Self = Self(3);
    /// Query whether the caller holds a given capability.
    pub const CAP_QUERY: Self = Self(4);
    /// Delegate a (necessarily narrower) capability set to another task.
    pub const CAP_DELEGATE: Self = Self(5);
    /// Revoke a previously delegated capability set.
    pub const CAP_REVOKE: Self = Self(6);
    /// Read the monotonic clock.
    pub const CLOCK_GET: Self = Self(7);
    /// Bind to a hardware interrupt line.
    ///
    /// Argument: `line: u32` — architecture-defined IRQ identifier
    /// (GSI on x86_64, GIC `IntId` on `AArch64`, PLIC source on
    /// RISC-V; the per-architecture binding is documented in
    /// `docs/src/security/irq.md`). Returns an opaque
    /// [`crate::IrqHandle`] (kernel-issued, unforgeable) bound to the
    /// calling task. Requires [`crate::CapabilityId::IRQ_BIND`].
    pub const IRQ_BIND: Self = Self(8);
    /// Wait for a wake-up on a previously bound interrupt handle.
    ///
    /// Arguments: `handle: IrqHandle`, `timeout_ns: u64`. The kernel
    /// blocks the caller on the handle's wait queue. Returns
    /// `Ok(())` when the interrupt fires (the kernel masks the line
    /// at the controller before resuming the waiter so the same edge
    /// does not stampede the driver), or [`crate::Errno::TimedOut`]
    /// if `timeout_ns` elapses first. Requires
    /// [`crate::CapabilityId::IRQ_BIND`] — the handle is also
    /// re-checked against the calling task's binding to defend
    /// against handle forgery.
    pub const IRQ_WAIT: Self = Self(9);
    /// Fill a user buffer with cryptographically secure random bytes.
    ///
    /// Arguments: `buf: *mut u8` (user pointer), `len: usize`,
    /// `flags: u32` ([`crate::RandomFlags`]). Returns the number of
    /// bytes written. The kernel draws from its CSPRNG-backed output
    /// reserve; the call is unprivileged (drawing
    /// randomness needs no capability), but a `len` above
    /// [`crate::RANDOM_REQUEST_MAX_BYTES`] is refused. Before the kernel
    /// RNG is seeded it returns [`crate::Errno::EntropyNotReady`] rather
    /// than waiting on entropy sources that are, by then, dead.
    pub const RANDOM_GET: Self = Self(10);
    /// Write a byte buffer to one of the calling process's inherited
    /// standard streams.
    ///
    /// Arguments: `fd: u32` (the standard descriptor — [`crate::STDOUT`],
    /// [`crate::STDERR`], or [`crate::STDINFO`]), `buf: *const u8` (user
    /// pointer), `len: usize`. Returns the number of bytes written. The
    /// kernel resolves `fd` against the caller's per-process descriptor
    /// table ([`crate::DescriptorTable`]) — the inherited descriptor, not
    /// an ambient device, is the authority — then copies the buffer
    /// through the validated `copy_from_user` boundary
    /// and emits it to that descriptor's kernel stream backing. In the
    /// bootstrap session every backing is the discovered console (the
    /// detected framebuffer when present, else the first discovered UART,
    /// `plans/PI.md` P6), so use of a console-backed stream additionally
    /// requires [`crate::CapabilityId::CONSOLE_WRITE`]. An `fd` that is
    /// not a writable inherited stream fails closed; a build with no
    /// backing wired fails closed with [`crate::Errno::NotImplemented`].
    pub const STREAM_WRITE: Self = Self(11);
    /// Spawn a new process from an embedded program named by an absolute
    /// path (`plans/SPAWN.md` SP3, SP10).
    ///
    /// Arguments: `path: *const u8` (user pointer to the program's
    /// absolute path), `path_len: usize`, `attach: u64` (the address of an
    /// encoded [`crate::SpawnAttach`] block, or `0` for full inherit), and
    /// `attach_len: usize` (its exact byte length,
    /// [`crate::SPAWN_ATTACH_LEN`], zero when absent). The attach block
    /// selects the child's target user ([`crate::SPAWN_UID_INHERIT`] or a
    /// concrete uid, kernel-gated on
    /// [`crate::CapabilityId::SPAWN_AS_USER`]), the console its base
    /// descriptor table comes from ([`CONSOLE_INHERIT`](crate::CONSOLE_INHERIT)
    /// = the **caller's own** table; any other value names a console index
    /// reported by [`SyscallNumber::CONSOLE_COUNT`], failing closed with
    /// [`crate::Errno::NotFound`] when not installed), and one
    /// [`crate::FdWire`] per standard descriptor — so a shell wires a
    /// child's fd 0/1/2/3 onto pre-opened files, resources, or pipe ends
    /// of the caller's **own** open table, each owner-checked before any
    /// state is touched. The kernel
    /// copies the path in through the validated `copy_from_user`
    /// boundary, looks it up in the kernel's
    /// embedded-program registry, builds a fresh **hardware-isolated**
    /// address space for it, registers it as a runnable process,
    /// and returns the new process's PID; the caller keeps running (a
    /// true concurrent spawn, not an `exec`-style hand-off). Gated by
    /// [`crate::CapabilityId::PROC_SPAWN`] — spawning materialises a new
    /// principal and hands it the CPU, so it is privileged rather than
    /// ambient. The spawned program receives only the
    /// intersection of its own signed manifest request and its user's
    /// grants; spawn authority does not widen the child's
    /// authority. A build with no spawn service wired, or a path naming
    /// no registered program, fails closed.
    pub const SPAWN: Self = Self(12);
    /// Read a byte buffer from the calling process's inherited standard
    /// input.
    ///
    /// Arguments: `fd: u32` (the standard descriptor — normally
    /// [`crate::STDIN`]), `buf: *mut u8` (user pointer), `len: usize`.
    /// Returns the number of bytes read. The kernel resolves `fd` against
    /// the caller's per-process descriptor table ([`crate::DescriptorTable`])
    /// and reads from that descriptor's kernel stream backing — in the
    /// bootstrap session the first discovered keyboard/UART input source
    /// (`plans/PI.md` P6) — into a bounded kernel staging buffer, copying it
    /// out through the validated `copy_to_user` boundary. The input counterpart of [`SyscallNumber::STREAM_WRITE`]: a
    /// short read (fewer bytes than `len`, possibly zero when no input is
    /// pending) is valid, so the caller loops. Use of a console-backed
    /// stream additionally requires [`crate::CapabilityId::CONSOLE_READ`].
    /// Only the console's controlling (foreground) owner drains its input
    /// queue (`plans/DISPLAY.md` D5): while an owner is recorded through
    /// [`Self::CONSOLE_FOREGROUND`], any other task's read of that console
    /// is refused with [`crate::Errno::NotForeground`] before any input is
    /// consumed — a background reader fails closed, never stopped by an
    /// asynchronous signal; an unowned console reads openly. An `fd` that
    /// is not a readable inherited stream fails closed; a build with no
    /// backing wired fails closed with [`crate::Errno::NotImplemented`].
    pub const STREAM_READ: Self = Self(13);
    /// Map a fresh anonymous `RW` region into the calling process's own
    /// address space (`plans/SPAWN.md` SP5).
    ///
    /// Arguments: `len: usize` (bytes, rounded up to whole pages),
    /// `flags: u32` ([`crate::MapFlags`]), `addr_hint: u64` (a page-aligned
    /// placement hint; `0` means "kernel chooses"). Returns the base address
    /// of the new region. The region is zeroed before it is visible, is
    /// always `RW` and never executable (W^X), and is
    /// mapped only into the **caller's own** hardware-isolated address space
    /// (no global user heap, no cross-process mapping). The
    /// call is unprivileged — growing one's own address space needs no
    /// capability (precedent) — but the kernel validates
    /// every argument and fails closed. A region that would carry the
    /// process past its address-space or pinned-memory bound is refused with
    /// [`crate::Errno::OutOfRange`]; a frame- or page-table-allocation
    /// failure returns [`crate::Errno::OutOfMemory`] rather than panicking;
    /// a build with no memory service wired fails closed with
    /// [`crate::Errno::NotImplemented`].
    pub const MEM_MAP: Self = Self(14);
    /// Release a region previously returned by [`SyscallNumber::MEM_MAP`]
    /// from the calling process's own address space (`plans/SPAWN.md` SP5).
    ///
    /// Arguments: `base: u64` (page-aligned) and `len: usize` (bytes, rounded
    /// up to whole pages). Every page of the range must be anonymous memory
    /// the caller mapped, any part of what it mapped, or all of it code
    /// installed into the caller ([`SyscallNumber::CODE_INSTALL`]); a range
    /// holding any other page fails closed with [`crate::Errno::NotFound`],
    /// releasing nothing. The frames reclaimed are zeroed on free (secret
    /// hygiene). A build with no memory service wired fails closed with
    /// [`crate::Errno::NotImplemented`].
    pub const MEM_UNMAP: Self = Self(15);
    /// Wait for a child process to exit, reaping it and reporting its
    /// exit code (`plans/SPAWN.md` SP6).
    ///
    /// Arguments: `pid: i64` (the child to wait for, or [`WAIT_PID_ANY`] to
    /// wait for any of the caller's children), `status: *mut
    /// tairix_wait_status_t` (a non-null user pointer the kernel writes the
    /// typed [`crate::WaitStatusRecord`] into — an exited record carrying
    /// the reaped child's exit code, or, when requested with
    /// [`WaitFlags::STOPPED`], a stopped record carrying the stopping
    /// signal), and `flags: u32` (a [`WaitFlags`] set). Returns the
    /// reported child's PID. A process may only wait
    /// on its **own** children — waiting reaps a child the caller spawned,
    /// so it grants no authority over anything else and needs no
    /// capability (precedent — "list my own processes");
    /// the kernel validates the parent/child relationship and fails closed. Waiting on a `pid` that is not a child of the
    /// caller fails closed with [`crate::Errno::NotFound`]; a build with no
    /// process-wait service wired fails closed with
    /// [`crate::Errno::NotImplemented`].
    ///
    /// With [`WaitFlags::NONBLOCK`] set the call polls instead of blocking:
    /// it reaps an already-exited child if one exists, otherwise — when a
    /// matching child is still running — it returns [`crate::Errno::WouldBlock`]
    /// (the `abi-v1` "nothing yet, retry" signal) without parking the caller,
    /// and `status` is left untouched. With the bit clear the call blocks
    /// until a child becomes reapable (never busy-polls). With
    /// [`WaitFlags::STOPPED`] set the call also reports a child freshly
    /// stopped by [`crate::Signal::Stop`] — returning its PID and writing a
    /// stopped record — **without reaping it**; each stop is reported once,
    /// re-armed by [`crate::Signal::Continue`]. A reserved flag bit
    /// fails closed with [`crate::Errno::OutOfRange`].
    pub const WAIT: Self = Self(16);
    /// Read the calling process's effective limit for one resource.
    ///
    /// Arguments: `kind: u32` (a [`crate::LimitKind`] discriminant) and
    /// `out: *mut tairix_resource_limit_t` (a non-null user pointer the kernel
    /// writes the encoded [`crate::ResourceLimit`] into). Returns an error
    /// code (`Ok(0)` on success). Observing one's *own* effective limit is
    /// the unprivileged baseline — it grants no authority and needs no
    /// capability (precedent) — but the kernel validates
    /// `kind` and the pointer and fails closed. An
    /// unassigned `kind` fails with [`crate::Errno::OutOfRange`]; a build
    /// with no resource-limit service wired fails closed with
    /// [`crate::Errno::NotImplemented`].
    pub const RLIMIT_GET: Self = Self(17);
    /// Set the calling process's limit for one resource.
    ///
    /// Arguments: `kind: u32` (a [`crate::LimitKind`] discriminant) and
    /// `in: *const tairix_resource_limit_t` (a non-null user pointer to the
    /// encoded [`crate::ResourceLimit`] to install). Returns an error code
    /// (`Ok(0)` on success). A process may freely *lower* a bound, but
    /// *raising* a hard bound — or setting any bound above the inherited
    /// ceiling — requires [`crate::CapabilityId::RLIMIT_RAISE`] and
    /// otherwise fails with [`crate::Errno::PermissionDenied`]. A malformed
    /// pair (`soft > hard`) or an unassigned `kind` fails closed with
    /// [`crate::Errno::OutOfRange`]; a build with no resource-limit service
    /// wired fails closed with [`crate::Errno::NotImplemented`].
    pub const RLIMIT_SET: Self = Self(18);
    /// Read the system user database (`/System/Security/Users`) the kernel
    /// loaded off the mounted root volume at boot (
    /// `plans/PI.md` P11).
    ///
    /// Arguments: `buf: *mut u8` (a non-null user pointer) and
    /// `len: usize` (the buffer's capacity). Returns the number of bytes
    /// copied — the database's exact `users-v1` text, which the caller
    /// parses with the same fail-closed `lib/users` parser the kernel
    /// used. Gated by [`crate::CapabilityId::USERS_READ`]: the text
    /// carries every account's salted password record, so only the
    /// authentication principal (login) may read it (no
    /// ambient authority). A buffer smaller than the database fails
    /// closed with [`crate::Errno::BufferTooSmall`] — the kernel never
    /// truncates a credential database; sizing the
    /// buffer at the format's own 64 KiB maximum always suffices. A build
    /// holding no database — no root volume mounted, or the record was
    /// refused at boot — fails closed with [`crate::Errno::NotFound`], so
    /// a system without accounts refuses every login rather than
    /// inventing one.
    pub const USERS_DB_READ: Self = Self(19);
    /// Report how many system text consoles are installed
    /// (`plans/PI.md` P11).
    ///
    /// No arguments. Returns the number of console stream backings the
    /// boot path installed — each one an independent text console (the
    /// video console when a display is active, else the discovered UART)
    /// a spawner may attach a child's standard streams to through
    /// [`SyscallNumber::SPAWN`]'s `console` argument. PID 1 `init` uses
    /// it to start one login session per installed console
    /// (`plans/PI.md` P11). A UART beside an active display is not
    /// installed as a console at all: it carries only the debug log, so
    /// no session can draw over the log stream. Gated by
    /// [`crate::CapabilityId::CONSOLE_WRITE`]: console topology belongs
    /// to the principals that drive consoles, not to every task.
    pub const CONSOLE_COUNT: Self = Self(20);
    /// Set the console read line discipline of one of the calling
    /// process's inherited input streams (`plans/PI.md` P11 — the
    /// [`crate::InputMode`]: cooked, secret, or raw).
    ///
    /// Arguments: `fd: u32` (the input descriptor — normally
    /// [`crate::STDIN`]) and `mode: u32` (an [`crate::InputMode`]
    /// discriminant; the reserved `0` and every unknown value fail closed
    /// with [`crate::Errno::OutOfRange`]). Returns an error code (`Ok(0)`
    /// on success). The mode is the line-discipline behaviour of the
    /// console *backing*: **cooked** (the default) echoes every byte a
    /// [`SyscallNumber::STREAM_READ`] of `fd` consumes back to that
    /// descriptor's console output so an interactive user sees what they
    /// type; **secret** suppresses echo and shows the activity indicator
    /// instead (login's password read — the secret is never rendered but
    /// the operator sees progress); **raw** suppresses echo and draws
    /// nothing (a full-screen curses program paints its own display). The
    /// kernel performs the echo/indicator itself (it owns the line
    /// discipline), so a reader needs no separate
    /// [`crate::CapabilityId::CONSOLE_WRITE`] for it. Gated by
    /// [`crate::CapabilityId::CONSOLE_READ`]: the input discipline belongs
    /// to the principal that reads the console, never to every task — and,
    /// like the input drain, to the console's controlling (foreground)
    /// owner while one is recorded ([`Self::CONSOLE_FOREGROUND`],
    /// `plans/DISPLAY.md` D5): any other task's mode change is refused
    /// with [`crate::Errno::NotForeground`], so a background task cannot
    /// flip the foreground program's discipline under it. An
    /// `fd` that is not a readable inherited stream fails closed with
    /// [`crate::Errno::NotFound`]; a build with no console wired fails
    /// closed with [`crate::Errno::NotImplemented`].
    pub const STREAM_INPUT_MODE: Self = Self(21);
    /// Inject one key edge for a seat.
    ///
    /// Arguments: `seat: u64` (the seat whose keyboard produced the edge, the
    /// boot seat `0` for a directly attached keyboard; an unknown id fails
    /// closed with [`crate::Errno::NotFound`]), `buf: *const u8` (one
    /// [`crate::input::KeyEdge`]) and `len: usize` (its length,
    /// [`crate::input::KeyEdge::WIRE_LEN`]). Returns the bytes consumed, or a
    /// negative error code.
    ///
    /// A keyboard driver reports only which physical key went down or up. The
    /// seat reads every edge from every keyboard on it under one set of
    /// modifiers, locks and layout, and routes the [`crate::input::KeyInput`]
    /// each makes by who holds the seat: with the text console foreground a
    /// press is typed into the focused console's input queue (drained by
    /// [`SyscallNumber::STREAM_READ`]); with the desktop foreground every
    /// record goes to the seat's keyboard channel (drained by
    /// [`SyscallNumber::KEYBOARD_READ`]). A press of a key already down and a
    /// release of one not down are consumed unread. Gated by
    /// [`crate::CapabilityId::INPUT_INJECT`]: feeding a seat's keyboard is
    /// privileged, never ambient. A malformed edge is refused fail-closed.
    pub const KEY_INJECT: Self = Self(22);
    /// Acquire ownership of a seat — one display with its keyboard — and
    /// claim its input focus (`plans/PI.md` P11 — input follows the
    /// surface owner).
    ///
    /// Argument: `seat: u64` (the seat to acquire; the boot seat is `0`
    /// and every further seat is minted per discovered display node — an
    /// unknown id fails closed with [`crate::Errno::NotFound`]). Returns
    /// the minted lease's generation (`>= 1`) or a negative error code.
    /// The compositing window manager calls this when it takes over a
    /// screen: the kernel records the **kernel-attested caller** as that
    /// seat's owner, and key edges subsequently
    /// injected for the seat ([`SyscallNumber::KEY_INJECT`]) are delivered as
    /// [`crate::input::KeyInput`] records the owner drains with
    /// [`SyscallNumber::KEYBOARD_READ`] — the same keyboard stream now
    /// following the new surface owner automatically (the desktop analogue
    /// of "input follows the foreground tty"). A seat the caller is not
    /// given ([`SyscallNumber::SEAT_GIVE`]) refuses the claim with
    /// [`crate::Errno::PermissionDenied`], one held by another task with
    /// [`crate::Errno::SeatBusy`] (ownership is never displaced), and a
    /// repeat acquire by the holder is refused with
    /// [`crate::Errno::AlreadyExists`]. Gated by
    /// [`crate::CapabilityId::DISPLAY`]: owning the seat is privileged,
    /// never ambient (`plans/DISPLAY.md`).
    pub const DISPLAY_ACQUIRE: Self = Self(23);
    /// Release a seat and return its keyboard input focus to the text
    /// console (`plans/PI.md` P11).
    ///
    /// Arguments: `seat: u64` (the seat to release; an unknown id fails
    /// closed with [`crate::Errno::NotFound`]) and `next: u64`, a
    /// [`ReleaseSurface`](crate::seat::ReleaseSurface) discriminant saying
    /// what becomes of the seat's screen — the text console takes it back,
    /// or it is held cleared for the graphical presenter taking over. A
    /// value outside that closed set fails closed with
    /// [`crate::Errno::OutOfRange`]. Returns an error code (`Ok(0)` on
    /// success). The
    /// inverse of [`SyscallNumber::DISPLAY_ACQUIRE`]: the seat owner
    /// calls it when it relinquishes the screen, and the kernel returns
    /// the seat's keyboard to the text console so a login/shell
    /// once again receives it. The release is owner-checked: a caller
    /// that does not hold the seat is refused with
    /// [`crate::Errno::SeatNotOwner`] (or [`crate::Errno::SeatRevoked`]
    /// once, after an administrative eviction) — never a global "flip it
    /// back" switch. Gated by [`crate::CapabilityId::DISPLAY`]
    /// (`plans/DISPLAY.md`).
    pub const DISPLAY_RELEASE: Self = Self(24);
    /// Read one decoded keyboard event from a seat's keyboard channel
    /// (`plans/PI.md` P11 — keyboard input for the
    /// desktop).
    ///
    /// Arguments: `seat: u64` (the seat whose channel is drained; an
    /// unknown id fails closed with [`crate::Errno::NotFound`]),
    /// `buf: *mut u8` (a buffer of at least
    /// [`crate::input::KeyInput::WIRE_LEN`] bytes) and `len: usize` (its
    /// length). Returns the number of bytes written — one
    /// [`crate::input::KeyInput`] record — or `0` when the channel is
    /// momentarily drained; a buffer too small to hold a record fails
    /// closed with [`crate::Errno::BufferTooSmall`]. The
    /// task that owns the seat (the window manager / desktop
    /// session) drains the records the seat registry routed to it while it
    /// held the seat. Gated by [`crate::CapabilityId::INPUT_READ`] **and**
    /// owner-gated against the seat's live lease: a caller that does not
    /// hold the seat is refused with [`crate::Errno::SeatNotOwner`] (or
    /// [`crate::Errno::SeatRevoked`] after an administrative eviction), so
    /// the keyboard stream is delivered only to whoever currently owns the
    /// surface, and an unattached channel denies rather than leaking to a
    /// device (`plans/DISPLAY.md`).
    pub const KEYBOARD_READ: Self = Self(25);
    /// Map a granted device MMIO register window into the calling
    /// driver's own address space (`plans/PI.md`
    /// P10 chunk 5d-0 — the `DriverHost` MMIO/DMA surface reachable over
    /// IPC).
    ///
    /// Arguments: `handle: u64` — an unforgeable, kernel-issued
    /// device-resource grant handle the driver received for the matched
    /// hardware-tree node it binds (one handle per [`crate::hwtree::HwResource`]
    /// the node requested); `offset: usize` — the byte offset of the
    /// sub-region to map *within* that granted window; and `len: usize` —
    /// its length in bytes. The kernel resolves the handle **against the
    /// calling task** (handle forgery is rejected exactly as
    /// [`SyscallNumber::IRQ_WAIT`] re-checks its binding),
    /// confirms the grant names a window
    /// ([`crate::hwtree::HwResourceKind::is_window`]), confirms
    /// `[offset, offset + len)` lies wholly inside it, and maps **only** that
    /// sub-region into the caller's own hardware-isolated address space,
    /// returning its base user virtual address. The memory type follows the
    /// grant: registers caching disabled, a scan-out surface as its policy
    /// says, and a device's memory region write-back. A driver can therefore never synthesise a pointer to
    /// arbitrary physical memory: it maps a region inside one the kernel
    /// chose to grant it, and nothing more (no ambient authority).
    /// Mapping a sub-region (not the whole grant) is what lets a driver
    /// granted a large outbound bus aperture map just the single BAR it
    /// enumerated rather than the entire window. Gated by
    /// [`crate::CapabilityId::MMIO_MAP`]; an unknown or non-owned handle, a
    /// grant of the wrong kind, a sub-region that overflows or escapes the
    /// granted window, or a build with no map facility wired fails closed.
    /// [`crate::Errno::DeviceOffline`] while the kernel holds the caller's
    /// device in reset, and [`crate::Errno::Busy`] while it resets it
    /// ([`SyscallNumber::DEVICE_RESET`]).
    pub const MMIO_MAP: Self = Self(26);
    /// Allocate a DMA-coherent buffer for the calling driver, bounded by a
    /// granted device DMA constraint (`plans/PI.md`
    /// P10 chunk 5d-0 — the `DriverHost` MMIO/DMA surface reachable over
    /// IPC).
    ///
    /// Arguments: `handle: u64` — an unforgeable, kernel-issued
    /// device-resource grant handle the driver received for the matched
    /// hardware-tree node it binds (a [`crate::hwtree::HwResourceKind::Dma`]
    /// constraint, or a context [`SyscallNumber::DMA_CONTEXT_CREATE`] made
    /// from one, which carves into that context under the grant it was made
    /// from); `len: usize` — the number of bytes to allocate; `reach:
    /// u32` — the address bits the driver's device drives, 1 to 64
    /// ([`crate::driver::dma::DmaReach`]), which narrows the grant's limit and
    /// never widens it; and `device_out: *mut u64` — a user pointer the
    /// kernel writes the buffer's **device-visible** base address to on
    /// success. The kernel resolves the handle **against the calling task**
    /// (rejecting forgery exactly as [`SyscallNumber::MMIO_MAP`] does),
    /// confirms it names a DMA constraint, carves a zeroed region the device
    /// reaches within that limit (a device never reaches memory the kernel
    /// did not grant it), mapped as ordinary memory for a device the grant
    /// says snoops the CPU's caches and uncached for one that does not — one
    /// physically contiguous block for an untranslated device, its pages
    /// wherever frames are free, mapped end to end into its domain, for one
    /// a translation unit confines — maps it `RW`,
    /// non-executable, guard-bracketed into the caller's own address space,
    /// writes the device-visible base to `device_out`, and returns the base
    /// **user virtual address** the driver's CPU accesses go through. For a
    /// coherent bus (and the QEMU `virt` stand-in) the device-visible
    /// address is the CPU-physical base; a translating inbound viewport
    /// (`dma_translated`) maps it onto the far-side bus address. The buffer
    /// is held against the caller's hardware-tree node: should the caller end
    /// still holding it, it is quarantined rather than freed
    /// ([`SyscallNumber::DMA_QUIESCED`]).
    ///
    /// Gated by [`crate::CapabilityId::MEM_DMA`]. Returns `-errno`:
    /// [`Errno::NotFound`] for a handle the caller does not hold, which is
    /// what a grant revoked by its node's removal answers, or a context whose
    /// grant it no longer holds;
    /// [`Errno::OutOfRange`] for a grant that is neither `Dma` nor a context,
    /// a reach of no bits or more than 64, a length past its extent or,
    /// untranslated, past the largest contiguous block, a limit no RAM lies
    /// below, a block a translating window cannot name, or an address-space
    /// limit that cannot hold the first domain of a unit inside the device;
    /// [`Errno::LengthOutOfRange`] for a zero length;
    /// [`Errno::PermissionDenied`] for a caller not loaded for a node;
    /// [`Errno::DeviceOffline`] for a node that left the tree while its grant
    /// was still being revoked;
    /// [`Errno::Busy`] for a node a kernel driver owns, or whose isolation
    /// group another node's driver holds;
    /// [`Errno::DeviceFault`] for a carve the node's translation unit refused
    /// to map, or could not confirm it took back;
    /// [`Errno::NotSupported`] where the port cannot map memory uncached for
    /// a device that does not snoop, or for a context of a device no unit
    /// translates;
    /// [`Errno::OutOfMemory`] when no free block lies below the limit, the
    /// caller's DMA window has no free slot, or the quarantine cannot make
    /// room for the block; [`Errno::BadAddress`] for a page-table or
    /// direct-map failure, or a `device_out` that faults; and
    /// [`Errno::NotImplemented`] where no DMA facility, live space, or
    /// quarantine is wired.
    pub const DMA_ALLOC: Self = Self(27);
    /// Enumerate the device-resource grants the kernel minted for the
    /// calling driver task, delivering the unforgeable handles the driver
    /// passes to [`SyscallNumber::MMIO_MAP`] / [`SyscallNumber::DMA_ALLOC`]
    /// (`plans/PI.md` P10 chunk 5d-2 — handing
    /// a spawned driver process the handles for its matched node).
    ///
    /// Arguments: `buf: *mut u8` — a buffer the kernel fills with the
    /// caller's grant set, serialised as consecutive
    /// [`crate::hwtree::GrantedResource`] records (each
    /// [`crate::hwtree::GrantedResource::WIRE_LEN`] bytes) — and `len: usize`
    /// — its capacity in bytes. The kernel reads the grant set of the
    /// **calling task** (the kernel-trusted caller id, never a caller-supplied
    /// value), copies every record out through the
    /// validated boundary, and returns the total number of bytes written. A
    /// task with no grants returns `0`. A buffer too small to hold the whole
    /// set fails closed with [`Errno::BufferTooSmall`] rather than delivering
    /// a partial grant list; the driver sizes its buffer
    /// for the matched node's resource count, bounded by
    /// [`crate::hwtree::HwNode`]'s fixed resource maximum.
    ///
    /// Needs **no capability**: a task reads only its *own* minted grants,
    /// which confers no authority over anything else (the
    /// own-process-observer baseline). The handles are useless without the
    /// `CAP_MMIO_MAP` / `CAP_MEM_DMA` the matched driver also holds, and the
    /// kernel re-checks ownership when they are presented.
    pub const RESOURCE_GRANTS: Self = Self(28);
    /// Copy the discovered hardware tree out to the
    /// calling task (the read-only System Information API hardware view).
    ///
    /// Arguments: `buf: *mut u8` (a non-null user pointer) and
    /// `len: usize` (the buffer's capacity). Returns the number of bytes
    /// copied: a fixed [`crate::hwtree::HwTreeHeader`] (the store's current
    /// generation and the node count) followed by that many
    /// [`crate::hwtree::HwNode`] records, each
    /// [`crate::hwtree::HwNode::WIRE_LEN`] bytes. The caller parses the
    /// header to learn the generation (the value it passes to
    /// [`SyscallNumber::HW_TREE_WAIT`]) and the node count.
    ///
    /// Gated by [`crate::CapabilityId::SYSINFO_HW`]: the hardware inventory
    /// is a privileged global view, never an
    /// ambient read. A buffer too small for the whole snapshot fails closed
    /// with [`crate::Errno::BufferTooSmall`] — the inventory is never
    /// truncated; the caller grows its buffer and retries
    /// (the node count is a discovered capacity, not a fixed ceiling ). A build with no hardware-tree source wired fails
    /// closed with
    /// [`crate::Errno::NotImplemented`]. There is no `/proc`/`/sys` device
    /// tree and no path that bypasses this capability check.
    pub const HW_TREE_READ: Self = Self(29);
    /// Block the calling task until the hardware tree changes past a
    /// previously observed generation (reactive
    /// re-match and hotplug).
    ///
    /// Arguments: `last_generation: u64` (the generation the caller last
    /// observed through [`SyscallNumber::HW_TREE_READ`]'s header) and
    /// `timeout_ns: u64` ([`crate::NO_TIMEOUT_NS`] for none).
    /// Returns `Ok(0)` once the store's generation differs from
    /// `last_generation` — a node was seeded, appended, or removed — so the
    /// caller re-reads the tree and re-matches; returns
    /// [`crate::Errno::TimedOut`] if the deadline elapses first. The kernel
    /// blocks the caller cooperatively (re-checking the generation between
    /// scheduler dispatches, the same shape as
    /// [`SyscallNumber::IRQ_WAIT`] / [`SyscallNumber::WAIT`]), never
    /// busy-spinning.
    ///
    /// Gated by [`crate::CapabilityId::SYSINFO_HW`] — the same privilege as
    /// reading the tree. A build with no hardware-tree source wired fails
    /// closed with [`crate::Errno::NotImplemented`].
    pub const HW_TREE_WAIT: Self = Self(30);
    /// Make a **synchronous** capability-checked call to a kernel-owned IPC
    /// call endpoint: post a request, block until exactly one matching reply
    /// arrives, and copy it out (Design D D2b —
    /// `plans/PI.md`).
    ///
    /// Unlike [`SyscallNumber::IPC_SEND`] (fire-and-forget over a
    /// [`crate::ipc`] port), this is request/reply: the kernel correlates the
    /// posted request with one reply through an opaque per-call ticket, so a
    /// system service can answer a specific caller. The first consumer is the
    /// reactive device manager (`userland/system/devmgr`) reading the
    /// read-only `/System` driver store over the disk-owning kernel service's
    /// file-read endpoint ([`crate::driver_store`]).
    ///
    /// Arguments: `endpoint: u64` — the kernel-owned call endpoint id (a
    /// well-known reserved id such as
    /// [`crate::driver_store::DRIVER_STORE_ENDPOINT`], or a delegated one);
    /// `request: *const u8` and `request_len: usize` — the request payload;
    /// `reply: *mut u8` and `reply_cap: usize` — the buffer the reply is
    /// copied into. Returns the number of reply bytes written (`>= 0`), or
    /// `-errno`.
    ///
    /// The kernel enforces the endpoint's required send capability against
    /// the **caller's** effective set before posting (no ambient authority), validates both buffers against the
    /// caller's address space, and blocks the caller cooperatively until the
    /// reply arrives (the same park shape as [`SyscallNumber::HW_TREE_WAIT`]
    /// / [`SyscallNumber::WAIT`]), never busy-spinning. A full
    /// outstanding-call queue is the retryable [`crate::Errno::WouldBlock`].
    /// A reply larger than `reply_cap` fails closed with
    /// [`crate::Errno::BufferTooSmall`]; an unknown
    /// endpoint, a missing capability, or the endpoint being destroyed
    /// mid-call each fail closed. A build with no call-endpoint registry
    /// wired fails closed with [`crate::Errno::NotImplemented`].
    pub const IPC_CALL: Self = Self(31);

    /// Create and register a kernel-owned synchronous **call endpoint** the
    /// calling task then *serves*, so a user-space system service can answer
    /// [`SyscallNumber::IPC_CALL`] requests (Design D D3 — the server half of
    /// the synchronous IPC primitive; `plans/PI.md`).
    ///
    /// [`SyscallNumber::IPC_CALL`] is the caller half and was, until now,
    /// answerable only by a kernel-resident service (the disk-owning
    /// driver-store kthread). This trio — `call_create` / `call_recv` /
    /// `call_reply` — lets an ordinary user-space process be the *callee*, so
    /// a driver or system service (an autoloaded mailbox service, say) can
    /// serve the one synchronous primitive
    /// rather than a hand-rolled convention over two async ports.
    ///
    /// Arguments: `endpoint: u64` — the call-endpoint id to bind (a
    /// well-known reserved id the service publishes); `send_caps: *const u8`
    /// and `recv_caps: *const u8` — two `CapabilitySet` wire images
    /// (`CapabilitySet::WIRE_LEN` bytes each) naming the capability a
    /// *caller* must hold to post and the capability a
    /// *server* must hold to [`SyscallNumber::CALL_RECV`]/
    /// [`SyscallNumber::CALL_REPLY`]; `max_request`, `max_reply`, `capacity:
    /// usize` — the endpoint payload and outstanding-call bounds (a
    /// fail-closed memory bound). Returns `0`, or `-errno`.
    ///
    /// Binding a **restricted-sender** endpoint (non-empty `send_caps`)
    /// requires [`crate::CapabilityId::IPC_BIND_PRIVILEGED`], and a reserved
    /// well-known id binds only for its owner ([`crate::ipc::reserved_owner`])
    /// holding it too — a seat's channel for the holder of its live lease
    /// instead — each enforced before any state is touched
    /// ([`crate::Errno::PermissionDenied`]); an id already bound fails
    /// closed with [`crate::Errno::AlreadyExists`] so the kernel never
    /// re-points a live endpoint. The endpoint's worst case — `capacity`
    /// calls of the larger payload — is charged to the creator's
    /// [`crate::LimitKind::IpcQueueBytes`] limit, and a bind past it fails
    /// closed with [`crate::Errno::LimitExceeded`]. The endpoint is owned by
    /// the creating task and torn down (in-flight callers released
    /// fail-closed) when that task exits or takes it down with
    /// [`SyscallNumber::CALL_DESTROY`]. A build with no
    /// call-endpoint registry wired fails closed with
    /// [`crate::Errno::NotImplemented`].
    pub const CALL_CREATE: Self = Self(32);

    /// Receive the next request posted to a call endpoint the calling task
    /// owns, blocking until one arrives (Design D D3 — the server-side
    /// receive half; `plans/PI.md`).
    ///
    /// Arguments: `endpoint: u64` — the bound call-endpoint id; `buf: *mut u8`
    /// and `buf_cap: usize` — the buffer the request payload is copied into;
    /// `ticket_out: *mut u64` — receives the opaque per-call ticket the
    /// server must answer with via [`SyscallNumber::CALL_REPLY`]. Returns the
    /// number of request bytes written (`>= 0`), or `-errno`.
    ///
    /// The kernel enforces the endpoint's required **receive** capability
    /// against the caller's effective set before touching any state
    /// (no ambient authority), validates both
    /// pointers against the caller's address space, and blocks the caller
    /// cooperatively until a request is posted (the same park shape as
    /// [`SyscallNumber::IPC_CALL`]), never busy-spinning. A
    /// request larger than `buf_cap` fails closed with
    /// [`crate::Errno::BufferTooSmall`] and is left queued; an unknown endpoint, a missing capability, or the endpoint
    /// being destroyed each fail closed.
    pub const CALL_RECV: Self = Self(33);

    /// Answer one received call on an endpoint the calling task owns,
    /// releasing the blocked caller (Design D D3 — the server-side reply
    /// half; `plans/PI.md`).
    ///
    /// Arguments: `endpoint: u64` — the bound call-endpoint id; `ticket: u64`
    /// — the ticket from [`SyscallNumber::CALL_RECV`]; `reply: *const u8` and
    /// `reply_len: usize` — the reply payload. Returns `0`, or `-errno`.
    ///
    /// The kernel enforces the endpoint's required **receive** capability
    /// against the caller before touching state, validates
    /// the buffer, and wakes the caller blocked in [`SyscallNumber::IPC_CALL`]
    /// for that ticket. A reply larger than the endpoint's `max_reply`, an
    /// unknown or already-answered ticket, or an unknown endpoint each fail
    /// closed.
    pub const CALL_REPLY: Self = Self(34);

    /// Block the calling task until the system user database leaves its
    /// *pending* (still-being-unlocked) state (
    /// `plans/PI.md` P11 — the reactive companion to
    /// [`SyscallNumber::USERS_DB_READ`]).
    ///
    /// Argument: `timeout_ns: u64` ([`crate::NO_TIMEOUT_NS`] for none).
    /// Under design B `login` is spawned **before** the in-kernel
    /// unlock kthread mounts the root, so an early
    /// [`SyscallNumber::USERS_DB_READ`] reports [`crate::Errno::WouldBlock`]
    /// — the live-but-not-ready signal. Rather than re-reading in a yield
    /// loop (a busy spin), `login` calls this once: the
    /// kernel parks it off the run queue and wakes it the instant the unlock
    /// reaches a terminal outcome — a database is installed, or the unlock
    /// gives up with none — so the next read returns the database
    /// ([`crate::Errno`]-free) or the inert [`crate::Errno::NotImplemented`].
    /// Returns `Ok(0)` once the database is no longer pending (so the caller
    /// re-reads and re-classifies), or [`crate::Errno::TimedOut`] if the
    /// deadline elapses first. The kernel blocks cooperatively (the same park
    /// shape as [`SyscallNumber::HW_TREE_WAIT`]), never busy-spinning.
    ///
    /// Gated by [`crate::CapabilityId::USERS_READ`] — the same privilege as
    /// reading the database; only the authentication principal (login) waits
    /// on it (no ambient authority). A build with no
    /// users-database service wired is never pending, so the wait returns
    /// `Ok(0)` immediately and the subsequent read fails closed with
    /// [`crate::Errno::NotImplemented`].
    pub const USERS_DB_WAIT: Self = Self(35);

    /// Emit a structured diagnostic record to the kernel's system log.
    ///
    /// Arguments: `record: *const u8` — a non-null pointer to an encoded
    /// [`crate::LogRecordRef`] wire image (see [`crate::log`]); `len: usize`
    /// — its length. Returns `0`, or `-errno`.
    ///
    /// Gated by [`crate::CapabilityId::LOG_EMIT`]: the kernel verifies the
    /// capability, copies in at most [`crate::LOG_RECORD_MAX`] bytes, and
    /// fully validates the record before touching state.
    /// It then emits the record through its **diagnostic** log sink (the
    /// serial UART on a debug build, the video console on release),
    /// attributing it to the calling task — the caller cannot forge that
    /// attribution. This never reaches the hash-chained security audit log,
    /// which stays kernel-only. A malformed record fails
    /// closed with the decoder's [`crate::Errno`]; the
    /// record is best-effort and below the active level threshold is dropped
    /// in O(1).
    pub const LOG_EMIT: Self = Self(36);

    /// Publish a discovered child device node into the live hardware tree
    /// (recursive, user-space hardware discovery).
    ///
    /// Arguments: `node: *const u8` — a non-null pointer to a wire-encoded
    /// [`crate::HwNode`] (see [`crate::hwtree`]); `len: usize` — its length.
    /// Returns the id the kernel assigned the node, or `-errno`. An id is
    /// never reissued within a boot, so one names one device throughout; a
    /// publish once every id has been issued fails with
    /// [`crate::Errno::NoSpace`] rather than reusing one.
    ///
    /// Gated by [`crate::CapabilityId::HW_EMIT`]: the kernel verifies the
    /// capability, copies in at most [`crate::hwtree::HwNode::WIRE_LEN`]
    /// bytes, and fully decodes and validates the node before touching state. A user-space **bus** driver (PCIe, USB) calls this
    /// to publish each device it enumerates, so the device manager autoloads
    /// the matching driver in turn — discovery is data-driven, never a
    /// compiled-in list. The node is admitted **only** when
    /// every [`crate::hwtree::HwResource`] it requests is wholly contained
    /// within a device-resource grant the calling driver holds from its own
    /// node or from no device, so an emitted child can never carry more
    /// authority than its emitter, nor authority another device's removal
    /// would not reach (no ambient authority). Any malformed node, an unknown
    /// parent, or an out-of-grant resource fails closed; a shared region
    /// retired by a node's removal is refused
    /// ([`crate::Errno::PermissionDenied`]); and a driver whose own node
    /// has left the tree publishes nothing ([`crate::Errno::NotFound`]); a
    /// successful publish bumps the hardware-tree generation, waking the
    /// device manager's reactive autoload (the same change channel
    /// [`SyscallNumber::HW_TREE_WAIT`] observes).
    pub const HW_EMIT_NODE: Self = Self(37);

    /// Remove a previously-published child device node — and its whole
    /// subtree — from the live hardware tree (hotplug
    /// removal: a removed node unloads its driver).
    ///
    /// Arguments: `node_id: u64` — the [`crate::HwNode::id`] of the node to
    /// remove; `flags: u32` — the [`crate::HwRemoveFlags`] posture word.
    /// Returns `0`, or `-errno`.
    ///
    /// Gated by [`crate::CapabilityId::HW_EMIT`], the **same** privilege as
    /// publishing ([`SyscallNumber::HW_EMIT_NODE`]): a user-space **bus**
    /// driver that enumerated a device and published it now reports that the
    /// device has gone (a USB port-down, a PCIe hot-remove). The kernel owns
    /// the topology, so removal is bounded exactly like publication
    /// (no ambient authority): the caller may remove **only**
    /// a node whose parent is the caller's *own* matched node — a child it
    /// itself published — never an arbitrary node it does not own. The whole
    /// subtree rooted at that node is removed (a bus child may itself have
    /// published grandchildren), so a stale descendant can never outlive its
    /// parent. An unknown id, or a node the caller does not own, fails closed
    /// with [`crate::Errno::NotFound`] / [`crate::Errno::PermissionDenied`]. A successful removal bumps the hardware-tree
    /// generation, waking the device manager's reactive watch (the same
    /// change channel [`SyscallNumber::HW_TREE_WAIT`] observes) so it unloads
    /// the driver bound to the vanished node — the
    /// symmetric counterpart of [`SyscallNumber::HW_EMIT_NODE`], which adds a
    /// node and leaves the *load* to the device manager.
    ///
    /// `flags` selects the removal posture. [`crate::HwRemoveFlags::empty`]
    /// is a **surprise removal** — a device that physically vanished — and
    /// always proceeds: a live volume on a departed device cannot be kept
    /// alive by pretending the device is still there.
    /// [`crate::HwRemoveFlags::ORDERLY`] is the **stop-if-idle** posture an
    /// administrator uses to retire a still-present device (stopping an
    /// assembled RAID array): the kernel refuses with [`crate::Errno::Busy`],
    /// removing nothing, while a volume is still attached on a block-service
    /// endpoint the node declares — the busy check is decided *atomically*
    /// with the removal, so an attach cannot race in between. A reserved flag
    /// bit fails closed with [`crate::Errno::OutOfRange`] before any state is
    /// touched.
    pub const HW_REMOVE_NODE: Self = Self(38);

    /// Allocate a message-signalled interrupt (MSI) vector for a PCI
    /// function and report the architecture-built doorbell to program into
    /// the function's MSI capability.
    ///
    /// Arguments: `out: *const u8` — a non-null pointer to a caller buffer
    /// the kernel fills with an encoded [`crate::MsiAllocation`] (the
    /// allocated virtual interrupt line plus the MSI doorbell address and
    /// data word); `out_len: usize` — its capacity. Returns the number of
    /// bytes written ([`crate::MsiAllocation::WIRE_LEN`]), or `-errno`.
    ///
    /// Gated by [`crate::CapabilityId::IRQ_BIND`] — the same privilege a
    /// driver needs to `irq_bind` the resulting line. The kernel's
    /// interrupt controller mints a free MSI vector, lazily brings the
    /// platform's MSI controller up, and **grants the calling task
    /// [`crate::MsiAllocation::resource`]**, so the caller may both bind the
    /// line and forward that resource onto a child node it publishes through
    /// [`SyscallNumber::HW_EMIT_NODE`] — never ambient authority. A platform
    /// with no MSI controller fails closed with
    /// [`crate::Errno::NotImplemented`]; exhaustion of the vector space
    /// fails closed with [`crate::Errno::OutOfRange`]. The returned doorbell
    /// is opaque to the caller — a bus driver writes it verbatim into the
    /// function's MSI capability (the message-address/data registers) so the
    /// device's interrupt routes to the allocated line.
    pub const MSI_ALLOC: Self = Self(39);

    /// Create a cross-process **shared-memory region** the calling task owns
    /// and maps, and that it may then grant to another task
    /// (`plans/USB.md` — the URB transport data buffer).
    ///
    /// Arguments: `len: usize` — the region size in bytes (rounded up to
    /// whole pages); `id_out: *mut u64` — a user pointer the kernel writes
    /// the new region's kernel-allocated, unforgeable id to on success.
    /// Returns the base **user virtual address** the region is mapped at
    /// (`RW`, non-executable, cacheable, guard-bracketed), or `-errno`.
    ///
    /// The kernel draws RAM of its own, in as many blocks as it finds free,
    /// maps it reading as zeros (no cross-process leak) and end to end into the
    /// caller's own address space, records the region against the caller as its
    /// owner, and **grants the calling task a device resource for the region** (a
    /// [`crate::hwtree::HwResource::shared`]), so the owner may both map it
    /// and forward it onto a child node it publishes through
    /// [`SyscallNumber::HW_EMIT_NODE`] — never ambient authority. The region
    /// and its frames live until the owner and every grantee have released
    /// their mappings (or exited), at which point the frames are zeroed and
    /// freed. Gated by [`crate::CapabilityId::SHM`]; a zero length, frame
    /// exhaustion (deterministic OOM), or a build with no shared-memory
    /// facility wired fails closed.
    pub const SHM_CREATE: Self = Self(40);

    /// Map a shared-memory region the kernel has **granted** the calling
    /// task into its own address space (`plans/USB.md` — the class driver
    /// mapping the buffer its matched node carried).
    ///
    /// Arguments: `handle: u64` — an unforgeable, kernel-issued
    /// device-resource grant handle the kernel minted the caller itself, for
    /// the matched hardware-tree node it binds or a region it made (a
    /// [`crate::hwtree::HwResourceKind::Shared`] region); a region another
    /// process delegated maps only through [`SyscallNumber::SHM_MAP_FROM`].
    /// Returns the base **user virtual address** the region is mapped at
    /// (`RW`, non-executable, cacheable, guard-bracketed), or `-errno`.
    ///
    /// The kernel resolves the handle **against the calling task**
    /// (rejecting forgery exactly as [`SyscallNumber::MMIO_MAP`] does),
    /// confirms it names a shared region, maps that region's existing
    /// kernel-owned frames into the caller's own address space, and accounts
    /// the mapping against the region so its frames are not freed while the
    /// caller still maps them. A driver therefore reaches exactly the one
    /// region the kernel granted it and no other process's buffer
    /// (no ambient authority). Gated by [`crate::CapabilityId::SHM`]; an
    /// unknown or non-owned handle, a grant of the wrong kind, a region that
    /// has been torn down, or a build with no shared-memory facility wired
    /// fails closed, and a region retired by the removal of the node it was
    /// conferred through is refused with `PermissionDenied`.
    pub const SHM_MAP: Self = Self(41);

    /// Release a shared-memory mapping the calling task established with
    /// [`SyscallNumber::SHM_CREATE`], [`SyscallNumber::SHM_CREATE_DMA`],
    /// [`SyscallNumber::SHM_MAP`] or [`SyscallNumber::SHM_MAP_FROM`]
    /// (`plans/USB.md` — a per-device buffer released on hot-removal).
    ///
    /// Arguments: `base: u64` — the base user virtual address the map
    /// returned. A shared mapping is released whole, so it takes no length.
    /// Returns `0`, or `-errno`.
    ///
    /// The kernel validates that `base` is a shared mapping of the
    /// **calling task**, tears down only that mapping's page-table entries,
    /// and drops the caller's reference to the underlying region; when the
    /// owner and every grantee have released the region its frames are zeroed
    /// (zero-on-free) and returned to the allocator. Needs **no capability**:
    /// it only releases the caller's own mapping (the
    /// [`SyscallNumber::MEM_UNMAP`] posture). A `base` that does not name a
    /// live shared mapping of the caller fails closed with
    /// [`crate::Errno::NotFound`]; a build with no shared-memory facility
    /// wired fails closed with [`crate::Errno::NotImplemented`].
    pub const SHM_UNMAP: Self = Self(42);

    /// Create a kernel **wait-set**: a growable, caller-owned object that
    /// multiplexes readiness of several heterogeneous event sources so one
    /// process can service them all without a busy poll loop (`plans/USB.md`
    /// — the asynchronous host-controller event loop).
    ///
    /// Takes no arguments. Returns an opaque, kernel-minted wait-set handle
    /// (unforgeable in the same sense as an [`IrqHandle`]: re-checked against
    /// the calling task on every later use), or `-errno`.
    ///
    /// A wait-set is the scalable analogue of `epoll`/`kqueue`: membership is
    /// registered once with [`SyscallNumber::WAITSET_CTL`] and persists across
    /// waits, so [`SyscallNumber::WAITSET_WAIT`] passes only the set handle —
    /// never a per-wait array — and the set grows on demand rather than
    /// capping the number of sources at a fixed ceiling. Needs no capability:
    /// the set observes only resources the caller already holds, each
    /// owner-checked when it is added. Each set counts against the caller's
    /// [`crate::LimitKind::WaitSets`] limit and each member against its
    /// [`crate::LimitKind::WaitSetMembers`], so a set past either fails closed
    /// with [`crate::Errno::LimitExceeded`]; [`Self::WAITSET_CLOSE`] returns
    /// both.
    pub const WAITSET_CREATE: Self = Self(43);

    /// Add or remove a member of a wait-set created with
    /// [`SyscallNumber::WAITSET_CREATE`] (`plans/USB.md`).
    ///
    /// Arguments: `set: u64` — the wait-set handle; `op: u32` — a
    /// [`crate::WaitSetOp`] (`Add` / `Del`); `kind: u32` — a
    /// [`crate::WaitSourceKind`]; `id: u64` — the resource the member names
    /// (per the kind's own docs: an IPC call-endpoint id the caller serves,
    /// an [`IrqHandle`] the caller bound, a child PID or
    /// [`crate::WAITSET_CHILD_ANY`], a seat id the caller leases, a message
    /// port the caller bound, or a pipe-read descriptor of the caller's own
    /// open table); `token: u64` — an opaque,
    /// caller-chosen value [`SyscallNumber::WAITSET_WAIT`] reports back when
    /// this member is ready. Returns `0`, or `-errno`.
    ///
    /// On `Add` the kernel **resolves and owner-checks the named resource
    /// against the calling task before recording it** (no ambient authority):
    /// an endpoint not owned by the caller, or an IRQ handle not bound by it,
    /// fails the call closed. The set thus only ever observes resources the
    /// caller already holds. A handle that is not the caller's own wait-set,
    /// an unknown `op`/`kind`, or `Del` of an absent member fails closed.
    pub const WAITSET_CTL: Self = Self(44);

    /// Block until **any one** member of a wait-set is ready, reporting which
    /// (`plans/USB.md`).
    ///
    /// Arguments: `set: u64` — the wait-set handle; `timeout_ns: u64` — a
    /// relative timeout, or [`NO_TIMEOUT_NS`](crate::NO_TIMEOUT_NS) for none (block until a
    /// member is ready); `token_out: *mut u64` — a non-null user pointer the
    /// kernel writes the ready member's caller-chosen token to on success.
    /// Returns `0` (a member was ready, its token written to `token_out`), or
    /// `-errno` ([`crate::Errno::TimedOut`] when the timeout elapses with no
    /// member ready).
    ///
    /// The caller *parks* off the run queue between readiness checks — it is
    /// woken when an IPC request is posted to one of its member endpoints,
    /// when one of its member IRQ lines fires, or by the timeout — so an idle
    /// service burns no CPU (the charter forbids spinning a core). Each
    /// member is re-checked against the calling task as it is scanned, so a
    /// member whose resource was torn down fails that member closed. Needs no
    /// capability (it only observes resources the caller already holds, each
    /// owner-checked when added). A handle that is not the caller's own
    /// wait-set, or a faulting `token_out`, fails closed.
    pub const WAITSET_WAIT: Self = Self(45);

    /// Open the file or directory at a path, returning a per-process file
    /// descriptor.
    ///
    /// Arguments: `dirfd: u32`, `path: *const u8` (user pointer), `path_len:
    /// usize` (`1..=`[`crate::FS_PATH_MAX`]), `flags: u32`
    /// ([`crate::OpenFlags`]) and `mode: u32` (the permission bits a create
    /// asks for, at most [`crate::FS_MODE_MASK`], and `0` unless `flags`
    /// carries [`crate::OpenFlags::CREATE`]; any other mode is
    /// [`Errno::OutOfRange`]). Returns a new descriptor at or above
    /// [`crate::STD_STREAM_COUNT`], or `-errno`.
    ///
    /// A relative path resolves from `dirfd`: a descriptor the caller holds on
    /// a directory or on the catalog, or [`crate::FD_CWD`] for its working
    /// directory. Any other descriptor is [`Errno::NotADirectory`] and an
    /// unopened number [`Errno::NotFound`]; an absolute path ignores `dirfd`.
    /// This is how every path-taking `fs_*` call resolves. Each component is
    /// resolved under the caller's kernel-attested identity, search permission
    /// checked on every directory looked in, the start included, and `..`
    /// names the directory the walk came through, never what the text before
    /// it spells. Gated by [`crate::CapabilityId::FS_ACCESS`].
    ///
    /// With [`crate::OpenFlags::CREATE`] a missing regular file is created
    /// with `mode` less the caller's umask ([`Self::FS_UMASK`]), in a setgid
    /// directory's group when it is made in one;
    /// [`crate::OpenFlags::EXCLUSIVE`] refuses an existing one;
    /// [`crate::OpenFlags::TRUNCATE`] empties it. `CREATE | DIRECTORY |
    /// EXCLUSIVE` makes a directory as [`Self::FS_MKDIR`] does and answers it
    /// open with no read or write access. An open of neither `READ` nor
    /// `WRITE` is a resolve-only handle for `fs_stat`/`fs_readdir` and the
    /// descriptor-relative calls. The descriptor is bound to the node the open
    /// reached for its whole life: a rename, a new file at its old name, or
    /// the loss of its last name never moves it. A process holding its
    /// `open-files` soft limit of descriptors is refused with
    /// [`Errno::LimitExceeded`].
    pub const FS_OPEN: Self = Self(46);
    /// Release a file descriptor returned by [`SyscallNumber::FS_OPEN`].
    ///
    /// Argument: `fd: u32`. Returns `0`, or `-errno`. The kernel drops the
    /// open-handle entry from the caller's per-process descriptor table; a
    /// standard descriptor (fd 0/1/2/3) or an `fd` naming no open handle
    /// fails closed with [`Errno::NotFound`]. Needs
    /// [`crate::CapabilityId::FS_ACCESS`].
    pub const FS_CLOSE: Self = Self(47);
    /// Read up to `len` bytes from an open file at an explicit offset.
    ///
    /// Arguments: `fd: u32` (an open handle with read access), `offset: u64`
    /// (the byte offset to read from), `buf: *mut u8` (user pointer), and
    /// `len: usize` (at most [`crate::FS_IO_MAX`]). Returns the number of
    /// bytes read (`0` at end of file), or `-errno`. The kernel resolves the
    /// handle against the caller's descriptor table, re-authorises the read
    /// against the node the handle is bound to, and copies the bytes out
    /// through the validated `copy_to_user` boundary. A handle without read
    /// access, or a standard descriptor, fails closed; one whose volume left
    /// by force answers [`Errno::Stale`].
    pub const FS_READ: Self = Self(48);
    /// Write up to `len` bytes to an open file at an explicit offset.
    ///
    /// Arguments: `fd: u32` (an open handle with write access), `offset: u64`
    /// (ignored when the handle was opened [`crate::OpenFlags::APPEND`], which
    /// always writes at the current end of file), `buf: *const u8` (user
    /// pointer), and `len: usize` (at most [`crate::FS_IO_MAX`]). Returns the
    /// number of bytes written, or `-errno`. The kernel copies the buffer in
    /// through the validated `copy_from_user` boundary and re-authorises the
    /// write through the secured VFS; a read-only mount, a handle without
    /// write access, or a standard descriptor fails closed.
    pub const FS_WRITE: Self = Self(49);
    /// Read the next batch of an open directory's entries into a caller
    /// buffer.
    ///
    /// Arguments: `fd: u32` (an open directory handle), `buf: *mut u8` (user
    /// pointer), `len: usize`, and `from: u32` (a [`crate::ReaddirFrom`]).
    /// Writes as many whole [`crate::DirEntry`] records as fit, from the open
    /// description's listing position, and advances it; returns the bytes
    /// written, `0` at the end of the directory. At most
    /// [`crate::READDIR_BATCH_MAX`] bytes are filled per call.
    ///
    /// [`Errno::BufferTooSmall`] means the next record alone does not fit, and
    /// leaves the position unchanged. The listing is of the directory the
    /// handle is bound to, however it has been renamed; a removed one lists
    /// nothing, and [`Errno::Stale`] means the handle no longer reaches it.
    /// An entry present for the whole listing is returned exactly once; one
    /// added or removed meanwhile may or may not be. A handle that does not
    /// name a directory fails closed.
    pub const FS_READDIR: Self = Self(50);
    /// Report the structural metadata of an open file or directory.
    ///
    /// Arguments: `fd: u32` (any open handle, including a resolve-only one),
    /// `out: *mut u8` (user pointer), and `out_len: usize`. Returns the
    /// number of bytes written: one [`crate::FileStat`]
    /// ([`crate::FileStat::WIRE_LEN`] bytes). A buffer too small fails closed
    /// with [`Errno::BufferTooSmall`].
    pub const FS_STAT: Self = Self(51);
    /// Set the length of an open file.
    ///
    /// Arguments: `fd: u32` (an open handle with write access) and
    /// `size: u64`. Returns `0`, or `-errno`. The kernel re-authorises the
    /// operation through the secured VFS; a read-only mount, a directory
    /// handle, or a handle without write access fails closed.
    pub const FS_TRUNCATE: Self = Self(52);
    /// Flush an open handle's filesystem to its backing store.
    ///
    /// Argument: `fd: u32` (any open handle). Returns `0`, or `-errno`. The
    /// kernel flushes the filesystem backing the handle so prior writes are
    /// durable. A standard descriptor or an `fd` naming no open handle fails
    /// closed.
    pub const FS_SYNC: Self = Self(53);
    /// Create a directory at a path.
    ///
    /// Arguments: `dirfd: u32`, `path: *const u8`, `path_len: usize`, resolved
    /// as [`Self::FS_OPEN`] resolves them, and `mode: u32` (the permission bits
    /// the directory asks for, at most [`crate::FS_MODE_MASK`], else
    /// [`Errno::OutOfRange`]). Returns `0`, or `-errno`. The directory is born
    /// with `mode` less the caller's umask ([`Self::FS_UMASK`]); made in a
    /// setgid directory it takes that directory's group and its setgid bit. A
    /// read-only mount, an existing name, or a denied parent fails closed.
    /// Gated by [`crate::CapabilityId::FS_ACCESS`].
    pub const FS_MKDIR: Self = Self(54);
    /// Remove a file or empty directory by name.
    ///
    /// Arguments: `dirfd: u32`, `path: *const u8`, `path_len: usize`, resolved
    /// as [`Self::FS_OPEN`] resolves them, `flags: u32`
    /// ([`crate::UnlinkFlags`]), and `expect: u64`: the address of a
    /// [`crate::NodeExpect`] when `flags` carries an expectation bit, and `0`
    /// otherwise, any mismatch being [`Errno::OutOfRange`]. Returns `0`, or
    /// `-errno`. A name that no longer meets the expectation answers
    /// [`Errno::Stale`] and nothing is removed, decided under the volume's
    /// lock. A non-empty directory, a read-only mount, a missing name, or a
    /// denied parent fails closed. Gated by
    /// [`crate::CapabilityId::FS_ACCESS`].
    pub const FS_UNLINK: Self = Self(55);
    /// Release a per-process DMA buffer previously carved by
    /// [`SyscallNumber::DMA_ALLOC`] — the symmetric free for the device-DMA
    /// allocator (`plans/PI.md` P10). A long-running driver that issues many
    /// transfers must reclaim each request's bounce buffers, or it leaks DMA
    /// frames until it exits.
    ///
    /// Arguments: `handle: u64` (the same unforgeable DMA-constraint grant
    /// handle [`SyscallNumber::DMA_ALLOC`] was called with, or the context
    /// handle it carved through) and `cpu_va: u64`
    /// (the CPU base address that `dma_alloc` returned). Returns `0`, or
    /// `-errno`. The kernel frees only a buffer live in the **calling task's**
    /// own DMA window (`caller.task_id` is kernel-trusted); a forged or
    /// foreign handle, or a `cpu_va` that is not the base of a live carve,
    /// fails closed without releasing anything, so a stale, double, or
    /// cross-task free can never release frames it does not own. The freed
    /// frames are zeroed before they return to the allocator (zero-on-free),
    /// so a later allocation cannot recover the buffer's bytes. Gated by
    /// [`crate::CapabilityId::MEM_DMA`].
    pub const DMA_FREE: Self = Self(56);
    /// Move a file or directory from one name to another.
    ///
    /// Arguments: `from: *const u8` and `to: *const u8`, each the address of a
    /// [`crate::PathAt`] naming one end as [`Self::FS_OPEN`] resolves a path,
    /// `flags: u32` ([`crate::RenameFlags`]), and `expect: u64`: the address of
    /// a [`crate::NodeExpect`] the source must still meet when `flags` carries
    /// [`crate::RenameFlags::EXPECT_NODE`], and `0` otherwise, any mismatch
    /// being [`Errno::OutOfRange`]. Returns `0`, or `-errno`. The moved node
    /// keeps its identity and contents. Search and write on both parents (and
    /// write on a directory moved to a new parent) are required; a missing
    /// source, a non-empty directory destination, a directory moved into its
    /// own subtree, a read-only mount, or a denied parent fails closed, and a
    /// source that no longer meets its expectation answers [`Errno::Stale`]. A
    /// move between two projections is refused with
    /// [`crate::Errno::CrossVolume`] (the `EXDEV` equivalent), so a mover can
    /// fall back to copy-then-remove on exactly that condition. Gated by
    /// [`crate::CapabilityId::FS_ACCESS`].
    pub const FS_RENAME: Self = Self(57);
    /// Read the kernel-attested [`Origin`](crate::Origin) of the caller whose
    /// in-service call this server is currently handling.
    ///
    /// Arguments: `endpoint: u64` (a call endpoint the calling task owns),
    /// `ticket: u64` (the in-service ticket a prior
    /// [`CALL_RECV`](Self::CALL_RECV) returned), `origin: *mut u8` (user
    /// buffer), `origin_cap: usize` (its capacity, at least
    /// [`crate::ORIGIN_WIRE_LEN`]). On success the caller's attested origin is
    /// written little-endian to `origin` and its byte length returned.
    ///
    /// The origin was snapshotted from the *posting* task's own kernel state
    /// at call time, so it is authoritative and unforgeable by that caller.
    /// Like [`CALL_RECV`](Self::CALL_RECV)/[`CALL_REPLY`](Self::CALL_REPLY)
    /// the kernel confirms the reader owns the endpoint and holds its required
    /// receive capability before exposing anything; a foreign endpoint, an
    /// unknown or not-in-service ticket, or a buffer shorter than
    /// [`crate::ORIGIN_WIRE_LEN`] fails closed. The summary it carries is the
    /// caller's capability *membership* bitmap, never any capability token.
    pub const CALL_PEER_ORIGIN: Self = Self(58);
    /// Read the kernel's wall-clock time and its provenance state.
    ///
    /// Arguments: `out: *mut u8` (user buffer), `out_cap: usize` (its
    /// capacity, at least [`crate::WallClockReading::WIRE_LEN`]). On success
    /// the current [`WallClockReading`](crate::WallClockReading) — a
    /// [`Time64`](crate::Time64) instant plus a
    /// [`WallTimeState`](crate::WallTimeState) byte — is written
    /// little-endian to `out` and its byte length returned. A buffer shorter
    /// than the wire length fails closed.
    ///
    /// Unprivileged: any task may read the wall clock. Before a trusted
    /// source has set it the reading is the Unix epoch tagged
    /// [`WallTimeState::Unset`](crate::WallTimeState::Unset); ordering of
    /// events never relies on this value (the monotonic clock and sequence
    /// numbers are the ordering authority).
    pub const WALL_TIME_GET: Self = Self(59);
    /// Set the kernel's wall-clock time from a trusted source.
    ///
    /// Arguments: `time: *const u8` (a little-endian
    /// [`Time64`](crate::Time64), [`crate::Time64::WIRE_LEN`] bytes),
    /// `time_len: usize`, `state: u32` (the
    /// [`WallTimeState`](crate::WallTimeState) discriminant to record —
    /// `Firmware`, `Trusted`, or `Adjusted`). Returns `0`, or `-errno`.
    ///
    /// Gated by [`crate::CapabilityId::TIME_SET`]: only a principal trusted
    /// to drive the clock may call it. A malformed instant, a short buffer,
    /// or a `state` that is not a settable variant
    /// ([`Unset`](crate::WallTimeState::Unset) is rejected) fails closed.
    /// The monotonic clock is unaffected; only the wall-time offset and
    /// state change.
    pub const WALL_TIME_SET: Self = Self(60);
    /// Read the kernel's per-boot identifier ([`crate::BootId`]).
    ///
    /// Arguments: `out: *mut u8` (user buffer), `out_cap: usize` (its
    /// capacity, at least [`crate::BOOT_ID_LEN`]). On success the 16-byte
    /// [`BootId`](crate::BootId) the kernel minted for this boot is written to
    /// `out` and its byte length returned. A buffer shorter than
    /// [`crate::BOOT_ID_LEN`] fails closed.
    ///
    /// Unprivileged: the boot id is a public per-boot nonce, not a secret, so
    /// any task may read it (like [`Self::CLOCK_GET`] / [`Self::WALL_TIME_GET`]).
    /// If the kernel's random subsystem was not seeded in time to mint one the
    /// call fails closed with
    /// [`Errno::EntropyNotReady`] — the kernel never returns the all-zero
    /// [`BootId::UNSET`](crate::BootId::UNSET) sentinel as if it were a real id.
    pub const BOOT_ID_GET: Self = Self(61);
    /// Read the **unfiltered, global** kernel introspection view.
    ///
    /// Arguments: `domain: u32` (an [`IntrospectDomain`](crate::IntrospectDomain)
    /// discriminant), `arg: u64` (a domain-specific selector — a record
    /// offset for the paged domains, unused otherwise), `out: *mut u8` (user
    /// buffer), `out_cap: usize` (its capacity). On success the requested
    /// records are written to `out` little-endian and the byte length
    /// returned; otherwise `-errno`.
    ///
    /// Gated by [`crate::CapabilityId::SYSINFO_INTROSPECT`], held only by the
    /// user-space System Information service (`sysinfod`). The kernel primitive
    /// always returns the whole system's state and **never narrows by
    /// principal**: all per-client scoping is enforced by `sysinfod` against
    /// each requester's kernel-attested [`Origin`](crate::Origin). Every field
    /// is validated and the call fails closed (a bad domain, a short buffer,
    /// or an unresolvable target task all deny). For the per-task limits
    /// domain the target task's 128-bit [`ProcId`](crate::ProcId) is supplied
    /// in `out` on entry (a `u64` arg cannot carry it), which the kernel
    /// resolves against the capability table so the answer survives PID reuse.
    pub const SYSINFO_INTROSPECT: Self = Self(62);
    /// Read the character-cell geometry of the text console backing a
    /// standard stream, as the `top` terminal UI needs.
    ///
    /// Arguments: `fd: u32` (a standard descriptor the caller owns —
    /// typically [`crate::STDOUT`]), `out: *mut u8` (user buffer), `out_cap:
    /// usize` (its capacity, at least [`crate::TerminalSize::WIRE_LEN`]). On
    /// success the console's [`TerminalSize`](crate::TerminalSize) is written
    /// little-endian to `out` and its byte length returned; otherwise
    /// `-errno`.
    ///
    /// Unprivileged, like [`Self::CLOCK_GET`] / [`Self::WALL_TIME_GET`]: a
    /// program may always ask how big its own terminal is. The kernel reports
    /// a size **only** for a console whose geometry it actually knows (a
    /// framebuffer text console); for a byte-stream console (a UART) the true
    /// size of the remote terminal is unknowable to the kernel, so the call
    /// fails closed with [`Errno::NotImplemented`] and the client terminal
    /// library applies the conventional 80×24 fallback — the kernel never
    /// fabricates a size. An `fd` that is not an open stream, or a buffer
    /// shorter than the wire length, also fails closed.
    pub const TERMINAL_SIZE: Self = Self(63);
    /// Deliver a control signal to another process (`plans/SPAWN.md` SP7,
    /// `plans/NEW-TASKBAR.md` T11).
    ///
    /// Arguments: `pid: i64` (the target) and `signal: u32` (a
    /// [`crate::Signal`] discriminant). Returns `0`, or `-errno`. The kernel
    /// identifies the sender from its own per-CPU current-task slot (never a
    /// caller-supplied identity) and settles the target rule in precedence
    /// order before anything is delivered:
    ///
    /// 1. a live **child** of the caller — the parent/child relationship is
    ///    the authority, so no capability is required, like [`Self::WAIT`];
    /// 2. else a target whose kernel-attested owner is the caller's own
    ///    principal — a principal already controls its own processes, so
    ///    again no capability is required;
    /// 3. else [`crate::CapabilityId::PROC_CONTROL`], because the target
    ///    belongs to a *different* principal. A caller without it is refused
    ///    with [`Errno::PermissionDenied`].
    ///
    /// A non-positive `pid`, or one naming no live task, fails closed with
    /// [`Errno::NotFound`]; a `signal` value that is not a defined
    /// [`crate::Signal`] fails closed with [`Errno::OutOfRange`]; a build
    /// with no process-signal service wired fails closed with
    /// [`Errno::NotImplemented`] rather than pretending the signal landed.
    ///
    /// Audited per call — delivering a signal is a security-relevant
    /// process-lifecycle decision — and a cross-principal decision (rules 2
    /// and 3, allowed or denied alike) additionally records the caller, the
    /// target, the signal, and which rule decided it.
    pub const SIGNAL: Self = Self(64);
    /// Change the calling process's working directory (`plans/SHELL.md` P2).
    ///
    /// Arguments: `dirfd: u32`, `path: *const u8`, `path_len: usize`, resolved
    /// as [`Self::FS_OPEN`] resolves them, and `flags: u32`
    /// ([`crate::AtFlags`]). Returns `0`, or `-errno`. The target must be a
    /// directory the caller may search; the working directory then holds that
    /// node, not its name, so a rename of it or of any directory above it
    /// moves nothing, and later relative paths resolve from it.
    /// [`crate::AtFlags::EMPTY_PATH`] with an empty path changes to the
    /// directory `dirfd` holds (`fchdir`). [`crate::AtFlags::NO_FOLLOW`] is
    /// [`Errno::OutOfRange`]: a working directory is reached through its links.
    /// A refusal leaves the working directory unchanged. Gated by
    /// [`crate::CapabilityId::FS_ACCESS`].
    pub const FS_CHDIR: Self = Self(65);
    /// Report the calling process's working directory into a caller buffer
    /// (`plans/SHELL.md` P2).
    ///
    /// Arguments: `buf: *mut u8` (user pointer) and `buf_cap: usize` (its
    /// capacity). Returns the number of bytes written — the path that names
    /// the working directory now, however it has been renamed since it was
    /// set, with no trailing slash except the root's — or `-errno`. A working
    /// directory that has been removed answers [`Errno::NotFound`], and one
    /// whose name the caller may no longer read [`Errno::PermissionDenied`]. A
    /// buffer too small to hold the whole path fails closed with
    /// [`Errno::BufferTooSmall`]; the path is never truncated. Reading one's
    /// own working directory grants no authority over any other principal, so
    /// no capability is required and the call is not audited.
    pub const FS_GETCWD: Self = Self(66);
    /// Resolve a typed resource reference (`plans/ALIAS.md`) and open it to a
    /// new descriptor (`plans/SHELL.md` P5).
    ///
    /// Arguments: `reference: *const u8` (user pointer to the textual
    /// resource reference, e.g. `sys:random`), `reference_len: usize` (at most
    /// [`crate::RESOURCE_REF_MAX`]), and the [`crate::OpenFlags`] bits naming
    /// the access requested. Returns a non-negative descriptor number, or
    /// `-errno`.
    ///
    /// The kernel copies the reference in through the validated
    /// `copy_from_user` boundary, parses it with the single shared reference
    /// parser (`lib/resref`) — never a second parser — and resolves it through
    /// the capability-checked namespace resolver. A reference names a *typed
    /// non-filesystem resource* (there is no `/dev`, `/proc`, or `/sys`), so
    /// this is the resource-reference analogue of [`Self::FS_OPEN`]: the
    /// descriptor it returns is read and written with [`Self::FS_READ`] /
    /// [`Self::FS_WRITE`] and released with [`Self::FS_CLOSE`], but its
    /// backing is the resolved resource rather than a filesystem path.
    ///
    /// Authorisation is per namespace and selector and is decided from the
    /// kernel-attested caller identity (never a caller-supplied one), so the
    /// call carries no blanket dispatch capability: an unprivileged resource
    /// (`sys:random`, `sys:null`) needs none, while a privileged namespace is
    /// checked inside the resolver and fails closed. A malformed reference, an
    /// unknown or not-yet-served namespace, or a selector the caller may not
    /// reach fails closed without minting a descriptor. Every resolution is
    /// audited — opening a resource is a security-relevant decision.
    pub const RESOURCE_OPEN: Self = Self(67);
    /// Read the calling task's **own** kernel-attested [`crate::Origin`].
    ///
    /// Arguments: `out: *mut u8` (user buffer) and `out_cap: usize` (its
    /// capacity, at least [`crate::ORIGIN_WIRE_LEN`]). On success the caller's
    /// own [`Origin`](crate::Origin) — trust domain, owning uid/gid, task id,
    /// process-instance [`ProcId`](crate::ProcId), and the non-secret
    /// effective-capability summary — is written little-endian to `out` and
    /// its byte length returned; a buffer shorter than
    /// [`crate::ORIGIN_WIRE_LEN`] fails closed.
    ///
    /// This is the self-directed twin of [`Self::CALL_PEER_ORIGIN`]: where
    /// that lets a server learn the identity of the *peer* it is servicing,
    /// this lets a task learn its *own*. Every field is read from the caller's
    /// own kernel-held task record (never a caller-supplied value), so a task
    /// can neither forge another principal's origin nor inflate its own — the
    /// summary carries the capability *membership* bitmap only, no capability
    /// tokens. Unprivileged: a task may always learn its own identity (like
    /// [`Self::CLOCK_GET`] / [`Self::BOOT_ID_GET`]) and doing so grants no
    /// authority, so no capability is required and the call is not audited.
    pub const SELF_ORIGIN: Self = Self(68);
    /// Administer the user-account and group databases
    /// (`plans/CAPABILITY_USE.md` CU4).
    ///
    /// Arguments: `req: *const u8` + `req_len: usize` — one versioned, typed
    /// [`crate::users_admin::UsersAdminRequest`] record (create / modify /
    /// delete / lock / unlock an account, edit its grants, replace its
    /// stored password record, create / delete a group, or list either
    /// database's non-secret fields) — and `out: *mut u8` + `out_cap: usize`,
    /// the response buffer the list operations fill (mutating operations
    /// write nothing). Returns the response byte length (`0` for a mutating
    /// operation) or a negative [`Errno`].
    ///
    /// Gated on `CAP_USER_ADMIN` at dispatch and audited per call: editing
    /// the account databases is the account-administration authority and is
    /// never ambient. The kernel additionally enforces, inside the handler,
    /// that a grant edit never widens an account beyond the *caller's own*
    /// effective capability set (delegation narrows), that the last active
    /// administrator can be neither deleted nor locked nor stripped of
    /// `CAP_USER_ADMIN` (user management cannot be bricked), and that every
    /// field passes the same fail-closed `users-v1` validation the on-disk
    /// format enforces. A change binds at the *next* spawn or login; running
    /// processes keep the capability record they were derived with. Password
    /// material crosses this boundary only as a ready salted PBKDF2 record
    /// built by the caller, and no operation ever returns stored password
    /// material.
    pub const USERS_ADMIN: Self = Self(69);
    /// Switch a seat's foreground session — retarget which text console an
    /// unowned seat's input drains to (`plans/DISPLAY.md` D3, the
    /// `chvt`/`VT_ACTIVATE` analogue).
    ///
    /// Arguments: `seat_id: u64` (the seat to retarget) and `console: u32`
    /// (the index of the installed
    /// text console that becomes the seat's foreground). Returns `0` or a
    /// negative [`Errno`]: an unknown seat or console index fails closed
    /// with [`Errno::NotFound`] before any state changes, so a typo can
    /// never strand input on a console that does not exist.
    ///
    /// Gated on `CAP_SEAT_ADMIN` at dispatch and audited per call: moving
    /// the foreground redirects every subsequent keystroke of an unowned
    /// seat, the classic console-hijack primitive, so it is the
    /// seat-multiplexing authority's alone — `CAP_DISPLAY` owns one lease
    /// and cannot re-route a seat. A held seat keeps routing to its owner;
    /// the new foreground takes effect when the lease ends.
    pub const SEAT_SWITCH: Self = Self(70);
    /// Forcibly revoke a seat's current lease — evict a wedged or
    /// switched-away owner (`plans/DISPLAY.md` D3, the DRM
    /// `DROP_MASTER`-by-an-administrator analogue).
    ///
    /// Argument: `seat_id: u64` (the seat whose lease is revoked).
    /// Returns `0` or a negative [`Errno`]:
    /// an unknown seat fails closed with [`Errno::NotFound`], and revoking
    /// an unowned seat refuses with [`Errno::SeatNotOwner`] (there is no
    /// lease to revoke) rather than reporting a success that changed
    /// nothing.
    ///
    /// Gated on `CAP_SEAT_ADMIN` at dispatch and audited per call — the
    /// record carries the evicted owner's task id, so every eviction is
    /// attributable. The seat becomes acquirable immediately and its input
    /// returns to the text foreground; the evicted owner's next owner-gated
    /// call (`display_release` / `keyboard_read` / a future present) fails
    /// closed with the distinct [`Errno::SeatRevoked`], so a well-behaved
    /// compositor learns it lost the seat rather than scribbling over the
    /// new foreground.
    pub const SEAT_REVOKE: Self = Self(71);

    /// Grant (or release) the console's controlling (foreground)
    /// ownership — the drain right on its input queue and the target the
    /// line discipline signals on `^C`/`^Z` (`plans/SPAWN.md` SP9,
    /// `plans/DISPLAY.md` D5 — the `tcsetpgrp` analogue, without the
    /// signal races).
    ///
    /// Arguments: `fd: u32` (a readable inherited standard-stream
    /// descriptor of the **caller's own** table — the console it names is
    /// the one whose ownership changes, the same fd-scoped authority
    /// [`Self::STREAM_INPUT_MODE`] uses) and `pid: i64` (a **live child of
    /// the caller** to make the owner, the caller's **own** pid to hold the
    /// terminal itself, or `0` to release). While an owner is recorded,
    /// **only the owner** drains the console's input ([`Self::STREAM_READ`],
    /// re-checked before every byte is taken, so a reader parked before the
    /// terminal changed hands takes nothing after) or changes its line
    /// discipline ([`Self::STREAM_INPUT_MODE`]) — every other task is refused
    /// with [`crate::Errno::NotForeground`]. The cooked-mode line discipline
    /// consumes `^C`/`^Z` and delivers [`crate::Signal::Interrupt`] /
    /// [`crate::Signal::Stop`] to a **job** — an owner the terminal was
    /// handed to — instead of queueing the byte; a process holding its own
    /// terminal (the shell at its prompt) is no job and reads the bytes.
    /// With no owner (or in raw/secret mode) every byte flows to the reader
    /// unchanged. Returns an error code (`Ok(0)` on success).
    ///
    /// Fails closed, with layered, capability-minimal authority: a
    /// non-readable or unbacked `fd` and an unknown console are refused
    /// ([`crate::Errno::NotFound`] / [`crate::Errno::NotImplemented`]); a
    /// non-zero `pid` that is not a live child of the caller is
    /// [`crate::Errno::NotFound`] (the drain right only moves down the
    /// spawn chain — inherited and intersected, never widened); and the
    /// slot transition is owner-checked — a grant is honoured only from an
    /// unowned console, the recorded granter, or the current owner, and a
    /// release only from the granter or the owner, anything else refused
    /// with [`crate::Errno::NotForeground`] so a bystander can neither
    /// take the drain right nor open the console by clearing it. A dead
    /// owner never wedges the console: `exit` releases its ownership and
    /// the read gate clears an owner proven dead (task ids are never
    /// reused).
    pub const CONSOLE_FOREGROUND: Self = Self(72);

    /// Create a pipe: a bounded, kernel-buffered unidirectional byte
    /// stream connecting two descriptors of the **caller's own** open
    /// table (`plans/SPAWN.md` SP10 — the `cmd | cmd` primitive).
    ///
    /// Arguments: `out: *mut u32` (a non-null user pointer the kernel
    /// writes two `u32` descriptors into — the read end first, then the
    /// write end). Both descriptors draw from the same per-process
    /// allocator [`Self::FS_OPEN`] and [`Self::RESOURCE_OPEN`] use, are
    /// read/written through [`Self::FS_READ`] / [`Self::FS_WRITE`] (the
    /// file offset is meaningless for a pipe and ignored), and are closed
    /// through [`Self::FS_CLOSE`]. A read on an empty pipe **parks** the
    /// caller until bytes arrive or every write end is closed (then
    /// end-of-stream, `0`); a write to a full pipe parks until space
    /// frees, and a write with every read end closed fails closed with
    /// [`crate::Errno::BrokenPipe`]. An end is handed to a child by
    /// naming its descriptor in a [`crate::SpawnAttach`] wire
    /// ([`SyscallNumber::SPAWN`]). Unprivileged: a pipe reaches only the
    /// caller's own table and carries no authority of its own —
    /// transferring an end rides the `CAP_PROC_SPAWN`-gated spawn.
    pub const PIPE_CREATE: Self = Self(73);

    /// Set the POSIX permission bits of a file or directory (the
    /// `fchmodat(2)` shape).
    ///
    /// Arguments: `dirfd: u32`, `path: *const u8`, `path_len: usize`, resolved
    /// as [`Self::FS_OPEN`] resolves them, `mode: u32` — the new permission
    /// bits, at most [`crate::FS_MODE_MASK`] (a word carrying any higher bit is
    /// [`crate::Errno::OutOfRange`] at dispatch) — and `flags: u32`
    /// ([`crate::AtFlags`]): [`crate::AtFlags::NO_FOLLOW`] changes a final
    /// link itself, and [`crate::AtFlags::EMPTY_PATH`] with an empty path the
    /// node `dirfd` holds (`fchmod`). Only the node's **owner** may change its
    /// mode — holding a capability does not override ownership — and the
    /// projection must be writable; ownership, ACL, and capability gate are
    /// untouched. Gated on `CAP_FS_ACCESS` like the other path-taking calls.
    pub const FS_SET_MODE: Self = Self(74);

    /// Resolve a published port name to its live IPC endpoint id.
    ///
    /// Arguments: `name: *const u8` (a non-null user pointer to the ASCII
    /// name bytes) and `name_len: usize` (at most
    /// [`crate::PORT_NAME_MAX_LEN`]). The kernel copies the bytes in
    /// through the validated `copy_from_user` boundary, validates them
    /// against the [`crate::PortName`] grammar (fail closed — a byte
    /// sequence that is not a well-formed name is refused before the
    /// registry is consulted), and looks the name up in the kernel's
    /// named-port registry. Returns the bound endpoint id — the value the
    /// caller then passes to [`Self::IPC_SEND`] / [`Self::IPC_RECV`] — or
    /// [`crate::Errno::NotFound`] when no port is currently published
    /// under that name.
    ///
    /// Unprivileged and unaudited, like the other pure observers
    /// ([`Self::CAP_QUERY`], [`Self::CLOCK_GET`]): resolving a name grants
    /// nothing — every send is still capability-checked at the port by
    /// [`Self::IPC_SEND`], and publication itself is a kernel-side,
    /// bind-authority-checked operation. This is how a process reaches a
    /// well-known service port (a desktop input feed, a system service)
    /// without a compiled-in endpoint number.
    pub const PORT_RESOLVE: Self = Self(75);

    /// Map a byte range of an open file into the calling process's own
    /// address space as a demand-paged, read-only private mapping
    /// (the `mmap(2)` shape; see [`crate::memory`]).
    ///
    /// Arguments: `fd: u32` (a descriptor the caller opened for reading,
    /// bound to a filesystem node), `offset: u64` (the file byte offset
    /// the mapping starts at; must be page-aligned), and `len: u64` (the
    /// mapping length in bytes, rounded up to whole pages). Returns the
    /// page-aligned base address of the new region. No page is read or
    /// backed at call time: each page is populated on first access by the
    /// kernel's fault path, reading through the secured VFS under the
    /// **mapping-time** identity (uid + capability snapshot, the same
    /// authority model as the open descriptor itself), so a 20 TB file
    /// costs only the pages actually touched. A page whose first byte
    /// lies at or past end-of-file is not backed: touching it terminates
    /// the faulting process (the `SIGBUS` analogue, fail closed); a page
    /// straddling end-of-file is zero-filled past the end. The mapping is
    /// always read-only and never executable (W^X); it survives a later
    /// `fs_close` of `fd` and an unlink of the file (the region holds the
    /// node and its own authority snapshot). Unprivileged like
    /// [`SyscallNumber::MEM_MAP`] — the region lands only in the caller's
    /// own hardware-isolated space — but the handler requires the
    /// descriptor to be open for reading and `CAP_FS_ACCESS`, the same
    /// gate `fs_read` applies. The page-rounded extent is charged against
    /// the caller's `AddressSpaceBytes` limit.
    pub const FILE_MAP: Self = Self(76);

    /// Release a region previously returned by [`SyscallNumber::FILE_MAP`]
    /// from the calling process's own address space.
    ///
    /// Arguments: `base: u64` (the region's base, exactly as returned by
    /// `file_map`) and `len: u64` (the region's full length in bytes, as
    /// requested at map time). Only the whole region can be released;
    /// a partial or unknown range fails closed with
    /// [`crate::Errno::NotFound`]. Pages never touched were never backed
    /// and cost nothing to release; resident pages are unmapped and their
    /// frames zeroed on free (secret hygiene). Unprivileged, mirroring
    /// [`SyscallNumber::MEM_UNMAP`].
    pub const FILE_UNMAP: Self = Self(77);

    /// Inject one decoded pointer event into the kernel seat registry
    /// (`plans/PI.md` P11 — input follows the surface owner; the pointer
    /// analogue of [`SyscallNumber::KEY_INJECT`]).
    ///
    /// Arguments: `seat: u64` (the seat the event belongs to — the seat
    /// whose pointing device produced it, the boot seat `0` for a directly
    /// attached device; an unknown id fails closed with
    /// [`crate::Errno::NotFound`]), `buf: *const u8` (one
    /// [`crate::input::PointerInput`] record) and `len: usize` (its length,
    /// [`crate::input::PointerInput::WIRE_LEN`]). Returns the number of
    /// bytes consumed, or a negative error code. The pointer-input driver
    /// (virtio-input / USB HID) emits the *device-resolved event* — a
    /// motion, button edge, or scroll step — and the kernel seat registry
    /// decides the destination by who currently holds that seat: while the
    /// desktop (window manager) owns it the whole record is routed to the
    /// seat's pointer channel (drained by [`SyscallNumber::POINTER_READ`]);
    /// while the seat is unowned the record is consumed and discarded —
    /// the text console has no pointer consumer, and dropping at the
    /// arbiter keeps the routing policy out of the device driver exactly
    /// as for key edges. Gated by [`crate::CapabilityId::INPUT_INJECT`]:
    /// feeding the system's input stream is privileged, never ambient. A
    /// malformed record is refused fail-closed.
    pub const POINTER_INJECT: Self = Self(78);

    /// Read one decoded pointer event from a seat's pointer channel
    /// (`plans/PI.md` P11 — pointer input for the desktop; the pointer
    /// analogue of [`SyscallNumber::KEYBOARD_READ`]).
    ///
    /// Arguments: `seat: u64` (the seat whose channel is drained; an
    /// unknown id fails closed with [`crate::Errno::NotFound`]),
    /// `buf: *mut u8` (a buffer of at least
    /// [`crate::input::PointerInput::WIRE_LEN`] bytes) and `len: usize`
    /// (its length). Returns the number of bytes written — one
    /// [`crate::input::PointerInput`] record — or `0` when the channel is
    /// momentarily drained; a buffer too small to hold a record fails
    /// closed with [`crate::Errno::BufferTooSmall`]. The task that owns the
    /// seat (the window manager / desktop session) drains the records the
    /// seat registry routed to it while it held the seat. Gated by
    /// [`crate::CapabilityId::INPUT_READ`] **and** owner-gated against the
    /// seat's live lease: a caller that does not hold the seat is refused
    /// with [`crate::Errno::SeatNotOwner`] (or
    /// [`crate::Errno::SeatRevoked`] after an administrative eviction), so
    /// pointer input is delivered only to whoever currently owns the
    /// surface, and an unattached channel denies rather than leaking to a
    /// device (`plans/DISPLAY.md`).
    pub const POINTER_READ: Self = Self(79);

    /// Attach a filesystem driver to a runtime block source and publish
    /// the volume's root (`plans/DEVICES.md` D3b).
    ///
    /// Arguments: a non-null pointer to an encoded
    /// [`crate::volume::VolumeAttachRequest`] and its length (at most
    /// [`crate::volume::VOLUME_ATTACH_MAX_LEN`]). The request names a
    /// block-service endpoint + shared data window ([`crate::blkio`],
    /// both held as kernel grants by the calling volume manager), the
    /// probed partition extent, the filesystem type, and the catalog name
    /// the root is projected under (`/Storage/<name>`). The kernel
    /// re-validates everything against live state — the endpoint, the
    /// window, the device geometry, the extent bounds, the name — opens
    /// the filesystem read-only or read-write per the device's write
    /// policy, mounts it `noexec` as removable media is, and publishes its
    /// stable identity into
    /// the volume forest so `id::<volume-id>/…` paths resolve. Requires
    /// `CAP_FS_MOUNT`; every attach decision is audited.
    pub const VOLUME_ATTACH: Self = Self(80);

    /// Detach a runtime-attached volume: flush it, retract its mount, and
    /// unpublish its root (`plans/DEVICES.md` D3b).
    ///
    /// Arguments: a non-null pointer to an encoded
    /// [`crate::volume::VolumeDetachRequest`] (the volume's stable
    /// 16-byte identity plus the [`crate::volume::DetachMode`] byte) and its
    /// length (exactly [`crate::volume::VOLUME_DETACH_LEN`]). Only a volume
    /// attached at runtime — through [`SyscallNumber::VOLUME_ATTACH`],
    /// [`SyscallNumber::FSSERVE_ATTACH`] or [`SyscallNumber::IMAGE_ATTACH`] —
    /// can be detached; the boot volumes are permanent and refuse this path.
    /// The volume is flushed first and a plain detach fails closed on a flush
    /// error (or an unavailable, surprise-removed volume) rather than
    /// discarding uncommitted data; a **force** detach (`plans/DEVICES.md`
    /// D4b) retracts the volume anyway, deliberately discarding the retained
    /// set with its own audit event; a **lost** detach forces a volume
    /// recorded lost and is a plain detach of any other. A network or
    /// disk-image volume's owner may detach it, and the user at the seat — the
    /// ordinary account whose login holds the primary seat — may plainly
    /// detach a removable device's volume; any other detach needs
    /// `CAP_FS_MOUNT`, checked by the handler once it knows the volume. A
    /// parser sandbox is refused the call before any of that. Every detach
    /// decision is audited.
    pub const VOLUME_DETACH: Self = Self(81);

    /// Grant the serving task of a call endpoint the right to map a shared
    /// memory region the caller owns (`plans/DISPLAY.md` D7a — the display
    /// client hands its frame buffer to the display service).
    ///
    /// Arguments: the region id a prior [`SyscallNumber::SHM_CREATE`]
    /// returned, the call-endpoint id whose **serving task** receives the
    /// grant, and the [`crate::ShareTerms`] it receives it on. The caller must
    /// itself hold a `Shared` grant for the region on terms that pass those on
    /// (delegation never widens authority), and the endpoint must have a live
    /// server; the recipient
    /// is resolved kernel-side from the endpoint at grant time, never a
    /// caller-supplied (recyclable) PID, so a grant cannot land on a reused
    /// task id. Returns the minted unforgeable grant handle, which the
    /// caller forwards in-band for the recipient's
    /// [`SyscallNumber::SHM_MAP_FROM`] naming the caller — the handle is
    /// owner- and grantor-checked there, so the number is useless to a
    /// bystander. The caller must be allowed to
    /// post to the endpoint, so no bystander can grow its server's grant
    /// table; one that may not, and a region retired by the removal of the
    /// node it was conferred through, are refused with `PermissionDenied`.
    /// Requires `CAP_SHM`; every mint is audited, exactly as `shm_create`.
    pub const SHM_GRANT: Self = Self(82);

    /// Report whether the in-flight caller of a served call endpoint holds
    /// a seat's live lease (`plans/DISPLAY.md` D7a — the display service's
    /// per-present check).
    ///
    /// Arguments: the endpoint id, the ticket of the in-service call
    /// (exactly as [`SyscallNumber::CALL_PEER_ORIGIN`]), then the seat id.
    /// The caller must own the endpoint and hold its receive capability;
    /// the check is valid only between `call_recv` and `call_reply`, so a
    /// server learns seat facts only about a task it is actively
    /// servicing — seat ownership is never enumerable (that listing stays
    /// behind `CAP_SYSINFO_HW`). Returns the live lease's generation
    /// (`>= 1`) when the peer holds the seat, and `0` when it holds none and
    /// the seat is given to it ([`Self::SEAT_GIVE`]), so is its to take; fails
    /// closed with [`crate::Errno::SeatNotOwner`] (neither),
    /// [`crate::Errno::SeatRevoked`] (the peer's lease was
    /// revoked and is unacknowledged), or [`crate::Errno::NotFound`] (no
    /// such seat, endpoint, or in-flight ticket). No capability beyond the
    /// endpoint's own receive gate: the authority is serving the in-flight
    /// call, exactly as `call_peer_origin`. Not audited per call — it is
    /// the per-frame present gate (the kernel-side `PresentGate` is not
    /// audited per check either); the security decision it feeds (a refused
    /// present) is the service's to log.
    pub const CALL_PEER_SEAT: Self = Self(83);

    /// Read one extended attribute of the node an open descriptor holds (the
    /// `fgetxattr(2)` shape). Attributes are reached through descriptors
    /// only: open a link with [`crate::OpenFlags::NO_FOLLOW`] to reach the
    /// link's own.
    ///
    /// Arguments: `fd: u32`, `key: *const u8` + `key_len: usize` (a
    /// `lib/fsmeta`-grammar `namespace.rest` key, `1..=`
    /// [`crate::FS_ATTR_KEY_MAX`] bytes), and `value_out: *mut u8` +
    /// `value_out_len: usize` (the caller's buffer). Returns the number of
    /// value bytes written. Gated on `CAP_FS_ACCESS`; the caller needs read
    /// permission on the node, the `system`/`trusted` namespaces are refused
    /// outright, and a `required_cap` gate on the node is honoured. Fails
    /// closed with [`crate::Errno::NoData`] when the node carries no such
    /// attribute (a value may legitimately be empty, so absence is never an
    /// empty read), [`crate::Errno::BufferTooSmall`] when the value does not
    /// fit (never truncated), and [`crate::Errno::NotSupported`] on a volume
    /// whose format stores no attributes.
    pub const FS_ATTR_GET: Self = Self(84);

    /// Set (insert or replace) one extended attribute of the node an open
    /// descriptor holds (the `fsetxattr(2)` shape).
    ///
    /// Arguments: `fd: u32`, `key`/`key_len` (as [`Self::FS_ATTR_GET`]), and
    /// `value: *const u8` + `value_len: usize` (at most
    /// [`crate::FS_ATTR_VALUE_MAX`] bytes; the value is opaque to the kernel).
    /// The write is one copy-on-write transaction in the driver — fully
    /// applied or not at all. Through a grant that writes it acts as the
    /// grant's identity, so a holder trusted to rewrite the node keeps what it
    /// is; refused through one that does not, and through any other
    /// descriptor it acts as the caller. That identity needs `CAP_FS_ACCESS`,
    /// write permission on the node, a writable projection, a valid
    /// `lib/fsmeta` key in a non-privileged namespace, and the node's
    /// `required_cap` gate.
    /// Refusals include [`crate::Errno::NoSpace`] (the per-inode attribute
    /// bounds) and [`crate::Errno::NotSupported`] (a volume without attribute
    /// storage).
    pub const FS_ATTR_SET: Self = Self(85);

    /// Enumerate the extended-attribute keys of the node an open descriptor
    /// holds, one key per call by index, rather than `flistxattr(2)`'s packed
    /// buffer.
    ///
    /// Arguments: `fd: u32`, `index: u64` (the position to yield), and
    /// `key_out: *mut u8` + `key_out_len: usize`. Returns the key's byte
    /// length (written into `key_out`), or `0` once `index` is past the last
    /// visible attribute — a real key is never empty, so `0` unambiguously
    /// means end-of-list. Keys whose namespace the caller may not read
    /// (`system`/`trusted`) are omitted, never revealed. Gated on
    /// `CAP_FS_ACCESS`; the caller needs read permission on the node.
    /// Iteration order is the driver's stable on-disk order.
    pub const FS_ATTR_LIST: Self = Self(86);

    /// Remove one extended attribute of the node an open descriptor holds
    /// (the `fremovexattr(2)` shape).
    ///
    /// Arguments: `fd: u32` and `key`/`key_len` (as [`Self::FS_ATTR_GET`]).
    /// One copy-on-write transaction, acting as [`Self::FS_ATTR_SET`] does;
    /// that identity needs `CAP_FS_ACCESS`, write permission on the node, a
    /// writable projection, and a non-privileged namespace. Fails closed with [`crate::Errno::NoData`]
    /// when the node carries no such attribute and
    /// [`crate::Errno::NotSupported`] on a volume without attribute storage.
    pub const FS_ATTR_REMOVE: Self = Self(87);

    /// Bind an asynchronous IPC message port owned by the calling task.
    ///
    /// Arguments: `endpoint: u64` (the port id senders will name),
    /// `max_payload: usize`, `capacity: usize` (the payload cap is limited by
    /// the global ABI message ceiling, and the port's worst case — `capacity`
    /// messages of `max_payload` bytes — is charged to the caller's
    /// [`crate::LimitKind::IpcQueueBytes`] limit, a bind past it failing
    /// closed with [`crate::Errno::LimitExceeded`]). The port
    /// accepts [`Self::IPC_SEND`]s from any capable sender — each message
    /// carries its sender's kernel-attested [`crate::Origin`], so the
    /// owner authenticates senders on receive — and is drained only by
    /// its owner through [`Self::IPC_RECV`], parked via a wait-set member
    /// of kind [`crate::WaitSourceKind::Port`]. A reserved well-known
    /// endpoint id binds only for its owner ([`crate::ipc::reserved_owner`];
    /// no port is a seat's) holding `CAP_IPC_BIND_PRIVILEGED`, exactly as
    /// [`Self::CALL_CREATE`] does, so a squatter cannot claim a service
    /// rendezvous, nor one service's privilege another's; an id already
    /// bound fails closed with
    /// [`crate::Errno::AlreadyExists`]. The port is torn down by
    /// [`Self::PORT_UNBIND`] or when its owner exits.
    pub const PORT_BIND: Self = Self(88);

    /// Read the kernel's boot-static machine summary
    /// ([`crate::BootFacts`]): the CPU architecture, the boot CPU's
    /// discovered model name ([`crate::CpuName`]), the number of
    /// processor cores brought under the scheduler, and the installed
    /// physical memory the boot path discovered.
    ///
    /// Arguments: `out` (user pointer) and `out_cap` (its capacity in
    /// bytes). On success the kernel writes the
    /// [`crate::BOOT_FACTS_WIRE_LEN`]-byte encoding and returns the byte
    /// count; a capacity below the wire length fails closed with
    /// [`crate::Errno::BufferTooSmall`]. The facts are minted once at boot
    /// from kernel-attested state and never change; like
    /// [`Self::BOOT_ID_GET`] the value is public machine shape, not live
    /// state, so the call is unprivileged and not audited. Live figures
    /// (memory usage, per-process detail) stay behind the
    /// capability-gated System Information API.
    pub const BOOT_FACTS_GET: Self = Self(89);

    /// Delegate one of the caller's own open descriptors — a filesystem
    /// file, a pipe end or a directory — to another live process as a
    /// one-shot grant
    /// (`plans/CAPABILITY_USE.md` CU6 — the user-mediated file picker's
    /// hand-off).
    ///
    /// Arguments: `fd` (a descriptor of the caller's own open table backed
    /// by a filesystem file opened to read or write, or a pipe end, or by a
    /// directory, whatever it was opened to do, under [`GRANT_SUBTREE`]; a
    /// pty, resource or catalog is refused),
    /// `write_ceiling` (zero for a read-only file and for either end of a
    /// pipe, which has no extent; for a writable file, the most bytes from its
    /// start the recipient may write or extend to, or [`GRANT_EXTENT_INHERIT`]
    /// to pass on the caller's own reach; for a directory, zero to let the
    /// recipient change nothing beneath it, else the bound on each file it
    /// writes there), the recipient's [`crate::ProcId`] (taken from a
    /// kernel-attested source such as `call_peer_origin`), and flags
    /// ([`GRANT_FILE_ONLY`], [`GRANT_SUBTREE`], never both). For a file the
    /// kernel freezes the *caller's* identity and effective capability set
    /// with the descriptor's node and access, and for a directory the
    /// caller's identity with no capability but `CAP_FS_ACCESS`; a pipe end
    /// is handed on as itself, and holds its side open until it is redeemed
    /// or let go. The recipient is minted an unforgeable handle that resolves
    /// only when presented by the recipient itself ([`Self::FD_REDEEM`]).
    ///
    /// A descriptor that is itself a redeemed delegation is passed on as it
    /// was captured, under its original grantor's identity, and its ceiling
    /// can only shrink: the new one is the lesser of the two, so a relay can
    /// never widen what it was handed. Delegation never widens authority:
    /// the redeemed descriptor's every operation is re-authorised against the
    /// node as the frozen identity, so the owner's chmod revokes it.
    pub const FD_GRANT: Self = Self(90);

    /// Redeem a [`Self::FD_GRANT`] handle minted to the calling task,
    /// installing the delegated file, directory or pipe end into the caller's
    /// own open table.
    ///
    /// Arguments: `handle` (the grant handle received in-band). The
    /// redemption is **one-shot**: the grant record is consumed only when
    /// the descriptor allocation succeeds, so a refusal at the caller's
    /// `open-files` limit leaves the grant intact for a retry and a redeemed
    /// handle can never be redeemed twice. A handle minted to another task resolves to nothing
    /// (`NotFound`), indistinguishable from a handle that never existed.
    /// The call is unprivileged: receiving user-mediated, already-checked
    /// authority is the point of the delegation, and every later operation
    /// on a delegated file is still VFS-checked under the grantor's captured
    /// identity.
    pub const FD_REDEEM: Self = Self(91);
    /// Mark the calling process's entire anonymous memory — current and
    /// future — as pinned: ineligible for the compressed `ramzip` tier and
    /// any future lower swap tier (`plans/STRESSTEST.md` ST2, the API
    /// behind `plans/SWAPSWAPSWAP.md` section 5's pinned class).
    ///
    /// No arguments. Returns an error code (`Ok(0)` on success; already
    /// pinned is success — the process is in the requested state). Gated by
    /// [`crate::CapabilityId::MEM_PIN`] and audited per call: exempting
    /// memory from pressure management system-wide is a
    /// denial-of-service lever against every other tenant. Bounded by the
    /// caller's effective [`crate::LimitKind::PinnedMemoryBytes`] soft
    /// bound: a pin whose anonymous bytes already exceed the bound fails
    /// closed with [`crate::Errno::OutOfRange`], and while pinned the same
    /// bound caps further anonymous growth (`mem_map`, demand-grown
    /// stack). Pinning is process-scoped state: it is not inherited across
    /// [`SyscallNumber::SPAWN`] (a child starts unpinned) and is cleared
    /// on exit. It grants no residency promise beyond "never enters a swap
    /// tier": pages are still faulted lazily, zero-on-free and encryption
    /// guarantees are unchanged, and the process stays killable.
    pub const MEM_PIN: Self = Self(92);
    /// Clear the calling process's [`SyscallNumber::MEM_PIN`] mark,
    /// restoring its anonymous memory's eligibility for the compressed
    /// tier (`plans/STRESSTEST.md` ST2).
    ///
    /// No arguments. Returns an error code (`Ok(0)` on success; already
    /// unpinned is success). Requires no capability — releasing the
    /// caller's own exemption narrows its footprint and grants nothing
    /// (the `mem_unmap` posture) — but is audited per call like
    /// [`SyscallNumber::MEM_PIN`], so the audit trail carries both edges
    /// of every pin window.
    pub const MEM_UNPIN: Self = Self(93);

    /// Operate on the calling process's own **signal intake** — the
    /// fail-closed signal-observation opt-in (`plans/STRESSTEST.md` ST3).
    ///
    /// Arguments: `op` (a [`crate::SignalIntakeOp`] discriminant; an unknown
    /// value fails closed with [`Errno::OutOfRange`]). Returns a
    /// value-or-negative-errno `u64`: `Enable`/`Disable` return `0`, `Take`
    /// returns the drained signal's wire discriminant
    /// ([`crate::Signal::as_u32`]).
    ///
    /// With the intake enabled, a termination-request signal
    /// ([`crate::Signal::Interrupt`] or [`crate::Signal::Terminate`])
    /// delivered to the process — by a parent's [`Self::SIGNAL`] or by the
    /// console line discipline's foreground `^C` — is recorded as one
    /// pending observable event instead of terminating it. The pending
    /// event is waitable through a wait-set member of kind
    /// [`crate::WaitSourceKind::Signal`] and drained with
    /// [`crate::SignalIntakeOp::Take`], so the observer stays event-driven
    /// (never a poll loop). The signals stay honest: [`crate::Signal::Kill`]
    /// is never observable or maskable, `Stop`/`Continue` stay
    /// scheduler-side, and a **second** termination-request signal arriving
    /// while one is pending undrained escalates to the default terminate
    /// path — an opted-in process that stops draining stays killable with a
    /// plain `^C ^C`, no capability, no privileged override.
    ///
    /// Own-process disposition needs no capability (the same tier as
    /// [`Self::STREAM_INPUT_MODE`]); every call is audited like
    /// [`Self::SIGNAL`] itself, so the trail carries the opt-in, the
    /// opt-out, and each observed delivery's drain. The opt-in is
    /// process-scoped state: never inherited across [`Self::SPAWN`] and
    /// cleared on exit.
    pub const SIGNAL_INTAKE: Self = Self(94);

    /// Set the calling task's **scheduling class** — enter or leave the
    /// strict-priority real-time band (`plans/USB.md`; `SchedClass`).
    ///
    /// Argument: `realtime` (`u32` boolean — non-zero requests the
    /// strict-priority real-time scheduling class, zero requests the fair
    /// time-shared class; the `SchedClass` type lives in `kernel/sched/api`).
    /// Returns an error code
    /// (`Ok(0)` on success). Self-only: a task can set only *its own* class,
    /// so there is no target-task argument and no way to reclass another
    /// principal (no ambient authority).
    ///
    /// Gated by [`crate::CapabilityId::SCHED_REALTIME`]: a real-time task is
    /// dispatched ahead of every time-shared task on its CPU and is never
    /// preempted by one, so a CPU-bound workload cannot delay it — the
    /// guarantee an interrupt-serving driver needs (the microkernel
    /// threaded-IRQ / `SCHED_FIFO` analogue). The whole syscall carries the
    /// gate, in both directions: a task's scheduling class is per-task state
    /// and the capability is static (a signed manifest request intersected
    /// with the user's grants), so only a capability holder is ever
    /// real-time and only a holder ever needs to leave the class — gating
    /// both directions denies nothing a legitimate caller could do while
    /// keeping the privileged direction (entering) firmly closed to everyone
    /// else (fail closed; no ambient authority). The change governs the
    /// task's next enqueue onward; the usual caller elevates itself once at
    /// start-up, then blocks on its device IRQ, so every subsequent wake is
    /// strict-priority. Every call is audited: entering or leaving strict
    /// priority is a security-relevant scheduling decision, and the volume
    /// is low (once per driver start), so the record cannot drown the log.
    pub const SCHED_SET_REALTIME: Self = Self(95);

    /// Set the owning user and/or group of a file or directory (the
    /// `fchownat(2)` shape).
    ///
    /// Arguments: `dirfd: u32`, `path: *const u8`, `path_len: usize`, resolved
    /// as [`Self::FS_OPEN`] resolves them, `uid: u32` and `gid: u32` — the new
    /// owning user and group, either of which may be
    /// [`crate::FS_OWNER_UNCHANGED`] to leave that field — and `flags: u32`
    /// ([`crate::AtFlags`]): [`crate::AtFlags::NO_FOLLOW`] changes a final
    /// link itself, and [`crate::AtFlags::EMPTY_PATH`] with an empty path the
    /// node `dirfd` holds (`fchown`). A call leaving both fields unchanged is a
    /// well-formed no-op.
    ///
    /// Reassigning the **uid**, or setting a **gid** the caller is not a
    /// member of, is the privileged [`crate::CapabilityId::FS_CHOWN`]
    /// operation and is refused without it. Absent that capability, only the
    /// node's **owner** may change the group, and only to a group the caller
    /// already belongs to. The projection must be writable. Any successful
    /// ownership change **clears the setuid and setgid bits**, so a reassigned
    /// file can never become a setuid-to-someone-else escalation. Gated on
    /// `CAP_FS_ACCESS` at dispatch; a refused change leaves the node untouched.
    pub const FS_SET_OWNER: Self = Self(96);

    /// Create a pseudo-terminal (PTY): one kernel object joining a
    /// **master** end (held by a terminal emulator) and a **slave** end
    /// (wired as a child's fd 0/1/2), whose slave carries the same
    /// console-class line discipline a hardware-console-backed shell gets
    /// (`plans/PTY.md`). This is the primitive the graphical terminal hosts
    /// its shell over, in place of two raw pipes with no discipline.
    ///
    /// Arguments: `out: *mut u32` (a non-null user pointer the kernel
    /// writes two `u32` descriptors into — the master end first, then the
    /// slave end), and `rows: u32` / `cols: u32`, the pty's initial
    /// character-cell geometry (the emulator's own `COLS`×`ROWS`). Each
    /// dimension must be non-zero and fit a `u16`; a zero or oversized
    /// dimension fails closed with [`crate::Errno::OutOfRange`] before any
    /// state is touched.
    ///
    /// Both descriptors draw from the same per-process allocator
    /// [`Self::FS_OPEN`] and [`Self::PIPE_CREATE`] use, are read/written
    /// through [`Self::FS_READ`] / [`Self::FS_WRITE`] (the file offset is
    /// meaningless and ignored), and are closed through [`Self::FS_CLOSE`].
    /// A **master write** is the terminal's keystrokes fed through the input
    /// discipline (cooked-mode local echo onto the master's read side,
    /// `^C`/`^Z` delivered as [`crate::Signal::Interrupt`] /
    /// [`crate::Signal::Stop`] to the slave's foreground job); a **master
    /// read** drains the slave's (cooked) program output; a **slave read**
    /// drains the input; a **slave write** is cooked (`ONLCR`) onto the
    /// output. A read on an empty ring **parks** the caller until bytes
    /// arrive or every peer end is closed (then end-of-stream, `0`); a
    /// write to a full ring parks until space frees, and a write with every
    /// peer end closed fails closed with [`crate::Errno::BrokenPipe`].
    ///
    /// The slave is a *tty*: [`Self::STREAM_INPUT_MODE`],
    /// [`Self::TERMINAL_SIZE`], and [`Self::CONSOLE_FOREGROUND`] all
    /// recognise a slave descriptor and route to the pty's own discipline,
    /// exactly as they do for a console-backed stream. An end is handed to a
    /// child by naming its descriptor in a [`crate::SpawnAttach`] wire
    /// ([`SyscallNumber::SPAWN`]). Unprivileged, like [`Self::PIPE_CREATE`]:
    /// a pty reaches only the caller's own table and carries no authority of
    /// its own — transferring the slave rides the `CAP_PROC_SPAWN`-gated
    /// spawn.
    pub const PTY_CREATE: Self = Self(97);

    /// Set a pseudo-terminal's character-cell geometry from its **master**
    /// end — the graphical terminal's window-resize path (`plans/PTY.md`).
    ///
    /// A pty is created ([`Self::PTY_CREATE`]) with a fixed initial
    /// `rows`×`cols`; when the user drag-resizes the terminal window the
    /// emulator recomputes the new character grid and calls this to update
    /// the shared [`crate::TerminalSize`] both ends observe, so the shell's
    /// prompt sizing ([`Self::TERMINAL_SIZE`]) and any full-screen program
    /// track the real window. It is the tty `TIOCSWINSZ` analogue.
    ///
    /// Arguments: `fd: u32` (a pty **master** descriptor of the caller —
    /// anything else fails closed with [`crate::Errno::NotFound`], never
    /// leaking which case occurred), and `rows: u32` / `cols: u32`, the new
    /// geometry. Each dimension must be non-zero and fit a `u16`; a zero or
    /// oversized dimension fails closed with [`crate::Errno::OutOfRange`]
    /// before any state is touched. Unprivileged, exactly like
    /// [`Self::PTY_CREATE`]: it reaches only the caller's own pty and carries
    /// no authority of its own.
    pub const PTY_SET_SIZE: Self = Self(98);

    /// Post a request to a call endpoint **without blocking**, arming a
    /// per-request deadline, and receive the opaque ticket correlating its
    /// reply (`plans/FIX-IO.md` IO1 — the asynchronous half of
    /// [`SyscallNumber::IPC_CALL`]).
    ///
    /// [`SyscallNumber::IPC_CALL`] bundles post + park + reap with no
    /// deadline, so one wedged callee parks the caller forever and a caller
    /// can drive only one device at a time. This splits the post out: it
    /// enqueues the request, wakes the bound server, arms a one-shot deadline,
    /// and returns immediately so the caller can multiplex many outstanding
    /// requests (one per device) on a wait-set
    /// ([`crate::WaitSourceKind::CallReply`]) and reap each with
    /// [`SyscallNumber::CALL_REAP`].
    ///
    /// Arguments: `endpoint: u64` — the call-endpoint id; `request: *const u8`
    /// and `request_len: usize` — the request payload; `ticket_out: *mut u64`
    /// — receives the minted ticket; `deadline_ns: u64` — the relative
    /// timeout after which the reap reports [`crate::Errno::TimedOut`], or
    /// [`NO_TIMEOUT_NS`](crate::NO_TIMEOUT_NS) for a request answered only by
    /// its server or by the endpoint's end.
    /// Returns `0`, or `-errno`.
    ///
    /// The same capability, per-endpoint grant, and size checks as
    /// [`SyscallNumber::IPC_CALL`] are enforced kernel-side before anything is
    /// posted (no new authority; the endpoint re-checks its send capability).
    /// A closed or unknown endpoint, a missing capability, or an over-capacity
    /// endpoint each fail closed. A build with no call-endpoint registry
    /// wired fails closed with [`crate::Errno::NotImplemented`].
    pub const CALL_POST: Self = Self(99);

    /// Reap the reply to a request posted with [`SyscallNumber::CALL_POST`],
    /// **without blocking** (`plans/FIX-IO.md` IO1).
    ///
    /// Arguments: `endpoint: u64` — the call-endpoint id; `ticket: u64` — the
    /// ticket [`SyscallNumber::CALL_POST`] minted; `reply: *mut u8` and
    /// `reply_cap: usize` — the buffer the reply is copied into. Returns the
    /// number of reply bytes written (`>= 0`), or `-errno`.
    ///
    /// Non-blocking: returns [`crate::Errno::WouldBlock`] while the reply is
    /// still pending, [`crate::Errno::TimedOut`] once the ticket's deadline
    /// has elapsed (the kernel retires the ticket and best-effort cancels the
    /// in-flight request — a wedged device thus fails closed deterministically
    /// rather than parking the caller forever), [`crate::Errno::BrokenPipe`]
    /// once the endpoint has ended, whatever the ticket, and
    /// [`crate::Errno::NotFound`] for a withdrawn ticket or one that is not
    /// this caller's (no existence oracle — a foreign ticket is
    /// indistinguishable from an unknown one). A reply larger than `reply_cap`
    /// fails closed with [`crate::Errno::BufferTooSmall`]. The caller parks on
    /// a [`crate::WaitSourceKind::CallReply`] wait-set member between reaps, or
    /// awaits the one call with [`SyscallNumber::CALL_AWAIT`]; the reap itself
    /// never blocks.
    pub const CALL_REAP: Self = Self(100);

    /// Withdraw one outstanding request posted with
    /// [`SyscallNumber::CALL_POST`], freeing the endpoint slot deterministically
    /// (`plans/FIX-IO.md` IO1).
    ///
    /// Arguments: `endpoint: u64` — the call-endpoint id; `ticket: u64` — the
    /// ticket to withdraw. Returns `0` if a call the caller posted was
    /// cancelled, else `-errno`.
    ///
    /// A per-ticket form of the task-exit call scrub: a consumer abandoning a
    /// wedged transfer cancels it so the slot is not held until the endpoint
    /// tears down. Only the ticket's own poster may cancel it; a foreign,
    /// unknown, or already-completed ticket fails closed with
    /// [`crate::Errno::NotFound`] (no existence oracle).
    pub const CALL_CANCEL: Self = Self(101);

    /// Publish the recovery health of the fault domain the calling driver
    /// *owns* — its own interior hardware-tree node — into the live tree
    /// (`plans/FIX-IO.md` IO4, cross-process fault-domain propagation).
    ///
    /// A bus/hub/controller driver that owns an interior node beneath which a
    /// group of devices hang turns a controller-wide blip (an HC reset, a hub
    /// mid-reset) into *one* fault-domain event: it records the node's
    /// [`crate::blkio::FaultDomainState`] here and the tree generation is
    /// bumped; the leaf drivers beneath read it on their recovery path, so
    /// the subtree sees one coherent recovery episode rather than N spurious
    /// child removals. This is a
    /// **distinct** signal from the surprise-removal hotplug path
    /// ([`SyscallNumber::HW_REMOVE_NODE`]): the node stays present, only its
    /// health changes, so a merely-recovering subtree is never torn down.
    ///
    /// Argument: `health: u64` — the [`crate::blkio::FaultDomainState::as_u8`]
    /// discriminant of the new health (`0` Healthy, `1` Recovering, `2`
    /// Offline). Any other value fails closed with [`Errno::OutOfRange`].
    /// Returns `0`, or `-errno`.
    ///
    /// The kernel resolves the *caller's own* matched node from its task id
    /// (never a caller-supplied node id), so a driver can only ever set the
    /// health of the interior node it was autoloaded for — no ambient
    /// authority, no forging another driver's health. It shares the
    /// [`crate::CapabilityId::HW_EMIT`] grant with the emit/remove hotplug
    /// path (a driver that may reshape its own subtree may report its own
    /// health) and is audited per call (low-volume, security-relevant). A
    /// caller with no loaded node, or a build with no hardware-tree store
    /// wired, fails closed ([`Errno::PermissionDenied`] /
    /// [`Errno::NotImplemented`]).
    pub const HW_NODE_HEALTH: Self = Self(102);

    /// Report the hardware-tree node id the calling driver was autoloaded for
    /// — the driver's own place in the discovered topology
    /// (`plans/FIX-IO.md` IO4, leaf-side fault-domain attribution).
    ///
    /// A user-space driver receives its device-resource grants at spawn, but
    /// not its node's *identity*, so it cannot locate itself in the hardware
    /// tree ([`SyscallNumber::HW_TREE_READ`]) to resolve its fault-domain
    /// ancestors. This returns that identity: the id of the node the driver
    /// bound to, so a leaf block driver can read the published
    /// [`crate::blkio::FaultDomainState`] of its parent bus/hub/controller
    /// chain ([`crate::hwtree::ancestor_imposed_status`]) and attribute a
    /// controller-wide blip to the fault domain rather than to the disk.
    ///
    /// Takes no argument. Returns the caller's own node id (a non-negative
    /// [`crate::hwtree::HwNode`] id) on success, or `-errno`.
    ///
    /// The kernel resolves the node from the caller's task id (never a
    /// caller-supplied id), so a driver only ever learns its *own* identity —
    /// no ambient authority and no window onto the global tree. It is the
    /// unprivileged self-identity baseline (like reading one's own pid or
    /// growing one's own address space with [`SyscallNumber::MEM_MAP`]): it
    /// needs no capability and is not audited. A caller with no matched node
    /// (not an autoloaded driver) fails closed with [`Errno::NotFound`].
    pub const HW_SELF_NODE: Self = Self(103);

    /// Change a process's time-shared scheduling service level
    /// ([`crate::SchedPriority`]) — the Switchboard's "lower priority"
    /// recovery action (`plans/NEW-TASKBAR.md` T12).
    ///
    /// Arguments: `pid` (`i64`, the whole register, the target process) and
    /// `priority` (a [`crate::SchedPriority`] wire discriminant; `0` and
    /// unknown values fail closed with [`Errno::OutOfRange`]).
    ///
    /// The target rule mirrors [`SyscallNumber::SIGNAL`]: the caller may
    /// act on its **own child**, else a process of its **own principal**,
    /// else it needs [`crate::CapabilityId::PROC_CONTROL`] — so the
    /// dispatcher cannot gate the call with one capability and the handler
    /// decides per target. **Raising** the level (toward
    /// [`crate::SchedPriority::High`]) additionally requires
    /// `CAP_PROC_CONTROL` regardless of the target rule, so no user can
    /// weight their own work above other principals' fair share; lowering
    /// and re-stating the current level follow the plain target rule.
    /// Cross-principal outcomes and every raise attempt are audited.
    ///
    /// The level is the process's: every thread runs at it, and a thread
    /// created later joins at it. A process holding a seat's display runs in
    /// the `High` band for as long as it does, and at this level again once
    /// it does not.
    pub const SCHED_SET_PRIORITY: Self = Self(104);

    /// End the machine's power state: flush every mounted volume, then
    /// power the platform off or reset it (`plans/NEW-TASKBAR.md` T13).
    ///
    /// Argument: `action` (a [`crate::PowerAction`] wire discriminant; `0`
    /// and unknown values fail closed with [`Errno::OutOfRange`]).
    ///
    /// Gated flat on [`crate::CapabilityId::SYSTEM_POWER`] — unlike
    /// [`Self::SIGNAL`] there is no per-target tier to decide, because the
    /// target is the whole machine — and audited on every call, allowed or
    /// refused. The handler flushes **every** mounted volume before it asks
    /// the platform to stop (where [`Self::FS_SYNC`] flushes only the one
    /// filesystem behind a caller's handle), so a shutdown never abandons
    /// buffered writes.
    ///
    /// On success the platform stops and the call never returns. It returns
    /// only when the machine is still running: [`Errno::NotSupported`] when
    /// the port has no primitive for the requested transition, or the
    /// flush's own error when a device fault means the volumes are not
    /// durable — in both cases the caller reports the refusal rather than
    /// assuming the machine went down.
    pub const SYSTEM_POWER: Self = Self(105);

    /// Grant the serving task of one call endpoint the right to *call*
    /// another call endpoint the caller already holds — the endpoint half of
    /// grant delegation, and the exact sibling of [`Self::SHM_GRANT`]
    /// (`plans/FIX-IO.md` `IO6b`).
    ///
    /// A grant-restricted endpoint is reachable only by a task holding the
    /// per-endpoint [`crate::HwResource::endpoint`] grant, which until now
    /// could be acquired only by creating the endpoint or inheriting it from
    /// a matched hardware node at spawn. A process that must drive several
    /// devices as one — a RAID array composing its member disks — could
    /// therefore never be assembled, because no task can hold client
    /// authority over endpoints belonging to several matched nodes. This
    /// completes the delegation primitive rather than widening authority.
    ///
    /// Arguments: `endpoint` (the endpoint id the caller already holds a
    /// grant for) and `recipient` (the endpoint whose **live serving task**
    /// receives the delegated grant — never a caller-supplied, recyclable
    /// PID). Returns the minted grant handle, which the caller forwards
    /// in-band to the recipient; the handle resolves only when presented by
    /// the recipient task itself, so the number is useless to a bystander.
    ///
    /// Narrowing-only and fail closed: the caller's *own* grant is checked
    /// before any endpoint state is read, so a task can delegate only an
    /// endpoint it may already call. A grant the caller does not hold and an
    /// unknown recipient endpoint are the same [`Errno::NotFound`] with
    /// nothing minted, so the reply confirms nothing about foreign
    /// endpoints, and a caller that may not post to the recipient is
    /// [`Errno::PermissionDenied`]. Gated on [`crate::CapabilityId::IPC_ENDPOINT`] — the
    /// capability the endpoint resource itself declares, exactly as
    /// [`Self::SHM_GRANT`] is gated on the shared-region resource's
    /// `CAP_SHM` — and audited on every mint.
    pub const CALL_GRANT: Self = Self(106);

    /// Read the operator's one-boot login choice
    /// ([`crate::BootSession`]), as made in the pre-boot Supervisor with
    /// `continue text` / `continue gui`.
    ///
    /// No arguments. Returns the [`crate::BootSession`] discriminant; a
    /// boot the operator never diverted reports
    /// [`crate::BootSession::Unset`] and the stored `os.loginType` default
    /// decides. Recorded once by the boot path and immutable thereafter,
    /// so — like [`Self::BOOT_FACTS_GET`] — the value is public boot state
    /// rather than live state: it grants no authority, names no account,
    /// and reveals no secret, hence unprivileged and not audited.
    pub const BOOT_SESSION_GET: Self = Self(107);

    /// Discard everything a finished session left on the terminal behind one
    /// of the calling process's inherited streams, so none of it reaches
    /// whoever uses that terminal next.
    ///
    /// The session boundary of a shared terminal: a text login runs one
    /// user's session and then prompts the next on the same console, and
    /// neither the output the session left on the screen — including the
    /// screen it was *not* showing, which no erase sequence can reach — nor
    /// the keystrokes it typed ahead but never read are the next user's to
    /// see. A retained framebuffer console blanks both cell grids, rewrites
    /// every pixel, and drops a partly received escape sequence; a
    /// byte-stream console asks the remote emulator to clear its display and
    /// its saved scrollback; a pseudo-terminal drops both of its rings. Every
    /// backing also discards pending input and returns the read line
    /// discipline to the interactive cooked default.
    ///
    /// `args[0]` is one of the caller's own inherited stream descriptors
    /// naming the terminal (a pty slave of the caller resolves to that pty).
    /// Requires **both** halves' authority —
    /// [`crate::CapabilityId::CONSOLE_WRITE`]
    /// (checked by the dispatcher) and [`crate::CapabilityId::CONSOLE_READ`]
    /// (checked by the handler before any state is touched), because the
    /// purge destroys retained output *and* discards queued input — and, like
    /// every other terminal-control call, admits only the terminal's
    /// controlling owner. Audited: it is a security-relevant discard of one
    /// principal's data at a session boundary. Returns `0`.
    pub const TERMINAL_PURGE: Self = Self(108);

    /// Create a second thread of execution inside the calling process's own
    /// address space, returning its thread id (`plans/THREADS.md` T3b).
    ///
    /// Arguments: `entry: *const ()` — the U-mode entry address the new thread
    /// starts at, which must lie in an executable mapping of the caller's own
    /// space; `arg: u64` — the value placed in the first-argument register
    /// there; `stack_len: usize` — the thread's user-stack size, or
    /// [`crate::THREAD_STACK_DEFAULT`] for the caller's effective
    /// `stack-bytes` bound; `tls_base: u64` — the thread's initial thread
    /// pointer (`TPIDR_EL0` / `tp` / `IA32_FS_BASE`), `0` for none;
    /// `clear_on_exit: *mut u32` — a word in the caller's own space the kernel
    /// zeroes and futex-wakes when this thread dies, `0` for none. Returns the
    /// new thread id, or `-errno`.
    ///
    /// The kernel reserves the thread's stack — **and the unbacked guard page
    /// below it** — out of the process's own anonymous window, so a stack
    /// overrun faults deterministically, two threads can never share a stack,
    /// and the whole region is released when the thread dies (`plans/THREADS.md`
    /// decision 5a). The reservation is charged against the caller's
    /// `stack-bytes` bound and the new thread against its `threads` bound, both
    /// fail-closed.
    ///
    /// Unprivileged: a thread runs in the caller's *own* hardware-isolated
    /// address space under the caller's own single capability record, so it
    /// grants no authority over anything else — the same reasoning that makes
    /// [`Self::MEM_MAP`] unprivileged. Audited: a new schedulable principal is
    /// a lifecycle event, exactly as [`Self::SPAWN`] is.
    pub const THREAD_CREATE: Self = Self(109);

    /// End the calling thread without ending its siblings
    /// (`plans/THREADS.md` T3b).
    ///
    /// No arguments and no return: the thread's `clear_on_exit` word (if it
    /// named one) is zeroed and futex-woken, its stack and per-thread kernel
    /// state are released, and it is reaped. The **last** thread of a process
    /// to end is a process exit — the process's status is `0`, exactly as
    /// falling off the end of `main` gives.
    ///
    /// Ending oneself needs no capability. Audited for the same reason
    /// [`Self::EXIT`] is.
    pub const THREAD_EXIT: Self = Self(110);

    /// Block until the 32-bit word at `uaddr` is changed and woken, unless it
    /// no longer holds `expected` (`plans/THREADS.md` decision 5).
    ///
    /// Arguments: `uaddr: *const u32` — a naturally aligned word in the
    /// caller's own address space; `expected: u32` — the value the caller
    /// observed before deciding to block; `timeout_ns: u64` — a relative
    /// timeout, or [`NO_TIMEOUT_NS`](crate::NO_TIMEOUT_NS) for none. Returns `0` when woken by
    /// [`Self::FUTEX_WAKE`], or `-errno`: [`crate::Errno::WouldBlock`] when the
    /// word does not hold `expected` (the caller re-tests and retries — this is
    /// the lost-wake-up race closing, not a failure),
    /// [`crate::Errno::TimedOut`] when the timeout elapses, and
    /// [`crate::Errno::Interrupted`] when the thread is being terminated.
    ///
    /// This is the one generic blocking primitive userland builds a mutex,
    /// condition variable, and thread join over, so an *uncontended* lock is
    /// pure user-space atomics and never enters the kernel at all. The wait key
    /// is `(process, uaddr)`: address spaces are per-process and isolated, so a
    /// key is unforgeable and names nothing outside the caller. Unprivileged
    /// and unaudited — a hot, self-scoped blocking primitive that decides no
    /// security question.
    pub const FUTEX_WAIT: Self = Self(111);

    /// Wake up to `count` threads of the calling process blocked in
    /// [`Self::FUTEX_WAIT`] on `uaddr`, returning how many were woken.
    ///
    /// Arguments: `uaddr: *const u32` — the same word the waiters named;
    /// `count: u32` — the maximum number of waiters to release
    /// ([`u32::MAX`] for "all of them"). Returns the number woken, or
    /// `-errno`.
    ///
    /// Waiters are released oldest-first, so repeated contention cannot move an
    /// older waiter behind newer arrivals and a `count` of 1 is a genuine
    /// wake-one rather than a thundering herd. Waking nobody is success
    /// (`0`): by the register-before-retest discipline a waiter that is not yet
    /// parked re-tests the word itself. Unprivileged and unaudited, as
    /// [`Self::FUTEX_WAIT`].
    pub const FUTEX_WAKE: Self = Self(112);

    /// Create a symbolic link.
    ///
    /// Arguments: `target: *const u8`, `target_len: usize` — the path to
    /// store, verbatim and unresolved; `dirfd: u32`, `link: *const u8`,
    /// `link_len: usize` — where the new link is created, resolved as
    /// [`Self::FS_OPEN`] resolves a path. Returns `0` or `-errno`.
    ///
    /// The target is *data*, not a path the kernel walks: it is bounded by
    /// [`crate::fs::FS_SYMLINK_MAX`] and stored as given, so a link may
    /// legitimately dangle and creating one grants no authority over
    /// whatever it names. Authority is decided where it always is — at the
    /// **use** of a path, per component, under the caller's attested
    /// identity — so this call checks only the caller's right to create a
    /// name in the link's own parent directory.
    ///
    /// Requires `CAP_FS_ACCESS` and is audited: it adds a name that changes
    /// how later resolutions behave.
    pub const FS_SYMLINK: Self = Self(113);

    /// Read a symbolic link's stored target.
    ///
    /// Arguments: `dirfd: u32`, `path: *const u8`, `path_len: usize` — the
    /// link itself, resolved as [`Self::FS_OPEN`] resolves a path;
    /// `out: *mut u8`, `out_len: usize` — where the target is written.
    /// Returns the target's length in bytes, or `-errno`.
    ///
    /// The **final** component is never followed — that is the whole point
    /// of the call — while earlier components resolve normally. The target
    /// is returned exactly as stored, with no terminator and no
    /// normalisation, and [`crate::Errno::OutOfRange`] answers a path whose
    /// final component is not a link, so a caller can never mistake a
    /// regular file's contents for a target. An `out` too small to hold the
    /// whole target fails closed with [`crate::Errno::BufferTooSmall`]
    /// rather than returning a truncated path that would resolve somewhere
    /// else.
    ///
    /// Requires `CAP_FS_ACCESS`. A pure read, unaudited like
    /// [`Self::FS_STAT`].
    pub const FS_READLINK: Self = Self(114);

    /// Add a second directory entry naming an existing node — a hard link.
    ///
    /// Arguments: `existing: *const u8` and `new: *const u8`, each the address
    /// of a [`crate::PathAt`] naming one end as [`Self::FS_OPEN`] resolves a
    /// path — the node that gains a name, and the new name — and `flags: u32`,
    /// a [`crate::LinkFlags`] word. Returns `0`, or `-errno`.
    ///
    /// With an empty `flags` **neither final component is followed** — POSIX
    /// `link()`: the inode that gains a name is the one the caller spelled, so
    /// a symbolic link planted on the way cannot redirect the new name onto an
    /// object the caller never asked for.
    /// [`LinkFlags::FOLLOW`](crate::LinkFlags::FOLLOW) is the
    /// `linkat(AT_SYMLINK_FOLLOW)` posture `ln -L` asks for, resolving the
    /// existing name's final link. The **new** name is never followed under
    /// either: it is a name being created, and a create never replaces an
    /// existing name.
    ///
    /// The new name is authorised as an ordinary create in **its own**
    /// parent, and grants no authority the caller did not already hold over
    /// the node — the existing name is resolved under the caller's attested
    /// identity like any other path.
    ///
    /// Refusals that are about the operation rather than the caller:
    /// [`crate::Errno::IsADirectory`] for a directory (the tree must stay a
    /// tree), [`crate::Errno::CrossVolume`] when the two names do not resolve
    /// through one projection (a second directory entry for one inode cannot
    /// span two backings), [`crate::Errno::TooManyLinks`] when the
    /// format's per-inode name count would overflow, and
    /// [`crate::Errno::NotSupported`] on a format with no such object.
    ///
    /// Requires `CAP_FS_ACCESS`. Audited like [`Self::FS_SYMLINK`]: it
    /// changes what a later resolution reaches.
    pub const FS_LINK: Self = Self(115);

    /// Canonicalise a path: resolve every symbolic link and every `..` and
    /// report the one absolute path that names the result.
    ///
    /// Arguments: `dirfd: u32`, `path: *const u8`, `path_len: usize` — the
    /// path to canonicalise, resolved as [`Self::FS_OPEN`] resolves a path, a
    /// relative one from where `dirfd`'s directory stands now however it has
    /// been renamed; `out: *mut u8`, `out_len: usize` — where the canonical
    /// path is written; `mode: u32` — a [`crate::RealpathMode`] value deciding
    /// how much of the path must exist. Returns the canonical path's length in
    /// bytes, or `-errno`.
    ///
    /// This is the kernel's **one** canonicalisation, and the reason a tool
    /// must not write its own: `..` is applied to the nodes the walk really
    /// traversed rather than to the text (so `/a/link/../b` reaches what
    /// `link` names, never `/a/b`), every link hop is charged against the
    /// same fail-closed budget that answers a cycle with
    /// [`crate::Errno::LinkLoop`], search permission is required on every
    /// directory the resolution passes through, and a link cannot resolve
    /// outside what its mount projects. A userland copy that disagreed by
    /// one of those rules would print a path the kernel resolves elsewhere.
    ///
    /// The answer contains no `.`, no `..`, and no symbolic link, and is
    /// written without a terminator. An `out` too small for the whole path
    /// fails closed with [`crate::Errno::BufferTooSmall`] rather than
    /// returning a prefix that names a different node.
    ///
    /// Requires `CAP_FS_ACCESS`. A pure read, unaudited like
    /// [`Self::FS_READLINK`].
    pub const FS_REALPATH: Self = Self(116);

    /// Read one value from a granted legacy I/O port
    /// (`plans/TIMESYNC.md` TS-3).
    ///
    /// Arguments: `handle: u64` — an unforgeable, kernel-issued
    /// device-resource grant handle the driver received for the matched
    /// hardware-tree node it binds (a
    /// [`crate::hwtree::HwResourceKind::Port`] range); `port: u64` — the
    /// port to read; and `width: u64` — a [`crate::PortWidth`] discriminant
    /// (1, 2, or 4 bytes). The kernel resolves the handle **against the
    /// calling task** (rejecting forgery exactly as
    /// [`SyscallNumber::MMIO_MAP`] does), confirms it names a port range,
    /// decodes the width, and confirms `port .. port + width` lies wholly
    /// inside the granted range before issuing anything — a wider access
    /// than the grant covers would reach a neighbouring device's registers.
    ///
    /// Unbounded port I/O is privilege escalation: the ports a machine
    /// exposes include the interrupt controller, the DMA controller, and
    /// the reset line, so a driver reaches exactly the range its matched
    /// node requested and nothing else (no ambient authority). Gated by
    /// [`crate::CapabilityId::MMIO_MAP`], the same authority the node's
    /// port resource already requires. An unknown or non-owned handle, a
    /// grant of the wrong kind, an unrepresentable width, an access
    /// escaping the granted range, or a platform with no I/O port space
    /// fails closed.
    ///
    /// Returns the value read, zero-extended, or (by the shared register
    /// convention) a negated errno.
    pub const PORT_READ: Self = Self(117);

    /// Write one value to a granted legacy I/O port
    /// (`plans/TIMESYNC.md` TS-3).
    ///
    /// Arguments are [`Self::PORT_READ`]'s plus `value: u64`, of which only
    /// the width's own bits reach the bus. Every check
    /// [`Self::PORT_READ`] makes applies identically — the grant is
    /// resolved against the calling task, the kind confirmed, the width
    /// decoded, and the access bounded inside the granted range — before a
    /// single `out` is issued.
    ///
    /// It IS audited per call, unlike the read: a write to a legacy port
    /// changes device state a later reader cannot reconstruct, and a driver
    /// issues few of them.
    pub const PORT_WRITE: Self = Self(118);

    /// Declare the calling thread's interactive frame budget, in
    /// nanoseconds (`plans/FIX-STALLTRACE.md`).
    ///
    /// The single argument is `budget_ns: u64`, clamped by
    /// [`crate::latency::clamp_budget_ns`];
    /// [`crate::latency::BUDGET_DISARM`] disarms the watch. The kernel then
    /// opens a span each time this thread returns from an event wait and
    /// closes it at the next one, and reports an overrun with the blocking
    /// syscall, the time lost, and a load-relative user backtrace.
    ///
    /// It grants nothing, changes no scheduling decision, and reaches no
    /// other thread, so it requires no capability — a thread describes only
    /// its own responsiveness obligation.
    ///
    /// Returns the budget actually armed, which is `0` on an image that
    /// compiles the diagnostics out. That is an answer rather than an
    /// error: a surface reads back what it got and carries on, never
    /// branching on the image it runs in.
    pub const LATENCY_WATCH: Self = Self(119);

    /// Take or release an advisory byte-range lock on the file behind an
    /// open descriptor (`plans/FILELOCK.md`).
    ///
    /// Arguments are `(fd: u32, mode: u32, flags: u32, start: u64, len: u64,
    /// timeout_ns: u64)`: a [`crate::LockMode`], [`crate::LockFlags`], the
    /// [`crate::LockRange`] spelling (`len` of [`crate::LOCK_LEN_TO_END`]
    /// runs to the end of the file), and a deadline
    /// ([`crate::NO_TIMEOUT_NS`] to wait indefinitely).
    ///
    /// The lock belongs to the descriptor's **open file description**, so
    /// duplicated and spawn-inherited descriptors share it while a second
    /// `fs_open` of the same file is a distinct owner that conflicts. It is
    /// released explicitly, when the last descriptor on the description
    /// closes, or when the process exits.
    ///
    /// Requires the same `CAP_FS_ACCESS` the descriptor's own open needed,
    /// and the descriptor's own access: a shared lock needs read access, an
    /// exclusive one write access. The lock is on the node the descriptor is
    /// bound to, so a rename moves nothing; a granted descriptor takes none
    /// ([`Errno::NotSupported`]).
    ///
    /// Returns `0`, or `-errno`: [`Errno::WouldBlock`] for a
    /// [`crate::LockFlags::NONBLOCK`] request that would have waited,
    /// [`Errno::Deadlock`] when waiting would close a cycle of waiters,
    /// [`Errno::TimedOut`] when the deadline passed first,
    /// [`Errno::Interrupted`] when a signal unwound the wait, and
    /// [`Errno::LimitExceeded`] at the process's `file-locks` bound.
    pub const FS_LOCK: Self = Self(120);

    /// Report the first advisory lock that would block a given request on
    /// the file behind an open descriptor (`plans/FILELOCK.md`).
    ///
    /// Arguments are `(fd: u32, mode: u32, start: u64, len: u64, out:
    /// UserPtr, out_cap: Len)`, and the answer is a
    /// [`crate::LockConflict`] naming the holder's mode, range, and pid.
    ///
    /// Returns the bytes written — `0` when the request would be granted, so
    /// "nothing in the way" is an answer rather than an error — or `-errno`.
    /// A conflict report is a snapshot: nothing reserves the range, and only
    /// [`Self::FS_LOCK`] can acquire it.
    pub const FS_LOCK_QUERY: Self = Self(121);

    /// Take the machine's CPU frequency mechanism role, declaring the
    /// operating range this driver can deliver.
    ///
    /// The single argument is a [`crate::cpufreq::CpuFreqLimits`] `UserPtr`.
    /// Returns an opaque handle naming the binding, or `-errno`:
    /// [`Errno::PermissionDenied`] without `CAP_CPUFREQ`,
    /// [`Errno::OutOfRange`] for a range no governor could pick from, and
    /// [`Errno::AlreadyExists`] when a live mechanism is already bound — the
    /// machine has one clock policy, and two drivers fighting over it would
    /// be worse than none. The binding is released when the holding task
    /// exits, so a replaced driver needs no explicit unbind.
    pub const CPUFREQ_BIND: Self = Self(122);

    /// Block until the governor's performance target moves, then report it.
    ///
    /// Arguments are `(handle: Handle, last_seq: u64, out: UserPtr)`; `out`
    /// receives a [`crate::cpufreq::CpuFreqTarget`]. The call returns as soon
    /// as the published sequence differs from `last_seq`, so a driver that
    /// passes `0` on its first call is answered at once and one that was busy
    /// applying a rate observes only the newest target.
    ///
    /// Returns `Ok(0)` with `out` written, or `-errno`:
    /// [`Errno::NotFound`] when the handle is not this task's live binding,
    /// and [`Errno::Interrupted`] when a signal unwound the wait. There is no
    /// timeout: the kernel wakes the waiter both on a demand change and at the
    /// point its own decay would next move the target, so the wait is bounded
    /// without the caller pacing it.
    pub const CPUFREQ_WAIT: Self = Self(123);

    /// Read a system notice topic's current payload
    /// (`plans/NOTICE.md`).
    ///
    /// Arguments are `(topic: u32, buf: UserPtr, len: usize)`; `topic` is a
    /// [`crate::notice::NoticeTopic`] wire value and `buf` receives exactly
    /// that topic's [`payload_len`](crate::notice::NoticeTopic::payload_len).
    /// Returns the byte count written, or `-errno`:
    /// [`Errno::OutOfRange`] for an unknown topic and
    /// [`Errno::LengthOutOfRange`] for a buffer too small to hold the payload
    /// — a short read is refused rather than answered with a truncated value.
    ///
    /// Unprivileged and non-blocking: every topic carries a machine-wide fact
    /// no principal owns, and a woken subscriber must be able to converge
    /// without an IPC round trip on the loop that owes the user a frame.
    pub const NOTICE_READ: Self = Self(124);

    /// Publish a system notice topic's current value
    /// (`plans/NOTICE.md`).
    ///
    /// Arguments are `(topic: u32, payload: UserPtr, len: usize)`. The
    /// payload must be exactly the topic's
    /// [`payload_len`](crate::notice::NoticeTopic::payload_len) and must
    /// decode, so a subscriber never reads a shape it would refuse.
    /// Publishing the value already in force moves no generation and wakes
    /// nobody.
    ///
    /// Authority is per topic and fail-closed, with no capability of its own:
    /// [`Desktop`](crate::notice::NoticeTopic::Desktop) admits only the holder
    /// of a seat's live display lease — the one principal that owns what is on
    /// screen — and every kernel-owned topic refuses a userland publish
    /// outright. Returns `Ok(0)`, or `-errno`: [`Errno::OutOfRange`] for an
    /// unknown topic, [`Errno::LengthOutOfRange`] for a wrong-length payload,
    /// [`Errno::PermissionDenied`] for a caller without the topic's authority,
    /// and whatever the payload's own decode refuses.
    pub const NOTICE_PUBLISH: Self = Self(125);

    /// Declare the calling driver's device quiesced, releasing the DMA memory
    /// earlier drivers of the same hardware-tree node left in quarantine
    /// (`plans/OPEN-DEFECTS.md` D167).
    ///
    /// A driver that exits holding [`SyscallNumber::DMA_ALLOC`] carves does
    /// not return them to the allocator, because its device may still master
    /// them; they are held against its node until a later instance for the
    /// node calls this once its device can no longer reach them — after a
    /// reset, for most devices. A carve an earlier instance leaves after the
    /// call is freed as it arrives. Memory the caller itself carved is never
    /// released by its own call. The kernel admits at most one driver per
    /// node, from admission until its last thread is down, so no earlier
    /// instance can still be programming the device.
    ///
    /// No arguments. Returns the bytes freed now, or `-errno`:
    /// [`Errno::NotFound`] for a caller that was not loaded for a node, and
    /// [`Errno::NotImplemented`] where no quarantine is wired. Gated by
    /// [`crate::CapabilityId::MEM_DMA`].
    pub const DMA_QUIESCED: Self = Self(126);

    /// Create a shared region a DMA master may reach (`plans/SOUND.md`
    /// SND5b): zeroed memory carved under a DMA grant's addressing constraint
    /// — one physically contiguous block for an untranslated device, its
    /// pages mapped end to end into its domain for a translated one — and
    /// mapped alike in every process that maps it: coherent, so no mapping can
    /// hold a line the device never sees, or through the caches, each then
    /// seeing what the other wrote once it is settled
    /// ([`SyscallNumber::SHM_SYNC`]).
    ///
    /// Arguments: the handle of the caller's `Dma` grant, or of a context
    /// [`SyscallNumber::DMA_CONTEXT_CREATE`] made from it, which carves into
    /// that context, the byte length,
    /// the address bits its device drives (as [`SyscallNumber::DMA_ALLOC`]'s
    /// `reach`), what the device may do to the region
    /// ([`crate::driver::DmaAccess`]), how the processes that map it cache it
    /// ([`crate::driver::DmaCaching`]), then the user pointer the region id and
    /// the region's device address — translated through the grant's bus window —
    /// are written to, a `u64` each. Returns the base virtual address of the
    /// caller's mapping, or `-errno`:
    /// [`Errno::NotFound`] for a handle the caller does not hold, which is
    /// what a grant revoked by its node's removal answers, or a context whose
    /// grant it no longer holds,
    /// [`Errno::OutOfRange`] for a grant that is neither `Dma` nor a context,
    /// a reach of no bits or more than 64, an access or a caching there is not, a
    /// length past its extent, a block the device could not reach, or an
    /// address-space limit that cannot hold the first domain of a unit inside
    /// the device,
    /// [`Errno::NotSupported`] for a context of a device no unit translates,
    /// or a read-only region for one, since nothing would hold it to that, and
    /// for a device that snoops no cache on a machine that cannot clean its own,
    /// [`Errno::PermissionDenied`] for a caller not loaded for a node or
    /// lacking `CAP_SHM`, and [`Errno::DeviceOffline`] for a node that left the
    /// tree while its grant was still being revoked. The region reserves room in the caller's node quarantine
    /// (`plans/OPEN-DEFECTS.md` D167). The caller's own unmap is its word that
    /// its device is done with the region, as [`SyscallNumber::DMA_FREE`] is
    /// for a carve; should the caller end still mapping it, its frames go to
    /// the quarantine when the last mapping goes, because the device may still
    /// be mastering them. Gated by [`crate::CapabilityId::MEM_DMA`]; audited.
    pub const SHM_CREATE_DMA: Self = Self(127);

    /// Grant the in-service caller of an endpoint the caller owns the right
    /// to map a shared region the caller holds — the reply-side counterpart
    /// of [`SyscallNumber::SHM_GRANT`], which reaches only an endpoint's
    /// server.
    ///
    /// Arguments: the region id, the endpoint id, then the ticket of the call
    /// being served (as [`SyscallNumber::CALL_PEER_ORIGIN`]). The caller must
    /// hold a `Shared` grant for the region and must own the endpoint with its
    /// receive capability; the recipient is the task the kernel recorded as
    /// posting that call, never a caller-supplied id, and a recipient that has
    /// already ended receives nothing. Returns the minted grant handle, which
    /// the caller forwards in its reply; it resolves only for the recipient's
    /// [`SyscallNumber::SHM_MAP_FROM`] naming the caller.
    /// Fails closed with [`Errno::NotFound`] (no such region held, endpoint,
    /// in-service ticket, or live recipient) or
    /// [`Errno::PermissionDenied`] (not the endpoint's server, or a region
    /// retired by its node's removal). Gated by [`crate::CapabilityId::SHM`];
    /// audited.
    pub const SHM_GRANT_PEER: Self = Self(128);

    /// Report whether the in-service caller of an endpoint the caller owns
    /// holds a grant covering a quoted resource — the grant counterpart of
    /// [`SyscallNumber::CALL_PEER_SEAT`].
    ///
    /// Arguments: the endpoint id, the ticket of the call being served, then
    /// a user pointer to one wire-encoded
    /// [`crate::hwtree::HwResource`]. The caller must own the endpoint and
    /// hold its receive capability, so a server learns this only about a task
    /// it is actively serving. Returns `0` when one of the peer's grants
    /// covers the resource, or `-errno`: [`Errno::PermissionDenied`] when
    /// none does or the caller is not the endpoint's server,
    /// [`Errno::NotFound`] for an unknown endpoint or ticket, and the record's
    /// own decode error. No capability beyond the endpoint's receive gate;
    /// not audited — the decision it feeds is the server's to log.
    pub const CALL_PEER_HOLDS: Self = Self(129);

    /// Watch, stop watching, or take the exit of a process *instance*
    /// (`plans/ZEROCONF.md` Z4; [`crate::PeerWatchOp`]).
    ///
    /// Arguments: the op, then a pointer to and the length of one 16-byte
    /// [`crate::ProcId`] — read for `Watch` and `Unwatch`, written for
    /// `Take`. Returns `Ok(0)`, or `-errno`: [`Errno::NotFound`] for an
    /// instance with no live process (or not watched),
    /// [`Errno::WouldBlock`] for a `Take` with nothing waiting,
    /// [`Errno::BufferTooSmall`] for a length short of an identity, and
    /// [`Errno::OutOfMemory`] when the registry cannot grow.
    ///
    /// Ungated: an instance id is unforgeable and learnt only from an attested
    /// `Origin`, and a watch reveals only when a process the caller already
    /// knows has gone.
    pub const PEER_WATCH: Self = Self(130);

    /// Read the hardware-tree node the in-service caller of an endpoint the
    /// caller owns was admitted for — the node counterpart of
    /// [`SyscallNumber::CALL_PEER_ORIGIN`], so a server can require that a
    /// request comes from the driver of a particular kind of device.
    ///
    /// Arguments: the endpoint id, the ticket of the call being served, then a
    /// user pointer to and the length of a buffer for one wire-encoded
    /// [`crate::HwNode`]. The caller must own the endpoint and hold its
    /// receive capability. The peer is resolved by its process instance, never
    /// its reusable pid, so a poster that has exited names nothing. Returns the
    /// record's length, or `-errno`: [`Errno::PermissionDenied`] when the
    /// caller is not the endpoint's server, [`Errno::BufferTooSmall`] for a
    /// buffer short of one record, and [`Errno::NotFound`] for an unknown
    /// endpoint or ticket, a peer that is not a driver loaded for a node, or a
    /// node that has left the tree. No capability beyond the endpoint's
    /// receive gate; not audited — the decision it feeds is the server's to
    /// log.
    pub const CALL_PEER_NODE: Self = Self(131);

    /// Redeem a [`Self::FD_GRANT`] handle minted to the calling task, **only
    /// if** the process instance the caller names minted it.
    ///
    /// Arguments: `handle`, then a user pointer to and the length of the
    /// expected grantor's 16-byte attested `ProcId`. What a deputy redeems
    /// with: a service redeeming a handle another process named to it binds
    /// the redemption to that process, so a caller cannot have the service
    /// consume a delegation someone else minted to it. A handle the named
    /// instance did not mint answers [`Errno::NotFound`], exactly like one
    /// that does not exist, and stays pending for its own grantor.
    /// Otherwise as [`Self::FD_REDEEM`]: one-shot, ungated, audited.
    pub const FD_REDEEM_FROM: Self = Self(132);

    /// Map a shared-memory region another process delegated the calling task
    /// ([`Self::SHM_GRANT`], [`Self::SHM_GRANT_PEER`]), **only if** the
    /// process instance the caller names delegated it.
    ///
    /// Arguments: `handle`, a user pointer to and the length of the expected
    /// grantor's 16-byte attested `ProcId`, `most`, then the `len_out` pointer
    /// [`Self::SHM_MAP`] writes the region's byte length to. What a server
    /// maps a region a client named with: every client's delegations land in
    /// the server's one grant table, so the handle alone cannot say whose
    /// region it is, and binding the map to the client a request came from
    /// keeps one client from naming another's. A handle the named instance did
    /// not delegate answers [`Errno::NotFound`], exactly like one that does not
    /// exist. A region spanning more pages than `most` bytes answers
    /// [`Errno::LengthOutOfRange`] before anything is mapped, so a client
    /// cannot have the server map, and pin, more than the request needs.
    /// Otherwise as [`Self::SHM_MAP`]: gated by [`crate::CapabilityId::SHM`]
    /// and audited.
    pub const SHM_MAP_FROM: Self = Self(133);

    /// Inject one touch frame into a seat (`plans/POINTING.md`; the touch
    /// analogue of [`SyscallNumber::POINTER_INJECT`]).
    ///
    /// Arguments: `seat: u64` (the seat the touch surface belongs to; an
    /// unknown id fails closed with [`crate::Errno::NotFound`]),
    /// `buf: *const u8` (one [`crate::touch::TouchFrame`] record) and
    /// `len: usize` (its length, [`crate::touch::TouchFrame::WIRE_LEN`]).
    /// Returns the bytes consumed, or a negative error code. The kernel
    /// validates the frame, stamps it with the injecting task and the
    /// monotonic instant it arrived — over whatever the driver wrote — and
    /// queues it on the seat's touch channel while the desktop holds the
    /// seat, the oldest frame dropped when the channel is full; while the
    /// seat is unowned the frame is consumed and discarded. Gated by
    /// [`crate::CapabilityId::INPUT_INJECT`]. A malformed frame is refused
    /// fail-closed.
    pub const TOUCH_INJECT: Self = Self(134);

    /// Read one touch frame from a seat's touch channel (`plans/POINTING.md`;
    /// the touch analogue of [`SyscallNumber::POINTER_READ`]).
    ///
    /// Arguments: `seat: u64`, `buf: *mut u8` (at least
    /// [`crate::touch::TouchFrame::WIRE_LEN`] bytes) and `len: usize`.
    /// Returns the bytes written — one [`crate::touch::TouchFrame`] — or `0`
    /// when the channel is momentarily drained; a buffer too small for a
    /// frame fails closed with [`crate::Errno::BufferTooSmall`]. Gated by
    /// [`crate::CapabilityId::INPUT_READ`] **and** owner-gated against the
    /// seat's live lease, exactly as [`SyscallNumber::POINTER_READ`]: a
    /// touchscreen's contacts can spell what was typed on an on-screen
    /// keyboard, so they reach only the seat's owner.
    pub const TOUCH_READ: Self = Self(135);

    /// Arm a change watch on an open directory descriptor
    /// (`docs/src/filesystem/watch.md`).
    ///
    /// Arguments: `fd: u32` — a directory the caller opened itself, under
    /// the same authority `fs_readdir` needs — and `latency_ns: u64`, the
    /// least interval between two reports of its
    /// [`crate::WaitSourceKind::DirWatch`] member (`0` reports every change
    /// at once; at most [`crate::fs::DIR_WATCH_LATENCY_MAX_NS`]). Returns `0`.
    /// [`crate::Errno::AlreadyExists`] for a descriptor already armed,
    /// [`crate::Errno::LimitExceeded`] past the caller's
    /// [`crate::LimitKind::DirWatches`] bound. Gated by
    /// [`crate::CapabilityId::FS_ACCESS`].
    pub const FS_WATCH: Self = Self(136);

    /// Drain the changes an armed directory watch has recorded
    /// (`docs/src/filesystem/watch.md`).
    ///
    /// Arguments: `fd: u32`, `buf: *mut u8` and `len: usize` (at least
    /// [`crate::fs::DirChangeBatch::MIN_BUFFER`]). Returns the bytes written:
    /// one [`crate::fs::DirChangeBatch`] whose records are what `fs_readdir`
    /// reports for each changed name now. Gated by
    /// [`crate::CapabilityId::FS_ACCESS`].
    pub const FS_WATCH_READ: Self = Self(137);

    /// Admit one sender to a port the caller owns: the process instance
    /// serving a call endpoint the caller names. From then on the port
    /// refuses an [`Self::IPC_SEND`] from any other instance with
    /// [`crate::Errno::PermissionDenied`], so a port whose id another
    /// process can work out cannot be filled by it to starve the sender it
    /// serves. Naming the sender by the endpoint it serves lets the kernel
    /// attest who that is, where an identity passed in would be the caller's
    /// word.
    ///
    /// Arguments: `port: u64` (a port the caller bound through
    /// [`Self::PORT_BIND`]) and `server: u64` (a bound call endpoint, whose
    /// serving instance is admitted as it is now). A later call replaces the
    /// admitted sender; messages already queued stay. An unbound port or
    /// endpoint is [`crate::Errno::NotFound`], and a port another process
    /// owns [`crate::Errno::PermissionDenied`]. Ungated: the caller narrows
    /// only its own port.
    pub const PORT_ADMIT: Self = Self(138);

    /// Whether the caller holds the controlling (foreground) ownership of
    /// the terminal `fd` names (`plans/DISPLAY.md` D5) — the `tcgetpgrp`
    /// question, answered for the caller alone.
    ///
    /// Arguments: `fd: u32`, one of the caller's own inherited standard
    /// streams naming a console, or a pty slave of the caller. Returns `1`
    /// when the caller owns the terminal, `0` when it is unowned or another
    /// task owns it, or `-errno`: [`crate::Errno::NotFound`] for a
    /// descriptor naming no terminal, [`crate::Errno::NotImplemented`] for
    /// an unknown console. A program that draws on its terminal only while
    /// it is in the foreground asks this once, then learns of every change
    /// through a [`crate::WaitSourceKind::Foreground`] member rather than by
    /// asking again. Requires [`crate::CapabilityId::CONSOLE_READ`], the
    /// authority every other terminal control names; not audited, because
    /// it reads the caller's own standing and changes nothing.
    pub const FOREGROUND_HELD: Self = Self(139);

    /// Mark the calling driver's own node settled (`plans/SOUND.md` SND22):
    /// every child its device presented when it came up has been published,
    /// so whatever it publishes next arrived on a running machine.
    ///
    /// Takes no arguments. Returns `0`, or `-errno`. The kernel resolves the
    /// caller's own matched node from its task id, so a driver settles only
    /// the node it was loaded for. It shares the
    /// [`crate::CapabilityId::HW_EMIT`] grant with the publish path: only a
    /// driver that may publish children has a settling of its own to
    /// announce, and the kernel settles every other driver's node as it
    /// loads it. A caller with no loaded node, or a build with no
    /// hardware-tree store wired, fails closed
    /// ([`Errno::PermissionDenied`] / [`Errno::NotImplemented`]).
    pub const HW_NODE_SETTLE: Self = Self(140);

    /// Host the kernel's framebuffer console on the caller's display.
    ///
    /// Arguments: `handle`, the caller's `Dma` grant the memory is carved
    /// under; `width: u32`, `height: u32`, the mode the display shows the
    /// console at; `reach: u32`, the address bits the device drives; then
    /// `(buf, len)`, into which one
    /// [`crate::driver::display::HostedConsole`] is written. Returns the bytes
    /// written, or `-errno`. Only the driver of a node discovery marked
    /// [`crate::HwProperty::ConsoleHost`] is answered
    /// ([`Errno::PermissionDenied`] otherwise), and it holds
    /// [`crate::CapabilityId::MEM_DMA`], since its device reads the console.
    ///
    /// The kernel paints the console into zeroed, physically contiguous memory
    /// below the node's DMA reach, mapped into its translation domain where it
    /// has one, and answers where the device reaches it; from then on the rows
    /// it paints are owed to the caller ([`Self::CONSOLE_DAMAGE`],
    /// [`crate::WaitSourceKind::ConsoleDamage`]). A console the firmware lit a screen
    /// for moves only once the boot has handed it on, so the engine's mode set
    /// never lands under a prompt; the call waits until then. Another call at
    /// the same mode answers the same memory, mapped for the caller's own
    /// instance; another mode is [`Errno::Busy`] until the memory is
    /// relinquished ([`Self::CONSOLE_RELINQUISH`]). No console to host
    /// ([`Errno::NotFound`]), a mode no glyph fits
    /// ([`Errno::LengthOutOfRange`]), memory the device cannot reach
    /// ([`Errno::OutOfRange`]) and none to be had ([`Errno::OutOfMemory`])
    /// leave the console where it was.
    pub const CONSOLE_ADOPT: Self = Self(141);

    /// Close a wait-set the caller created with [`Self::WAITSET_CREATE`],
    /// releasing its members and returning what the set and its members were
    /// charged against the caller's limits.
    ///
    /// Arguments: `set: u64`, the set's handle. Returns `0`, or `-errno`:
    /// [`crate::Errno::NotFound`] for a handle naming no set of the caller.
    /// A wait another of the caller's threads has under way on the set ends
    /// at its next event or deadline, as an `epoll_wait` on a descriptor
    /// closed under it does. Ungated and not audited, like the create it
    /// undoes.
    pub const WAITSET_CLOSE: Self = Self(142);

    /// Tear down a port the caller bound with [`Self::PORT_BIND`], discarding
    /// any messages still queued and returning what it was charged against
    /// the caller's [`crate::LimitKind::IpcQueueBytes`] limit.
    ///
    /// Arguments: `endpoint: u64`, the port's id. Returns `0`, or `-errno`:
    /// [`crate::Errno::NotFound`] for an id naming no port, and
    /// [`crate::Errno::PermissionDenied`] for a port another process owns. A
    /// sender parked for room in the port is woken to find it gone, and the
    /// id is free to bind again. Ungated — the caller unbinds only its own
    /// port — and audited like the bind it undoes.
    pub const PORT_UNBIND: Self = Self(143);

    /// Report whether the in-service caller of an endpoint the caller serves
    /// owns a port — the port counterpart of [`Self::CALL_PEER_SEAT`], asked
    /// before a server agrees to post into a port its caller names.
    ///
    /// Arguments: the endpoint id, the ticket of the call being served, then
    /// the port id. The caller must own the endpoint and hold its receive
    /// capability, so a server learns this only about a task it is actively
    /// serving. Returns `0` when the peer owns the port, or `-errno`:
    /// [`crate::Errno::PermissionDenied`] when it does not — an unbound port
    /// and another process's answer alike, so the reply tells no one which
    /// ports exist — or the caller is not the endpoint's server, and
    /// [`crate::Errno::NotFound`] for an unknown endpoint or ticket or a peer
    /// that has ended. No capability beyond the endpoint's receive gate; not
    /// audited — the decision it feeds is the server's to log.
    pub const CALL_PEER_PORT: Self = Self(144);

    /// Mark the calling driver's own node a key source: its device's key
    /// presses now reach the seat, so a key pressed from here on arrives.
    ///
    /// Takes no arguments. Returns `0`, or `-errno`. The kernel resolves the
    /// caller's own matched node from its task id, so a driver marks only the
    /// node it was loaded for, and it forgets the mark as that driver ends.
    /// Requires [`crate::CapabilityId::INPUT_INJECT`], the grant the key
    /// presses are delivered under. A caller with no loaded node, or a build
    /// with no hardware-tree store wired, fails closed
    /// ([`Errno::PermissionDenied`] / [`Errno::NotImplemented`]). Not
    /// audited: it changes no authority.
    pub const HW_NODE_KEY_SOURCE: Self = Self(145);

    /// Tell another live process, one-shot, where one of the caller's own
    /// filesystem descriptors points — and nothing more.
    ///
    /// Arguments: `fd` (a descriptor of the caller's own table naming a file
    /// or folder; what is told is the path it was opened as, which a later
    /// rename can leave stale), then a user pointer to and the length of the
    /// recipient's
    /// attested 16-byte [`crate::ProcId`]. Returns the minted handle, which
    /// the caller forwards in-band and only the recipient can present, to
    /// [`Self::FD_REDEEM_LOCATION`]; or `-errno`: [`Errno::NotFound`] for a
    /// descriptor the caller does not hold or a recipient no live process
    /// is, [`Errno::OutOfRange`] for a pipe, pty or resource, which is
    /// stored nowhere, [`Errno::BufferTooSmall`] for a short identity, and
    /// [`Errno::LimitExceeded`] past [`crate::FD_GRANT_PENDING_MAX`] pending
    /// to that recipient, which it shares with delegations.
    ///
    /// A location opens nothing, and its path is told only to a recipient
    /// that may name paths itself, so a program holding no filesystem
    /// capability — an editor handed one document — can ask the desktop to
    /// show the user where its file is without learning the path or passing
    /// the file on. Ungated for that reason, and not audited: the
    /// redemption is where anything is disclosed.
    pub const FD_GRANT_LOCATION: Self = Self(146);

    /// Read the absolute path a [`Self::FD_GRANT_LOCATION`] handle minted to
    /// the calling task tells, **only if** the process instance the caller
    /// names minted it.
    ///
    /// Arguments: `handle`, a user pointer to and the length of the expected
    /// grantor's attested `ProcId`, then the buffer the path is written to
    /// and its capacity. Returns the path's length, or `-errno`:
    /// [`Errno::NotFound`] for a handle that instance did not mint to the
    /// caller, as for a handle that never existed, [`Errno::OutOfRange`] for
    /// a delegated file or pipe end rather than a location, and
    /// [`Errno::BufferTooSmall`] for a buffer shorter than the path — each
    /// leaving the location pending — or [`Errno::PermissionDenied`] when the
    /// descriptor reaches its file as another user than the caller, since a
    /// path is told only to a principal that could have named it; that
    /// location can never be read, so it is consumed, as is one told into a
    /// buffer the caller cannot be written through. Requires
    /// [`crate::CapabilityId::FS_ACCESS`], the authority to name a path at
    /// all, and audited as the disclosure.
    pub const FD_REDEEM_LOCATION: Self = Self(147);

    /// Take the rows the hosted console painted since the last take.
    ///
    /// Arguments: `(buf, len)`, into which one
    /// [`crate::driver::display::DamageRect`] covering them is written.
    /// Returns the bytes written, `0` when nothing is owed, or `-errno`:
    /// [`Errno::PermissionDenied`] for any caller but the driver instance the
    /// console is hosted for. Ungated beyond that, and not audited: a
    /// high-volume read of what the caller's own screen shows.
    pub const CONSOLE_DAMAGE: Self = Self(148);

    /// Give back the memory the console is hosted on: the caller vouches that
    /// its device no longer reads it.
    ///
    /// Takes no arguments. Returns `0`, or `-errno`. The console keeps its
    /// text and paints nothing until it is adopted again; the memory returns
    /// to the allocator once the device is known to have lost it — its
    /// translation confirms the unmap, or, with none, on the caller's word as
    /// the node's live driver. Only that driver is answered
    /// ([`Errno::PermissionDenied`] otherwise, [`Errno::NotFound`] with
    /// nothing hosted on its node), and it holds
    /// [`crate::CapabilityId::MEM_DMA`]. Audited: it takes the console off a
    /// device.
    pub const CONSOLE_RELINQUISH: Self = Self(149);

    /// Map the caller's spawn share: the shared region its spawner handed it
    /// in a sandbox spawn ([`crate::SpawnAttach::with_share`]) — a
    /// screensaver's frame, or the output a parser sandbox writes.
    ///
    /// Arguments: `(len_out)`, a user pointer the region's byte length is
    /// written to. Returns the mapped base address (read-write, never
    /// executable), or `-errno`: [`Errno::NotFound`] for a caller handed no
    /// share or one whose region is gone, [`Errno::PermissionDenied`] for a
    /// region retired with its device, the copy fault's errno for a `len_out`
    /// that cannot be written, and [`Errno::AlreadyExists`] once an earlier
    /// call claimed the share, whatever that call answered: a share is mapped
    /// by one call at most. No capability gates it — the spawn grant is the
    /// authority — so it is the one memory call a sandbox handed a share adds.
    /// Audited, as every grant of a window onto another process's memory is.
    pub const SHARE_MAP: Self = Self(150);

    /// Find where the next data or hole of an open file begins: the
    /// `SEEK_DATA` / `SEEK_HOLE` pair.
    ///
    /// Arguments: `fd: u32` (an open file handle), `offset: u64`, and
    /// `region: u32` (a [`crate::SeekRegion`] discriminant). Returns the
    /// offset of the first byte at or after `offset` in a region of that
    /// kind, or `-errno`: [`Errno::NoData`] when there is none (the offset is
    /// at or past the end, or only holes follow it), [`Errno::OutOfRange`]
    /// for an unknown region, [`Errno::IsADirectory`] for a directory handle.
    /// A file's end always begins a hole. Ungated beyond the handle, and not
    /// audited.
    pub const FS_SEEK_REGION: Self = Self(151);

    /// Punch a hole in an open file: make `[offset, offset + len)` read as
    /// zeros and release the storage it occupied, keeping the file's length.
    ///
    /// Arguments: `fd: u32` (an open handle with write access), `offset:
    /// u64`, and `len: u64`. The range is clipped to the file's length, and
    /// an empty one changes nothing. Returns `0`, or `-errno`:
    /// [`Errno::NotSupported`] where the volume's format keeps no holes,
    /// [`Errno::ReadOnly`] on a read-only mount, [`Errno::PermissionDenied`]
    /// for a handle without write access, [`Errno::OutOfRange`] for a range
    /// whose end overflows. Audited.
    pub const FS_PUNCH: Self = Self(152);

    /// Set the calling process's file mode creation mask, the `umask(2)`
    /// shape: the permission bits every later create of the process
    /// withholds from the mode it asks for.
    ///
    /// Argument: `mask: u32` — the new mask, at most [`crate::FS_UMASK_BITS`],
    /// or [`crate::FS_UMASK_QUERY`] to read the mask without changing it; any
    /// other value is [`Errno::OutOfRange`]. Returns the mask held before. A
    /// process starts with its spawner's mask, and PID 1 with `0o022`. A
    /// process's mask decides only what its own creates are born with, so no
    /// capability gates it and it is not audited.
    pub const FS_UMASK: Self = Self(153);

    /// Ask whether the caller may read, write or run a node, the
    /// `faccessat(2)` shape, without opening it.
    ///
    /// Arguments: `dirfd: u32`, `path: *const u8`, `path_len: usize`, resolved
    /// as [`Self::FS_OPEN`] resolves them, `want: u32` ([`crate::Access`]:
    /// POSIX's `R_OK`, `W_OK` and `X_OK` values; `0` asks only that the node
    /// exists, and any other bit is [`Errno::OutOfRange`]), and `flags: u32`
    /// ([`crate::AtFlags`]). Returns `0` when every asked access would be
    /// granted, or the `-errno` the first refused one would meet.
    ///
    /// The answer is the caller's own: the node's mode, ACL and capability
    /// gate under its attested identity, then the projection's flags — `WRITE`
    /// through a read-only projection is [`Errno::ReadOnly`], and `EXEC` of a
    /// regular file through a `noexec` one [`Errno::PermissionDenied`].
    /// [`crate::AtFlags::NO_FOLLOW`] asks about a final link itself, and
    /// [`crate::AtFlags::EMPTY_PATH`] with an empty path about the node
    /// `dirfd` holds, under the authority that descriptor's own operations run
    /// as. The answer describes a moment, not a promise: the operation it
    /// leads to is checked again. Gated by
    /// [`crate::CapabilityId::FS_ACCESS`]; a pure query, not audited.
    pub const FS_ACCESS: Self = Self(154);

    /// Read blocks of a volume this user-space filesystem driver serves
    /// (`plans/FSSERVE.md` §4).
    ///
    /// Arguments: `volume: u64` (the id its [`crate::HwResourceKind::Volume`]
    /// grant names), `lba: u64` (the first block, counted from the volume's
    /// start), `buf: *mut u8`, and `len: usize` — whole blocks, at most
    /// [`crate::volume::VOLUME_IO_MAX`] bytes. Returns `0`, or `-errno`:
    /// [`Errno::PermissionDenied`] without a grant covering the volume,
    /// [`Errno::LengthOutOfRange`] for a length that is not whole blocks or
    /// a range past the volume's end, [`Errno::DeviceOffline`] once the
    /// volume is gone, the device's own error otherwise. Gated by
    /// [`crate::CapabilityId::FS_SERVE`]; not audited, being the data path
    /// of a driver whose authority was decided when it was given the volume.
    pub const VOLUME_READ: Self = Self(155);

    /// Write blocks of a volume this driver serves: the arguments and errors
    /// of [`Self::VOLUME_READ`], with `buf` the source, plus
    /// [`Errno::ReadOnly`] for a volume that may not be written. Gated by
    /// [`crate::CapabilityId::FS_SERVE`]; not audited, for the same reason.
    pub const VOLUME_WRITE: Self = Self(156);

    /// Describe, flush or discard a volume this driver serves.
    ///
    /// Arguments: `volume: u64`, `request: *const u8` and `request_len:
    /// usize` (a [`crate::volume::VolumeCtl`] frame), `reply: *mut u8` and
    /// `reply_cap: usize`. Returns the reply's length — a
    /// [`crate::volume::VolumeInfo`] for a description, nothing for a flush
    /// or a discard — or `-errno`, as [`Self::VOLUME_READ`]. Gated by
    /// [`crate::CapabilityId::FS_SERVE`]; not audited.
    pub const VOLUME_CTL: Self = Self(157);

    /// Serve the filesystem on a volume this driver was given, or refuse it.
    ///
    /// Arguments: `volume: u64`, `frame: *const u8` and `frame_len: usize`
    /// (a [`crate::fsserve::ServeFrame`]), `grant: *mut u8` and `grant_cap:
    /// usize`. For a serve the kernel creates the driver's call endpoint and
    /// data window, mounts the volume, and writes the
    /// [`crate::fsserve::ServeGrant`] to `grant`, returning its length; for a
    /// refusal it retracts the volume, recording why, and returns `0`. Fails
    /// with [`Errno::PermissionDenied`] without a grant covering the volume
    /// and [`Errno::AlreadyExists`] for a volume already served. Gated by
    /// [`crate::CapabilityId::FS_SERVE`]; audited.
    pub const VOLUME_SERVE: Self = Self(158);

    /// Offer a network volume to one principal's program (`plans/FSSERVE.md`
    /// §6).
    ///
    /// Arguments: `frame: *const u8` and `frame_len: usize` (a
    /// [`crate::netattach::NetworkOffer`]), `grant: *mut u8` and `grant_cap:
    /// usize`. The kernel creates the volume's call endpoint and data window
    /// and writes the [`crate::netattach::OfferGrant`] to `grant`, returning
    /// its length. Nothing is mounted until that program attaches it. Gated
    /// by [`crate::CapabilityId::FS_SERVE`]; audited.
    pub const FSSERVE_OFFER: Self = Self(159);

    /// Attach a network volume offered to the caller.
    ///
    /// Arguments: `offer: u64`, `frame: *const u8` and `frame_len: usize` (a
    /// [`crate::netattach::NetworkAttach`]), `reply: *mut u8` and
    /// `reply_cap: usize`. Writes the [`crate::netattach::NetworkAttachReply`]
    /// and returns its length: a name or target that will not take the volume
    /// is answered as such, and leaves the offer to be attached again. An
    /// offer made for any other principal or program is [`Errno::NotFound`];
    /// a shared or explicit presentation needs
    /// [`crate::CapabilityId::FS_MOUNT`]. Ungated at the dispatcher, since the
    /// offer names who may; audited.
    pub const FSSERVE_ATTACH: Self = Self(160);

    /// Tell the kernel about an offer this server made: that it is working on
    /// the calls it holds, that it withdraws the offer, that it abandons an
    /// offer nobody attached, or how its connection stands for the mount
    /// table to show ([`crate::netattach::FsserveCtl`]).
    ///
    /// Arguments: `offer: u64`, `op: u32`. Returns `0` or `-errno`; an offer
    /// another server made is [`Errno::NotFound`], and an abandon of one
    /// attached or lost, or held by an attach, [`Errno::Busy`] — the attach
    /// retiring it as it lets go, unless it took it. Gated by
    /// [`crate::CapabilityId::FS_SERVE`]; a withdrawal or an abandon is
    /// audited, a sign of life or a standing is not.
    pub const FSSERVE_CTL: Self = Self(161);

    /// Project an attached volume's subtree at a directory under `/Users` or
    /// `/Storage` (`plans/NEW-NAMESPACE.md` NS-4a).
    ///
    /// Arguments: `request: *const u8` and `request_len: usize` (a
    /// [`crate::volume::ViewBindRequest`]). Returns `0` or `-errno`. A caller
    /// without [`crate::CapabilityId::FS_MOUNT`] may bind only a volume it
    /// owns onto an empty directory it owns. Ungated at the dispatcher;
    /// audited.
    pub const VIEW_BIND: Self = Self(162);

    /// Withdraw the projection at a directory.
    ///
    /// Arguments: `target: *const u8` and `target_len: usize`, an absolute
    /// path. Returns `0` or `-errno`. A caller without
    /// [`crate::CapabilityId::FS_MOUNT`] may withdraw only a projection it
    /// made. Ungated at the dispatcher; audited.
    pub const VIEW_UNBIND: Self = Self(163);

    /// Attach the volume a disk-image file holds, for the caller
    /// (`plans/DISK-IMAGES.md`).
    ///
    /// Arguments: `fd: u32`, a descriptor the caller opened on the image;
    /// `frame: *const u8` and `frame_len: usize` (an
    /// [`crate::imageattach::ImageAttach`]); `reply: *mut u8` and `reply_cap:
    /// usize`; `dir: u32`, a descriptor the caller opened on the directory
    /// holding the image, which the frame's file name names it in, or
    /// [`crate::imageattach::IMAGE_NO_DIRECTORY`]. Parks until the volume's
    /// filesystem driver serves it or refuses it, writes the
    /// [`crate::imageattach::ImageAttachReply`] and returns its length. The
    /// descriptors are the authority: the image's must be readable, and the
    /// volume is writable only when it is writable too — an archive only when
    /// the caller also owns the file and may write the directory, under whose
    /// name it is replaced. A shared or explicit presentation needs
    /// [`crate::CapabilityId::FS_MOUNT`]. Ungated at the dispatcher; audited.
    pub const IMAGE_ATTACH: Self = Self(164);

    /// Read bytes of a region of an archive attachment this filesystem driver
    /// serves (`plans/ARCHIVES.md` §2): the archive, or one of its work files.
    ///
    /// Arguments: `volume: u64` (the id its [`crate::HwResourceKind::Volume`]
    /// grant names), `region: u32` ([`crate::volume::ARCHIVE_REGION`] or a
    /// work file), `offset: u64`, `buf: *mut u8`, and `len: usize`, at most
    /// [`crate::volume::VOLUME_IO_MAX`]. Returns how many bytes it read,
    /// fewer only where the region ends, or `-errno`:
    /// [`Errno::PermissionDenied`] without a grant covering the volume,
    /// [`Errno::NotSupported`] for a volume that is no archive,
    /// [`Errno::OutOfRange`] for a region the attachment does not have,
    /// [`Errno::LengthOutOfRange`] for a length past the bound,
    /// [`Errno::DeviceOffline`] once the volume is gone. Gated by
    /// [`crate::CapabilityId::FS_SERVE`]; not audited, as `volume_read`.
    pub const ARCHIVE_READ: Self = Self(165);

    /// Write bytes of a work file of an archive attachment this driver serves,
    /// extending it as needed: the arguments and errors of
    /// [`Self::ARCHIVE_READ`], with `buf` the source and `region` a work file,
    /// returning `0`, plus [`Errno::ReadOnly`] once the volume takes no writes.
    /// Gated by [`crate::CapabilityId::FS_SERVE`]; not audited.
    pub const ARCHIVE_WRITE: Self = Self(166);

    /// Await the reply to one request posted with
    /// [`SyscallNumber::CALL_POST`], parking until it lands.
    ///
    /// Arguments and returns are [`SyscallNumber::CALL_REAP`]'s: `endpoint`,
    /// `ticket`, and the `reply` buffer with its `reply_cap`. Where a reap
    /// answers [`crate::Errno::WouldBlock`], an await parks instead, and is
    /// woken by that call's reply alone, its deadline, or the endpoint ending,
    /// so a process with several calls outstanding to one endpoint never wakes
    /// for another's. Whichever of the process's threads awaits is the one the
    /// reply wakes, with the call's poster; one thread awaits a call at a time,
    /// so a second is refused [`crate::Errno::Busy`]. A call withdrawn with
    /// [`SyscallNumber::CALL_CANCEL`] wakes its awaiter, which then answers
    /// [`crate::Errno::NotFound`]. [`crate::Errno::Interrupted`] once the
    /// process is being killed, the call left posted.
    pub const CALL_AWAIT: Self = Self(167);

    /// Title a published volume: write the label its filesystem records
    /// (`docs/src/filesystem/drives.md` §8).
    ///
    /// Arguments: a pointer to the encoded
    /// [`crate::volume::VolumeRetitleRequest`] — the volume's key and the
    /// title — and its length, at most
    /// [`crate::volume::VOLUME_RETITLE_MAX_LEN`]. The dispatcher checks no
    /// capability, since who may turns on the volume: a disk image's volume is
    /// its owner's alone, a device's volume the mount authority's, and a
    /// removable one also the user at the seat's where they may write its
    /// root; a share's title is its server's. The handler decides once it
    /// knows the volume, and every decision is audited.
    pub const VOLUME_RETITLE: Self = Self(168);

    /// Answer for the writes a re-inserted volume holds while its device
    /// cannot prove the medium the one they were made on: write them to it,
    /// or discard them (`docs/src/filesystem/drives.md` §8).
    ///
    /// Arguments: a pointer to the encoded
    /// [`crate::volume::VolumeReplayRequest`] — the volume's key and the
    /// answer — and its exact length, [`crate::volume::VOLUME_REPLAY_LEN`].
    /// The dispatcher requires [`crate::CapabilityId::DISPLAY`]; the handler
    /// requires the caller to hold the seat for the user at it, so only the
    /// desktop that put the question answers it, and only for a volume
    /// awaiting an answer. Every decision is audited.
    pub const VOLUME_REPLAY: Self = Self(169);

    /// Read the kernel-attested [`Origin`](crate::Origin) of a live child the
    /// calling process spawned.
    ///
    /// Arguments: `pid: i64` (as [`Self::SPAWN`] returned it), `out: *mut u8`
    /// and `out_cap: usize` (at least [`crate::ORIGIN_WIRE_LEN`]). Returns the
    /// origin's byte length, the origin written little-endian to `out` from the
    /// child's own kernel-held record — with no app identity or capabilities
    /// until its program is verified. A parent holds its child's pid until it
    /// reaps it, so the answer is never a later holder's. Every other pid, an
    /// exited child's included, is the same [`crate::Errno::NotFound`], and a
    /// short buffer [`crate::Errno::BufferTooSmall`]. Unprivileged and
    /// unaudited, like [`Self::SELF_ORIGIN`]: a parent learning who its own
    /// child is gains no authority.
    pub const CHILD_ORIGIN: Self = Self(170);

    /// Grant the process instance the caller names the right to map a shared
    /// region the caller holds: the sibling of [`Self::SHM_GRANT`] and
    /// [`Self::SHM_GRANT_PEER`] for a recipient that binds no endpoint and has
    /// no call in service, named as [`Self::FD_GRANT`] names its recipient.
    ///
    /// Arguments: the region id, a user pointer to and the length of the
    /// recipient's 16-byte attested [`crate::ProcId`], read from an `Origin`
    /// ([`Self::CHILD_ORIGIN`], [`Self::CALL_PEER_ORIGIN`]), then the
    /// [`crate::ShareTerms`] it receives it on. The caller's own `Shared`
    /// grant for the region, on terms that pass those on, is checked before
    /// the recipient is read, and the instance is resolved as the grant is
    /// minted, so one no live process holds receives nothing, though a
    /// successor holds its number.
    /// Returns the minted handle, which maps only through the recipient's
    /// [`Self::SHM_MAP_FROM`] naming the caller, or `-errno`:
    /// [`Errno::NotFound`] (no such region held, a released region, or no live
    /// recipient), [`Errno::PermissionDenied`] (a region retired by its node's
    /// removal), [`Errno::BufferTooSmall`] (a length short of an identity) and
    /// [`Errno::LimitExceeded`] once the caller has [`SHM_GRANT_TO_MAX`]
    /// regions with that recipient. Gated by [`crate::CapabilityId::SHM`];
    /// audited.
    pub const SHM_GRANT_TO: Self = Self(171);

    /// Move a region a compiler sandbox filled out of its address space and
    /// map it read-execute into the one sandbox the caller pairs that
    /// compiler with, at a kernel-chosen address.
    ///
    /// Arguments: `compiler: i64` and `target: i64`, pids as [`Self::SPAWN`]
    /// returned them; `base: u64`, page-aligned, in the compiler's space; and
    /// `len: usize`, rounded up to whole pages. Both must be live sandboxed
    /// children of the caller, and distinct, and the compiler's first install
    /// pairs it with that target for the compiler's life. Every page of the
    /// range must be the compiler's anonymous memory and one it has written.
    /// Its pages leave the compiler with what they hold, every CPU's
    /// instruction fetch is made to see them, and they map read-execute,
    /// never writable, in the target's code window. Returns the address in
    /// the target, or `-errno`, the compiler's range left as it was on every
    /// refusal but the last two: [`Errno::NotFound`] (no such live child, or a
    /// range not wholly the compiler's written anonymous memory),
    /// [`Errno::PermissionDenied`] (a child that is not sandboxed, one child
    /// named twice, or a compiler paired with another target),
    /// [`Errno::BadAlignment`] (`base`), [`Errno::LengthOutOfRange`] (no
    /// length), [`Errno::OutOfRange`] (a range past the address space, or the
    /// target's address-space bound), [`Errno::OutOfMemory`] (no room in the
    /// target's code window), [`Errno::MediumError`] (a page of the range the
    /// compressed tier could not restore), and then, the pages having left
    /// the compiler, [`Errno::OutOfMemory`] (the target's page tables) and
    /// [`Errno::DeviceFault`] (the platform refused to fence every CPU's
    /// instruction fetch). The target releases its code with
    /// [`Self::MEM_UNMAP`]. Gated by [`crate::CapabilityId::JIT_MAP_EXEC`];
    /// audited.
    pub const CODE_INSTALL: Self = Self(172);

    /// Set a node's access and modification times (the `utimensat(2)`
    /// shape).
    ///
    /// Arguments: `dirfd: u32`, `path: *const u8`, `path_len: usize`, resolved
    /// as [`Self::FS_OPEN`] resolves them, `times: *const` [`crate::TimesChange`]
    /// and its length, and `flags: u32` ([`crate::AtFlags`]):
    /// [`crate::AtFlags::NO_FOLLOW`] changes a final link itself and
    /// [`crate::AtFlags::EMPTY_PATH`] with an empty path the node `dirfd`
    /// holds (`futimens`). Each time is kept, stamped now, or set to an
    /// instant; the metadata-change time moves to now with any change, and
    /// nothing changes, unchecked, when both are kept. Stamping both now
    /// needs ownership or write access, and any other change ownership — or,
    /// of a node whose format records no owner, write access: no capability
    /// overrides it. A path named through a directory capability,
    /// or a granted descriptor, acts as its grantor where the grant writes and
    /// is refused where it does not; anything else acts as the caller, who
    /// needs `CAP_FS_ACCESS`. An instant the volume cannot keep exactly is
    /// [`crate::Errno::TimestampOutOfRange`], unless the record asks for the
    /// nearest it can. Returns [`crate::TimesKept`] as a word: whether every
    /// instant was kept exactly. Audited.
    pub const FS_SET_TIMES: Self = Self(173);
    /// Report the space accounting of the volume an open file or directory
    /// lies on (`fstatvfs`).
    ///
    /// Arguments: `fd: u32`, `out: *mut u8` and `out_len: usize`. Returns the
    /// number of bytes written: one
    /// [`crate::driver::filesystem::VolumeStats`]
    /// ([`VolumeStats::WIRE_LEN`](crate::driver::filesystem::VolumeStats::WIRE_LEN)
    /// bytes), as the volume's driver reports it now. A descriptor the caller
    /// opened needs `CAP_FS_ACCESS`, as [`Self::FS_STAT`] does; a delegated
    /// one acts as its grantor. A descriptor on no volume — a pipe, a
    /// resource, the storage catalog — is [`Errno::NotSupported`].
    pub const FS_VOLUME_STATS: Self = Self(174);
    /// Release a window [`SyscallNumber::MMIO_MAP`] mapped into the calling
    /// driver, so a region larger than the driver's device window can be
    /// used a part at a time.
    ///
    /// Arguments: `base: u64` — the base user virtual address `mmio_map`
    /// returned. Returns `0`, or `-errno`. The kernel unmaps exactly the
    /// window it recorded at that base in the **calling task's** own device
    /// window, and no CPU reaches it once the call returns; the device's
    /// memory is the device's, so nothing is freed. Needs **no capability**:
    /// it only releases the caller's own mapping (the
    /// [`SyscallNumber::SHM_UNMAP`] posture). A `base` that is not the base
    /// of a live window of the caller fails closed with
    /// [`crate::Errno::NotFound`]; a build with no map facility wired with
    /// [`crate::Errno::NotImplemented`].
    pub const MMIO_UNMAP: Self = Self(175);
    /// Take down a call endpoint the calling process bound with
    /// [`SyscallNumber::CALL_CREATE`], so a service that cannot serve it after
    /// all leaves nothing bound for a caller to wait on.
    ///
    /// Arguments: `endpoint: u64`. Returns `0`, or `-errno`. As the owner's
    /// exit does, the kernel revokes every grant naming the endpoint before it
    /// unbinds it, so no holder's grant reaches whatever binds the id next;
    /// fails each call it holds, waking its caller; and answers the server's
    /// next receive [`crate::Errno::NotFound`]. Needs **no capability**: only
    /// the endpoint's owner may take it down, the gate its receive has. An
    /// endpoint another process owns fails closed with
    /// [`crate::Errno::PermissionDenied`], and an id nothing is bound to with
    /// [`crate::Errno::NotFound`].
    pub const CALL_DESTROY: Self = Self(176);
    /// A second descriptor of the caller's on the open file description its
    /// descriptor `fd` is one handle on — a file, directory, pipe or pty end,
    /// resource or catalog — with the same access, cursor and lock owner,
    /// numbered the lowest free past the standard streams.
    ///
    /// Arguments: `fd: u32`. Returns the new descriptor, or `-errno`. Needs
    /// **no capability**: the copy confers nothing the caller's own
    /// descriptor does not, and lives in the caller's table alone. A
    /// descriptor the caller does not hold fails closed with
    /// [`crate::Errno::NotFound`], a standard stream the console backs among
    /// them, as it holds no description; a copy past its `open-files` bound
    /// with [`crate::Errno::LimitExceeded`], one past the descriptor numbers
    /// with [`crate::Errno::OutOfRange`], and one with no room for it with
    /// [`crate::Errno::OutOfMemory`].
    pub const FD_DUP: Self = Self(177);
    /// Make a context of the calling driver's device's DMA from its `Dma`
    /// grant: a domain the driver makes current in turn, of device addresses
    /// reaching all its table holds — at least `reach` bytes, short of it
    /// only past what the unit reaches (`plans/GPU.md` GP9.4).
    ///
    /// Arguments: `dma: u64`, the grant's handle, and `reach: u64`. Returns
    /// the context's handle, which [`SyscallNumber::DMA_ALLOC`] and
    /// [`SyscallNumber::SHM_CREATE_DMA`] take in the grant's place to carve
    /// into the context, or `-errno`. Needs `CAP_MEM_DMA`. The context's
    /// tables are charged against the caller's address-space limit until it
    /// ends, and the first context's, once, from the caller's first carve,
    /// select or reset until the caller ends or its node leaves the tree.
    /// [`crate::Errno::NotSupported`] where no unit inside the device makes
    /// its owner's domains current in turn, and [`crate::Errno::OutOfRange`]
    /// past the limit or for a reach holding no page.
    pub const DMA_CONTEXT_CREATE: Self = Self(178);
    /// Make the context `context` names the one the calling driver's device
    /// reaches memory through: its traffic drained once, the context's
    /// domain made current, the faults the last one raised recorded. The
    /// `Dma` grant names the first context, as a carve taking it does.
    ///
    /// Arguments: `context: u64`. Returns `0`, or `-errno`. Needs
    /// `CAP_MEM_DMA`. [`crate::Errno::DeviceFault`] where the unit could not
    /// switch, or the kernel silenced the device's stream for a fault storm:
    /// the device's memory traffic then reaches nothing, and every select
    /// answers so, until [`SyscallNumber::DEVICE_RESET`], its registers still
    /// reachable; [`crate::Errno::OutOfMemory`] where the switch could not be
    /// recorded, the device untouched; [`crate::Errno::Busy`] where another
    /// call switched past it, or reset the device, before it was confirmed;
    /// and [`crate::Errno::OutOfRange`] past the address-space limit where it
    /// would make the first context.
    pub const DMA_CONTEXT_SELECT: Self = Self(179);
    /// End the context `context` names, crediting back what its making
    /// charged.
    ///
    /// Arguments: `context: u64`. Returns `0`, or `-errno`. Needs
    /// `CAP_MEM_DMA`. [`crate::Errno::Busy`] while it is current, maps a
    /// carve, or may still be walked after a switch that failed, until a
    /// reset; [`crate::Errno::DeviceFault`] where its unit cannot confirm it
    /// gone, the context kept for a later call to end;
    /// [`crate::Errno::PermissionDenied`] for the first context, which ends
    /// with the driver.
    pub const DMA_CONTEXT_END: Self = Self(180);
    /// Cycle the reset the kernel holds for the calling driver's device — the
    /// first powers it — bringing it back with no context current.
    ///
    /// Takes no arguments; returns `0`, or `-errno`. Needs `CAP_MEM_DMA`. The
    /// kernel holds such a device in reset, its bridges stopped, from its
    /// driver's load until a reset answers: until then, and while the reset
    /// runs, the driver maps no device window
    /// ([`SyscallNumber::MMIO_MAP`] answers [`crate::Errno::DeviceOffline`],
    /// or [`crate::Errno::Busy`] during the reset), so none of its accesses
    /// meets a stopped bridge or starts work before the unit is back.
    /// [`crate::Errno::Busy`] while the caller maps any device window or
    /// another of its threads resets the device;
    /// [`crate::Errno::NotSupported`] where the kernel holds no reset for the
    /// device; [`crate::Errno::OutOfRange`] past the address-space limit
    /// where it would make the first context; [`crate::Errno::DeviceOffline`]
    /// once the caller's domains have ended with its node; and
    /// [`crate::Errno::DeviceFault`] where the device did not come back — its
    /// clock not running — and stays held.
    pub const DEVICE_RESET: Self = Self(181);
    /// Read a machine settings document as it stands: the administrator's
    /// layer, else the image's default
    /// ([`crate::driver_store::SystemConfigFile`]).
    ///
    /// Arguments: `which: u32` (the document's discriminant), `out: *mut u8`
    /// and `out_len: usize`. Returns the number of bytes written, `0` where
    /// neither layer exists and the documented defaults apply. Ungated: the
    /// machine configuration and the shares document are world-readable, hold
    /// no credential, and are read by the kernel itself under no authority, so
    /// a service acting on a setting trusts no relay and needs no filesystem
    /// access. [`crate::Errno::PermissionDenied`] for the network document,
    /// which only the settings service reads; [`crate::Errno::OutOfRange`]
    /// for an unknown document; [`crate::Errno::NotImplemented`] while the
    /// volume holding the administrator's layer is not served, as before the
    /// root is unlocked; [`crate::Errno::LengthOutOfRange`] for a document
    /// past its [`max_len`](crate::driver_store::SystemConfigFile::max_len);
    /// [`crate::Errno::BufferTooSmall`] where `out_len` cannot hold the whole
    /// document. Not audited.
    pub const SYSTEM_CONFIG_READ: Self = Self(182);
    /// Offer the kernel the NT hash of a password `login` has just verified
    /// for account `uid`, to keep for the account's SMB sign-in.
    ///
    /// Arguments: `uid: u32`, `digest: *const u8` (exactly
    /// [`crate::ntlm::PASSWORD_DIGEST_LEN`] bytes: the digest of the password
    /// record the password was verified against), `hash: *const u8` (exactly
    /// [`crate::ntlm::NT_HASH_LEN`] bytes). Gated on `CAP_USERS_READ`, the
    /// authentication principal's. The kernel takes the hash only while the
    /// account's sign-in waits for one, the account is active, and `digest`
    /// names the password record it holds now — so a database read before a
    /// password changed can never offer the old one — and reads `hash` only
    /// then. Answers `1` when it took the hash and `0` when none was wanted;
    /// [`crate::Errno::Stale`] when `digest` names another record than the
    /// account's, [`crate::Errno::NotFound`] for an unknown `uid`, and
    /// [`crate::Errno::NotImplemented`] before the account engine runs.
    /// Audited.
    pub const NTLM_CAPTURE: Self = Self(183);
    /// Verify an NTLMv2 sign-in against the NT hash the kernel keeps for the
    /// account it names, answering the account and the session's key.
    ///
    /// Arguments: `request: *const u8` and `request_len: usize`, one
    /// [`crate::ntlm::NtlmVerifyRequest`]; `out: *mut u8` and `out_len: usize`
    /// for the [`crate::ntlm::NtlmVerified`] answer. Gated on
    /// `CAP_SMB_SERVE`. Every failure of the sign-in itself — an unknown
    /// account, sign-in off or waiting, a wrong proof, a malformed response —
    /// is the one [`crate::Errno::PermissionDenied`] and costs the same work;
    /// [`crate::Errno::Busy`] while the account cools down after wrong
    /// proofs, which is answered without verifying; [`crate::Errno::BadMagic`]
    /// or [`crate::Errno::LengthOutOfRange`] for a request that does not
    /// decode; [`crate::Errno::BufferTooSmall`] where `out` cannot hold the
    /// answer. Audited.
    pub const NTLM_VERIFY: Self = Self(184);
    /// Take, raise, lower or release the lease the **open file description**
    /// behind a descriptor holds, or acknowledge a break of it
    /// (`plans/LEASES.md`).
    ///
    /// Arguments are `(fd: u32, level: u32)`, `level` a
    /// [`crate::LeaseLevel`]'s bits. A level the description does not hold
    /// takes or raises its lease: only on a regular file the caller's
    /// kernel-attested account owns — through a delegated folder, the
    /// delegation's frozen account — read caching only on a description open
    /// for reading with no other description of the file open for writing,
    /// write caching only on one open for writing with no other description
    /// open at all, and nothing while a break of it is pending. A level within
    /// the one held lowers it, acknowledging a pending break it meets; `0`
    /// releases it. The lease is released when the last descriptor on the
    /// description closes.
    ///
    /// Returns `0`, or `-errno`: [`Errno::NotFound`] for an unopened
    /// descriptor, [`Errno::NotSupported`] for a descriptor that is not a
    /// regular file's, [`Errno::PermissionDenied`] for a file the account does
    /// not own or a level the description's access cannot carry,
    /// [`Errno::Busy`] when another description's open stands in the way or a
    /// break is pending, [`Errno::OutOfRange`] for a malformed level, and
    /// [`Errno::LimitExceeded`] at the process's `file-locks` bound. Audited.
    pub const FS_LEASE: Self = Self(185);
    /// Report where the lease of the description behind a descriptor stands.
    ///
    /// Arguments are `(fd: u32, out: UserPtr, out_cap: Len)`; the answer is a
    /// [`crate::LeaseStatus`]: the level held and the level a pending break
    /// asks for. Returns the bytes written or `-errno`, as
    /// [`Self::FS_LEASE`]'s descriptor checks, and
    /// [`Errno::BufferTooSmall`] where `out` cannot hold the status.
    pub const FS_LEASE_QUERY: Self = Self(186);
    /// List the caller's descriptors whose lease has a break pending.
    ///
    /// Arguments are `(out: UserPtr, out_cap: Len)`; the answer is a run of
    /// [`crate::LeaseBreakRecord`]s, in descriptor order, as many as `out`
    /// holds: a caller with more sees the rest on its next call, its
    /// `LeaseBreak` member staying ready until every break is answered.
    /// Returns the records written, `0` where no break is pending, or
    /// [`Errno::BufferTooSmall`] where `out` holds no record.
    pub const FS_LEASE_BREAKS: Self = Self(187);
    /// Let an IRQ binding's line go without waiting.
    ///
    /// Arguments: `handle: IrqHandle`. A driver that has serviced its device
    /// says so without parking, so a line it shares delivers another device's
    /// interrupt while it goes on working. On a line signalling by level that
    /// answers every fire so far, taken by a wait or not; an edge or a message
    /// not yet taken stays for the next wait. Returns `0`, or
    /// [`crate::Errno::NotFound`] for a handle not the caller's. Requires
    /// [`crate::CapabilityId::IRQ_BIND`].
    pub const IRQ_REARM: Self = Self(188);
    /// Map a shared region another process delegated into a context of the
    /// calling driver's device, beside every mapping it has and into none of
    /// the driver's own memory: the device then reads and writes it where its
    /// owner does, with no copy between (`plans/GPU.md` GP9.17).
    ///
    /// Arguments: `context: u64`, a [`SyscallNumber::DMA_CONTEXT_CREATE`]
    /// handle or the `Dma` grant's for the first context; `region: u64`, the
    /// region's grant handle; `grantor`, a pointer to the
    /// [`crate::PROC_ID_LEN`]-byte attested identity of the process that
    /// delegated it, as [`SyscallNumber::SHM_MAP_FROM`] takes it; `len: Len`,
    /// the bytes the region is to span, to the page; `reach: u32`, the address
    /// bits the device drives; and `access: u32`, a
    /// [`crate::driver::DmaAccess`]. Returns the device address of its first
    /// byte, the rest following contiguously, or `-errno`. Needs
    /// `CAP_MEM_DMA` and `CAP_SHM`.
    ///
    /// The region outlives its owner's end for as long as the device is mapped
    /// it, until [`SyscallNumber::DMA_REGION_UNMAP`] or the driver's end. Its
    /// CPU mappings stay cached: where the device snoops no cache, what either
    /// side wrote the other sees once [`SyscallNumber::SHM_SYNC`] has settled
    /// it.
    ///
    /// [`crate::Errno::PermissionDenied`] without `CAP_SHM`, for a caller
    /// loaded for no device, or for a region whose own device is gone;
    /// [`crate::Errno::NotFound`] for a handle `grantor` did not delegate the
    /// caller, no such context, or a region gone;
    /// [`crate::Errno::BadAddress`] for a `grantor` it cannot read;
    /// [`crate::Errno::LengthOutOfRange`] where the region spans other than
    /// `len`; [`crate::Errno::NotSupported`] for a device no unit translates,
    /// or one that snoops no cache on a machine that cannot clean its own;
    /// [`crate::Errno::OutOfRange`] for a grant of anything but a region,
    /// frames the device's unit cannot name, or an address-space limit its
    /// first domain would pass; [`crate::Errno::OutOfMemory`] where the context
    /// or the kernel has no room for it; [`crate::Errno::Busy`] while the
    /// kernel uses the region through the caches such a device bypasses, or
    /// another owner holds the device's isolation group;
    /// [`crate::Errno::DeviceOffline`] for a device gone; and
    /// [`crate::Errno::DeviceFault`] where its unit fails.
    pub const DMA_REGION_MAP: Self = Self(189);
    /// Take a region [`SyscallNumber::DMA_REGION_MAP`] mapped away from the
    /// calling driver's device.
    ///
    /// Arguments: `context: u64` and `device_addr: u64`, the address the map
    /// answered. Returns `0`, or `-errno`. Needs `CAP_MEM_DMA`.
    /// [`crate::Errno::NotFound`] where nothing is mapped there or there is no
    /// such context; [`crate::Errno::NotSupported`] for a device no unit
    /// translates; [`crate::Errno::Busy`] while another call takes it away; and
    /// [`crate::Errno::DeviceFault`] where the unit cannot confirm the device
    /// lost it: the region stays mapped, and is taken away by a later call, or
    /// by the kernel once [`SyscallNumber::DEVICE_RESET`] has reset the device,
    /// the context ends or the driver does.
    pub const DMA_REGION_UNMAP: Self = Self(190);
    /// Settle bytes of a shared region the caller maps between the CPUs'
    /// caches and the devices that snoop none it is mapped into, or was carved
    /// settled for ([`crate::driver::DmaCaching`]): what the CPUs wrote is then
    /// what such a device reads, and what one wrote, whether or not it has the
    /// region still, is what they read. Whole cache lines are:
    /// where a CPU wrote in one, the line is left as that CPU has it, and what a
    /// device wrote beside it there is lost.
    ///
    /// Arguments: `base: u64`, the mapping's base; `offset: u64` and
    /// `len: Len`, the bytes. Returns how many from `offset` it settled — a
    /// bounded part of a long range, at least one of any, and all of them at
    /// once where no such device was ever given the region — or `-errno`. Needs
    /// **no capability**: it touches only the caller's own mapping.
    /// [`crate::Errno::NotFound`] where the caller maps nothing at `base`,
    /// [`crate::Errno::LengthOutOfRange`] past the region's end, and
    /// [`crate::Errno::BadAddress`] for bytes the kernel cannot reach.
    pub const SHM_SYNC: Self = Self(191);
    /// Ask whether a region the caller carved for its device
    /// ([`Self::SHM_CREATE_DMA`]) still holds its memory: something maps it, or
    /// some device reaches it, whether or not the caller does. What a driver
    /// that let a region go counts it by until everyone has.
    ///
    /// Argument: `region: u64`, its id. Returns `0` while it does, or
    /// [`crate::Errno::NotFound`] once it does not, or where the caller carved
    /// no such region. Needs **no capability**: it answers for the caller's own
    /// carves alone.
    pub const SHM_LIVES: Self = Self(192);
    /// Give a seat to one process alone, in place of whomever it was given to,
    /// or to nobody (`plans/DISPLAY.md` D14). Only the party a seat is given to
    /// may take it ([`Self::DISPLAY_ACQUIRE`]), and every seat starts given to
    /// nobody.
    ///
    /// Arguments: `seat_id: u64` and `pid: i64`, a live child of the caller's,
    /// or `0` for nobody. Returns `0` or a negative [`Errno`]:
    /// [`Errno::NotFound`] for an unknown seat or a `pid` that is no live child
    /// of the caller's. The seat is given to the child's own instance, so
    /// nothing the child starts may take it, and neither may a later process
    /// that comes to have its number. A lease already held stands until it
    /// ends: [`Self::SEAT_REVOKE`] ends one that will not.
    ///
    /// A whole login session is given its seat by the spawn that founds it
    /// ([`crate::SPAWN_FLAG_SEAT`]), before anything in it can run.
    ///
    /// Gated on `CAP_SEAT_ADMIN` at dispatch and audited per call: whoever a
    /// screen goes to next can put a login prompt before the next person at the
    /// machine.
    pub const SEAT_GIVE: Self = Self(193);

    /// Have the program at `path` read and verified before it is started, so
    /// that a later [`Self::SPAWN`] of it waits for no disk.
    ///
    /// Arguments: `path: *const u8`, `path_len: usize`, an entry point as
    /// [`Self::SPAWN`] takes it. Returns once the program is ready, or a
    /// negative error code. Nobody is waiting for what is read, so the disk is
    /// read only while everybody else leaves it alone: the call may take as
    /// long as they keep it, and a caller with anything else to do makes it on
    /// a thread of its own. Whoever starts the program meanwhile waits for this
    /// reading of it, which from then on stands aside for nobody.
    ///
    /// It starts nothing and promises nothing: what was read is kept as any
    /// program's launch is, until memory is wanted for something else, and a
    /// spawn that finds it gone reads it again. Only the system's own stores
    /// qualify, since what they hold cannot change before it is run.
    ///
    /// Fails with [`crate::Errno::NotFound`] where `path` names no program,
    /// [`crate::Errno::NotSupported`] outside the system's stores,
    /// [`crate::Errno::OutOfMemory`] where there is no room to keep it beside
    /// the others read ahead and not started yet,
    /// [`crate::Errno::Interrupted`] once the caller is to end, and otherwise as
    /// loading the program for the caller would.
    ///
    /// Gated on `CAP_PROC_SPAWN` at dispatch and read under the caller's own
    /// identity: it reaches no file, and costs no more, than starting the
    /// program does.
    pub const SPAWN_PREPARE: Self = Self(194);

    /// Inclusive upper bound on the syscall identifier space in `abi-v1`.
    pub const MAX: u16 = 1023;

    /// Wrap a raw value, validating that it falls inside the syscall table.
    ///
    /// Returns [`Errno::OutOfRange`] if `raw` exceeds [`SyscallNumber::MAX`].
    pub const fn from_raw(raw: u16) -> Result<Self, Errno> {
        if raw > Self::MAX {
            return Err(Errno::OutOfRange);
        }
        Ok(Self(raw))
    }

    /// Decode the architecture's syscall-number register.
    ///
    /// The register is 64 bits wide on every hardware target while the
    /// identifier space stops at [`SyscallNumber::MAX`], so the whole
    /// register is checked: a value with any bit set above the identifier
    /// space is not a syscall the kernel offers and is refused, never
    /// truncated into one it does. Every entry path decodes through here so
    /// the reserved upper bits cannot mean one thing to the dispatcher and
    /// another to a test kernel.
    ///
    /// # Errors
    ///
    /// [`Errno::OutOfRange`] if `raw` exceeds [`SyscallNumber::MAX`].
    pub fn from_register(raw: u64) -> Result<Self, Errno> {
        let narrow = u16::try_from(raw).map_err(|_| Errno::OutOfRange)?;
        Self::from_raw(narrow)
    }

    /// Raw on-wire value.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self.0
    }
}

/// Maximum length, in bytes, of the textual resource reference a
/// [`SyscallNumber::RESOURCE_OPEN`] call may pass.
///
/// The wire bound on the reference string the kernel copies in before it
/// hands the bytes to the single shared reference parser (`lib/resref`),
/// which enforces its own identical maximum (`tairix_resref::MAX_REF_LEN`) —
/// so a reference the ABI accepts always fits the parser's bound and the two
/// cannot drift. A longer reference fails closed with
/// [`Errno::LengthOutOfRange`] before any resolution work is done.
pub const RESOURCE_REF_MAX: usize = 1024;

/// The `pid` argument to [`SyscallNumber::WAIT`] that selects "any child".
///
/// Passing this rather than a specific PID waits for whichever of the
/// caller's children exits next (the POSIX `waitpid(-1, …)` convention).
/// A parser-sandbox worker ([`crate::SPAWN_FLAG_SANDBOX`]) is private to the
/// seam that spawned it and is never reported here; only a wait naming its
/// PID reaps it. A named constant keeps the sentinel from appearing as a
/// bare `-1` at every call site.
pub const WAIT_PID_ANY: i64 = -1;

/// Flags accepted by [`SyscallNumber::WAIT`].
///
/// A `#[repr(transparent)]` newtype over the `u32` flags register so the wire
/// representation is exactly the integer the syscall trampoline passes,
/// mirroring [`crate::MapFlags`]. Only the bits named here are defined; every
/// other bit is reserved and must be zero. [`WaitFlags::from_bits`] rejects a
/// value with any reserved bit set, so a future flag cannot be silently
/// ignored by an older kernel (validate every input, fail closed).
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Default)]
pub struct WaitFlags(u32);

impl WaitFlags {
    /// Do not block: report the child's status immediately if one is
    /// reapable, otherwise return [`Errno::WouldBlock`] without parking the
    /// caller.
    ///
    /// This is the non-blocking *poll* the shell's job control uses to report
    /// finished background jobs before the next prompt: with the bit set,
    /// [`SyscallNumber::WAIT`] either reaps an already-exited child (returning
    /// its PID, exactly as the blocking form does) or — when a matching child
    /// exists but has not exited yet — returns [`Errno::WouldBlock`], the
    /// established `abi-v1` "nothing yet, retry" signal (the same one
    /// [`SyscallNumber::USERS_DB_READ`] and the wait-set use). A poll that
    /// finds no reapable child is not a security decision, so it is recorded
    /// below the error level and cannot flood the audit log the way a
    /// per-call error would. With the bit clear, `wait` blocks until a child
    /// becomes reapable (never busy-polls).
    pub const NONBLOCK: Self = Self(1 << 0);

    /// Also report a child *stopped* by [`crate::Signal::Stop`] — the
    /// `WUNTRACED` analogue the shell's job control uses (`plans/SPAWN.md`
    /// SP9).
    ///
    /// With the bit set, [`SyscallNumber::WAIT`] additionally completes for
    /// a child freshly stopped by [`crate::Signal::Stop`]: it returns the
    /// child's PID and writes a *stopped* [`crate::WaitStatusRecord`]
    /// through `status` — **without reaping the child**, which stays
    /// waitable and resumable through [`crate::Signal::Continue`]. Each
    /// stop is reported exactly once (edge-triggered); a `Continue` re-arms
    /// the report for a later stop. With the bit clear a stopped child is
    /// invisible to `wait`, exactly as before. Combines with
    /// [`Self::NONBLOCK`]: the poll then also reports a pending stop
    /// instead of [`crate::Errno::WouldBlock`].
    pub const STOPPED: Self = Self(1 << 1);

    /// The set of all defined flag bits.
    ///
    /// Any bit outside this mask is reserved and rejected by
    /// [`WaitFlags::from_bits`].
    const DEFINED_BITS: u32 = Self::NONBLOCK.0 | Self::STOPPED.0;

    /// An empty flag set (blocking wait, no options).
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Raw flag bits, as carried on the ABI.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Build a flag set from raw bits, rejecting any reserved bit.
    ///
    /// # Errors
    ///
    /// Returns [`Errno::OutOfRange`] if `bits` sets any reserved
    /// (currently-undefined) bit.
    pub const fn from_bits(bits: u32) -> Result<Self, Errno> {
        if bits & !Self::DEFINED_BITS != 0 {
            return Err(Errno::OutOfRange);
        }
        Ok(Self(bits))
    }

    /// Whether every bit set in `other` is also set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether the caller asked for a non-blocking poll.
    #[must_use]
    pub const fn is_nonblock(self) -> bool {
        self.contains(Self::NONBLOCK)
    }

    /// Whether the caller asked to be told about stopped children too.
    #[must_use]
    pub const fn is_stopped(self) -> bool {
        self.contains(Self::STOPPED)
    }
}

/// Opaque, kernel-issued handle to a bound hardware interrupt line.
///
/// Returned by the `irq_bind` syscall and consumed by `irq_wait`. The
/// inner `u64` is unforgeable in the sense that the kernel rejects any
/// `irq_wait` whose `handle` was not previously minted for the calling
/// task (capabilities are unforgeable tokens;
/// no trusted-caller shortcuts). The wire representation is the raw
/// `u64`; the wrapper exists so call sites cannot confuse it with
/// arbitrary integer arguments.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct IrqHandle(u64);

impl IrqHandle {
    /// Reserved invalid value.
    ///
    /// The kernel must never mint this value; it is reserved so a
    /// caller-zeroed buffer cannot be mistaken for a live handle.
    pub const INVALID: Self = Self(0);

    /// Wrap a raw value as a handle.
    ///
    /// Reserved for the kernel's IRQ allocator. User-space code
    /// receives handles from `irq_bind`; constructing one by hand
    /// gains nothing because the kernel re-checks the handle against
    /// the caller's binding on every `irq_wait`.
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Raw on-wire value.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::{IrqHandle, SyscallNumber, WaitFlags, SYSCALL_TABLE_HASH_LEN};
    use crate::Errno;

    #[test]
    fn well_known_numbers_are_frozen() {
        // Numeric assignments are part of abi-v1; do not renumber.
        assert_eq!(SyscallNumber::YIELD.as_u16(), 0);
        assert_eq!(SyscallNumber::EXIT.as_u16(), 1);
        assert_eq!(SyscallNumber::IPC_SEND.as_u16(), 2);
        assert_eq!(SyscallNumber::IPC_RECV.as_u16(), 3);
        assert_eq!(SyscallNumber::CAP_QUERY.as_u16(), 4);
        assert_eq!(SyscallNumber::CAP_DELEGATE.as_u16(), 5);
        assert_eq!(SyscallNumber::CAP_REVOKE.as_u16(), 6);
        assert_eq!(SyscallNumber::CLOCK_GET.as_u16(), 7);
        assert_eq!(SyscallNumber::IRQ_BIND.as_u16(), 8);
        assert_eq!(SyscallNumber::IRQ_WAIT.as_u16(), 9);
        assert_eq!(SyscallNumber::RANDOM_GET.as_u16(), 10);
        assert_eq!(SyscallNumber::STREAM_WRITE.as_u16(), 11);
        assert_eq!(SyscallNumber::SPAWN.as_u16(), 12);
        assert_eq!(SyscallNumber::STREAM_READ.as_u16(), 13);
        assert_eq!(SyscallNumber::MEM_MAP.as_u16(), 14);
        assert_eq!(SyscallNumber::MEM_UNMAP.as_u16(), 15);
        assert_eq!(SyscallNumber::WAIT.as_u16(), 16);
        assert_eq!(SyscallNumber::RLIMIT_GET.as_u16(), 17);
        assert_eq!(SyscallNumber::RLIMIT_SET.as_u16(), 18);
        assert_eq!(SyscallNumber::USERS_DB_READ.as_u16(), 19);
        assert_eq!(SyscallNumber::CONSOLE_COUNT.as_u16(), 20);
        assert_eq!(SyscallNumber::STREAM_INPUT_MODE.as_u16(), 21);
        assert_eq!(SyscallNumber::KEY_INJECT.as_u16(), 22);
        assert_eq!(SyscallNumber::DISPLAY_ACQUIRE.as_u16(), 23);
        assert_eq!(SyscallNumber::DISPLAY_RELEASE.as_u16(), 24);
        assert_eq!(SyscallNumber::KEYBOARD_READ.as_u16(), 25);
        assert_eq!(SyscallNumber::MMIO_MAP.as_u16(), 26);
        assert_eq!(SyscallNumber::PORT_READ.as_u16(), 117);
        assert_eq!(SyscallNumber::PORT_WRITE.as_u16(), 118);
        assert_eq!(SyscallNumber::DMA_ALLOC.as_u16(), 27);
        assert_eq!(SyscallNumber::RESOURCE_GRANTS.as_u16(), 28);
        assert_eq!(SyscallNumber::HW_TREE_READ.as_u16(), 29);
        assert_eq!(SyscallNumber::HW_TREE_WAIT.as_u16(), 30);
        assert_eq!(SyscallNumber::IPC_CALL.as_u16(), 31);
        assert_eq!(SyscallNumber::CALL_CREATE.as_u16(), 32);
        assert_eq!(SyscallNumber::CALL_RECV.as_u16(), 33);
        assert_eq!(SyscallNumber::CALL_REPLY.as_u16(), 34);
        assert_eq!(SyscallNumber::USERS_DB_WAIT.as_u16(), 35);
        assert_eq!(SyscallNumber::LOG_EMIT.as_u16(), 36);
        assert_eq!(SyscallNumber::HW_EMIT_NODE.as_u16(), 37);
        assert_eq!(SyscallNumber::HW_REMOVE_NODE.as_u16(), 38);
        assert_eq!(SyscallNumber::MSI_ALLOC.as_u16(), 39);
        assert_eq!(SyscallNumber::SHM_CREATE.as_u16(), 40);
        assert_eq!(SyscallNumber::SHM_MAP.as_u16(), 41);
        assert_eq!(SyscallNumber::SHM_UNMAP.as_u16(), 42);
        assert_eq!(SyscallNumber::WAITSET_CREATE.as_u16(), 43);
        assert_eq!(SyscallNumber::WAITSET_CTL.as_u16(), 44);
        assert_eq!(SyscallNumber::WAITSET_WAIT.as_u16(), 45);
        assert_eq!(SyscallNumber::FS_OPEN.as_u16(), 46);
        assert_eq!(SyscallNumber::FS_CLOSE.as_u16(), 47);
        assert_eq!(SyscallNumber::FS_READ.as_u16(), 48);
        assert_eq!(SyscallNumber::FS_WRITE.as_u16(), 49);
        assert_eq!(SyscallNumber::FS_READDIR.as_u16(), 50);
        assert_eq!(SyscallNumber::FS_STAT.as_u16(), 51);
        assert_eq!(SyscallNumber::FS_TRUNCATE.as_u16(), 52);
        assert_eq!(SyscallNumber::FS_SYNC.as_u16(), 53);
        assert_eq!(SyscallNumber::FS_MKDIR.as_u16(), 54);
        assert_eq!(SyscallNumber::FS_UNLINK.as_u16(), 55);
        assert_eq!(SyscallNumber::DMA_FREE.as_u16(), 56);
        assert_eq!(SyscallNumber::FS_RENAME.as_u16(), 57);
        assert_eq!(SyscallNumber::CALL_PEER_ORIGIN.as_u16(), 58);
        assert_eq!(SyscallNumber::WALL_TIME_GET.as_u16(), 59);
        assert_eq!(SyscallNumber::WALL_TIME_SET.as_u16(), 60);
        assert_eq!(SyscallNumber::BOOT_ID_GET.as_u16(), 61);
        assert_eq!(SyscallNumber::SYSINFO_INTROSPECT.as_u16(), 62);
        assert_eq!(SyscallNumber::TERMINAL_SIZE.as_u16(), 63);
        assert_eq!(SyscallNumber::SIGNAL.as_u16(), 64);
        assert_eq!(SyscallNumber::FS_CHDIR.as_u16(), 65);
        assert_eq!(SyscallNumber::FS_GETCWD.as_u16(), 66);
        assert_eq!(SyscallNumber::RESOURCE_OPEN.as_u16(), 67);
        assert_eq!(SyscallNumber::SELF_ORIGIN.as_u16(), 68);
        assert_eq!(SyscallNumber::USERS_ADMIN.as_u16(), 69);
        assert_eq!(SyscallNumber::PORT_BIND.as_u16(), 88);
        assert_eq!(SyscallNumber::BOOT_FACTS_GET.as_u16(), 89);
        assert_eq!(SyscallNumber::SCHED_SET_REALTIME.as_u16(), 95);
        assert_eq!(SyscallNumber::FS_SET_OWNER.as_u16(), 96);
        assert_eq!(SyscallNumber::PTY_CREATE.as_u16(), 97);
        assert_eq!(SyscallNumber::PTY_SET_SIZE.as_u16(), 98);
        assert_eq!(SyscallNumber::CALL_POST.as_u16(), 99);
    }

    #[test]
    fn the_later_numbers_are_frozen_too() {
        assert_eq!(SyscallNumber::CALL_REAP.as_u16(), 100);
        assert_eq!(SyscallNumber::CALL_CANCEL.as_u16(), 101);
        assert_eq!(SyscallNumber::FS_WATCH.as_u16(), 136);
        assert_eq!(SyscallNumber::FS_WATCH_READ.as_u16(), 137);
        assert_eq!(SyscallNumber::PORT_ADMIT.as_u16(), 138);
        assert_eq!(SyscallNumber::FOREGROUND_HELD.as_u16(), 139);
        assert_eq!(SyscallNumber::HW_NODE_SETTLE.as_u16(), 140);
        assert_eq!(SyscallNumber::CONSOLE_ADOPT.as_u16(), 141);
        assert_eq!(SyscallNumber::WAITSET_CLOSE.as_u16(), 142);
        assert_eq!(SyscallNumber::PORT_UNBIND.as_u16(), 143);
        assert_eq!(SyscallNumber::CALL_PEER_PORT.as_u16(), 144);
        assert_eq!(SyscallNumber::HW_NODE_KEY_SOURCE.as_u16(), 145);
        assert_eq!(SyscallNumber::FD_GRANT_LOCATION.as_u16(), 146);
        assert_eq!(SyscallNumber::FD_REDEEM_LOCATION.as_u16(), 147);
        assert_eq!(SyscallNumber::CONSOLE_DAMAGE.as_u16(), 148);
        assert_eq!(SyscallNumber::CONSOLE_RELINQUISH.as_u16(), 149);
        assert_eq!(SyscallNumber::SHARE_MAP.as_u16(), 150);
        assert_eq!(SyscallNumber::FS_SEEK_REGION.as_u16(), 151);
        assert_eq!(SyscallNumber::FS_PUNCH.as_u16(), 152);
        assert_eq!(SyscallNumber::FS_UMASK.as_u16(), 153);
        assert_eq!(SyscallNumber::FS_ACCESS.as_u16(), 154);
        assert_eq!(SyscallNumber::VOLUME_READ.as_u16(), 155);
        assert_eq!(SyscallNumber::VOLUME_WRITE.as_u16(), 156);
        assert_eq!(SyscallNumber::VOLUME_CTL.as_u16(), 157);
        assert_eq!(SyscallNumber::VOLUME_SERVE.as_u16(), 158);
        assert_eq!(SyscallNumber::FSSERVE_OFFER.as_u16(), 159);
        assert_eq!(SyscallNumber::FSSERVE_ATTACH.as_u16(), 160);
        assert_eq!(SyscallNumber::FSSERVE_CTL.as_u16(), 161);
        assert_eq!(SyscallNumber::VIEW_BIND.as_u16(), 162);
        assert_eq!(SyscallNumber::VIEW_UNBIND.as_u16(), 163);
        assert_eq!(SyscallNumber::IMAGE_ATTACH.as_u16(), 164);
        assert_eq!(SyscallNumber::ARCHIVE_READ.as_u16(), 165);
        assert_eq!(SyscallNumber::ARCHIVE_WRITE.as_u16(), 166);
        assert_eq!(SyscallNumber::CALL_AWAIT.as_u16(), 167);
        assert_eq!(SyscallNumber::VOLUME_RETITLE.as_u16(), 168);
        assert_eq!(SyscallNumber::VOLUME_REPLAY.as_u16(), 169);
        assert_eq!(SyscallNumber::CHILD_ORIGIN.as_u16(), 170);
        assert_eq!(SyscallNumber::SHM_GRANT_TO.as_u16(), 171);
        assert_eq!(SyscallNumber::CODE_INSTALL.as_u16(), 172);
        assert_eq!(SyscallNumber::FS_SET_TIMES.as_u16(), 173);
        assert_eq!(SyscallNumber::FS_VOLUME_STATS.as_u16(), 174);
        assert_eq!(SyscallNumber::MMIO_UNMAP.as_u16(), 175);
        assert_eq!(SyscallNumber::CALL_DESTROY.as_u16(), 176);
        assert_eq!(SyscallNumber::FD_DUP.as_u16(), 177);
        assert_eq!(SyscallNumber::DMA_CONTEXT_CREATE.as_u16(), 178);
        assert_eq!(SyscallNumber::DMA_CONTEXT_SELECT.as_u16(), 179);
        assert_eq!(SyscallNumber::DMA_CONTEXT_END.as_u16(), 180);
        assert_eq!(SyscallNumber::DEVICE_RESET.as_u16(), 181);
        assert_eq!(SyscallNumber::SYSTEM_CONFIG_READ.as_u16(), 182);
        assert_eq!(SyscallNumber::IRQ_REARM.as_u16(), 188);
        assert_eq!(SyscallNumber::DMA_REGION_MAP.as_u16(), 189);
        assert_eq!(SyscallNumber::DMA_REGION_UNMAP.as_u16(), 190);
        assert_eq!(SyscallNumber::SHM_SYNC.as_u16(), 191);
        assert_eq!(SyscallNumber::SHM_LIVES.as_u16(), 192);
        assert_eq!(SyscallNumber::SEAT_GIVE.as_u16(), 193);
        assert_eq!(SyscallNumber::SPAWN_PREPARE.as_u16(), 194);
    }

    #[test]
    fn irq_handle_round_trips_and_invalid_is_zero() {
        assert_eq!(IrqHandle::INVALID.as_u64(), 0);
        let h = IrqHandle::from_raw(0xDEAD_BEEF_CAFE_F00D);
        assert_eq!(h.as_u64(), 0xDEAD_BEEF_CAFE_F00D);
        assert_ne!(h, IrqHandle::INVALID);
    }

    #[test]
    fn from_raw_enforces_table_bounds() {
        assert_eq!(
            SyscallNumber::from_raw(SyscallNumber::MAX).map(SyscallNumber::as_u16),
            Ok(1023)
        );
        assert_eq!(
            SyscallNumber::from_raw(SyscallNumber::MAX + 1),
            Err(Errno::OutOfRange),
        );
    }

    #[test]
    fn from_register_validates_the_whole_register() {
        assert_eq!(
            SyscallNumber::from_register(0).map(SyscallNumber::as_u16),
            Ok(0)
        );
        assert_eq!(
            SyscallNumber::from_register(u64::from(SyscallNumber::MAX)).map(SyscallNumber::as_u16),
            Ok(1023)
        );
        assert_eq!(
            SyscallNumber::from_register(u64::from(SyscallNumber::MAX) + 1),
            Err(Errno::OutOfRange)
        );

        // A bit set above the identifier space names no syscall. Narrowing
        // the register instead would answer with the low half — `yield` for
        // the first case here — so each of these must refuse.
        for high_bit in 16..64 {
            for low in [0u64, 1, u64::from(SyscallNumber::MAX)] {
                let aliased = (1u64 << high_bit) | low;
                assert_eq!(
                    SyscallNumber::from_register(aliased),
                    Err(Errno::OutOfRange),
                    "{aliased:#x} must not decode"
                );
            }
        }
        assert_eq!(
            SyscallNumber::from_register(u64::MAX),
            Err(Errno::OutOfRange)
        );
    }

    #[test]
    fn hash_length_matches_sha256() {
        assert_eq!(SYSCALL_TABLE_HASH_LEN, 32);
    }

    #[test]
    fn wait_flags_empty_is_blocking() {
        let f = WaitFlags::empty();
        assert_eq!(f.bits(), 0);
        assert!(!f.is_nonblock());
    }

    #[test]
    fn wait_flags_nonblock_round_trips() {
        let f = WaitFlags::NONBLOCK;
        assert!(f.is_nonblock());
        let again = WaitFlags::from_bits(f.bits()).expect("defined bit");
        assert_eq!(again, f);
    }

    #[test]
    fn wait_flags_stopped_round_trips_and_combines() {
        let f = WaitFlags::STOPPED;
        assert!(f.is_stopped());
        assert!(!f.is_nonblock());
        assert_eq!(WaitFlags::from_bits(f.bits()), Ok(f));
        // The stop-report request combines with the non-blocking poll.
        let both = WaitFlags::from_bits(WaitFlags::NONBLOCK.bits() | WaitFlags::STOPPED.bits())
            .expect("defined bits");
        assert!(both.is_nonblock());
        assert!(both.is_stopped());
    }

    #[test]
    fn wait_flags_reserved_bits_are_rejected() {
        // Bit 2 is the first reserved bit today.
        assert_eq!(WaitFlags::from_bits(1 << 2), Err(Errno::OutOfRange));
        assert_eq!(WaitFlags::from_bits(u32::MAX), Err(Errno::OutOfRange));
    }
}
